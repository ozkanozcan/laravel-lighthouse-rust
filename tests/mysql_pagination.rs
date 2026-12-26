#![cfg(feature = "mysql")]

//! Runtime coverage for MySQL and MariaDB relation pagination.
//!
//! Run against a fresh disposable database named `lighthouse_test` with
//! `LIGHTHOUSE_MYSQL_TEST_URL` set. These tests are ignored in normal suites so
//! they never silently depend on a locally running database.

use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
use serde_json::json;

#[path = "mysql_pagination/via.rs"]
mod via;

fn test_database_url() -> String {
    let url =
        std::env::var("LIGHTHOUSE_MYSQL_TEST_URL").expect("set LIGHTHOUSE_MYSQL_TEST_URL to a disposable database URL");
    let path = url
        .split(['?', '#'])
        .next()
        .and_then(|url| url.split_once("://"))
        .and_then(|(_, host)| host.split_once('/'))
        .map(|(_, database)| database);
    assert_eq!(
        path,
        Some("lighthouse_test"),
        "expected a fresh lighthouse_test database"
    );
    assert!(
        url.starts_with("mysql://") || url.starts_with("mariadb://"),
        "expected a MySQL or MariaDB URL"
    );
    url
}

/// Builds an app against the explicitly guarded real-server URL. Fixture setup
/// stays with each test so the batched and reference apps share the same rows.
async fn mysql_app(provider: LighthouseServiceProvider, batching: &'static str) -> Application {
    let url = test_database_url();
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .with_config(move |config, _| {
            config.database.default = "mysql_test".into();
            let mut connection = ConnectionConfig::new(url.clone());
            connection.max_connections = 4;
            config.database.add_connection("mysql_test", connection);
        })
        .with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching)
        .create();

    app.scope(async || {
        let connection = db::default_connection()?;
        let driver = connection.driver();
        assert!(
            matches!(driver, db::Driver::MySql | db::Driver::MariaDb),
            "connected with {driver:?}"
        );
        let version = connection.server_version().await?;
        assert!(
            (driver == db::Driver::MySql && !version.to_ascii_lowercase().contains("mariadb"))
                || (driver == db::Driver::MariaDb && version.to_ascii_lowercase().contains("mariadb")),
            "URL selected {driver:?}, but server reported {version}"
        );
        Ok::<_, laravel::Error>(())
    })
    .await
    .expect("the configured real database should be reachable");

    app
}

async fn assert_same_page(
    batched: &Application,
    unbatched: &Application,
    query: &str,
) -> laravel::testing::TestResponse {
    let expected = unbatched.graphql(query).await;
    let actual = batched.graphql(query).await;
    assert_eq!(actual.assert_graphql_ok().json(), expected.assert_graphql_ok().json());
    actual
}

fn direct_provider() -> LighthouseServiceProvider {
    let lighthouse = Lighthouse::new().schema_sdl(
        r#"
        type Query {
            users: [User!]! @all @orderBy(column: "id")
            posts: [Post!]! @all @orderBy(column: "id")
        }
        type User {
            id: ID!
            numericLookup: [Post!]! @hasMany(type: PAGINATOR, localKey: "lookup", foreignKey: "user_id") @orderBy(column: "id")
            paged(minVotes: Int @where(key: "votes", operator: ">=")): [Post!]!
                @hasMany(type: PAGINATOR, scopes: ["published"])
                @orderBy(column: "id")
            simple: [Post!]! @hasMany(type: SIMPLE, scopes: ["published"]) @orderBy(column: "id", direction: DESC)
            connection: [Post!]! @hasMany(type: CONNECTION, scopes: ["published"]) @orderBy(column: "id")
            ambiguous: [Post!]! @hasMany(type: PAGINATOR, scopes: ["published"]) @orderBy(column: "votes")
            comments(trashed: Trashed @trashed): [Comment!]! @morphMany(morphName: "commentable", type: PAGINATOR, scopes: ["published"]) @orderBy(column: "id")
            simpleComments(trashed: Trashed @trashed): [Comment!]! @morphMany(morphName: "commentable", type: SIMPLE, scopes: ["published"]) @orderBy(column: "id")
            connectionComments(trashed: Trashed @trashed): [Comment!]! @morphMany(morphName: "commentable", type: CONNECTION, scopes: ["published"]) @orderBy(column: "id")
        }
        type Post {
            id: ID!
            comments(trashed: Trashed @trashed): [Comment!]! @morphMany(morphName: "commentable", type: PAGINATOR, scopes: ["published"]) @orderBy(column: "id")
        }
        type Comment { id: ID! body: String! }
        "#,
    )
    .scope("Post", "published", |query, _| {
        query.where_eq("published", true);
    })
    .scope("Comment", "published", |query, _| {
        query.where_eq("published", true);
    });

    LighthouseServiceProvider::new(lighthouse)
}

