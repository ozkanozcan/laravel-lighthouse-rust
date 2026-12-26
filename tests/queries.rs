//! End-to-end query directives against in-memory SQLite: @find, @first, @all, @paginate, @count, @aggregate and the
//! argument directives that filter and order them.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};
use serde_json::Value;

fn ids(response: &laravel::testing::TestResponse, path: &str) -> Vec<String> {
    let mut value = response.json();
    for segment in path.split('.') {
        value = value[segment].clone();
    }

    value
        .as_array()
        .unwrap_or_else(|| panic!("{path} should be a list in {}", response.json()))
        .iter()
        .map(|item| item["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[laravel::test]
async fn find_with_eq_and_rename_method_and_datetime() {
    let app = common::app().await;

    app.graphql("{ user(id: 1) { id name displayName shout created_at } }")
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path("data.user.id", "1")
        .assert_json_path("data.user.displayName", "Taylor")
        .assert_json_path("data.user.shout", "TAYLOR")
        .assert_json_path("data.user.created_at", "2025-01-02 03:04:05");

    app.graphql(r#"{ user(email: "abigail@example.com") { name } }"#)
        .await
        .assert_json_path("data.user.name", "Abigail");

    app.graphql("{ user(id: 99) { name } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.user", Value::Null);
}

#[laravel::test]
async fn rename_reads_nested_object_instead_of_dotted_literal_key() {
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { payload: Payload! @field(resolver: "Payload") }
            type Payload { basis: String @rename(attribute: "response_metadata.payment_basis") }
            "#,
        )
        .resolver("Payload", |_| async {
            Ok(json!({
                "response_metadata": { "payment_basis": "nested" },
                "response_metadata.payment_basis": "literal"
            }))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse);
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql("{ payload { basis } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.payload.basis", "nested");
}

#[laravel::test]
async fn rename_reads_nested_object_through_field_middleware() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { payload: Payload! @field(resolver: "Payload") }
            type Payload { basis: String @rename(attribute: "response_metadata.payment_basis") }
            "#,
        )
        .resolver("Payload", |_| async {
            Ok(json!({
                "response_metadata": { "payment_basis": "nested" },
                "response_metadata.payment_basis": "literal"
            }))
        })
        .field_middleware(move |info, next| {
            let observed = Arc::clone(&observed);
            Box::pin(async move {
                if info.parent_type() == "Payload" && info.field_name() == "basis" {
                    observed.fetch_add(1, Ordering::SeqCst);
                }
                next.run(info).await
            })
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse);
    let app = common::app_from(common::configure_with(provider)).await;

    let response = app.graphql("{ payload { basis } }").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    response
        .assert_graphql_ok()
        .assert_json_path("data.payload.basis", "nested");
}

#[laravel::test]
async fn rename_object_path_controls_with_and_without_middleware() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let cases = [
        (
            json!({"meta": {"value": "nested", "deep": {"value": "deeper"}}}),
            Some("nested"),
            Some("deeper"),
        ),
        (
            json!({"meta": {"value": "nested"}, "meta.value": "literal"}),
            Some("nested"),
            None,
        ),
        (
            json!({"meta.value": "literal", "meta.deep.value": "literal"}),
            None,
            None,
        ),
        (json!({}), None, None),
        (
            json!({"meta": {"value": null, "deep": {"value": null}}, "meta.value": "literal"}),
            None,
            None,
        ),
        (json!({"meta": null, "meta.value": "literal"}), None, None),
        (json!({"meta": "scalar", "meta.value": "literal"}), None, None),
        (
            json!({"meta": {"deep": "scalar"}, "meta.deep.value": "literal"}),
            None,
            None,
        ),
    ];
    let mut parents = Vec::new();
    let mut expected = Vec::new();
    for (mut parent, basis, deeper) in cases {
        parent["name"] = json!("direct");
        parents.push(parent);
        expected.push(json!({"basis": basis, "deeper": deeper, "aliased": "direct"}));
    }

    for middleware in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let data = json!(parents);
        let mut lighthouse = common::lighthouse()
            .schema_sdl(
                r#"
                type Query { payloads: [Payload!]! @field(resolver: "Payloads") }
                type Payload {
                    basis: String @rename(attribute: "meta.value")
                    deeper: String @rename(attribute: "meta.deep.value")
                    direct: String @rename(attribute: "name")
                }
                "#,
            )
            .resolver("Payloads", move |_| {
                let data = data.clone();
                async move { Ok(data) }
            });
        if middleware {
            let observed = Arc::clone(&calls);
            lighthouse = lighthouse.field_middleware(move |info, next| {
                let observed = Arc::clone(&observed);
                Box::pin(async move {
                    if info.parent_type() == "Payload" {
                        observed.fetch_add(1, Ordering::SeqCst);
                    }
                    next.run(info).await
                })
            });
        }
        let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse);
        let app = common::app_from(common::configure_with(provider)).await;
        let response = app.graphql("{ payloads { basis deeper aliased: direct } }").await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            if middleware { parents.len() * 3 } else { 0 }
        );
        response
            .assert_graphql_ok()
            .assert_json_path("data.payloads", json!(expected));
    }
}

