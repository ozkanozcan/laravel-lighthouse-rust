//! @auth, @guard, @can with gates and typed policies, and @throttle through the framework's rate limiter.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};
use serde_json::Value;

#[laravel::test]
async fn auth_returns_the_signed_in_user_without_hidden_fields() {
    let app = common::app().await;

    app.graphql("{ me { id name } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.me", Value::Null);

    let user = common::user(&app, 1).await;
    app.graphql("{ me { id name posts { id } } }")
        .acting_as(&user)
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.me",
            json!({ "id": "1", "name": "Taylor", "posts": [{ "id": "1" }, { "id": "2" }] }),
        );
}

#[laravel::test]
async fn guard_rejects_guests_per_field() {
    let app = common::app().await;

    // A guest still gets the other fields, like Lighthouse's per-field guards.
    let response = app.graphql(r#"{ secret hello(name: "guest") }"#).await;
    response
        .assert_ok()
        .assert_graphql_error_message("Unauthenticated.")
        .assert_json_path("data.hello", "Hello, guest!")
        .assert_json_path("errors.0.path", json!(["secret"]))
        .assert_json_path("data.secret", Value::Null);

    let user = common::user(&app, 2).await;
    app.graphql("{ secret }")
        .acting_as(&user)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.secret", "s3cret");
}

#[laravel::test]
async fn can_checks_gates_without_a_model() {
    let app = common::app().await;

    app.graphql("{ adminOnly }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    let taylor = common::user(&app, 1).await;
    app.graphql("{ adminOnly }")
        .acting_as(&taylor)
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    let admin = common::user(&app, 3).await;
    app.graphql("{ adminOnly }")
        .acting_as(&admin)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.adminOnly", "pong");
}

#[laravel::test]
async fn can_with_find_loads_typed_models_for_policies() {
    let app = common::app().await;

    app.graphql("{ viewPost(id: 1) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.viewPost.id", "1");
    app.graphql("{ viewPost(id: 2) { id } }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");
    app.graphql("{ viewPost(id: 99) { id } }")
        .await
        .assert_graphql_error_message("No query results for model [Post] 99");

    let abigail = common::user(&app, 2).await;
    app.graphql(r#"mutation { updatePost(id: 1, title: "Mine now") { id } }"#)
        .acting_as(&abigail)
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    let taylor = common::user(&app, 1).await;
    app.graphql(r#"mutation { updatePost(id: 1, title: "Edited") { id title } }"#)
        .acting_as(&taylor)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.updatePost", json!({ "id": "1", "title": "Edited" }));

    app.graphql("mutation { publishPost(id: 2) { id } }")
        .acting_as(&taylor)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.publishPost.id", "2");
}

#[laravel::test]
async fn throttle_limits_attempts_per_client() {
    let app = common::app().await;

    for _ in 0..2 {
        app.graphql("{ limited }")
            .await
            .assert_graphql_ok()
            .assert_json_path("data.limited", "pong");
    }

    app.graphql("{ limited }")
        .await
        .assert_graphql_error_message("Rate limit for Query.limited exceeded. Try again later.");
}

#[laravel::test]
async fn can_with_resolved_query_and_root_checks() {
    let app = common::app().await;

    app.graphql("{ resolvedPost(id: 3) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.resolvedPost.id", "3");
    app.graphql("{ resolvedPost(id: 4) { id } }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    app.graphql("{ queriedPosts(status: PUBLISHED) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.queriedPosts", json!([{ "id": "1" }, { "id": "3" }]));
    app.graphql("{ queriedPosts { id } }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    let taylor = common::user(&app, 1).await;
    let response = app
        .graphql("{ allUsers(ids: [1, 2]) { posts { id draftTitle } } }")
        .acting_as(&taylor)
        .await;
    response
        .assert_ok()
        .assert_json_path("data.allUsers.1.posts.0.draftTitle", "Rust tips")
        .assert_json_path("data.allUsers.0.posts.0.draftTitle", Value::Null)
        .assert_graphql_error_message("This action is unauthorized.");
}

#[laravel::test]
async fn can_family_directives_and_actions() {
    let app = common::app().await;

    app.graphql("{ findPost(id: 1) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.findPost.id", "1");
    // EXCEPTION_NOT_AUTHORIZED hides that the post does not exist.
    app.graphql("{ findPost(id: 99) { id } }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    app.graphql("{ canQueryPosts(status: PUBLISHED) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.canQueryPosts", json!([{ "id": "1" }, { "id": "3" }]));
    app.graphql("{ canResolvedPost(id: 2) { id } }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");

    let admin = common::user(&app, 3).await;
    app.graphql("{ canModelOnly }")
        .acting_as(&admin)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.canModelOnly", "pong");

    // RETURN_VALUE replaces the field for users who may not see it, without an error.
    let taylor = common::user(&app, 1).await;
    app.graphql("{ allUsers(ids: [1, 2]) { posts { ownerTitle } } }")
        .acting_as(&taylor)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.allUsers.0.posts.0.ownerTitle", "hidden")
        .assert_json_path("data.allUsers.1.posts.0.ownerTitle", "Rust tips");
}

#[laravel::test]
async fn request_guard_can_attach_credentials_to_the_original_request() {
    use laravel::http::Request;
    use laravel_lighthouse::LighthouseServer;

    struct TokenGuard;

    impl laravel::auth::RequestGuard for TokenGuard {
        type User = common::User;

        async fn user(&self, request: &mut Request) -> laravel::Result<Option<Self::User>> {
            let user = common::User::find(1).await?.unwrap();
            request.extensions_mut().insert(user.id);
            Ok(Some(user))
        }
    }

    let builder = common::configure_with(common::provider().auth_via::<TokenGuard>()).with_services(|services| {
        services.instance(TokenGuard);
    });
    let app = common::app_from(builder).await;

    app.scope(async || {
        let server = laravel::resolve::<LighthouseServer>().await?;
        let mut request = Request::from_http(laravel::axum::http::Request::new(laravel::axum::body::Body::empty()));
        let context = server.context(&mut request).await?;

        assert_eq!(request.extension::<i64>(), Some(&1));
        assert_eq!(server.execute("{ me { id } }", context).await["data"]["me"]["id"], "1");
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}
