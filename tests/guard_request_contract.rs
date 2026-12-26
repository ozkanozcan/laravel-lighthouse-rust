//! Guard-name metadata and request-level authentication are separate contracts.

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{AuthUser, Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[cfg(all(feature = "laravel", feature = "search"))]
mod common;

struct NoData;

impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("guard metadata fixtures must not read a database")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("guard metadata fixtures must not aggregate")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("guard metadata fixtures must not write")
    }
}

fn assert_guard_errors(response: &Value, expected: &[(&[&str], &[&str])]) {
    let errors = response["errors"].as_array().expect("guard errors");
    assert_eq!(errors.len(), expected.len(), "{response}");
    for (path, guards) in expected {
        let error = errors
            .iter()
            .find(|error| error["path"] == json!(path))
            .expect("unique aliased error path");
        assert_eq!(error["message"], "Unauthenticated.", "{response}");
        assert_eq!(error["extensions"], json!({"guards": guards}), "{response}");
    }
}

#[tokio::test]
async fn guard_metadata_preserves_bare_ordered_and_field_override_contracts_per_alias() {
    let protected = Arc::new(AtomicUsize::new(0));
    let protected_calls = Arc::clone(&protected);
    let panels = Arc::new(AtomicUsize::new(0));
    let panel_calls = Arc::clone(&panels);
    let public = Arc::new(AtomicUsize::new(0));
    let public_calls = Arc::clone(&public);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                    bare: String @guard @field(resolver: "Checked")
                    api: String @guard(with: ["api"]) @field(resolver: "Checked")
                    ordered: String @guard(with: ["api", "web"]) @field(resolver: "Checked")
                    panel: Panel! @field(resolver: "Panel")
                    public: String! @field(resolver: "Public")
                }
                type Panel @guard(with: ["type-first", "type-second"]) {
                    inherited: String @field(resolver: "Checked")
                    reset: String @guard @field(resolver: "Checked")
                    replacement: String @guard(with: ["field-only"]) @field(resolver: "Checked")
                }"#,
            )
            .resolver("Checked", move |info| {
                assert!(info.context.user().is_some(), "guards must reject before the resolver");
                protected_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!("allowed")) }
            })
            .resolver("Panel", move |_| {
                panel_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!({})) }
            })
            .resolver("Public", move |_| {
                public_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!("public")) }
            }),
    )
    .unwrap();
    let query =
        "{ empty: bare single: api many: ordered nested: panel { inherited reset replacement } sibling: public }";
    for authenticated in [false, true, false] {
        let context = Context::new(Arc::new(NoData))
            .with_user(authenticated.then(|| AuthUser::from_serialize(json!({"id":7})).unwrap()));
        let response = graphql.execute_json(query, context).await;
        if authenticated {
            assert_eq!(
                response,
                json!({"data": {
                    "empty":"allowed", "single":"allowed", "many":"allowed",
                    "nested":{"inherited":"allowed", "reset":"allowed", "replacement":"allowed"},
                    "sibling":"public"
                }})
            );
            assert_eq!(protected.load(Ordering::SeqCst), 6);
        } else {
            assert_eq!(
                response["data"],
                json!({
                    "empty":null, "single":null, "many":null,
                    "nested":{"inherited":null, "reset":null, "replacement":null}, "sibling":"public"
                })
            );
            assert_guard_errors(
                &response,
                &[
                    (&["empty"], &[]),
                    (&["single"], &["api"]),
                    (&["many"], &["api", "web"]),
                    (&["nested", "inherited"], &["type-first", "type-second"]),
                    (&["nested", "reset"], &[]),
                    (&["nested", "replacement"], &["field-only"]),
                ],
            );
        }
    }
    assert_eq!(
        protected.load(Ordering::SeqCst),
        6,
        "later guest must not inherit a prior principal"
    );
    assert_eq!(panels.load(Ordering::SeqCst), 3);
    assert_eq!(public.load(Ordering::SeqCst), 3);
}