#[laravel::test]
async fn rules_on_find_arguments_like_the_default_schema() {
    let app = common::app().await;

    app.graphql(r#"{ user(id: 1, email: "taylor@example.com") { name } }"#)
        .await
        .assert_ok()
        .assert_graphql_error_message("Validation failed for the field [user].")
        .assert_graphql_validation_keys(&["id", "email"]);

    app.graphql(r#"{ user(email: "not-an-email") { name } }"#)
        .await
        .assert_graphql_validation_keys(&["email"]);
}

#[laravel::test]
async fn paginate_with_where_like_and_order_by_enum() {
    let app = common::app().await;

    let response = app
        .graphql(
            r#"{ users(first: 2, page: 1, orderBy: [{ column: NAME, order: DESC }]) {
                paginatorInfo { count currentPage firstItem hasMorePages lastItem lastPage perPage total }
                data { id name }
            } }"#,
        )
        .await;
    response.assert_graphql_ok().assert_json_path(
        "data.users.paginatorInfo",
        json!({
            "count": 2, "currentPage": 1, "firstItem": 1, "hasMorePages": true,
            "lastItem": 2, "lastPage": 2, "perPage": 2, "total": 3
        }),
    );
    assert_eq!(ids(&response, "data.users.data"), ["1", "3"]);

    app.graphql(r#"{ users(name: "%a%", orderBy: [{ column: ID, order: ASC }]) { paginatorInfo { total perPage } data { name } } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.users.paginatorInfo.perPage", 10)
        .assert_json_path("data.users.paginatorInfo.total", 3);

    app.graphql(r#"{ users(name: "Tay%") { data { name } } }"#)
        .await
        .assert_json_path("data.users.data", json!([{ "name": "Taylor" }]));
}

#[laravel::test]
async fn paginate_resolver_returns_its_envelope_without_model_queries() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
            type Query {
                warm: Int! @field(resolver: "Warm")
                users: [User!]! @paginate(resolver: "Summary")
            }
            type User { id: ID! }
            "#,
        )
        .resolver("Warm", |_| async { Ok(json!(1)) })
        .resolver("Summary", move |info| {
            observed.lock().unwrap().push(info.args);
            async {
                Ok(json!({
                    "data": [{"id": 1}, {"id": 2}],
                    "paginatorInfo": {
                        "count": 2, "currentPage": 1, "firstItem": 1, "hasMorePages": false,
                        "lastItem": 2, "lastPage": 1, "perPage": 5, "total": 2
                    }
                }))
            }
        });
    let app = common::app_from(common::configure_with(
        laravel_lighthouse::LighthouseServiceProvider::new(lighthouse),
    ))
    .await;
    app.graphql("{ warm }").await.assert_ok().assert_graphql_ok();

    let queries = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&queries);
    app.scope(async || {
        laravel::db::listen(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    let response = app
        .graphql("{ users(first: 5, page: 1) { data { id } paginatorInfo { count currentPage firstItem hasMorePages lastItem lastPage perPage total } } }")
        .await;
    println!("S6_PAGINATOR_RESPONSE {}", response.json());
    response.assert_ok().assert_graphql_ok().assert_json_path(
        "data.users",
        json!({
            "data": [{"id": "1"}, {"id": "2"}],
            "paginatorInfo": {
                "count": 2, "currentPage": 1, "firstItem": 1, "hasMorePages": false,
                "lastItem": 2, "lastPage": 1, "perPage": 5, "total": 2
            }
        }),
    );
    assert_eq!(
        *calls.lock().unwrap(),
        vec![json!({"first": 5, "page": 1}).as_object().unwrap().clone()]
    );
    assert_eq!(queries.load(Ordering::SeqCst), 0);
}

fn paginator_resolver_schema(field: &str) -> laravel_lighthouse::Lighthouse {
    laravel_lighthouse::Lighthouse::new()
        .schema_sdl(format!(
            "type Query {{ {field} }} type User {{ id: ID! posts: [Post!]! @hasMany }} type Post {{ id: ID! }}
             input Filter {{ id: Int @eq }} input KeyFilter {{ ids: [ID!] @whereKey }}"
        ))
        .resolver("Page", |_| async { Ok(Value::Null) })
}

#[test]
fn paginate_resolver_lookup_is_checked_at_build_time() {
    use laravel_lighthouse::GraphQL;

    GraphQL::build(paginator_resolver_schema(
        "users: [User!]! @paginate(resolver: \"Page@__invoke\")",
    ))
    .unwrap();
    for name in ["\"Missing\"", "\"\"", "null", "true"] {
        let error = GraphQL::build(paginator_resolver_schema(&format!(
            "users: [User!]! @paginate(resolver: {name})"
        )))
        .unwrap_err()
        .to_string();
        assert!(error.contains("no resolver") && error.contains("@paginate"), "{error}");
    }
}

#[test]
fn paginate_resolver_rejects_model_and_builder_conflicts() {
    for arguments in [
        "resolver: \"Page\", model: \"User\"",
        "model: \"User\", resolver: \"Page\"",
        "resolver: \"Page\", builder: \"Build\"",
        "builder: \"Build\", resolver: \"Page\"",
    ] {
        let schema =
            paginator_resolver_schema(&format!("users: [User!]! @paginate({arguments})")).builder("Build", |_, _| {});
        let error = laravel_lighthouse::GraphQL::build(schema).unwrap_err().to_string();
        assert!(error.contains("mutually exclusive"), "{error}");
    }
    for directives in [
        "@field(resolver: \"Page\") @paginate(resolver: \"Page\")",
        "@paginate(resolver: \"Page\") @field(resolver: \"Page\")",
    ] {
        let error =
            laravel_lighthouse::GraphQL::build(paginator_resolver_schema(&format!("users: [User!]! {directives}")))
                .unwrap_err()
                .to_string();
        assert!(error.contains("one resolver directive"), "{error}");
    }
}

#[test]
fn paginate_resolver_rejects_ignored_query_constraints() {
    for field in [
        "users: [User!]! @paginate(resolver: \"Page\", scopes: [\"tenant\"])",
        "users(id: Int @eq): [User!]! @paginate(resolver: \"Page\")",
        "users(input: Filter @spread): [User!]! @paginate(resolver: \"Page\")",
        "users(input: KeyFilter): [User!]! @paginate(resolver: \"Page\")",
        "users(where: _ @whereConditions(columns: [\"id\"])): [User!]! @paginate(resolver: \"Page\")",
        "users(hasPosts: _ @whereHasConditions(relation: \"posts\", columns: [\"id\"])): [User!]! @paginate(resolver: \"Page\")",
        "users: [User!]! @paginate(resolver: \"Page\") @where(key: \"id\", value: 1)",
        "users: [User!]! @paginate(resolver: \"Page\") @whereNull(value: true)",
        "users: [User!]! @paginate(resolver: \"Page\") @orderBy(column: \"id\")",
        "users: [User!]! @paginate(resolver: \"Page\") @builder(method: \"Constraint\")",
        "users: [User!]! @paginate(resolver: \"Page\") @whereAuth(relation: \"posts\")",
    ] {
        let schema = paginator_resolver_schema(field)
            .scope("User", "tenant", |_, _| {})
            .builder_method("Constraint", |_, _| {});
        let error = laravel_lighthouse::GraphQL::build(schema).unwrap_err().to_string();
        assert!(error.contains("query constraints"), "{error}");
    }
}

#[laravel::test]
async fn paginate_resolver_checks_limits_before_invocation() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let schema = paginator_resolver_schema("users: [User!]! @paginate(resolver: \"Page\", maxCount: 2)").resolver(
        "Page",
        move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            async { Ok(Value::Null) }
        },
    );
    let app = common::app_from(common::configure_with(
        laravel_lighthouse::LighthouseServiceProvider::new(schema),
    ))
    .await;
    for (first, message) in [
        (
            3,
            "Maximum number of 2 requested items exceeded, got 3. Fetch smaller chunks.",
        ),
        (-1, "Requested pagination amount must be non-negative, got -1."),
    ] {
        app.graphql(&format!("{{ users(first: {first}) {{ data {{ id }} }} }}"))
            .await
            .assert_graphql_error_message(message);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[laravel::test]
async fn paginate_resolver_zero_invokes_then_normalizes_existing_styles() {
    use std::sync::{Arc, Mutex};

    for style in ["PAGINATOR", "SIMPLE", "CONNECTION"] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&calls);
        let page = if style == "CONNECTION" {
            json!({"edges": [{"node": {"id": 7}, "cursor": "MQ=="}], "pageInfo": {
                "hasNextPage": true, "hasPreviousPage": true, "startCursor": "MQ==", "endCursor": "MQ==",
                "total": 9, "count": 1, "currentPage": 9, "lastPage": 9
            }})
        } else {
            json!({"data": [{"id": 7}], "paginatorInfo": {
                "count": 1, "currentPage": 9, "firstItem": 9, "hasMorePages": true,
                "lastItem": 9, "lastPage": 9, "perPage": 5, "total": 9
            }})
        };
        let schema =
            paginator_resolver_schema(&format!("users: [User!]! @paginate(resolver: \"Page\", type: {style})"))
                .resolver("Page", move |info| {
                    observed.lock().unwrap().push(info.args);
                    let page = page.clone();
                    async move { Ok(page) }
                });
        let app = common::app_from(common::configure_with(
            laravel_lighthouse::LighthouseServiceProvider::new(schema),
        ))
        .await;
        let (query, args, expected) = if style == "CONNECTION" {
            (
                "{ users(first: 0, after: \"Mg==\") { edges { node { id } } pageInfo { total count currentPage lastPage hasNextPage hasPreviousPage startCursor endCursor } } }",
                json!({"first": 0, "after": "Mg=="}),
                json!({"edges": [], "pageInfo": {"total": 9, "count": 0, "currentPage": 1, "lastPage": 0,
                    "hasNextPage": false, "hasPreviousPage": false, "startCursor": null, "endCursor": null}}),
            )
        } else if style == "SIMPLE" {
            (
                "{ users(first: 0, page: 0) { data { id } paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages } } }",
                json!({"first": 0, "page": 0}),
                json!({"data": [], "paginatorInfo": {"count": 0, "currentPage": 0, "firstItem": null,
                    "lastItem": null, "perPage": 0, "hasMorePages": false}}),
            )
        } else {
            (
                "{ users(first: 0, page: 0) { data { id } paginatorInfo { total count currentPage lastPage firstItem lastItem perPage hasMorePages } } }",
                json!({"first": 0, "page": 0}),
                json!({"data": [], "paginatorInfo": {"total": 9, "count": 0, "currentPage": 0, "lastPage": 0,
                    "firstItem": null, "lastItem": null, "perPage": 0, "hasMorePages": false}}),
            )
        };
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path("data.users", expected);
        assert_eq!(*calls.lock().unwrap(), vec![args.as_object().unwrap().clone()]);
    }
}

