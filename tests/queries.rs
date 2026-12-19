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