#[cfg(all(feature = "laravel", feature = "search"))]
#[laravel::test]
async fn auth_via_prefers_preauthenticated_user_and_freezes_guarded_projection_per_request() {
    use laravel::http::Request;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::{
        AssertsGraphQL, InjectionValues, LighthouseServer, LighthouseServiceProvider, MakesGraphQLRequests,
    };

    struct FallbackGuard(Arc<AtomicUsize>);

    impl laravel::auth::RequestGuard for FallbackGuard {
        type User = common::User;

        async fn user(&self, request: &mut Request) -> laravel::Result<Option<Self::User>> {
            let turn = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            if turn.is_multiple_of(2) {
                return Ok(None);
            }
            request.extensions_mut().insert(
                InjectionValues::try_new(
                    json!({"client":{"id":format!("guard-{turn}")}})
                        .as_object()
                        .unwrap()
                        .clone(),
                )
                .unwrap(),
            );
            let user = common::User::find(1).await?.expect("seeded fallback user");
            Ok(Some(user))
        }
    }

    let guard_calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&guard_calls);
    let resolver_calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::clone(&resolver_calls);
    let lighthouse =
        Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                protected(scope: String): Identity @guard(with: ["api", "web"])
                    @inject(context: "client.id", name: "scope") @field(resolver: "Identity")
                public: String! @field(resolver: "Public")
            }
            type Identity { user: ID! scope: String }"#,
            )
            .resolver("Identity", move |info| {
                entered.fetch_add(1, Ordering::SeqCst);
                async move {
                    Ok(json!({"user":info.context.user().unwrap().attributes()["id"], "scope":info.args["scope"]}))
                }
            })
            .resolver("Public", |_| async { Ok(json!("public")) });
    let provider = LighthouseServiceProvider::new(lighthouse).auth_via::<FallbackGuard>();
    let app = common::app_from(
        common::configure_with(provider)
            .with_env("LIGHTHOUSE_DEBUG", "false")
            .with_services(move |services| {
                services.instance(FallbackGuard(observed));
            }),
    )
    .await;
    let query = r#"{ first: protected(scope: "caller-a") { user scope } second: protected(scope: "caller-b") { user scope } sibling: public }"#;
    let expected = |user: &str, scope: Value| {
        json!({
            "first":{"user":user,"scope":scope}, "second":{"user":user,"scope":scope}, "sibling":"public"
        })
    };

    let preauthenticated = common::user(&app, 2).await;
    app.graphql(query)
        .acting_as(&preauthenticated)
        .await
        .assert_graphql_ok()
        .assert_json_path("data", expected("2", Value::Null));
    assert_eq!(
        guard_calls.load(Ordering::SeqCst),
        0,
        "request user takes precedence over auth_via fallback"
    );
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 2);

    let batch = app
        .post("/graphql")
        .header("x-client-id", "spoofed")
        .json(json!([
            {"query":query, "extensions":{"client":{"id":"json-a"}}},
            {"query":query, "extensions":{"client":{"id":"json-b"}}}
        ]))
        .await;
    batch
        .assert_ok()
        .assert_json_path("0.data", expected("1", json!("guard-1")))
        .assert_json_path("1.data", expected("1", json!("guard-1")));
    let body = batch.json();
    assert!(
        body[0].get("errors").is_none() && body[1].get("errors").is_none(),
        "{body}"
    );
    assert_eq!(
        guard_calls.load(Ordering::SeqCst),
        1,
        "one fallback per HTTP batch, not per named field guard"
    );
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 6);

    let guest = app.graphql(query).await;
    guest
        .assert_ok()
        .assert_json_path("data", json!({"first":null,"second":null,"sibling":"public"}));
    assert_guard_errors(
        &guest.json(),
        &[(&["first"], &["api", "web"]), (&["second"], &["api", "web"])],
    );
    assert_eq!(guard_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        resolver_calls.load(Ordering::SeqCst),
        6,
        "guest guard rejects before protected resolver"
    );

    app.scope(async || {
        let server = laravel::resolve::<LighthouseServer>().await?;
        let mut request = Request::from_http(laravel::axum::http::Request::new(laravel::axum::body::Body::empty()));
        let context = server.context(&mut request).await?;
        assert_eq!(guard_calls.load(Ordering::SeqCst), 3);
        request.extensions_mut().insert(
            InjectionValues::try_new(
                json!({"client":{"id":"later-replacement"}})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap(),
        );
        drop(request);
        for captured in [context.clone(), context] {
            let response = server.execute(query, captured).await;
            assert_eq!(response, json!({"data":expected("1", json!("guard-3"))}));
        }
        assert_eq!(
            guard_calls.load(Ordering::SeqCst),
            3,
            "execution cannot reauthenticate or recapture projection"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 10);

    let fresh_guest = app.graphql(query).await;
    fresh_guest
        .assert_ok()
        .assert_json_path("data", json!({"first":null,"second":null,"sibling":"public"}));
    assert_guard_errors(
        &fresh_guest.json(),
        &[(&["first"], &["api", "web"]), (&["second"], &["api", "web"])],
    );
    assert_eq!(guard_calls.load(Ordering::SeqCst), 4);
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 10);
}