#[laravel::test]
async fn paginate_resolver_preserves_already_paged_styles_and_totals_without_reads() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    for style in ["PAGINATOR", "SIMPLE", "CONNECTION"] {
        let page = if style == "CONNECTION" {
            json!({"edges": [{"node": {"id": 7}, "cursor": "Mw=="}], "pageInfo": {
                "hasNextPage": true, "hasPreviousPage": true, "startCursor": "Mw==", "endCursor": "Mw==",
                "total": 9, "count": 1, "currentPage": 2, "lastPage": 5
            }})
        } else {
            json!({"data": [{"id": 7}], "paginatorInfo": {
                "count": 1, "currentPage": 2, "firstItem": 3, "hasMorePages": true,
                "lastItem": 3, "lastPage": 5, "perPage": 2, "total": 9
            }})
        };
        let schema =
            paginator_resolver_schema(&format!("users: [User!]! @paginate(resolver: \"Page\", type: {style})"))
                .resolver("Page", move |_| {
                    let page = page.clone();
                    async move { Ok(page) }
                });
        let app = common::app_from(common::configure_with(
            laravel_lighthouse::LighthouseServiceProvider::new(schema),
        ))
        .await;
        app.graphql("{ __typename }").await.assert_graphql_ok();
        let queries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&queries);
        app.scope(async || {
            laravel::db::listen(move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
        let (query, expected) = match style {
            "CONNECTION" => (
                "{ users(first: 2, after: \"Mg==\") { edges { cursor node { id } } pageInfo { total count currentPage lastPage hasNextPage hasPreviousPage startCursor endCursor } } }",
                json!({"edges": [{"node": {"id": "7"}, "cursor": "Mw=="}], "pageInfo": {
                    "total": 9, "count": 1, "currentPage": 2, "lastPage": 5, "hasNextPage": true,
                    "hasPreviousPage": true, "startCursor": "Mw==", "endCursor": "Mw=="}}),
            ),
            "SIMPLE" => (
                "{ users(first: 2, page: 2) { data { id } paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages } } }",
                json!({"data": [{"id": "7"}], "paginatorInfo": {"count": 1, "currentPage": 2,
                    "firstItem": 3, "lastItem": 3, "perPage": 2, "hasMorePages": true}}),
            ),
            _ => (
                "{ users(first: 2, page: 2) { data { id } paginatorInfo { total count currentPage lastPage firstItem lastItem perPage hasMorePages } } }",
                json!({"data": [{"id": "7"}], "paginatorInfo": {"total": 9, "count": 1, "currentPage": 2,
                    "lastPage": 5, "firstItem": 3, "lastItem": 3, "perPage": 2, "hasMorePages": true}}),
            ),
        };
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path("data.users", expected);
        assert_eq!(queries.load(Ordering::SeqCst), 0);
    }
}

#[laravel::test]
async fn paginate_resolver_inherits_native_defaults_and_forwards_page_arguments() {
    use std::sync::{Arc, Mutex};

    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let schema = paginator_resolver_schema(
        "configured: [User!]! @paginate(resolver: \"Page\")
         overridden: [User!]! @paginate(resolver: \"Page\", defaultCount: 3, maxCount: 4)
         inherited: [User!]! @paginate(resolver: \"Page\", defaultCount: null, maxCount: null)",
    )
    .resolver("Page", move |info| {
        observed
            .lock()
            .unwrap()
            .push(json!({"field": info.field_name(), "args": info.args}));
        async { Ok(json!({"data": []})) }
    });
    let app = common::app_from(
        common::configure_with(laravel_lighthouse::LighthouseServiceProvider::new(schema))
            .with_env("LIGHTHOUSE_PAGINATION_DEFAULT_COUNT", "2")
            .with_env("LIGHTHOUSE_PAGINATION_MAX_COUNT", "3"),
    )
    .await;
    for query in [
        "{ configured(page: -2) { data { id } } }",
        "{ overridden { data { id } } }",
        "{ inherited { data { id } } }",
    ] {
        app.graphql(query).await.assert_graphql_ok();
    }
    assert_eq!(
        *calls.lock().unwrap(),
        vec![
            json!({"field": "configured", "args": {"first": 2, "page": -2}}),
            json!({"field": "overridden", "args": {"first": 3}}),
            json!({"field": "inherited", "args": {"first": 2}}),
        ]
    );
    app.graphql("{ overridden(first: 4) { data { id } } }")
        .await
        .assert_graphql_ok();
    assert_eq!(
        calls.lock().unwrap().last().unwrap(),
        &json!({"field": "overridden", "args": {"first": 4}})
    );
    let before = calls.lock().unwrap().len();
    for field in ["configured", "inherited"] {
        app.graphql(&format!("{{ {field}(first: 4) {{ data {{ id }} }} }}"))
            .await
            .assert_graphql_error_message("Maximum number of 3 requested items exceeded, got 4. Fetch smaller chunks.");
    }
    let invalid = app.graphql("{ configured(first: null) { data { id } } }").await;
    assert!(invalid.json()["data"].is_null());
    assert!(
        invalid.json()["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("first")
    );
    assert_eq!(calls.lock().unwrap().len(), before);
}

#[laravel::test]
async fn paginate_resolver_preserves_forwarding_guards_middleware_and_errors() {
    use std::sync::{Arc, Mutex};

    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&calls);
    let events = Arc::new(Mutex::new(Vec::new()));
    let callback_events = Arc::clone(&events);
    let middleware_events = Arc::clone(&events);
    let schema = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
            type Query {
                parent: Parent! @field(resolver: "Parent")
                users(note: String @rename(attribute: "label")): [User!]! @paginate(resolver: "Page")
                guarded: [User!]! @guard @paginate(resolver: "Page")
            }
            type Parent { users(input: PageInput @spread): [User!]! @paginate(resolver: "Page") }
            input PageInput { note: String @rename(attribute: "label") }
            type User { id: ID! }
        "#,
        )
        .resolver("Parent", |_| async { Ok(json!({"tag": "parent"})) })
        .resolver("Page", move |info| {
            callback_events.lock().unwrap().push("callback");
            observed.lock().unwrap().push(json!({
                "root": info.root, "args": info.args, "parent": info.parent_type(), "field": info.field_name(),
                "user": info.context.user().and_then(|user| user.attributes().get("id")).cloned()
            }));
            let result = match info.args.get("label").and_then(Value::as_str) {
                Some("client") => Err(laravel_lighthouse::Error::client("page denied")),
                Some("internal") => Err(laravel_lighthouse::Error::internal("private paginator failure")),
                _ => Ok(json!({"data": [{"id": 7}]})),
            };
            async move { result }
        })
        .field_middleware(move |info, next| {
            let events = Arc::clone(&middleware_events);
            Box::pin(async move {
                let tracked = matches!(info.field_name(), "users" | "guarded");
                if tracked {
                    events.lock().unwrap().push("before");
                }
                let result = next.run(info).await;
                if tracked {
                    events.lock().unwrap().push("after");
                }
                result
            })
        });
    let app = common::app_from(
        common::configure_with(laravel_lighthouse::LighthouseServiceProvider::new(schema).auth::<common::User>())
            .with_env("LIGHTHOUSE_DEBUG", "false"),
    )
    .await;
    app.graphql("{ guarded(first: 1) { data { id } } }")
        .await
        .assert_graphql_error_message("Unauthenticated.");
    assert!(calls.lock().unwrap().is_empty());
    assert!(events.lock().unwrap().is_empty());

    let user = common::user(&app, 1).await;
    app.graphql("{ parent { alias: users(input: {note: \" hello \"}, first: 1, page: 1) { data { id } } } }")
        .acting_as(&user)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.parent.alias.data", json!([{"id": "7"}]));
    assert_eq!(
        *calls.lock().unwrap(),
        vec![json!({"root": {"tag": "parent"},
        "args": {"label": "hello", "first": 1, "page": 1}, "parent": "Parent", "field": "users", "user": 1})]
    );
    assert_eq!(*events.lock().unwrap(), ["before", "callback", "after"]);
    events.lock().unwrap().clear();
    app.graphql("{ guarded(first: 1) { data { id } } }")
        .acting_as(&user)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.guarded.data", json!([{"id": "7"}]));
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(*events.lock().unwrap(), ["before", "callback", "after"]);

    for (note, message) in [("client", "page denied"), ("internal", "Internal server error")] {
        events.lock().unwrap().clear();
        let response = app
            .graphql(&format!("{{ users(note: \"{note}\", first: 1) {{ data {{ id }} }} }}"))
            .await;
        response.assert_graphql_error_message(message);
        assert!(response.json()["data"].is_null());
        assert!(!response.json().to_string().contains("private paginator failure"));
        assert_eq!(*events.lock().unwrap(), ["before", "callback", "after"]);
    }
    assert_eq!(calls.lock().unwrap().len(), 4);
}

#[laravel::test]
async fn paginate_resolver_isolates_overlapping_users_arguments_and_aliases() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let entered = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::clone(&observed);
    let arrivals = Arc::clone(&entered);
    let schema = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
            type Query { users(tag: String!): [Item!]! @guard @paginate(resolver: "Page") }
            type Item { id: ID! tag: String! }
        "#,
        )
        .resolver("Page", move |info| {
            let barrier = Arc::clone(&barrier);
            let entered = Arc::clone(&arrivals);
            let observed = Arc::clone(&calls);
            async move {
                entered.fetch_add(1, Ordering::SeqCst);
                barrier.wait().await;
                assert_eq!(entered.load(Ordering::SeqCst), 2);
                let user = info.context.user().unwrap().attributes()["id"].as_u64().unwrap();
                let first = info.args["first"].as_u64().unwrap();
                let page = info.args["page"].as_u64().unwrap();
                let total = user + 8;
                let item = (page - 1) * first + 1;
                observed.lock().unwrap().push(json!({"user": user, "args": info.args,
                    "field": info.field_name(), "parent": info.parent_type()}));
                Ok(
                    json!({"data": [{"id": user + 100, "tag": info.args["tag"]}], "paginatorInfo": {
                        "count": 1, "currentPage": page, "firstItem": item, "lastItem": item,
                        "perPage": first, "total": total, "lastPage": total.div_ceil(first),
                        "hasMorePages": page < total.div_ceil(first)
                    }}),
                )
            }
        });
    let app = common::app_from(common::configure_with(
        laravel_lighthouse::LighthouseServiceProvider::new(schema).auth::<common::User>(),
    ))
    .await;
    let left_user = common::user(&app, 1).await;
    let right_user = common::user(&app, 2).await;
    let (left, right) = tokio::time::timeout(std::time::Duration::from_secs(30), futures_util::future::join(
        async { app.graphql("{ left: users(tag: \"alpha\", first: 1, page: 1) { data { id tag } paginatorInfo { count currentPage perPage total } } }").acting_as(&left_user).await },
        async { app.graphql("{ right: users(tag: \"beta\", first: 2, page: 3) { data { id tag } paginatorInfo { count currentPage perPage total } } }").acting_as(&right_user).await },
    )).await.expect("both resolver futures must reach the barrier");
    left.assert_ok().assert_graphql_ok().assert_json_path("data", json!({"left": {
        "data": [{"id": "101", "tag": "alpha"}], "paginatorInfo": {"count": 1, "currentPage": 1, "perPage": 1, "total": 9}
    }}));
    right.assert_ok().assert_graphql_ok().assert_json_path("data", json!({"right": {
        "data": [{"id": "102", "tag": "beta"}], "paginatorInfo": {"count": 1, "currentPage": 3, "perPage": 2, "total": 10}
    }}));
    let mut observed = observed.lock().unwrap().clone();
    observed.sort_by_key(|call| call["user"].as_u64().unwrap());
    assert_eq!(
        observed,
        vec![
            json!({"user": 1, "args": {"tag": "alpha", "first": 1, "page": 1}, "field": "users", "parent": "Query"}),
            json!({"user": 2, "args": {"tag": "beta", "first": 2, "page": 3}, "field": "users", "parent": "Query"}),
        ]
    );
    assert_eq!(entered.load(Ordering::SeqCst), 2);
}