async fn create_direct_fixture() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    for sql in [
        "CREATE TABLE users (
            id BIGINT PRIMARY KEY, lookup VARCHAR(8)
        )",
        "CREATE TABLE posts (
            id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, user_id BIGINT NOT NULL,
            votes INT NOT NULL, published BOOLEAN NOT NULL, deleted_at DATETIME,
            INDEX posts_by_user_id (user_id, id)
        )",
        "CREATE TABLE comments (
            id BIGINT PRIMARY KEY, body TEXT NOT NULL, commentable_id BIGINT, commentable_type VARCHAR(32),
            published BOOLEAN NOT NULL, deleted_at DATETIME,
            INDEX comments_by_morph (commentable_type, commentable_id, id)
        )",
        "INSERT INTO users VALUES (1, '7'), (2, '007'), (3, NULL), (4, NULL), (5, NULL), (6, NULL)",
        "INSERT INTO posts VALUES
            (1, 1, 5, TRUE, NULL), (2, 1, 10, TRUE, NULL),
            (3, 1, 15, FALSE, NULL), (4, 1, 20, TRUE, '2026-03-01 00:00:00'),
            (5, 2, 5, TRUE, NULL), (6, 7, 5, TRUE, NULL), (7, 2, 5, TRUE, NULL)",
        "INSERT INTO comments (id, body, commentable_id, commentable_type, published, deleted_at) VALUES
            (1, 'user first', 1, 'user', TRUE, NULL), (2, 'post first', 1, 'post', TRUE, NULL),
            (3, 'user second', 1, 'user', TRUE, NULL), (4, 'user hidden', 1, 'user', FALSE, NULL),
            (5, 'user deleted', 1, 'user', TRUE, '2026-03-01 00:00:00'),
            (6, 'same id other type', 1, 'post', TRUE, NULL)",
    ] {
        connection.query(sql).unprepared().await?;
    }
    Ok(())
}

#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn direct_relation_pages_match_the_real_server_reference() {
    let batched = mysql_app(direct_provider(), "true").await;
    let unbatched = mysql_app(direct_provider(), "false").await;
    batched.scope(create_direct_fixture).await.unwrap();

    let query = r#"{
        users {
            id
            numericLookup(first: 1) { data { id } paginatorInfo { total } }
            first: paged(minVotes: 5, first: 1) { data { id } paginatorInfo { total count currentPage lastPage } }
            beyond: paged(first: 2, page: 8) { data { id } paginatorInfo { total count lastPage } }
            zero: paged(first: 0) { data { id } paginatorInfo { total count } }
            simple(first: 1) { data { id } paginatorInfo { hasMorePages } }
            connection(first: 1, after: "MQ==") { edges { node { id } } pageInfo { total count currentPage lastPage hasNextPage } }
            ambiguous(first: 1) { data { id } paginatorInfo { total } }
            comments(first: 1) { data { id body } paginatorInfo { total } }
            withDeleted: comments(trashed: WITH, first: 10) { data { id } paginatorInfo { total } }
            simpleComments(first: 1) { data { id } paginatorInfo { hasMorePages } }
            connectionComments(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
        }
        posts { id comments(first: 1) { data { id body } paginatorInfo { total } } }
    }"#;
    let response = assert_same_page(&batched, &unbatched, query).await;
    response
        .assert_json_path("data.users.0.simple.data", json!([{ "id": "2" }]))
        .assert_json_path("data.users.0.first.data", json!([{ "id": "1" }]))
        .assert_json_path("data.users.0.first.paginatorInfo.total", 2)
        .assert_json_path("data.users.0.beyond.data", json!([]))
        .assert_json_path("data.users.0.beyond.paginatorInfo.total", 2)
        .assert_json_path("data.users.0.zero.data", json!([]))
        .assert_json_path("data.users.0.zero.paginatorInfo.total", 2)
        .assert_json_path("data.users.0.comments.paginatorInfo.total", 2)
        .assert_json_path("data.users.0.withDeleted.paginatorInfo.total", 3)
        .assert_json_path("data.users.1.comments.paginatorInfo.total", 0)
        .assert_json_path("data.users.0.numericLookup.data", json!([{ "id": "6" }]))
        .assert_json_path("data.users.1.numericLookup.data", json!([{ "id": "6" }]))
        .assert_json_path("data.users.2.numericLookup.data", json!([]))
        .assert_json_path("data.posts.0.comments.paginatorInfo.total", 2);

    use laravel::http::Request;
    use laravel_lighthouse::LighthouseServer;

    // The loader must not leave the caller’s transaction to read the page.
    let (server, context) = batched
        .scope(async || {
            let server = laravel::resolve::<LighthouseServer>().await?;
            let mut request = Request::from_http(laravel::axum::http::Request::new(laravel::axum::body::Body::empty()));
            let context = server.context(&mut request).await?;
            Ok::<_, laravel::Error>((server, context))
        })
        .await
        .unwrap();
    let inside = batched
        .scope(async || {
            db::transaction(async |_| {
                db::table("posts")
                    .insert(db::values! { user_id: 3, votes: 1, published: true })
                    .await?;
                Ok(server
                    .execute(
                        "{ users { id paged(first: 1) { data { id } paginatorInfo { total } } } }",
                        context,
                    )
                    .await)
            })
            .await
        })
        .await
        .unwrap();
    assert_eq!(inside["data"]["users"][2]["paged"]["paginatorInfo"]["total"], 1);
}
