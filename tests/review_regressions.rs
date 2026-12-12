//! Additional native regressions from independent source review. These are not
//! new PHP-method ports; existing original-oracle tests remain unchanged.
use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{Context, DataSource, Mutation, MutationOutput, Request, Result, Row, Variables};
use laravel_lighthouse::{GraphQL, Lighthouse, SchemaError};
use serde_json::Value as Json;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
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
    ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
        panic!("no database")
    }
    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("no database")
    }
}
fn context() -> Context {
    Context::new(Arc::new(NoData))
}

#[test]
fn rejects_default_expansion_cycles_without_executing_them() {
    for input in [
        "input Item { next: Item = {} }",
        "input Item { next: Other = {} } input Other { next: Item = {} }",
        "input Item { next: [Item] = [{}] }",
    ] {
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    "{input} type Query {{ foo(input: Item!): Int @field(resolver: \"Foo\") }}"
                ))
                .resolver("Foo", |_| async { panic!("schema checks must not execute a resolver") }),
        );
        assert!(
            matches!(result, Err(SchemaError::Definition(_))),
            "build accepted default expansion cycle: {input}"
        );
    }
    for input in [
        "input Item { next: Item }",
        "input Item { next: Item = {next: null} }",
        "input Item { next: [Item] = [] }",
        "input Item { next: Other = {} } input Other { next: Item }",
    ] {
        GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    "{input} type Query {{ foo(input: Item!): Int @field(resolver: \"Foo\") }}"
                ))
                .resolver("Foo", |_| async { Ok(json!(1)) }),
        )
        .expect("finite recursive input defaults remain valid");
    }
}

#[tokio::test]
async fn scalar_list_errors_complete_at_the_actual_item_boundary() {
    for (ty, values, query, data, path, conversions) in [
        (
            "[Encoded]",
            json!([42, "invalid", 7]),
            "{ sibling visible: values }",
            json!({"sibling":1,"visible":["n:42",null,"n:7"]}),
            json!(["visible", 1]),
            3,
        ),
        (
            "[Encoded!]",
            json!([42, "invalid", 7]),
            "{ sibling visible: values }",
            json!({"sibling":1,"visible":null}),
            json!(["visible", 1]),
            3,
        ),
        (
            "[Encoded!]!",
            json!([42, "invalid", 7]),
            "{ sibling visible: values }",
            Json::Null,
            json!(["visible", 1]),
            3,
        ),
        (
            "[[Encoded]]!",
            json!([[42, "invalid", 7], [9]]),
            "{ outer: node { matrix: values } }",
            json!({"outer":{"matrix":[["n:42",null,"n:7"],["n:9"]]}}),
            json!(["outer", "matrix", 0, 1]),
            4,
        ),
        (
            "[[Encoded!]!]",
            json!([[42, "invalid", 7], [9]]),
            "{ outer: node { matrix: values } }",
            json!({"outer":{"matrix":null}}),
            json!(["outer", "matrix", 0, 1]),
            4,
        ),
    ] {
        let serializations = Arc::new(AtomicUsize::new(0));
        let calls = serializations.clone();
        let nested_values = values.clone();
        let graphql = GraphQL::build(Lighthouse::new()
            .schema_sdl(format!("scalar Encoded type Query {{ sibling: Int! @field(resolver: \"Sibling\") values: {ty} @field(resolver: \"Values\") node: Node! @field(resolver: \"Node\") }} type Node {{ values: {ty} }}"))
            .scalar_codec("Encoded", laravel_lighthouse::ScalarCodec::new(|_| unreachable!("output-only fixture"), move |domain| {
                calls.fetch_add(1, Ordering::SeqCst);
                domain.as_i64().map(|n| async_graphql::Value::String(format!("n:{n}")))
                    .ok_or_else(|| laravel_lighthouse::Error::internal("private invalid scalar domain"))
            }))
            .resolver("Sibling", |_| async { Ok(json!(1)) })
            .resolver("Values", move |_| { let values = values.clone(); async move { Ok(values) } })
            .resolver("Node", move |_| { let values = nested_values.clone(); async move { Ok(json!({"values":values})) } })).unwrap();
        let response = graphql.execute_json(query, context()).await;
        assert_eq!(response["data"], data, "item completion for {ty}: {response}");
        assert_eq!(
            response["errors"].as_array().unwrap().len(),
            1,
            "single safe error: {response}"
        );
        assert_eq!(response["errors"][0]["message"], "Internal server error");
        assert_eq!(response["errors"][0]["path"], path);
        assert!(response["errors"][0].get("extensions").is_none());
        assert!(!response.to_string().contains("private invalid scalar domain"));
        assert_eq!(
            serializations.load(Ordering::SeqCst),
            conversions,
            "serializer must not rerun for error completion"
        );
    }
}