#[test]
fn paginate_resolver_style_admission_does_not_silently_fallback() {
    for (style, wrapper) in [
        ("PAGINATOR", "UserPaginator"),
        ("\"PAGINATOR\"", "UserPaginator"),
        ("SIMPLE", "UserSimplePaginator"),
        ("\"SIMPLE\"", "UserSimplePaginator"),
        ("CONNECTION", "UserConnection"),
        ("\"CONNECTION\"", "UserConnection"),
        ("null", "UserPaginator"),
    ] {
        let graphql = laravel_lighthouse::GraphQL::build(paginator_resolver_schema(&format!(
            "users: [User!]! @paginate(resolver: \"Page\", type: {style})"
        )))
        .unwrap();
        assert!(graphql.sdl_sorted().contains(&format!("type {wrapper} {{")));
    }
    for style in [
        "BOGUS",
        "\"paginator\"",
        "true",
        "1",
        "[PAGINATOR]",
        "{kind: PAGINATOR}",
    ] {
        let error = laravel_lighthouse::GraphQL::build(paginator_resolver_schema(&format!(
            "users: [User!]! @paginate(resolver: \"Page\", type: {style})"
        )))
        .unwrap_err()
        .to_string();
        assert!(error.contains("pagination type"), "{error}");
    }
}

#[laravel::test]
async fn paginate_resolver_invalid_results_fail_instead_of_falling_back() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let schema = paginator_resolver_schema("users(note: String): [User!]! @paginate(resolver: \"Page\")").resolver(
        "Page",
        move |info| {
            observed.fetch_add(1, Ordering::SeqCst);
            let page = match info.args["note"].as_str().unwrap() {
                "null" => Value::Null,
                "list" => json!({"data": "not a list"}),
                _ => json!({"data": [], "paginatorInfo": {}}),
            };
            async move { Ok(page) }
        },
    );
    let app = common::app_from(
        common::configure_with(laravel_lighthouse::LighthouseServiceProvider::new(schema))
            .with_env("LIGHTHOUSE_DEBUG", "false"),
    )
    .await;
    app.graphql("{ __typename }").await.assert_graphql_ok();
    let queries = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&queries);
    app.scope(async || {
        laravel::db::listen(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    for (index, (note, first, data, message, path)) in [
        (
            "null",
            1,
            Value::Null,
            "internal: non-null types require a return value",
            Some(json!(["users"])),
        ),
        (
            "list",
            1,
            Value::Null,
            "Internal server error",
            Some(json!(["users", "data"])),
        ),
        (
            "missing-total",
            0,
            Value::Null,
            "Internal server error",
            Some(json!(["users"])),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let response = app
            .graphql(&format!(
                "{{ users(note: \"{note}\", first: {first}) {{ data {{ id }} }} }}"
            ))
            .await;
        response.assert_ok();
        let value = response.json();
        assert_eq!(value["data"], data);
        assert_eq!(value["errors"].as_array().unwrap().len(), 1);
        assert_eq!(value["errors"][0]["message"], message);
        assert_eq!(value["errors"][0].get("path"), path.as_ref());
        assert!(value["errors"][0].get("extensions").is_none());
        assert_eq!(calls.load(Ordering::SeqCst), index + 1);
    }
    assert_eq!(queries.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn paginate_limits_and_simple_and_connection_styles() {
    let app = common::app().await;

    app.graphql("{ users(first: 51) { data { id } } }")
        .await
        .assert_graphql_error_message("Maximum number of 50 requested items exceeded, got 51. Fetch smaller chunks.");
    app.graphql("{ users(first: -1) { data { id } } }")
        .await
        .assert_graphql_error_message("Requested pagination amount must be non-negative, got -1.");

    app.graphql(
        "{ usersSimple(first: 2, page: 2) { paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages } data { id } } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.usersSimple.paginatorInfo",
        json!({ "count": 1, "currentPage": 2, "firstItem": 3, "lastItem": 3, "perPage": 2, "hasMorePages": false }),
    );

    app.graphql(
        "{ usersConnection(first: 2) { pageInfo { hasNextPage hasPreviousPage startCursor endCursor total count currentPage lastPage } edges { cursor node { id } } } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.usersConnection.pageInfo",
        json!({
            "hasNextPage": true, "hasPreviousPage": false, "startCursor": "MQ==", "endCursor": "Mg==",
            "total": 3, "count": 2, "currentPage": 1, "lastPage": 2
        }),
    )
    .assert_json_path("data.usersConnection.edges.1.cursor", "Mg==");

    app.graphql(r#"{ usersConnection(first: 2, after: "Mg==") { pageInfo { hasNextPage currentPage } edges { node { id } } } }"#)
        .await
        .assert_json_path("data.usersConnection.pageInfo.currentPage", 2)
        .assert_json_path("data.usersConnection.pageInfo.hasNextPage", false)
        .assert_json_path("data.usersConnection.edges", json!([{ "node": { "id": "3" } }]));
}

#[laravel::test]
async fn all_with_in_neq_not_in_and_field_order_by() {
    let app = common::app().await;

    let response = app
        .graphql(r#"{ allUsers(ids: [1, 2, 3], notName: "Admin") { id } }"#)
        .await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.allUsers"), ["2", "1"]);

    let response = app.graphql("{ allUsers(except: [2]) { id } }").await;
    assert_eq!(ids(&response, "data.allUsers"), ["3", "1"]);
}

#[laravel::test]
async fn first_with_enum_values_mapped_by_enum_directive() {
    let app = common::app().await;

    app.graphql("{ firstPost(status: DRAFT) { id status published legacy } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.firstPost",
            json!({ "id": "2", "status": "DRAFT", "published": false, "legacy": "Laravel news" }),
        );
}

#[laravel::test]
async fn omitted_filter_variables_differ_from_explicit_null() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            posts(
                body: String @eq
                except: String @neq(key: "body")
                after: Int @where(key: "id", operator: ">")
            ): [Post!]! @all @orderBy(column: "id")
            filtered(input: PostFilter @spread): [Post!]! @all @orderBy(column: "id")
            defaulted(body: String = "Borrow wisely" @eq): [Post!]! @all
        }
        input PostFilter { body: String @eq }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = r#"query ($body: String, $after: Int, $text: String = "Schemas") {
        eq: posts(body: $body) { id }
        neq: posts(except: $body) { id }
        gt: posts(after: $after) { id }
        spread: filtered(input: {body: $body}) { id }
        combined: posts(body: $body, after: 2) { id }
        argumentDefault: defaulted(body: $body) { id }
        variableDefault: defaulted(body: $text) { id }
    }"#;

    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    for path in ["data.eq", "data.neq", "data.gt", "data.spread"] {
        assert_eq!(ids(&omitted, path), ["1", "2", "3", "4"], "{path}");
    }
    assert_eq!(ids(&omitted, "data.combined"), ["3", "4"]);
    assert_eq!(ids(&omitted, "data.argumentDefault"), ["1"]);
    assert_eq!(ids(&omitted, "data.variableDefault"), ["3"]);

    let supplied = app.graphql_with(query, json!({"body": null, "text": null})).await;
    supplied.assert_graphql_ok();
    assert_eq!(ids(&supplied, "data.eq"), ["2"]);
    assert_eq!(ids(&supplied, "data.neq"), ["1", "3", "4"]);
    assert_eq!(ids(&supplied, "data.gt"), ["1", "2", "3", "4"]);
    assert_eq!(ids(&supplied, "data.spread"), ["2"]);
    assert!(ids(&supplied, "data.combined").is_empty());
    assert_eq!(ids(&supplied, "data.argumentDefault"), ["2"]);
    assert_eq!(ids(&supplied, "data.variableDefault"), ["2"]);
}

#[laravel::test]
async fn spread_input_field_defaults_apply_only_when_the_field_is_omitted() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            posts(filter: PostFilter @spread): [Post!]! @all @orderBy(column: "id")
            ranked(filter: Ranking = {} @spread): [Post!]! @all @orderBy(column: "id")
        }
        input PostFilter { body: String = "Borrow wisely" @eq }
        input Ranking { votes: Votes = {min: 20} @spread }
        input Votes { min: Int = 10 @builder(method: "minVotes") }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = r#"query ($body: String, $filter: PostFilter) {
        missingArgument: posts { id }
        emptyObject: posts(filter: {}) { id }
        missingFieldVariable: posts(filter: {body: $body}) { id }
        objectVariable: posts(filter: $filter) { id }
        explicitNull: posts(filter: {body: null}) { id }
        concreteValue: posts(filter: {body: "Schemas"}) { id }
    }"#;

    let response = app.graphql_with(query, json!({ "filter": {} })).await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.missingArgument"), ["1", "2", "3", "4"]);
    assert_eq!(ids(&response, "data.emptyObject"), ["1"]);
    assert_eq!(ids(&response, "data.missingFieldVariable"), ["1"]);
    assert_eq!(ids(&response, "data.objectVariable"), ["1"]);
    assert_eq!(ids(&response, "data.explicitNull"), ["2"]);
    assert_eq!(ids(&response, "data.concreteValue"), ["3"]);

    let response = app
        .graphql_with(
            "query ($votes: Votes, $min: Int, $override: Int = 5) {
                argumentDefault: ranked { id }
                omittedObject: ranked(filter: {votes: $votes}) { id }
                omittedField: ranked(filter: {votes: {min: $min}}) { id }
                operationDefault: ranked(filter: {votes: {min: $override}}) { id }
                explicitNull: ranked(filter: {votes: null}) { id }
            }",
            json!({}),
        )
        .await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.argumentDefault"), ["3"]);
    assert_eq!(ids(&response, "data.omittedObject"), ["3"]);
    assert_eq!(ids(&response, "data.omittedField"), ["1", "3"]);
    assert_eq!(ids(&response, "data.operationDefault"), ["1", "2", "3"]);
    assert_eq!(ids(&response, "data.explicitNull"), ["1", "2", "3", "4"]);
}

