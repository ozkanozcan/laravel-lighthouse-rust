//! Public document-cache ports: nuwave/lighthouse v6.72.5,
//! 574cdcfe20331cb8bb8c3a82288a3d78f9656561. Process-local AST/proofs replace
//! PHP serialization and cache events; counters measure actual library work.
/*
MIT License

Copyright (c) 2018 Christopher Moore

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{
    Context, DataSource, DocumentCacheConfig, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
struct NoData;
impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("no database")
    }
    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("no database")
    }
    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("no database")
    }
}
fn context() -> Context {
    Context::new(Arc::new(NoData))
}

// Observe the external storage boundary while delegating to the real bounded store.
struct StoreProbe {
    memory: laravel_lighthouse::MemoryDocumentCache,
    reads: AtomicUsize,
    writes: AtomicUsize,
    keys: std::sync::Mutex<Vec<String>>,
    ttls: std::sync::Mutex<Vec<std::time::Duration>>,
}
impl StoreProbe {
    fn new(capacity: usize, clock: Arc<AtomicUsize>) -> Self {
        Self {
            memory: laravel_lighthouse::MemoryDocumentCache::with_clock(capacity, move || {
                std::time::Duration::from_secs(clock.load(Ordering::SeqCst) as u64)
            }),
            reads: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            keys: Default::default(),
            ttls: Default::default(),
        }
    }
}
impl laravel_lighthouse::DocumentCacheStorage for StoreProbe {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<laravel_lighthouse::DocumentCacheEntry>>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.keys.lock().unwrap().push(key.to_owned());
        self.memory.get(key)
    }
    fn insert<'a>(
        &'a self,
        key: String,
        entry: laravel_lighthouse::DocumentCacheEntry,
        ttl: std::time::Duration,
    ) -> BoxFuture<'a, Result<()>> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.ttls.lock().unwrap().push(ttl);
        self.memory.insert(key, entry, ttl)
    }
}
fn build(config: DocumentCacheConfig, calls: Arc<AtomicUsize>) -> GraphQL {
    GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(config)
            .resolver("Foo", move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!(42)) }
            }),
    )
    .unwrap()
}
// QueryCacheTest.php::testEnabledWithDefaults, through ordinary public execute
// rather than a manual preparation helper. Resolver effects are never cached.
#[tokio::test]
async fn normal_execute_automatically_reuses_parsed_documents() {
    let calls = Arc::new(AtomicUsize::new(0));
    let graphql = build(
        DocumentCacheConfig {
            query_enabled: true,
            ..Default::default()
        },
        Arc::clone(&calls),
    );
    for _ in 0..2 {
        assert_eq!(
            graphql
                .execute_json(laravel_lighthouse::Request::new("{ foo }"), context())
                .await,
            json!({"data":{"foo":42}}),
        );
        assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// QueryCacheTest.php::testEnabledWithDefaults: core defaults match native
// configuration (query on, structural validation opt-in).
#[tokio::test]
async fn core_defaults_cache_queries_not_validation() {
    let graphql = build(DocumentCacheConfig::default(), Arc::new(AtomicUsize::new(0)));
    for _ in 0..2 {
        assert_eq!(
            graphql.execute_json("{ foo }", context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 0);
}

// Additional native trust boundary: a supplied AST with invalid/different source
// bypasses parsed-cache I/O and preserves its own operation/variables.
#[tokio::test]
async fn supplied_ast_bypasses_query_cache_without_losing_request_fields() {
    use laravel_lighthouse::{Request, Variables};
    let store = Arc::new(StoreProbe::new(8, Arc::new(AtomicUsize::new(0))));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(n: Int!): Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                store: "observed".into(),
                ..Default::default()
            })
            .document_cache_store("observed", store.clone())
            .resolver("Foo", |info| async move { Ok(info.args["n"].clone()) }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo(n: 1) }", context()).await,
        json!({"data":{"foo":1}})
    );
    let mut request = Request::new("invalid source deliberately not parsed")
        .operation_name("Chosen")
        .variables(Variables::from_json(json!({"n":77})));
    request.set_parsed_query(
        async_graphql::parser::parse_query("query Chosen($n: Int!) { selected: foo(n: $n) }").unwrap(),
    );
    assert_eq!(
        graphql.execute_json(request, context()).await,
        json!({"data":{"selected":77}})
    );
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(store.reads.load(Ordering::SeqCst), 1);
    assert_eq!(store.writes.load(Ordering::SeqCst), 1);
}

// Additional native privacy/admission contract: external-store keys are bounded
// opaque selectors, never raw source/variable values. Payload identity stays exact.
#[tokio::test]
async fn document_store_keys_do_not_expose_source_literals() {
    let store = Arc::new(StoreProbe::new(8, Arc::new(AtomicUsize::new(0))));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(secret: String): Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                validation_enabled: true,
                store: "observed".into(),
                ..Default::default()
            })
            .document_cache_store("observed", store.clone())
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    let source = r#"{ foo(secret: "never-log-this-marker") }"#;
    for _ in 0..2 {
        assert_eq!(
            graphql.execute_json(source, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    let keys = store.keys.lock().unwrap();
    assert_eq!(keys.len(), 4);
    assert!(
        keys.iter()
            .all(|key| key.len() <= 128 && !key.contains("never-log-this-marker") && !key.contains(source)),
        "store key exposed source"
    );
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 1);
}

// Additional native retention bound: a short cache key/source cannot admit an
// arbitrarily large caller-supplied AST into an opaque structural proof cache.
#[tokio::test]
async fn oversized_supplied_ast_executes_without_cache_io() {
    use laravel_lighthouse::Request;
    let store = Arc::new(StoreProbe::new(8, Arc::new(AtomicUsize::new(0))));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(text: String): Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                validation_enabled: true,
                max_document_bytes: 64,
                store: "observed".into(),
                ..Default::default()
            })
            .document_cache_store("observed", store.clone())
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    let actual = format!("{{ foo(text: {:?}) }}", "x".repeat(8192));
    for _ in 0..2 {
        let mut request = Request::new("{ foo }");
        request.set_parsed_query(async_graphql::parser::parse_query(&actual).unwrap());
        assert_eq!(
            graphql.execute_json(request, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 2);
}

// Additional native parsed-payload budget: AST overhead must fit the logical
// representation budget too, not just the source-byte admission limit.
#[tokio::test]
async fn parsed_ast_overhead_is_bounded_before_retention() {
    let store = Arc::new(StoreProbe::new(8, Arc::new(AtomicUsize::new(0))));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                max_document_bytes: 64,
                store: "observed".into(),
                ..Default::default()
            })
            .document_cache_store("observed", store.clone())
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    for _ in 0..2 {
        assert_eq!(
            graphql
                .execute_json("{ a: foo b: foo c: foo d: foo e: foo f: foo }", context())
                .await,
            json!({"data":{"a":42,"b":42,"c":42,"d":42,"e":42,"f":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 2);
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
}

// ValidationCachingTest.php::testEnabled: actual engine structural-stage work,
// not adapter get/put counts; no cached ValidationResult or resolver response.
#[tokio::test]
async fn test_validation_cache_enabled() {
    let calls = Arc::new(AtomicUsize::new(0));
    let graphql = build(
        DocumentCacheConfig {
            validation_enabled: true,
            ..Default::default()
        },
        Arc::clone(&calls),
    );
    for _ in 0..2 {
        assert_eq!(
            graphql.execute_json("{ foo }", context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// Additional Rust external-store boundary: outage must be a measured miss,
// never a skipped validation or failed resolver response.
#[tokio::test]
async fn cache_store_outages_fail_open() {
    use laravel_lighthouse::{DocumentCacheEntry, DocumentCacheStorage, Error};
    struct Outage;
    impl DocumentCacheStorage for Outage {
        fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<DocumentCacheEntry>>> {
            Box::pin(async { Err(Error::internal("cache unavailable")) })
        }
        fn insert<'a>(&'a self, _: String, _: DocumentCacheEntry, _: std::time::Duration) -> BoxFuture<'a, Result<()>> {
            Box::pin(async { Err(Error::internal("cache unavailable")) })
        }
    }
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                query_enabled: true,
                validation_enabled: true,
                store: "outage".into(),
                ..Default::default()
            })
            .document_cache_store("outage", Arc::new(Outage))
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    for _ in 0..2 {
        let request = graphql.cached_request("{ foo }").await.unwrap();
        assert_eq!(
            graphql.execute_json(request, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 2);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 2);
    assert!(graphql.document_cache_stats().storage_errors > 0);
}

// Additional Rust supplied-AST trust boundary: limits inspect the executed
// document regardless of cache switches, lifecycle hooks, or source text.
#[tokio::test]
async fn cache_limits_follow_authoritative_parsed_document() {
    for validation_enabled in [true, false] {
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::clone(&calls);
        let mut lighthouse = Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                query_enabled: false,
                validation_enabled,
                ..Default::default()
            })
            .resolver("Foo", move |_| {
                effects.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!(42)) }
            });
        lighthouse.settings_mut().max_query_complexity = Some(1);
        let graphql = GraphQL::build(lighthouse).unwrap();
        assert_eq!(
            graphql.execute_json("{ foo }", context()).await,
            json!({"data":{"foo":42}})
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        for source in ["{ foo }", "invalid", ""] {
            let mut request = laravel_lighthouse::Request::new(source);
            request.set_parsed_query(async_graphql::parser::parse_query("{ first: foo second: foo }").unwrap());
            let response = graphql.execute_json(request, context()).await;
            assert_eq!(
                response["errors"][0]["message"], "Max query complexity should be 1 but got 2.",
                "validation_enabled={validation_enabled}, source={source:?}: {response}"
            );
            assert!(response["data"].is_null());
            assert_eq!(calls.load(Ordering::SeqCst), 1, "rejected before resolver effects");
        }
    }
}

// Additional Rust warm-path contract: operation selection, variable coercion,
// live literal predicates, variable-dependent complexity and auth never cache.
#[tokio::test]
async fn warm_validation_preserves_request_dependent_checks() {
    use laravel_lighthouse::{AuthUser, Request, Variables};
    use std::sync::atomic::AtomicBool;
    let accepts = Arc::new(AtomicBool::new(true));
    let predicate = Arc::clone(&accepts);
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = Arc::clone(&calls);
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"scalar Guarded type Query { foo(n: Int!, value: Guarded): Int! @guard @complexity(resolver: "Cost") @field(resolver: "Foo") }"#)
        .document_cache(DocumentCacheConfig { query_enabled: true, validation_enabled: true, ..Default::default() })
        .scalar("Guarded", move |_| predicate.load(Ordering::SeqCst))
        .complexity("Cost", |_, args| args.get("n").and_then(Value::as_u64).unwrap_or(0) as usize)
        .resolver("Foo", move |_| { effects.fetch_add(1, Ordering::SeqCst); async { Ok(json!(42)) } });
    lighthouse.settings_mut().max_query_complexity = Some(2);
    let graphql = GraphQL::build(lighthouse).unwrap();
    let source = r#"query One($n: Int!) { foo(n: $n, value: "valid") } query Two($n: Int!) { alias: foo(n: $n, value: "valid") }"#;
    let authenticated = || context().with_user(Some(AuthUser::new(Row::new(), ())));
    for (operation, data) in [("One", json!({"foo":42})), ("Two", json!({"alias":42}))] {
        let request = graphql
            .cached_request(source)
            .await
            .unwrap()
            .operation_name(operation)
            .variables(Variables::from_json(json!({"n":1})));
        assert_eq!(
            graphql.execute_json(request, authenticated()).await,
            json!({"data":data})
        );
    }
    let request = || {
        Request::new(source)
            .operation_name("One")
            .variables(Variables::from_json(json!({"n":1})))
    };
    let denied = graphql.execute_json(request(), context()).await;
    assert_eq!(denied["errors"][0]["message"], "Unauthenticated.");
    let costly = graphql
        .execute_json(
            request().variables(Variables::from_json(json!({"n":3}))),
            authenticated(),
        )
        .await;
    assert_eq!(
        costly["errors"][0]["message"],
        "Max query complexity should be 2 but got 3."
    );
    let invalid = graphql
        .execute_json(
            request().variables(Variables::from_json(json!({"n":"bad"}))),
            authenticated(),
        )
        .await;
    assert!(invalid.get("errors").is_some());
    assert!(
        graphql
            .execute_json(request().operation_name("Missing"), authenticated())
            .await
            .get("errors")
            .is_some()
    );
    accepts.store(false, Ordering::SeqCst);
    assert!(
        graphql
            .execute_json(request(), authenticated())
            .await
            .get("errors")
            .is_some()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 1);
}

// QueryCacheTest.php::testDifferentQueriesHasDifferentKeys and
// ValidationCachingTest.php::{testDifferentQueriesHasDifferentKeys,testErrorsAreNotCached}.
#[tokio::test]
async fn distinct_documents_and_invalid_documents() {
    let graphql = build(
        DocumentCacheConfig {
            query_enabled: true,
            validation_enabled: true,
            ..Default::default()
        },
        Arc::new(AtomicUsize::new(0)),
    );
    for source in ["{ foo }", "{ alias: foo }", "{ missing }", "{ missing }"] {
        let request = graphql.cached_request(source).await.unwrap();
        let response = graphql.execute_json(request, context()).await;
        assert_eq!(response.get("errors").is_some(), source == "{ missing }");
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 3);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 4);
    for _ in 0..2 {
        assert!(graphql.cached_request("{").await.is_err());
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 5);
}

#[cfg(feature = "laravel")]
mod common;

#[cfg(feature = "laravel")]
mod automatic_http {
    use super::*;
    use laravel::config::database::ConnectionConfig;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::{LighthouseServer, LighthouseServiceProvider};

    fn application(provider: LighthouseServiceProvider) -> laravel::foundation::ApplicationBuilder {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "sync"),
                ("BROADCAST_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "memory"),
                ("FEATURE_STORE", "memory"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(|config, _| {
                config.database.default = "document_cache".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("document_cache", connection);
            })
            .with_providers(move |providers| {
                providers.add(provider);
            })
    }

    // QueryCacheTest.php::testStoreModeWithRestrictedSerializableClasses and
    // ValidationCachingTest.php::testEnabled, with deterministic native TTL.
    #[laravel::test]
    async fn configured_store_and_ttl_control_http_reuse() {
        let now = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(StoreProbe::new(8, Arc::clone(&now)));
        let app = application(LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
                .document_cache_store("observed", store.clone())
                .resolver("Foo", |_| async { Ok(json!(42)) }),
        ))
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_STORE", "observed")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_TTL_SECONDS", "5")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_CAPACITY", "8")
        .with_env("LIGHTHOUSE_VALIDATION_CACHE_ENABLED", "true")
        .create();
        for second in [0, 4, 5] {
            now.store(second, Ordering::SeqCst);
            let response = app.post("/graphql").json(json!({"query":"{ foo }"})).await;
            response.assert_ok();
            assert_eq!(response.json(), json!({"data":{"foo":42}}));
        }
        let server = app.resolve::<LighthouseServer>().await;
        assert_eq!(server.schema().document_cache_stats().parse_calls, 2);
        assert_eq!(server.schema().document_cache_stats().structural_validation_calls, 2);
        assert_eq!(store.reads.load(Ordering::SeqCst), 6);
        assert_eq!(store.writes.load(Ordering::SeqCst), 4);
        assert_eq!(*store.ttls.lock().unwrap(), vec![std::time::Duration::from_secs(5); 4]);
    }

    // QueryCacheTest.php::testDisabled and ValidationCachingTest.php::testDisabled:
    // real GET/POST/batch execution must not read or write an injected store.
    #[laravel::test]
    async fn disabled_http_caches_perform_zero_storage_io() {
        let store = Arc::new(StoreProbe::new(8, Arc::new(AtomicUsize::new(0))));
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::clone(&calls);
        let app = application(LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
                .document_cache_store("observed", store.clone())
                .resolver("Foo", move |_| {
                    effects.fetch_add(1, Ordering::SeqCst);
                    async { Ok(json!(42)) }
                }),
        ))
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_STORE", "observed")
        .with_env("LIGHTHOUSE_QUERY_CACHE_ENABLED", "false")
        .with_env("LIGHTHOUSE_VALIDATION_CACHE_ENABLED", "false")
        .create();
        assert_eq!(
            app.post("/graphql").json(json!({"query":"{ foo }"})).await.json(),
            json!({"data":{"foo":42}})
        );
        assert_eq!(
            app.get("/graphql?query=%7B%20foo%20%7D").await.json(),
            json!({"data":{"foo":42}})
        );
        assert_eq!(
            app.post("/graphql")
                .json(json!([{"query":"{ foo }"},{"query":"{ foo }"}]))
                .await
                .json(),
            json!([{"data":{"foo":42}},{"data":{"foo":42}}])
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert_eq!(store.reads.load(Ordering::SeqCst), 0);
        assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    }

    // ValidationCachingTest.php::{testEnabled,testErrorsAreNotCached} plus native
    // batch isolation, live predicates, operation selection and variable cost.
    #[laravel::test]
    async fn batches_keep_variables_limits_and_invalid_members_isolated() {
        use std::sync::atomic::AtomicBool;
        let accepts = Arc::new(AtomicBool::new(true));
        let predicate = Arc::clone(&accepts);
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::clone(&calls);
        let app = application(LighthouseServiceProvider::new(Lighthouse::new()
            .schema_sdl(r#"scalar Live type Query { foo(n: Int!, token: Live): Int! @complexity(resolver: "Cost") @field(resolver: "Foo") }"#)
            .scalar("Live", move |_| predicate.load(Ordering::SeqCst))
            .complexity("Cost", |_, args| args.get("n").and_then(Value::as_u64).unwrap_or(0) as usize)
            .resolver("Foo", move |info| { effects.fetch_add(1, Ordering::SeqCst); async move { Ok(info.args["n"].clone()) } })))
            .with_env("LIGHTHOUSE_VALIDATION_CACHE_ENABLED", "true")
            .with_env("LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY", "3").create();
        let source = r#"query One($n: Int!) { foo(n: $n, token: "allowed") } query Two($n: Int!) { other: foo(n: $n, token: "allowed") }"#;
        let response = app
            .post("/graphql")
            .json(json!([
                {"query":source,"operationName":"One","variables":{"n":1}},
                "not an operation",
                {"query":source,"operationName":"Two","variables":{"n":2}},
                {"query":source,"operationName":"One","variables":{"n":4}},
                {"query":source,"operationName":"One","variables":{"n":"bad"}},
                {"query":source,"operationName":"Missing","variables":{"n":1}},
                {"query":source,"operationName":"One","variables":{"n":3}},
                {"query":"{ missing }"}, {"query":"{ missing }"},
                {"query":"{"}, {"query":"{"}
            ]))
            .await;
        response.assert_ok();
        let results = response.json();
        assert_eq!(results[0], json!({"data":{"foo":1}}));
        assert_eq!(results[2], json!({"data":{"other":2}}));
        assert_eq!(results[6], json!({"data":{"foo":3}}));
        assert_eq!(
            results[3]["errors"][0]["message"],
            "Max query complexity should be 3 but got 4."
        );
        for index in [1, 4, 5, 7, 8, 9, 10] {
            assert!(results[index].get("errors").is_some(), "{results}");
        }
        let server = app.resolve::<LighthouseServer>().await;
        assert_eq!(server.schema().document_cache_stats().parse_calls, 4);
        assert_eq!(server.schema().document_cache_stats().structural_validation_calls, 3);
        accepts.store(false, Ordering::SeqCst);
        let rejected = app
            .post("/graphql")
            .json(json!({"query":source,"operationName":"One","variables":{"n":1}}))
            .await;
        assert!(rejected.json().get("errors").is_some());
        assert_eq!(server.schema().document_cache_stats().structural_validation_calls, 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    // Additional HTTP acceptance: Cache-Control analysis must share the same
    // parsed document instead of hiding extra parser work after execution.
    #[laravel::test]
    async fn cache_control_headers_do_not_reparse_warm_requests() {
        let app = application(LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl(r#"type Query { foo: Int! @cacheControl(maxAge: 60) @field(resolver: "Foo") }"#)
                .resolver("Foo", |_| async { Ok(json!(42)) }),
        ))
        .create();
        for _ in 0..2 {
            let response = app.post("/graphql").json(json!({"query":"{ foo }"})).await;
            response.assert_ok();
            assert_eq!(response.json(), json!({"data":{"foo":42}}));
            assert_eq!(response.header("cache-control"), Some("max-age=60, public"));
        }
        let server = app.resolve::<LighthouseServer>().await;
        assert_eq!(server.schema().document_cache_stats().parse_calls, 1);
    }

    // Additional HTTP authorization control: successful document proofs must
    // not cache live native gate decisions or resolver responses.
    #[laravel::test]
    async fn warm_http_documents_rerun_authorization() {
        use std::sync::atomic::AtomicBool;
        let allowed = Arc::new(AtomicBool::new(true));
        let policy = Arc::clone(&allowed);
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::clone(&calls);
        let app = application(LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl(r#"type Query { foo: Int! @can(ability: "allowed") @field(resolver: "Foo") }"#)
                .gate("allowed", move |_| {
                    let result = policy.load(Ordering::SeqCst);
                    async move { Ok(result) }
                })
                .resolver("Foo", move |_| {
                    effects.fetch_add(1, Ordering::SeqCst);
                    async { Ok(json!(42)) }
                }),
        ))
        .with_env("LIGHTHOUSE_VALIDATION_CACHE_ENABLED", "true")
        .create();
        assert_eq!(
            app.post("/graphql").json(json!({"query":"{ foo }"})).await.json(),
            json!({"data":{"foo":42}})
        );
        allowed.store(false, Ordering::SeqCst);
        let denied = app.post("/graphql").json(json!({"query":"{ foo }"})).await;
        assert_eq!(denied.json()["errors"][0]["message"], "This action is unauthorized.");
        let server = app.resolve::<LighthouseServer>().await;
        assert_eq!(server.schema().document_cache_stats().parse_calls, 1);
        assert_eq!(server.schema().document_cache_stats().structural_validation_calls, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // QueryCacheTest.php::testEnabledWithDefaults: real provider + native HTTP,
    // default bounded memory mode, no manual request-preparation helper.
    #[laravel::test]
    async fn defaults_cache_post_and_get_automatically() {
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::clone(&calls);
        let app = application(LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
                .resolver("Foo", move |_| {
                    effects.fetch_add(1, Ordering::SeqCst);
                    async { Ok(json!(42)) }
                }),
        ))
        .create();
        let post = app.post("/graphql").json(json!({"query":"{ foo }"})).await;
        post.assert_ok();
        assert_eq!(post.json(), json!({"data":{"foo":42}}));
        let get = app.get("/graphql?query=%7B%20foo%20%7D").await;
        get.assert_ok();
        assert_eq!(get.json(), json!({"data":{"foo":42}}));
        let server = app.resolve::<LighthouseServer>().await;
        assert_eq!(server.schema().document_cache_stats().parse_calls, 1);
        assert_eq!(server.schema().document_cache_stats().structural_validation_calls, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

// Additional Rust typed framework configuration contract; no global env mutation.
#[cfg(feature = "laravel")]
#[test]
fn framework_document_cache_controls() {
    let app = common::configure()
        .with_env("LIGHTHOUSE_QUERY_CACHE_ENABLED", "true")
        .with_env("LIGHTHOUSE_VALIDATION_CACHE_ENABLED", "true")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_TTL_SECONDS", "17")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_CAPACITY", "8")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_MAX_BYTES", "1024")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_STORE", "custom")
        .with_env("LIGHTHOUSE_DOCUMENT_CACHE_NAMESPACE", "schema-v2")
        .create();
    let settings = app
        .config()
        .section::<laravel_lighthouse::LighthouseConfig>()
        .settings(false, "testing");
    assert_eq!(
        settings.document_cache,
        DocumentCacheConfig {
            query_enabled: true,
            validation_enabled: true,
            ttl_seconds: 17,
            capacity: 8,
            max_document_bytes: 1024,
            store: "custom".into(),
            namespace: "schema-v2".into()
        }
    );
}

// Additional Rust retention contract: deterministic TTL, bounded FIFO and source
// admission. No sleeps, external services or timing assertions.
#[tokio::test]
async fn expiry_capacity_and_admission_bounds() {
    use laravel_lighthouse::MemoryDocumentCache;
    use std::time::Duration;
    let now = Arc::new(AtomicUsize::new(0));
    let clock = Arc::clone(&now);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                query_enabled: true,
                validation_enabled: true,
                store: "clock".into(),
                ttl_seconds: 5,
                ..Default::default()
            })
            .document_cache_store(
                "clock",
                Arc::new(MemoryDocumentCache::with_clock(8, move || {
                    Duration::from_secs(clock.load(Ordering::SeqCst) as u64)
                })),
            )
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    for time in [0, 4, 5] {
        now.store(time, Ordering::SeqCst);
        let request = graphql.cached_request("{ foo }").await.unwrap();
        assert_eq!(
            graphql.execute_json(request, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 2);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 2);
    let bounded = build(
        DocumentCacheConfig {
            query_enabled: true,
            capacity: 1,
            ..Default::default()
        },
        Arc::new(AtomicUsize::new(0)),
    );
    for query in ["{ foo }", "{ alias: foo }", "{ foo }"] {
        bounded.cached_request(query).await.unwrap();
    }
    assert_eq!(bounded.document_cache_stats().parse_calls, 3);
    for config in [
        DocumentCacheConfig {
            capacity: 0,
            ..Default::default()
        },
        DocumentCacheConfig {
            ttl_seconds: 0,
            ..Default::default()
        },
        DocumentCacheConfig {
            max_document_bytes: 1,
            ..Default::default()
        },
    ] {
        let graphql = build(
            DocumentCacheConfig {
                query_enabled: true,
                validation_enabled: true,
                ..config
            },
            Arc::new(AtomicUsize::new(0)),
        );
        for _ in 0..2 {
            let request = graphql.cached_request("{ foo }").await.unwrap();
            assert_eq!(
                graphql.execute_json(request, context()).await,
                json!({"data":{"foo":42}})
            );
        }
        assert_eq!(graphql.document_cache_stats().parse_calls, 2);
        assert_eq!(graphql.document_cache_stats().structural_validation_calls, 2);
    }
}

// QueryCacheTest.php::testDisabled and ValidationCachingTest.php::testDisabled.
#[tokio::test]
async fn disabled_caches_never_access_store() {
    use laravel_lighthouse::{DocumentCacheEntry, DocumentCacheStorage};
    struct Unused;
    impl DocumentCacheStorage for Unused {
        fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<DocumentCacheEntry>>> {
            panic!("disabled store accessed")
        }
        fn insert<'a>(&'a self, _: String, _: DocumentCacheEntry, _: std::time::Duration) -> BoxFuture<'a, Result<()>> {
            panic!("disabled store accessed")
        }
    }
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                store: "unused".into(),
                query_enabled: false,
                validation_enabled: false,
                ..Default::default()
            })
            .document_cache_store("unused", Arc::new(Unused))
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    for _ in 0..2 {
        let request = graphql.cached_request("{ foo }").await.unwrap();
        assert_eq!(
            graphql.execute_json(request, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 2);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 0);
}

// ValidationCachingTest.php::{testSameSchemaAndSameQueryHaveSameKeys,
// testDifferentSchemasHasDifferentKeys}. Recreate the application/schema with
// the same external store: equivalent builds must reuse the successful proof.
#[tokio::test]
async fn equivalent_rebuilt_schemas_reuse_but_schema_and_namespace_changes_miss() {
    use laravel_lighthouse::MemoryDocumentCache;
    let store = Arc::new(MemoryDocumentCache::new(32));
    let make = |sdl: &str, namespace: &str| {
        GraphQL::build(
            Lighthouse::new()
                .schema_sdl(sdl)
                .document_cache(DocumentCacheConfig {
                    validation_enabled: true,
                    store: "shared".into(),
                    namespace: namespace.into(),
                    ..Default::default()
                })
                .document_cache_store("shared", store.clone())
                .resolver("Foo", |_| async { Ok(json!(42)) }),
        )
        .unwrap()
    };
    let sdl = r#"type Query { foo: Int! @field(resolver: "Foo") }"#;
    let first = make(sdl, "v1");
    assert_eq!(
        first.execute_json("{ foo }", context()).await,
        json!({"data":{"foo":42}})
    );
    assert_eq!(
        first.clone().execute_json("{ foo }", context()).await,
        json!({"data":{"foo":42}})
    );
    assert_eq!(first.document_cache_stats().structural_validation_calls, 1);
    for (rebuilt, checks) in [(make(sdl, "v1"), 0), (make(sdl, "v2"), 1)] {
        assert_eq!(
            rebuilt.execute_json("{ foo }", context()).await,
            json!({"data":{"foo":42}})
        );
        assert_eq!(rebuilt.document_cache_stats().structural_validation_calls, checks);
    }
    let changed = make(r#"type Query { bar: Int! @field(resolver: "Foo") }"#, "v1");
    assert!(changed.execute_json("{ foo }", context()).await.get("errors").is_some());
    assert_eq!(changed.document_cache_stats().structural_validation_calls, 1);
}

// Equivalent structure is not authority to reuse captured predicates or results.
#[tokio::test]
async fn rebuilt_schema_rechecks_new_scalar_predicate_and_resolver() {
    use std::sync::atomic::AtomicBool;
    let store = Arc::new(laravel_lighthouse::MemoryDocumentCache::new(16));
    let allowed = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    for (enabled, result) in [(true, 42), (true, 77), (false, 0)] {
        allowed.store(enabled, Ordering::SeqCst);
        let gate = allowed.clone();
        let effects = calls.clone();
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(r#"scalar Mutable type Query { foo(n: Mutable!): Int! @field(resolver: "Foo") }"#)
                .document_cache(DocumentCacheConfig {
                    validation_enabled: true,
                    store: "shared".into(),
                    ..Default::default()
                })
                .document_cache_store("shared", store.clone())
                .scalar("Mutable", move |_| gate.load(Ordering::SeqCst))
                .resolver("Foo", move |_| {
                    effects.fetch_add(1, Ordering::SeqCst);
                    async move { Ok(json!(result)) }
                }),
        )
        .unwrap();
        let response = graphql.execute_json("{ foo(n: 1) }", context()).await;
        if enabled {
            assert_eq!(response, json!({"data":{"foo":result}}));
        } else {
            assert!(response.get("errors").is_some());
        }
        assert_eq!(
            graphql.document_cache_stats().structural_validation_calls,
            usize::from(result == 42)
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// Additional Rust limit control: omitted variables use operation defaults even
// on warm documents, before any resolver effects.
#[tokio::test]
async fn complexity_uses_variable_defaults_on_warm_documents() {
    use laravel_lighthouse::{Request, Variables};
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"type Query { foo(n: Int!): Int! @complexity(resolver: "Cost") @field(resolver: "Foo") }"#)
        .document_cache(DocumentCacheConfig {
            validation_enabled: true,
            ..Default::default()
        })
        .complexity("Cost", |_, args| {
            args.get("n").and_then(Value::as_u64).unwrap_or(0) as usize
        })
        .resolver("Foo", |_| async { Ok(json!(42)) });
    lighthouse.settings_mut().max_query_complexity = Some(2);
    let graphql = GraphQL::build(lighthouse).unwrap();
    let source = "query($n: Int! = 3) { foo(n: $n) }";
    assert_eq!(
        graphql
            .execute_json(
                Request::new(source).variables(Variables::from_json(json!({"n":1}))),
                context()
            )
            .await,
        json!({"data":{"foo":42}})
    );
    let response = graphql.execute_json(source, context()).await;
    assert_eq!(
        response["errors"][0]["message"],
        "Max query complexity should be 2 but got 3."
    );
}

// Additional Rust proof identity/limit control: a caller-supplied deeper AST
// cannot borrow a shallow document's successful structural proof.
#[tokio::test]
async fn warm_proofs_do_not_bypass_depth_limits() {
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"type Query { node: Node! @field(resolver: "Node") } type Node { value: Int! child: Node }"#)
        .document_cache(DocumentCacheConfig {
            validation_enabled: true,
            ..Default::default()
        })
        .resolver("Node", |_| async { Ok(json!({"value":1,"child":{"value":2}})) });
    lighthouse.settings_mut().max_query_depth = Some(2);
    let graphql = GraphQL::build(lighthouse).unwrap();
    assert_eq!(
        graphql.execute_json("{ node { value } }", context()).await,
        json!({"data":{"node":{"value":1}}})
    );
    let mut request = laravel_lighthouse::Request::new("{ node { value } }");
    request.set_parsed_query(async_graphql::parser::parse_query("{ node { child { value } } }").unwrap());
    let response = graphql.execute_json(request, context()).await;
    assert_eq!(response["errors"][0]["message"], "Query is nested too deep.");
}

// Additional Rust Send/concurrency contract: cloned schemas share warm proofs,
// while each operation still receives its own variables and resolver output.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_clones_keep_request_variables_isolated() {
    use laravel_lighthouse::Variables;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(n: Int!): Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                query_enabled: true,
                validation_enabled: true,
                ..Default::default()
            })
            .resolver("Foo", |info| async move { Ok(info.args["n"].clone()) }),
    )
    .unwrap();
    let source = "query($n: Int!) { foo(n: $n) }";
    let request = graphql
        .cached_request(source)
        .await
        .unwrap()
        .variables(Variables::from_json(json!({"n":0})));
    assert_eq!(
        graphql.execute_json(request, context()).await,
        json!({"data":{"foo":0}})
    );
    let handles = (1..=8)
        .map(|n| {
            let graphql = graphql.clone();
            tokio::spawn(async move {
                let request = graphql
                    .cached_request(source)
                    .await
                    .unwrap()
                    .variables(Variables::from_json(json!({"n":n})));
                (n, graphql.execute_json(request, context()).await)
            })
        })
        .collect::<Vec<_>>();
    let outcomes = futures_util::future::join_all(handles).await;
    for outcome in outcomes {
        let (n, response) = outcome.unwrap();
        assert_eq!(response, json!({"data":{"foo":n}}));
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 1);
}

// QueryCacheTest.php::testStoreModeWithRestrictedSerializableClasses: safe opaque
// process-local round trip replaces PHP object unserialization. Additional Rust
// wrong-key control proves a faulty store cannot substitute another document.
#[tokio::test]
async fn opaque_store_round_trip_rejects_foreign_payloads() {
    use laravel_lighthouse::{DocumentCacheEntry, DocumentCacheStorage};
    use std::sync::{Mutex, atomic::AtomicBool};
    #[derive(Default)]
    struct Store {
        entries: Mutex<Vec<(String, DocumentCacheEntry)>>,
        wrong: AtomicBool,
    }
    impl DocumentCacheStorage for Store {
        fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<DocumentCacheEntry>>> {
            Box::pin(async move {
                let entries = self.entries.lock().unwrap();
                Ok(if self.wrong.load(Ordering::SeqCst) {
                    entries.first().map(|(_, e)| e.clone())
                } else {
                    entries.iter().find(|(k, _)| k == key).map(|(_, e)| e.clone())
                })
            })
        }
        fn insert<'a>(
            &'a self,
            key: String,
            entry: DocumentCacheEntry,
            _: std::time::Duration,
        ) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                self.entries.lock().unwrap().push((key, entry));
                Ok(())
            })
        }
    }
    let store = Arc::new(Store::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
            .document_cache(DocumentCacheConfig {
                query_enabled: true,
                validation_enabled: true,
                store: "custom".into(),
                ..Default::default()
            })
            .document_cache_store("custom", store.clone())
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    for _ in 0..2 {
        let request = graphql.cached_request("{ foo }").await.unwrap();
        assert_eq!(
            graphql.execute_json(request, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 1);
    store.wrong.store(true, Ordering::SeqCst);
    let request = graphql.cached_request("{ alias: foo }").await.unwrap();
    assert_eq!(
        graphql.execute_json(request, context()).await,
        json!({"data":{"alias":42}})
    );
    assert_eq!(graphql.document_cache_stats().parse_calls, 2);
    assert_eq!(graphql.document_cache_stats().structural_validation_calls, 2);
}

// QueryCacheTest.php::testEnabledWithDefaults: explicit source preparation
// replaces transparent PHP request parsing; resolvers still execute twice.
#[tokio::test]
async fn test_query_cache_enabled() {
    let calls = Arc::new(AtomicUsize::new(0));
    let graphql = build(
        DocumentCacheConfig {
            query_enabled: true,
            ..Default::default()
        },
        Arc::clone(&calls),
    );
    for _ in 0..2 {
        let request = graphql.cached_request("{ foo }").await.unwrap();
        assert_eq!(
            graphql.execute_json(request, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    assert_eq!(graphql.document_cache_stats().parse_calls, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