#[test]
fn schema_annotations_are_not_silently_discarded() {
    for schema in [
        "schema @answer { query: Query }",
        "schema @unknown { query: Query }",
        "extend schema @unknown",
    ] {
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!("{schema} type Query {{ foo: Int @field(resolver: \"Foo\") }}"))
                .resolver("Foo", |_| async { Ok(json!(1)) })
                .directive(laravel_lighthouse::DirectiveExtension::resolver(
                    "directive @answer on FIELD_DEFINITION",
                    |_, _| async { panic!("invalid schema annotation must never execute") },
                )),
        );
        assert!(
            matches!(result, Err(SchemaError::Definition(_))),
            "schema annotation was discarded: {schema}"
        );
    }
    GraphQL::build(
        Lighthouse::new()
            .schema_sdl("schema { query: Query } type Query { foo: Int @field(resolver: \"Foo\") }")
            .resolver("Foo", |_| async { Ok(json!(1)) }),
    )
    .expect("unannotated schema remains supported");
}

#[test]
fn duplicate_directive_use_arguments_are_rejected_before_map_conversion() {
    for sdl in [
        "type Query { foo: Int @answer(amount: 1, amount: 2) }",
        "input Item { value: Int @mark(amount: 1, amount: 2) } type Query { foo(input: Item): Int @answer(amount: 1) }",
    ] {
        let callbacks = Arc::new(AtomicUsize::new(0));
        let effects = callbacks.clone();
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(sdl)
                .directive(laravel_lighthouse::DirectiveExtension::resolver(
                    "directive @answer(amount: Int) on FIELD_DEFINITION",
                    move |_, _| {
                        effects.fetch_add(1, Ordering::SeqCst);
                        async { Ok(json!(1)) }
                    },
                ))
                .directive(laravel_lighthouse::DirectiveExtension::metadata(
                    "directive @mark(amount: Int) on INPUT_FIELD_DEFINITION",
                )),
        );
        assert!(
            matches!(result, Err(SchemaError::Definition(_))),
            "duplicate use argument lost: {sdl}"
        );
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn custom_directive_model_does_not_change_native_query_ownership() {
    struct Users;
    impl DataSource for Users {
        fn select(&self, query: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
            Box::pin(async move {
                assert_eq!(
                    query.table, "native_users",
                    "custom model argument contaminated native planning"
                );
                assert_eq!(query.limit, Some(11), "native User model scope must run");
                Ok(vec![serde_json::from_value(json!({"id":1})).unwrap()])
            })
        }
        fn aggregate(
            &self,
            _: QuerySpec,
            _: Aggregate,
            _: String,
            _: Option<String>,
        ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
            panic!("no aggregate")
        }
        fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
            panic!("no mutation")
        }
    }
    let wrappers = Arc::new(AtomicUsize::new(0));
    let seen = wrappers.clone();
    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl(r#"type User { id: ID! } type Query { users: [User!]! @wrap(model: "Other", scopes: ["callback-only"], builder: "callback-only") @all }"#)
        .model_table("User", "native_users", "id")
        .model_table("Other", "other_rows", "id")
        .global_scope("User", "native", |query| query.limit = Some(11))
        .global_scope("Other", "wrong", |_| panic!("custom metadata selected Other model"))
        .directive(laravel_lighthouse::DirectiveExtension::middleware(
            "directive @wrap(model: String, scopes: [String!], builder: String) on FIELD_DEFINITION",
            move |directive, info, next| {
                assert_eq!(directive.string("model"), Some("Other"));
                assert_eq!(directive.strings("scopes"), Some(vec!["callback-only".into()]));
                assert_eq!(directive.string("builder"), Some("callback-only"));
                seen.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { next.run(info).await })
            }))).unwrap();
    assert_eq!(
        graphql
            .execute_json("{ users { id } }", Context::new(Arc::new(Users)))
            .await,
        json!({"data":{"users":[{"id":"1"}]}})
    );
    assert_eq!(wrappers.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn materialized_defaults_obey_live_scalar_predicates() {
    for (source, variables) in [
        ("{ foo(input: {}) }", json!({})),
        (r#"{ foo(input: {value: "allowed"}) }"#, json!({})),
        ("{ foo(input: {nested: [{}, {}]}) }", json!({})),
        ("query($v: Item!) { foo(input: $v) }", json!({"v":{}})),
        ("query($v: Item! = {}) { foo(input: $v) }", json!({})),
    ] {
        let allowed = Arc::new(AtomicBool::new(true));
        let predicate = allowed.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = calls.clone();
        let graphql = GraphQL::build(Lighthouse::new()
            .schema_sdl(r#"scalar Legacy input Item { value: Legacy = "allowed" nested: [Item] } type Query { foo(input: Item!): Int @field(resolver: "Foo") }"#)
            .document_cache(laravel_lighthouse::DocumentCacheConfig { validation_enabled: true, ..Default::default() })
            .scalar("Legacy", move |_| predicate.load(Ordering::SeqCst))
            .resolver("Foo", move |_| { effects.fetch_add(1, Ordering::SeqCst); async { Ok(json!(1)) } })).unwrap();
        let request = || Request::new(source).variables(Variables::from_json(variables.clone()));
        assert_eq!(
            graphql.execute_json(request(), context()).await,
            json!({"data":{"foo":1}})
        );
        allowed.store(false, Ordering::SeqCst);
        let rejected = graphql.execute_json(request(), context()).await;
        assert!(
            rejected.get("errors").is_some(),
            "live scalar predicate bypassed: {source}: {rejected}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "rejected default reached resolver");
    }
}