#[laravel::test]
async fn cached_spread_defaults_respect_direct_filters_even_when_dropped() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        input Filter { status: String = "draft" @rules(apply: ["required"]) @eq @drop }
        type Query {
            posts(status: String @eq, filter: Filter @spread, extra: Filter @spread): [Post!]!
                @all @orderBy(column: "id") @cache
        }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    let all = app.graphql("{ posts { id } }").await;
    all.assert_graphql_ok();
    assert_eq!(ids(&all, "data.posts"), ["1", "2", "3", "4"]);

    let drafts = app.graphql("{ posts(filter: {}) { id } }").await;
    drafts.assert_graphql_ok();
    assert_eq!(ids(&drafts, "data.posts"), ["2", "4"]);

    let published = app
        .graphql(r#"{ posts(status: "published", filter: {}) { id } }"#)
        .await;
    published.assert_graphql_ok();
    assert_eq!(ids(&published, "data.posts"), ["1", "3"]);

    let supplied = app
        .graphql(r#"{ posts(filter: {}, extra: {status: "published"}) { id } }"#)
        .await;
    supplied.assert_graphql_ok();
    assert_eq!(ids(&supplied, "data.posts"), ["1", "3"]);

    // The default in extra must not displace either explicit constraint.
    let conflicting = app
        .graphql(r#"{ posts(status: "published", filter: {status: "draft"}, extra: {}) { id } }"#)
        .await;
    conflicting.assert_graphql_ok();
    assert!(ids(&conflicting, "data.posts").is_empty());
}

#[laravel::test]
async fn omitted_builder_variables_preserve_schema_defaults_and_explicit_null() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            scoped(status: String @scope(name: "status")): [Post!]! @all @orderBy(column: "id")
            inIds(ids: [ID!] = [1, 3] @in(key: "id")): [Post!]! @all @orderBy(column: "id")
            likeTitle(pattern: String = "Rust%" @like(key: "title")): [Post!]! @all @orderBy(column: "id")
            nullBody(isNull: Boolean = true @whereNull(key: "body")): [Post!]! @all @orderBy(column: "id")
            limited(take: Int = 2 @limit): [Post!]! @all @orderBy(column: "id")
            byPublication(published: Boolean = false @eq @withoutGlobalScopes(names: ["SoftDeletingScope"])): [Post!]!
                @all @orderBy(column: "id")
        }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = r#"query (
        $status: String, $ids: [ID!], $pattern: String, $isNull: Boolean, $take: Int,
        $defaultPattern: String = "GraphQL%", $published: Boolean
    ) {
        scoped(status: $status) { id }
        inIds(ids: $ids) { id }
        likeTitle(pattern: $pattern) { id }
        nullBody(isNull: $isNull) { id }
        limited(take: $take) { id }
        variableDefault: likeTitle(pattern: $defaultPattern) { id }
        byPublication(published: $published) { id }
    }"#;

    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    assert_eq!(ids(&omitted, "data.scoped"), ["1", "2", "3", "4"]);
    assert_eq!(ids(&omitted, "data.inIds"), ["1", "3"]);
    assert_eq!(ids(&omitted, "data.likeTitle"), ["1"]);
    assert_eq!(ids(&omitted, "data.nullBody"), ["2"]);
    assert_eq!(ids(&omitted, "data.limited"), ["1", "2"]);
    assert_eq!(ids(&omitted, "data.variableDefault"), ["3"]);
    assert_eq!(ids(&omitted, "data.byPublication"), ["2", "4"]);

    let explicit_null = app
        .graphql_with(
            query,
            json!({ "status": null, "ids": null, "pattern": null, "isNull": null, "take": null, "published": null }),
        )
        .await;
    explicit_null.assert_graphql_ok();
    assert!(ids(&explicit_null, "data.scoped").is_empty());
    assert!(ids(&explicit_null, "data.byPublication").is_empty());
    for path in ["data.inIds", "data.likeTitle", "data.nullBody", "data.limited"] {
        assert_eq!(ids(&explicit_null, path), ["1", "2", "3", "4"], "{path}");
    }
    assert_eq!(ids(&explicit_null, "data.variableDefault"), ["3"]);
}

#[laravel::test]
async fn omitted_variables_keep_defaults_of_negated_and_range_filters() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            notIn(exclude: [ID!] = [1, 3] @notIn(key: "id")): [Post!]! @all @orderBy(column: "id")
            notNull(flag: Boolean = true @whereNotNull(key: "body")): [Post!]! @all @orderBy(column: "id")
            between(range: [Int!] = [2, 3] @whereBetween(key: "id")): [Post!]! @all @orderBy(column: "id")
            notBetween(range: [Int!] = [2, 3] @whereNotBetween(key: "id")): [Post!]! @all @orderBy(column: "id")
        }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = "query ($exclude: [ID!], $flag: Boolean, $in: [Int!], $out: [Int!]) {
        notIn(exclude: $exclude) { id }
        notNull(flag: $flag) { id }
        between(range: $in) { id }
        notBetween(range: $out) { id }
    }";
    let paths = ["data.notIn", "data.notNull", "data.between", "data.notBetween"];
    let defaults: [&[&str]; 4] = [&["2", "4"], &["1", "3", "4"], &["2", "3"], &["1", "4"]];

    let absent = app
        .graphql("{ notIn { id } notNull { id } between { id } notBetween { id } }")
        .await;
    absent.assert_graphql_ok();
    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    for (path, expected) in paths.into_iter().zip(defaults) {
        assert_eq!(ids(&absent, path), expected, "{path} without the argument");
        assert_eq!(ids(&omitted, path), expected, "{path} with an omitted variable");
    }

    let explicit_null = app
        .graphql_with(query, json!({ "exclude": null, "flag": null, "in": null, "out": null }))
        .await;
    explicit_null.assert_graphql_ok();
    for path in paths {
        assert_eq!(ids(&explicit_null, path), ["1", "2", "3", "4"], "{path} with null");
    }

    let supplied = app
        .graphql_with(
            query,
            json!({ "exclude": ["2"], "flag": false, "in": [1, 2], "out": [1, 2] }),
        )
        .await;
    supplied.assert_graphql_ok();
    let expected: [&[&str]; 4] = [&["1", "3", "4"], &["2"], &["1", "2"], &["3", "4"]];
    for (path, expected) in paths.into_iter().zip(expected) {
        assert_eq!(ids(&supplied, path), expected, "{path} with a value");
    }
}

#[laravel::test]
async fn omitted_variables_keep_order_search_and_filter_defaults() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            ordered(by: _ = [{column: ID, order: DESC}] @orderBy(columns: ["id"])): [Post!]! @all @orderBy(column: "id")
            trashed(mode: Trashed = ONLY @trashed): [Post!]! @all @orderBy(column: "id")
            keyed(id: ID @whereKey, mode: Trashed = ONLY @trashed): [Post!]! @all
            searched(term: String = "graphql" @search): [Post!]! @all @orderBy(column: "id")
            tagged(tag: String = "rust" @whereJsonContains(key: "tags")): [Post!]! @all @orderBy(column: "id")
            built(min: Int = 10 @builder(method: "minVotes")): [Post!]! @all @orderBy(column: "id")
            conditioned(where: _ = {column: TITLE, value: "GraphQL 101"} @whereConditions(columns: ["title"])): [Post!]!
                @all @orderBy(column: "id")
            nested(filter: Filter @spread): [Post!]! @all @orderBy(column: "id")
        }
        input Filter { mode: Trashed = ONLY @trashed }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema)
        .model::<common::Post>()
        .searchable(common::Post::search);
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        laravel::db::default_connection()?
            .query("UPDATE posts SET deleted_at='2026-03-01 00:00:00' WHERE id = 2")
            .statement()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    let query = "query (
        $order: [QueryOrderedByOrderByClause!], $mode: Trashed, $term: String,
        $tag: String, $min: Int, $where: QueryConditionedWhereWhereConditions
    ) {
        ordered(by: $order) { id }
        trashed(mode: $mode) { id }
        keyed(id: 2, mode: $mode) { id }
        searched(term: $term) { id }
        tagged(tag: $tag) { id }
        built(min: $min) { id }
        conditioned(where: $where) { id }
        nested(filter: {mode: $mode}) { id }
    }";
    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    assert_eq!(ids(&omitted, "data.ordered"), ["4", "3", "1"]);
    assert_eq!(ids(&omitted, "data.trashed"), ["2"]);
    assert_eq!(ids(&omitted, "data.keyed"), ["2"]);
    assert_eq!(ids(&omitted, "data.searched"), ["3"]);
    assert_eq!(ids(&omitted, "data.tagged"), ["1"]);
    assert_eq!(ids(&omitted, "data.built"), ["1", "3"]);
    assert_eq!(ids(&omitted, "data.conditioned"), ["3"]);
    // The input field default inside @spread must not lift the soft-delete scope.
    assert_eq!(ids(&omitted, "data.nested"), ["1", "3", "4"]);

    let nulls = app
        .graphql_with(
            query,
            json!({ "order": null, "mode": null, "term": null, "tag": null, "min": null, "where": null }),
        )
        .await;
    nulls.assert_graphql_ok();
    assert!(ids(&nulls, "data.keyed").is_empty());
    for field in [
        "ordered",
        "trashed",
        "searched",
        "tagged",
        "built",
        "conditioned",
        "nested",
    ] {
        assert_eq!(ids(&nulls, &format!("data.{field}")), ["1", "3", "4"], "{field}");
    }
}

#[laravel::test]
async fn omitted_variable_inside_a_supplied_builder_input_keeps_the_nullable_field() {
    let schema = common::lighthouse()
        .builder_method("byBody", |query, value| {
            if let Some(body) = value.get("body") {
                query.where_eq("body", body.clone());
            }
        })
        .schema_sdl(
            r#"
            input Filter { body: String = null }
            input Options { filter: Filter @builder(method: "byBody") }
            type Query {
                posts(filter: Filter = {body: "Borrow wisely"} @builder(method: "byBody")): [Post!]! @all
                wrapped(options: Options @spread): [Post!]! @all
            }
            type Post { id: ID! }
            "#,
        );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql_with(
        "query ($body: String) {
            posts(filter: {body: $body}) { id }
            wrapped(options: {filter: {body: $body}}) { id }
        }",
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.posts", json!([{ "id": "2" }]))
    .assert_json_path("data.wrapped", json!([{ "id": "2" }]));
}

#[laravel::test]
async fn omitted_variable_skips_a_builder_method_without_a_default() {
    let schema = common::lighthouse()
        .builder_method("byBody", |query, value| {
            query.where_eq("body", value.clone());
        })
        .schema_sdl(
            r#"
            type Query {
                posts(body: String @builder(method: "byBody")): [Post!]! @all @orderBy(column: "id")
            }
            type Post { id: ID! }
            "#,
        );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = "query ($body: String) { posts(body: $body) { id } }";

    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    assert_eq!(ids(&omitted, "data.posts"), ["1", "2", "3", "4"]);

    // Only post 2 has no body, so this shows that the method received null.
    let explicit_null = app.graphql_with(query, json!({ "body": null })).await;
    explicit_null.assert_graphql_ok();
    assert_eq!(ids(&explicit_null, "data.posts"), ["2"]);
}

#[laravel::test]
async fn omitted_variable_keeps_the_where_has_conditions_default() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            users(
                hasPosts: _ = {column: ID, value: 1} @whereHasConditions(relation: "posts", columns: ["id"])
            ): [User!]! @all @orderBy(column: "id")
        }
        type User { id: ID! posts: [Post!]! @hasMany }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = "query ($where: QueryUsersHasPostsWhereHasConditions) { users(hasPosts: $where) { id } }";

    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    assert_eq!(ids(&omitted, "data.users"), ["1"]);

    let explicit_null = app.graphql_with(query, json!({ "where": null })).await;
    explicit_null.assert_graphql_ok();
    assert_eq!(ids(&explicit_null, "data.users"), ["1", "2", "3"]);
}

#[laravel::test]
async fn where_key_fields_keep_scope_overriding_defaults_for_omitted_variables() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            keyed(
                id: ID @whereKey
                published: Boolean = false @eq @withoutGlobalScopes(names: ["SoftDeletingScope"])
            ): [Post!]! @all @orderBy(column: "id")
        }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = "query ($published: Boolean) { keyed(published: $published) { id } }";

    let absent = app.graphql("{ keyed { id } }").await;
    absent.assert_graphql_ok();
    assert_eq!(ids(&absent, "data.keyed"), ["2", "4"]);
    let omitted = app.graphql_with(query, json!({})).await;
    omitted.assert_graphql_ok();
    assert_eq!(ids(&omitted, "data.keyed"), ["2", "4"]);
    let explicit_null = app.graphql_with(query, json!({ "published": null })).await;
    explicit_null.assert_graphql_ok();
    assert!(ids(&explicit_null, "data.keyed").is_empty());
}

#[laravel::test]
async fn between_null_like_key_limit_and_date_clauses() {
    let app = common::app().await;

    let response = app.graphql("{ postsBetween(votes: { from: 5, to: 10 }) { id } }").await;
    assert_eq!(ids(&response, "data.postsBetween"), ["1", "2"]);

    let response = app
        .graphql("{ postsBetween(outside: { from: 5, to: 10 }) { id } }")
        .await;
    assert_eq!(ids(&response, "data.postsBetween"), ["3", "4"]);

    let response = app.graphql("{ postsWithoutBody(missing: true) { id } }").await;
    assert_eq!(ids(&response, "data.postsWithoutBody"), ["2"]);
    let response = app.graphql("{ postsWithoutBody(missing: false) { id } }").await;
    assert_eq!(ids(&response, "data.postsWithoutBody"), ["1", "3", "4"]);
    let response = app.graphql("{ postsWithoutBody { id } }").await;
    assert_eq!(ids(&response, "data.postsWithoutBody"), ["1", "2", "3", "4"]);
    let response = app.graphql("{ postsWithoutBody(missing: null) { id } }").await;
    assert_eq!(ids(&response, "data.postsWithoutBody"), ["1", "2", "3", "4"]);

    // The template escapes wildcards in the client value.
    let response = app.graphql(r#"{ postsLike(title: "ust") { id } }"#).await;
    assert_eq!(ids(&response, "data.postsLike"), ["1"]);
    let response = app.graphql(r#"{ postsLike(title: "%") { id } }"#).await;
    assert!(ids(&response, "data.postsLike").is_empty());

    let response = app.graphql("{ postsByKey(ids: [4, 1, 3], first: 2) { id } }").await;
    assert_eq!(ids(&response, "data.postsByKey"), ["1", "3"]);

    let response = app.graphql("{ postsSince(year: 2026) { id } }").await;
    assert_eq!(ids(&response, "data.postsSince"), ["3", "4"]);
}

#[laravel::test]
async fn field_null_filters_apply_to_queries_counts_and_relations() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            body: [Post!]! @all @whereNull(value: true) @orderBy(column: "id")
            bodyContradiction: [Post!]! @all
                @whereNull(key: "body", value: true)
                @whereNull(key: "body", value: false)
            bodyNotNull: [Post!]! @all @whereNull(key: "body", value: false) @orderBy(column: "id")
            bodyPresent: [Post!]! @all @whereNotNull(key: "body", value: true) @orderBy(column: "id")
            bodyMissing: [Post!]! @all @whereNotNull(key: "body", value: false) @orderBy(column: "id")
            posts(user_id: Int @eq): [Post!]! @all
                @whereNotNull(key: "body", value: true)
                @orderBy(column: "id")
            filteredCount: Int! @count(model: "Post") @whereNull(key: "body", value: true)
            users: [User!]! @all @orderBy(column: "id")
            usersLazy: [User!]! @all @lazyLoad(relations: ["posts"]) @orderBy(column: "id")
        }
        type User {
            id: ID!
            posts: [Post!]! @hasMany @whereNotNull(key: "body", value: true) @orderBy(column: "id")
        }
        type Post { id: ID! body: String }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let expected_users = json!([
        { "id": "1", "posts": [{ "id": "1" }] },
        { "id": "2", "posts": [{ "id": "3" }, { "id": "4" }] },
        { "id": "3", "posts": [] }
    ]);

    app.graphql(
        r#"{
            body { id }
            bodyContradiction { id }
            bodyNotNull { id }
            bodyPresent { id }
            bodyMissing { id }
            posts(user_id: 1) { id }
            filteredCount
            users { id posts { id } }
            usersLazy { id posts { id } }
        }"#,
    )
    .await
    .assert_ok()
    .assert_graphql_ok()
    .assert_json_path("data.body", json!([{ "id": "2" }]))
    .assert_json_path("data.bodyContradiction", json!([]))
    .assert_json_path("data.bodyNotNull", json!([{ "id": "1" }, { "id": "3" }, { "id": "4" }]))
    .assert_json_path("data.bodyPresent", json!([{ "id": "1" }, { "id": "3" }, { "id": "4" }]))
    .assert_json_path("data.bodyMissing", json!([{ "id": "2" }]))
    .assert_json_path("data.posts", json!([{ "id": "1" }]))
    .assert_json_path("data.filteredCount", 1)
    .assert_json_path("data.users", expected_users.clone())
    .assert_json_path("data.usersLazy", expected_users);
}

#[laravel::test]
async fn lazy_loaded_relations_keep_field_ordering_separate_from_preloaded_rows() {
    let schema = common::lighthouse()
        .global_scope("Post", "oldestFirst", |query| {
            query.order_by("created_at", false);
        })
        .schema_sdl(
            r#"
            type Query {
                users: [User!]! @all @lazyLoad(relations: ["posts"]) @orderBy(column: "id")
            }
            type User {
                id: ID!
                posts: [Post!]! @hasMany @orderBy(column: "id", direction: DESC)
                preloaded: [Post!]! @rename(attribute: "posts")
            }
            type Post { id: ID! }
            "#,
        );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql("{ users { id posts { id } preloaded { id } } }")
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.users",
            json!([
                { "id": "1", "posts": [{ "id": "2" }, { "id": "1" }], "preloaded": [{ "id": "1" }, { "id": "2" }] },
                { "id": "2", "posts": [{ "id": "4" }, { "id": "3" }], "preloaded": [{ "id": "3" }, { "id": "4" }] },
                { "id": "3", "posts": [], "preloaded": [] }
            ]),
        );
}

/// An app where `users` preloads the unconstrained `posts` relation that `User.posts` then constrains.
async fn lazy_posts_app(
    lighthouse: laravel_lighthouse::Lighthouse,
    posts: &str,
) -> laravel::testing::prelude::Application {
    let schema = lighthouse.schema_sdl(format!(
        r#"
        type Query {{
            users: [User!]! @all @lazyLoad(relations: ["posts"]) @orderBy(column: "id")
        }}
        type User {{
            id: ID!
            {posts}
            preloaded: [Post!]! @rename(attribute: "posts")
        }}
        type Post {{ id: ID! }}
        "#,
    ));
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema)
        .model::<common::User>()
        .model::<common::Post>();

    common::app_from(common::configure_with(provider)).await
}

#[laravel::test]
async fn lazy_loaded_relations_apply_the_trashed_argument() {
    let app = lazy_posts_app(
        common::lighthouse(),
        "posts(trashed: Trashed @trashed): [Post!]! @hasMany",
    )
    .await;
    app.scope(async || {
        laravel::db::default_connection()?
            .query("UPDATE posts SET deleted_at='2026-03-01 00:00:00' WHERE id = 2")
            .statement()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.graphql("{ users { posts(trashed: ONLY) { id } preloaded { id } } }")
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.users",
            json!([
                { "posts": [{ "id": "2" }], "preloaded": [{ "id": "1" }] },
                { "posts": [], "preloaded": [{ "id": "3" }, { "id": "4" }] },
                { "posts": [], "preloaded": [] }
            ]),
        );
}

#[laravel::test]
async fn lazy_loaded_relations_apply_the_without_global_scopes_argument() {
    let lighthouse = common::lighthouse().global_scope("Post", "publishedOnly", |query| {
        query.where_eq("published", true);
    });
    let app = lazy_posts_app(
        lighthouse,
        r#"posts(all: Boolean @withoutGlobalScopes(names: ["publishedOnly"])): [Post!]! @hasMany"#,
    )
    .await;

    app.graphql("{ users { posts(all: true) { id } preloaded { id } } }")
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.users",
            json!([
                { "posts": [{ "id": "1" }, { "id": "2" }], "preloaded": [{ "id": "1" }] },
                { "posts": [{ "id": "3" }, { "id": "4" }], "preloaded": [{ "id": "3" }] },
                { "posts": [], "preloaded": [] }
            ]),
        );
}

#[laravel::test]
async fn lazy_loaded_relations_apply_relation_scopes() {
    let app = lazy_posts_app(
        common::lighthouse(),
        r#"posts: [Post!]! @hasMany(scopes: ["published"])"#,
    )
    .await;

    app.graphql("{ users { posts { id } preloaded { id } } }")
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.users",
            json!([
                { "posts": [{ "id": "1" }], "preloaded": [{ "id": "1" }, { "id": "2" }] },
                { "posts": [{ "id": "3" }], "preloaded": [{ "id": "3" }, { "id": "4" }] },
                { "posts": [], "preloaded": [] }
            ]),
        );
}

#[laravel::test]
async fn lazy_loaded_relations_apply_field_builder_methods() {
    let app = lazy_posts_app(
        common::lighthouse(),
        r#"posts: [Post!]! @hasMany @builder(method: "minVotes", value: 10)"#,
    )
    .await;

    app.graphql("{ users { posts { id } preloaded { id } } }")
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.users",
            json!([
                { "posts": [{ "id": "1" }], "preloaded": [{ "id": "1" }, { "id": "2" }] },
                { "posts": [{ "id": "3" }], "preloaded": [{ "id": "3" }, { "id": "4" }] },
                { "posts": [], "preloaded": [] }
            ]),
        );
}

#[laravel::test]
async fn field_null_filters_apply_to_morph_to_targets() {
    let schema = common::lighthouse().schema_sdl(
        r#"
        type Query {
            comments: [Comment!]! @all @orderBy(column: "id")
        }
        type Comment {
            id: ID!
            commentable: Commentable @morphTo @whereNull(key: "updated_at", value: true)
            present: Commentable @morphTo(relation: "commentable") @whereNotNull(key: "updated_at", value: true)
        }
        type Post { id: ID! }
        type User { id: ID! }
        union Commentable = Post | User
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(schema)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        laravel::db::default_connection()?
            .query("UPDATE posts SET updated_at=NULL WHERE id = 1")
            .statement()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.graphql(
        r#"
        {
            comments {
                id
                commentable { __typename }
                present { __typename }
            }
        }
        "#,
    )
    .await
    .assert_ok()
    .assert_graphql_ok()
    .assert_json_path(
        "data.comments",
        json!([
            { "id": "1", "commentable": { "__typename": "Post" }, "present": null },
            { "id": "2", "commentable": null, "present": { "__typename": "User" } }
        ]),
    );
}

#[laravel::test]
async fn empty_where_key_limits_rows_totals_and_preloaded_relations() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            posts(ids: [ID!]! @whereKey): [Post!]! @paginate
            count(ids: [ID!]! @whereKey): Int! @count(model: "Post")
            users: [User!]! @all @lazyLoad(relations: ["posts"]) @orderBy(column: "id")
        }
        type User { posts(ids: [ID!] @whereKey): [Post!]! @hasMany }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql_with(
        "query ($ids: [ID!]!) {
            posts(ids: $ids, first: 2) { data { id } paginatorInfo { total } }
            count(ids: $ids)
            users { posts(ids: $ids) { id } selected: posts(ids: [2, 4]) { id } }
        }",
        json!({"ids": []}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.posts", json!({"data": [], "paginatorInfo": {"total": 0}}))
    .assert_json_path("data.count", 0)
    .assert_json_path(
        "data.users",
        json!([
            {"posts": [], "selected": [{"id": "2"}]},
            {"posts": [], "selected": [{"id": "4"}]},
            {"posts": [], "selected": []}
        ]),
    );
}

#[laravel::test]
async fn where_key_cache_keeps_filters_hidden_by_spread_and_drop() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        input Filter { ids: [ID!] @whereKey, status: String @eq @drop }
        input Paging { take: Int @limit }
        type Query {
            posts(ids: [ID!] @whereKey, input: Filter @spread, paging: Paging): [Post!]! @all @orderBy(column: "id") @cache
        }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql("{ posts(input: {ids: [1, 2]}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"1"}, {"id":"2"}]));
    app.graphql("{ posts(ids: [], input: {ids: [1, 2]}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([]));
    app.graphql(r#"{ posts(input: {ids: [1, 2], status: "draft"}) { id } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"2"}]));
    // An unrelated input without @spread must not acquire a limit just because the field accepts keys.
    app.graphql("{ posts(paging: {take: 1}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"1"}, {"id":"2"}, {"id":"3"}, {"id":"4"}]));
}

#[laravel::test]
async fn scopes_builders_and_search() {
    let app = common::app().await;

    let response = app.graphql("{ publishedPosts { id } }").await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.publishedPosts"), ["1", "3"]);

    let response = app.graphql(r#"{ postsByStatus(status: "draft") { id } }"#).await;
    assert_eq!(ids(&response, "data.postsByStatus"), ["2", "4"]);

    let response = app.graphql("{ builtPosts(minVotes: 10) { id } }").await;
    assert_eq!(ids(&response, "data.builtPosts"), ["1", "3"]);

    let response = app.graphql(r#"{ searchPosts(term: "graphql") { id title } }"#).await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.searchPosts"), ["3"]);
}

#[laravel::test]
async fn trim_count_aggregate_and_field_level_eq() {
    let app = common::app().await;

    // Strings are trimmed before they reach the query.
    app.graphql(r#"{ trimmed(title: "  Laravel news  ") { id } }"#)
        .await
        .assert_json_path("data.trimmed.id", "2");

    app.graphql("{ postCount voteSum draftCount }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data", json!({ "postCount": 4, "voteSum": 36, "draftCount": 2 }));
}

#[laravel::test]
async fn empty_model_sum_returns_zero_and_empty_relation_sum_stays_null() {
    let app = common::app().await;

    // Both sums refer to the same user, who has no posts.
    app.graphql("{ voteSum(user_id: 3) user(id: 3) { totalVotes } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data", json!({ "voteSum": 0, "user": { "totalVotes": null } }));
}

#[laravel::test]
async fn custom_resolvers_and_hidden_fields() {
    let app = common::app().await;

    app.graphql(r#"{ hello(name: "Lighthouse") }"#)
        .await
        .assert_json_path("data.hello", "Hello, Lighthouse!");

    // `@hide(env: ["testing"])` removes the field in the testing environment.
    let response = app.graphql("{ hiddenInProduction }").await;
    response.assert_ok();
    let message = response.json()["errors"][0]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(message.contains("hiddenInProduction"), "{message}");
}

#[laravel::test]
async fn get_requests_variables_batches_and_bad_bodies() {
    let app = common::app().await;

    app.get("/graphql?query=%7B%20user(id%3A%201)%20%7B%20name%20%7D%20%7D")
        .await
        .assert_ok()
        .assert_json_path("data.user.name", "Taylor");

    app.graphql_with("query ($id: ID) { user(id: $id) { name } }", json!({ "id": "2" }))
        .await
        .assert_json_path("data.user.name", "Abigail");

    app.post("/graphql")
        .json(json!([
            { "query": "{ user(id: 1) { name } }" },
            { "query": "{ user(id: 2) { name } }" }
        ]))
        .await
        .assert_ok()
        .assert_json_path("0.data.user.name", "Taylor")
        .assert_json_path("1.data.user.name", "Abigail");

    app.post("/graphql")
        .json(json!("not an operation"))
        .await
        .assert_ok()
        .assert_json_path("errors.0.message", "The request body must be a JSON GraphQL operation.");
}

#[laravel::test]
async fn custom_scalars_where_not_null_and_deprecations() {
    let app = common::app().await;

    app.graphql(r#"{ userByEmail(email: "admin@example.com") { id } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.userByEmail.id", "3");

    let response = app.graphql(r#"{ userByEmail(email: "nope") { id } }"#).await;
    assert!(!response.json()["errors"].as_array().unwrap_or(&Vec::new()).is_empty());

    let response = app.graphql("{ postsWithBody(present: true) { id } }").await;
    assert_eq!(ids(&response, "data.postsWithBody"), ["1", "3", "4"]);

    app.graphql(
        r#"{ __type(name: "Post") { fields(includeDeprecated: true) { name isDeprecated deprecationReason } } }"#,
    )
    .await
    .assert_json_path_where::<Vec<Value>>("data.__type.fields", |fields| {
        fields.iter().any(|field| {
            field["name"] == "legacy" && field["isDeprecated"] == true && field["deprecationReason"] == "Use title."
        })
    });
}

#[laravel::test]
async fn where_json_contains_matches_items_of_json_columns() {
    let app = common::app().await;

    let response = app.graphql(r#"{ postsTagged(tag: "rust") { id } }"#).await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.postsTagged"), ["1"]);

    let response = app.graphql(r#"{ postsTagged(tags: ["rust", "tips"]) { id } }"#).await;
    assert_eq!(ids(&response, "data.postsTagged"), ["1"]);

    let response = app
        .graphql(r#"{ postsTagged(tags: ["rust", "graphql"]) { id } }"#)
        .await;
    assert!(ids(&response, "data.postsTagged").is_empty());
}
