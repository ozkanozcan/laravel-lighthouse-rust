//! Relation directives and N+1 batching: @belongsTo, @hasOne, @hasMany (plain and paginated), @belongsToMany,
//! @count and @aggregate on relations.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use laravel::db;
use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, LighthouseServiceProvider, MakesGraphQLRequests};

async fn pagination_apps(
    provider: LighthouseServiceProvider,
    seed: impl AsyncFn() -> laravel::Result<()>,
) -> (Application, Application) {
    let make_app = |batching| {
        common::app_from(common::configure_with(provider.clone()).with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching))
    };
    let batched = make_app("true").await;
    let unbatched = make_app("false").await;
    for app in [&batched, &unbatched] {
        app.scope(&seed).await.unwrap();
    }
    (batched, unbatched)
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

async fn count_query_reads(app: &Application, query: &str) -> usize {
    app.graphql(query).await.assert_graphql_ok();
    let reads = count_reads(app).await;
    app.graphql(query).await.assert_graphql_ok();
    reads.swap(0, Ordering::Relaxed)
}

async fn assert_batch_reads_at_most(batched: &Application, unbatched: &Application, query: &str, budget: usize) {
    let batched_reads = count_query_reads(batched, query).await;
    let unbatched_reads = count_query_reads(unbatched, query).await;
    assert!(
        batched_reads <= budget,
        "expected a parent-independent read budget of {budget}, got {batched_reads} batched reads"
    );
    assert!(
        batched_reads < unbatched_reads,
        "expected relation batching to reduce reads ({batched_reads} batched, {unbatched_reads} unbatched)"
    );
}

async fn count_reads(app: &Application) -> Arc<AtomicUsize> {
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    app.scope(async || {
        db::listen(move |info| {
            if info.read {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
    })
    .await;
    reads
}

#[laravel::test]
async fn belongs_to_has_many_has_one_and_belongs_to_many() {
    let app = common::app().await;

    app.graphql(
        "{ allUsers(ids: [1, 2]) {
            id
            posts(orderBy: [{ column: VOTES, order: DESC }]) { id author { name } }
            latestPost { id }
            roles { name }
        } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.allUsers",
        json!([
            {
                "id": "2",
                "posts": [{ "id": "3", "author": { "name": "Abigail" } }, { "id": "4", "author": { "name": "Abigail" } }],
                "latestPost": { "id": "3" },
                "roles": [{ "name": "author" }]
            },
            {
                "id": "1",
                "posts": [{ "id": "1", "author": { "name": "Taylor" } }, { "id": "2", "author": { "name": "Taylor" } }],
                "latestPost": { "id": "1" },
                "roles": [{ "name": "editor" }, { "name": "author" }]
            }
        ]),
    );

    app.graphql("{ user(id: 3) { posts { id } roles { id } latestPost { id } postsCount totalVotes } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.user",
            json!({ "posts": [], "roles": [], "latestPost": null, "postsCount": 0, "totalVotes": null }),
        );
}

#[laravel::test]
async fn limit_on_relation_arguments_applies_per_parent() {
    let app = common::app().await;

    app.graphql("{ allUsers(ids: [1, 2]) { id posts(first: 1, orderBy: [{ column: VOTES, order: ASC }]) { id } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.allUsers",
            json!([{ "id": "2", "posts": [{ "id": "4" }] }, { "id": "1", "posts": [{ "id": "2" }] }]),
        );
}

#[laravel::test]
async fn paginated_relations_and_relation_counts() {
    let app = common::app().await;

    app.graphql(
        "{ user(id: 1) {
            pagedPosts(page: 2, first: 1) { paginatorInfo { total currentPage lastPage } data { id } }
            postsCount
            totalVotes
        } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.user",
        json!({
            "pagedPosts": { "paginatorInfo": { "total": 2, "currentPage": 2, "lastPage": 2 }, "data": [{ "id": "2" }] },
            "postsCount": 2,
            "totalVotes": 15
        }),
    );

    // `defaultCount: 2` on the relation applies without `first`.
    app.graphql("{ user(id: 2) { pagedPosts { paginatorInfo { perPage count } } } }")
        .await
        .assert_json_path(
            "data.user.pagedPosts.paginatorInfo",
            json!({ "perPage": 2, "count": 2 }),
        );
}

#[laravel::test]
async fn paginated_has_many_matches_the_per_parent_queries() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            id: ID!
            paged(min: Int @where(key: "votes", operator: ">="), orderBy: _ @orderBy(columns: ["votes"])): [Post!]!
                @hasMany(type: PAGINATOR, scopes: ["published"], defaultCount: 2, maxCount: 3)
                @orderBy(column: "id", direction: DESC)
            simple: [Post!]! @hasMany(type: SIMPLE, scopes: ["published"]) @orderBy(column: "id")
            connection: [Post!]! @hasMany(type: CONNECTION, scopes: ["published"]) @orderBy(column: "id")
            qualified: [Post!]! @hasMany(type: PAGINATOR, scopes: ["published"]) @orderBy(column: "posts.id", direction: DESC)
            # The column deliberately does not exist. A count for first: 0 skips ordering.
            countOnly: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "unused_order")
            tied: [Post!]! @hasMany(type: PAGINATOR, scopes: ["published"]) @orderBy(column: "votes", direction: DESC)
        }
        type Post { id: ID! title: String! }
        "#,
    );
    let make_app = |batching| {
        let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse.clone())
            .model::<common::User>()
            .model::<common::Post>();
        common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching))
    };
    let batched = make_app("true").await;
    let unbatched = make_app("false").await;
    for app in [&batched, &unbatched] {
        app.scope(async || {
            db::table("posts")
                .insert([
                    db::values! { user_id: 1, title: "Five", votes: 25, published: true },
                    db::values! { user_id: 1, title: "Six", votes: 25, published: true },
                    db::values! { user_id: 1, title: "Seven", votes: 30, published: true },
                ])
                .await?;
            db::table("posts")
                .filter(db::col("id").eq(1))
                .update(db::values! { deleted_at: "2026-03-01 00:00:00" })
                .await?;
            // SQLite can scan this index backwards on an individual parent's descending query.
            db::default_connection()?
                .query("CREATE INDEX posts_by_user_votes ON posts(user_id, votes)")
                .statement()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }

    let query = r#"{
        users {
            id
            ordered: paged(orderBy: [{ column: VOTES, order: ASC }]) {
                data { id title }
                paginatorInfo { total count currentPage lastPage perPage firstItem lastItem hasMorePages }
            }
            filtered: paged(min: 30) { data { id } paginatorInfo { total } }
            second: paged(first: 1, page: 2) { data { id } paginatorInfo { total currentPage lastPage hasMorePages } }
            beyond: paged(first: 1, page: 15) { data { id } paginatorInfo { total count lastPage hasMorePages } }
            zero: paged(first: 0) { data { id } paginatorInfo { total count lastPage } }
            simple(first: 2) { data { id } paginatorInfo { count hasMorePages } }
            last: simple(first: 2, page: 2) { data { id } paginatorInfo { count hasMorePages } }
            simpleZero: simple(first: 0) { data { id } paginatorInfo { hasMorePages } }
            qualified(first: 1) { data { id } paginatorInfo { total } }
            countOnly(first: 0) { data { id } paginatorInfo { total } }
            tied(first: 1, page: 2) { data { id } paginatorInfo { total } }
            connection(first: 1, after: "MQ==") {
                edges { cursor node { id } }
                pageInfo { total count currentPage lastPage hasNextPage hasPreviousPage startCursor endCursor }
            }
            empty: connection(first: 0) { edges { cursor } pageInfo { total hasNextPage } }
        }
    }"#;
    let expected = unbatched.graphql(query).await;
    let actual = batched.graphql(query).await;
    assert_eq!(actual.assert_graphql_ok().json(), expected.assert_graphql_ok().json());

    actual
        .assert_json_path(
            "data.users.0.ordered.data",
            json!([{ "id": "6", "title": "Six" }, { "id": "5", "title": "Five" }]),
        )
        .assert_json_path("data.users.0.filtered.data", json!([{ "id": "7" }]))
        .assert_json_path("data.users.0.beyond.paginatorInfo.total", 3)
        .assert_json_path("data.users.0.simple.paginatorInfo.hasMorePages", true)
        .assert_json_path("data.users.0.last.paginatorInfo.hasMorePages", false)
        .assert_json_path("data.users.0.qualified.data", json!([{ "id": "7" }]))
        .assert_json_path("data.users.0.connection.edges.0.node.id", "6")
        .assert_json_path("data.users.1.second.data", json!([]))
        .assert_json_path("data.users.1.second.paginatorInfo.total", 1)
        .assert_json_path("data.users.2.second.paginatorInfo.total", 0);

    batched
        .graphql("{ users { paged(first: 4) { data { id } } } }")
        .await
        .assert_graphql_error_message("Maximum number of 3 requested items exceeded, got 4. Fetch smaller chunks.");

    // The fixed id order breaks ties in votes, so the composite order can still batch.
    let reads = count_reads(&batched).await;
    batched
        .graphql(
            "{ users {
                paged(first: 1, orderBy: [{ column: VOTES, order: ASC }]) { data { id } }
                simple(first: 1) { data { id } }
                connection(first: 1) { edges { cursor } }
            } }",
        )
        .await
        .assert_graphql_ok()
        .assert_json_path("data.users.0.paged.data", json!([{ "id": "6" }]));
    assert_eq!(
        reads.load(Ordering::Relaxed),
        7,
        "users plus one layout and one page read per field"
    );
}

#[laravel::test]
async fn paginated_has_many_uses_sqlite_equality_for_custom_keys() {
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"type Query { users: [User!]! @field(resolver: "Parents") }
            type User {
                numeric: [Post!]! @hasMany(type: PAGINATOR, localKey: "lookup", foreignKey: "user_id") @orderBy(column: "id")
                textual: [Post!]! @hasMany(type: PAGINATOR, localKey: "lookup", foreignKey: "owner") @orderBy(column: "id")
            }
            type Post { id: ID! }"#,
        )
        .resolver("Parents", |_| async {
            let mut keys = vec![json!(1), json!("001"), json!("A"), json!("a"), json!(null)];
            keys.extend((5..=20).map(serde_json::Value::from));
            Ok(serde_json::Value::Array(keys.into_iter().map(|key| json!({ "lookup": key })).collect()))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        let connection = db::default_connection().unwrap();
        for sql in [
            "ALTER TABLE posts ADD COLUMN owner TEXT COLLATE NOCASE",
            "UPDATE posts SET owner = CASE id WHEN 1 THEN '1' WHEN 2 THEN '001' WHEN 3 THEN 'a' ELSE 'A' END",
        ] {
            connection.query(sql).statement().await.unwrap();
        }
    })
    .await;

    let response = app
        .graphql(
            "{ users {
                numeric(first: 1) { data { id } paginatorInfo { total } }
                textual(first: 1) { data { id } paginatorInfo { total } }
            } }",
        )
        .await;
    let users = &response.assert_graphql_ok().json()["data"]["users"];
    assert_eq!(
        users[0]["numeric"],
        json!({ "data": [{ "id": "1" }], "paginatorInfo": { "total": 2 } })
    );
    assert_eq!(users[1]["numeric"], users[0]["numeric"]);
    assert_eq!(users[0]["textual"]["data"], json!([{ "id": "1" }]));
    assert_eq!(users[1]["textual"]["data"], json!([{ "id": "2" }]));
    assert_eq!(
        users[2]["textual"],
        json!({ "data": [{ "id": "3" }], "paginatorInfo": { "total": 2 } })
    );
    assert_eq!(users[3]["textual"], users[2]["textual"]);
    assert_eq!(
        users[4]["textual"],
        json!({ "data": [], "paginatorInfo": { "total": 0 } })
    );
}

#[laravel::test]
async fn paginated_has_many_preserves_columns_named_like_window_metadata() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"type Query { users: [User!]! @all @orderBy(column: "id") }
        type User { posts: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id") }
        type Post { position: String! @rename(attribute: "__lighthouse_position") }"#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse)
        .model::<common::User>()
        .model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::default_connection()?
            .query("ALTER TABLE posts ADD COLUMN __lighthouse_position TEXT DEFAULT 'model value'")
            .statement()
            .await?;
        db::default_connection()?
            .query("CREATE INDEX posts_by_user ON posts(user_id)")
            .statement()
            .await
    })
    .await
    .unwrap();

    app.graphql("{ users { posts(first: 1) { data { position } paginatorInfo { total } } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.users.0.posts.data.0.position", "model value")
        .assert_json_path("data.users.0.posts.paginatorInfo.total", 2);
}

#[laravel::test]
async fn pivot_aggregates_preserve_duplicate_links_and_ignore_missing_numbers() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { allUsers: [User!]! @all @orderBy(column: "id") }
        type User {
            id: ID!
            membershipCount: Int! @count(relation: "roles")
            scoreCount: Int! @count(relation: "roles", columns: ["score"])
            distinctScoreCount: Int! @count(relation: "roles", columns: ["score"], distinct: true)
            distinctLinkCount: Int! @count(relation: "roles", columns: ["pivot"], distinct: true)
            scoreSum: Float @aggregate(relation: "roles", column: "score", function: SUM)
            scoreAvg: Float @aggregate(relation: "roles", column: "score", function: AVG)
            scoreMin: Float @aggregate(relation: "roles", column: "score", function: MIN)
            scoreMax: Float @aggregate(relation: "roles", column: "score", function: MAX)
            roles: [Role!]! @belongsToMany
        }
        type Role { id: ID! }
        "#,
    );
    let app = common::app_from(common::configure_with(
        laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::User>(),
    ))
    .await;

    app.scope(async || {
        let db = db::default_connection()?;
        db.query("ALTER TABLE roles ADD COLUMN score TEXT").statement().await?;
        db.query("UPDATE roles SET score = '1' WHERE id = 1").statement().await?;
        db.query("INSERT INTO roles (name, score) VALUES ('number', '3'), ('text', 'not-a-number')")
            .statement()
            .await?;

        // Role 2 is shared and has a null score. Role 3 has two identical links and one with a different label.
        db.query("ALTER TABLE role_user ADD COLUMN label TEXT").statement().await?;
        db.query("INSERT INTO role_user (user_id, role_id, label) VALUES (1, 3, 'a'), (1, 3, 'a'), (1, 3, 'b'), (1, 4, NULL)")
            .statement()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    app.graphql(
        "{ allUsers { id membershipCount scoreCount distinctScoreCount distinctLinkCount scoreSum scoreAvg scoreMin scoreMax } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.allUsers",
        json!([
            { "id": "1", "membershipCount": 6, "scoreCount": 5, "distinctScoreCount": 3, "distinctLinkCount": 5,
              "scoreSum": 10, "scoreAvg": 2.5, "scoreMin": 1, "scoreMax": 3 },
            { "id": "2", "membershipCount": 1, "scoreCount": 0, "distinctScoreCount": 0, "distinctLinkCount": 1,
              "scoreSum": null, "scoreAvg": null, "scoreMin": null, "scoreMax": null },
            { "id": "3", "membershipCount": 0, "scoreCount": 0, "distinctScoreCount": 0, "distinctLinkCount": 0,
              "scoreSum": null, "scoreAvg": null, "scoreMin": null, "scoreMax": null }
        ]),
    );
}

#[laravel::test]
async fn paginated_belongs_to_many_keeps_each_parents_pivot() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            roles: [Role!]! @belongsToMany @orderBy(column: "id")
            paged: [Role!]! @belongsToMany(relation: "roles", type: PAGINATOR) @orderBy(column: "id")
            simple: [Role!]! @belongsToMany(relation: "roles", type: SIMPLE) @orderBy(column: "id")
            connection: [Role!]! @belongsToMany(relation: "roles", type: CONNECTION) @orderBy(column: "id")
        }
        type Role { id: ID! pivot: Membership }
        type Membership { label: String! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (app, unbatched) = pagination_apps(provider, async || {
        let db = db::default_connection()?;
        db.query("ALTER TABLE role_user ADD COLUMN label TEXT")
            .statement()
            .await?;
        db.query("UPDATE role_user SET label = 'link-' || user_id || '-' || role_id")
            .statement()
            .await?;
        add_users_through(12).await?;
        Ok(())
    })
    .await;

    let query = r#"{
        users {
            roles { id pivot { label } }
            paged(first: 1) { data { id pivot { label } } paginatorInfo { total } }
            second: paged(first: 1, page: 2) { data { id pivot { label } } }
            simple(first: 1) { data { id pivot { label } } paginatorInfo { hasMorePages } }
            connection(first: 1) { edges { node { id pivot { label } } } }
        }
    }"#;
    let response = assert_same_page(&app, &unbatched, query).await;
    let body = response.json();
    let users = &body["data"]["users"];
    // Both users have role 2, but the membership is different.
    let shared = json!({"id":"2", "pivot":{"label":"link-1-2"}});
    assert_eq!(users[0]["roles"][1], shared);
    assert_eq!(users[0]["second"]["data"], json!([shared]));
    assert_eq!(users[0]["paged"]["paginatorInfo"]["total"], 2);
    assert_eq!(users[0]["simple"]["paginatorInfo"]["hasMorePages"], true);
    for (i, label) in [(0, "link-1-1"), (1, "link-2-2")] {
        let first = &users[i]["roles"][0];
        assert_eq!(first["pivot"]["label"], label);
        assert_eq!(&users[i]["paged"]["data"][0], first);
        assert_eq!(&users[i]["simple"]["data"][0], first);
        assert_eq!(&users[i]["connection"]["edges"][0]["node"], first);
    }
    assert_eq!(users[2]["paged"]["data"], json!([]));

    assert_batch_reads_at_most(
        &app,
        &unbatched,
        r#"{
            users {
                paged(first: 1) { data { id } }
                simple(first: 1) { data { id } }
                connection(first: 1) { edges { node { id } } }
            }
        }"#,
        8,
    )
    .await;
}

#[laravel::test]
async fn paginated_pivots_retry_only_the_parent_with_a_visible_tie() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            roles: [Role!]! @belongsToMany(type: PAGINATOR) @orderBy(column: "name")
            simple: [Role!]! @belongsToMany(relation: "roles", type: SIMPLE) @orderBy(column: "name")
        }
        type Role { id: ID! pivot: Membership! }
        type Membership { label: String! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (batched, unbatched) = pagination_apps(provider, async || {
        add_users_through(100).await?;
        let sql = "INSERT INTO roles (name) VALUES ('reader'), ('editor');
                   DELETE FROM role_user;
                   ALTER TABLE role_user ADD COLUMN label TEXT;
                   CREATE INDEX by_member ON role_user(user_id, role_id, label DESC);
                   INSERT INTO role_user (user_id, role_id, label)
                       SELECT users.id, roles.id, 'original' FROM users CROSS JOIN roles WHERE roles.id <= 3;";
        db::default_connection()?.query(sql).unprepared().await?;
        Ok(())
    })
    .await;

    let query = "{
        users { roles(first: 2) { data { id pivot { label } } paginatorInfo { total count hasMorePages } } }
    }";
    // User 50's second row ties with the third. First use two different editors,
    // then two links to the same editor with different pivot data.
    // Three batch reads plus links, an optional count and the related rows for user 50.
    for (change, total, budget) in [
        (
            "UPDATE role_user SET role_id = 4 WHERE user_id = 50 AND role_id = 3",
            3,
            6,
        ),
        (
            "UPDATE role_user SET role_id = 3 WHERE user_id = 50 AND role_id = 4;
             INSERT INTO role_user VALUES (50, 1, 'second')",
            4,
            5,
        ),
    ] {
        for app in [&batched, &unbatched] {
            app.scope(async || db::default_connection()?.query(change).unprepared().await)
                .await
                .unwrap();
        }
        assert_same_page(&batched, &unbatched, query)
            .await
            .assert_json_path("data.users.49.roles.paginatorInfo.total", total)
            .assert_json_path("data.users.99.roles.paginatorInfo.total", 3);
        let reads = count_query_reads(&batched, query).await;
        assert!(
            reads <= budget,
            "expected at most {budget} reads, got {reads} for {change}"
        );

        // Both editors fall outside the visible SIMPLE page.
        let simple = "{ users { simple(first: 1) { data { id } paginatorInfo { hasMorePages } } } }";
        assert_same_page(&batched, &unbatched, simple).await;
        assert_eq!(count_query_reads(&batched, simple).await, 3);
    }
}

#[laravel::test]
async fn repeated_pivot_links_count_as_separate_memberships() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { user(id: ID! @eq): User @find users: [User]! @all @orderBy(column: "id") }
        type User {
            id: ID!
            roles: [Role!]! @belongsToMany(type: PAGINATOR, table: "memberships",
                foreignPivotKey: "member", relatedPivotKey: "role", relatedKey: "name")
            simple: [Role!]! @belongsToMany(type: SIMPLE, table: "memberships",
                foreignPivotKey: "member", relatedPivotKey: "role", relatedKey: "name")
            invalid: [Role!]! @belongsToMany(type: PAGINATOR, table: "memberships",
                foreignPivotKey: "member", relatedPivotKey: "role", relatedKey: "name") @orderBy(column: "missing")
        }
        type Role { name: String! pivot: Membership! }
        type Membership { label: String! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (app, unbatched) = pagination_apps(provider, async || {
        let db = db::default_connection()?;
        db.query("CREATE TABLE memberships (member INTEGER, role TEXT, label TEXT)")
            .statement()
            .await?;
        db.query("INSERT INTO memberships VALUES (1, 'editor', 'a'), (1, 'editor', 'b'), (1, 'absent', 'c')")
            .statement()
            .await?;
        add_users_through(12).await?;
        Ok(())
    })
    .await;

    let query = "{ user(id: 1) {
            first: roles(first: 1) { data { pivot { label } } paginatorInfo { total } }
            next: roles(first: 1, page: 2) { data { pivot { label } } }
            simple(first: 0) { data { name } paginatorInfo { hasMorePages } }
        } }";
    let response = assert_same_page(&app, &unbatched, query).await;
    response
        .assert_json_path("data.user.first.paginatorInfo.total", 2)
        .assert_json_path(
            "data.user.simple",
            json!({"data": [], "paginatorInfo": {"hasMorePages": false}}),
        );
    let body = response.json();
    let mut labels = ["first", "next"].map(|page| {
        let data = body["data"]["user"][page]["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        data[0]["pivot"]["label"].as_str().unwrap()
    });
    labels.sort_unstable();
    assert_eq!(labels, ["a", "b"]);

    let list_query = r#"{
        users {
            id
            roles(first: 1) { data { name pivot { label } } paginatorInfo { total } }
            past: roles(first: 1, page: 9) { data { name } paginatorInfo { total } }
        }
    }"#;
    assert_same_page(&app, &unbatched, list_query)
        .await
        .assert_json_path("data.users.0.roles.paginatorInfo.total", 2)
        .assert_json_path("data.users.0.past.data", json!([]))
        .assert_json_path("data.users.0.past.paginatorInfo.total", 2)
        .assert_json_path("data.users.1.roles.paginatorInfo.total", 0)
        .assert_json_path("data.users.2.past.paginatorInfo.total", 0);

    assert_batch_reads_at_most(&app, &unbatched, list_query, 6).await;

    // Even for first: 0, the original loader sorts rows for parents with repeated links.
    let zero = "{ users { invalid(first: 0) { data { name } paginatorInfo { total } } } }";
    for fixture in [&app, &unbatched] {
        let response = fixture.graphql(zero).await;
        response.assert_graphql_error_message("Internal server error");
        response
            .assert_json_path("data.users.0", json!(null))
            .assert_json_path("data.users.1.invalid.paginatorInfo.total", 0);
    }
}

#[laravel::test]
async fn paginated_relations_do_not_resolve_missing_filter_columns_to_batch_aliases() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all }
        type User {
            comments(fk: Int @eq): [Comment!]! @morphMany(type: PAGINATOR)
            posts(
                record: Int @eq(key: "__lighthouse_id")
                parent: Int @eq(key: "__lighthouse_key")
                position: Int @eq(key: "__LIGHTHOUSE_INDEX")
            ): [Post!]! @hasMany(type: SIMPLE) @orderBy(column: "id")
            roles(target: Int @eq): [Role!]! @belongsToMany(type: PAGINATOR) @orderBy(column: "id")
        }
        type Comment { id: ID! }
        type Post { id: ID! }
        type Role { id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (batched, unbatched) = pagination_apps(provider, async || {
        add_users_through(12).await?;
        db::default_connection()?
            .query("CREATE INDEX posts_by_parent ON posts(user_id, id)")
            .statement()
            .await?;
        Ok(())
    })
    .await;

    // All three lookups must work until a missing filter column is supplied.
    let valid = "{
        users {
            comments(first: 1) { data { id } }
            posts(first: 1) { data { id } }
            roles(first: 1) { data { id } }
        }
    }";
    assert_same_page(&batched, &unbatched, valid).await;

    for query in [
        "{ users { comments(first: 1, fk: 1) { data { id } } } }",
        "{ users { roles(first: 1, target: 1) { data { id } } } }",
        "{ users { posts(first: 1, record: 1) { data { id } } } }",
        "{ users { posts(first: 1, parent: 1) { data { id } } } }",
        "{ users { posts(first: 1, position: 1) { data { id } } } }",
    ] {
        for app in [&batched, &unbatched] {
            app.graphql(query)
                .await
                .assert_graphql_error_message("Internal server error");
        }
    }
}

#[laravel::test]
async fn paginated_relations_preserve_implicit_sqlite_rowid_keys() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            posts: [Post!]! @hasMany(foreignKey: "RoWiD", type: PAGINATOR) @orderBy(column: "id")
            roles: [Role!]! @belongsToMany(foreignPivotKey: "oid", type: PAGINATOR) @orderBy(column: "id")
        }
        type Post { id: ID! }
        type Role { id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (batched, unbatched) = pagination_apps(provider, async || add_users_through(12).await).await;
    let query = "{
        users {
            posts(first: 1) { data { id } paginatorInfo { total } }
            roles(first: 1) { data { id } paginatorInfo { total } }
        }
    }";
    assert_same_page(&batched, &unbatched, query)
        .await
        .assert_json_path("data.users.1.posts.data", json!([{"id": "2"}]))
        .assert_json_path("data.users.2.roles.data", json!([{"id": "2"}]));
}

#[laravel::test]
async fn wide_belongs_to_many_pages_fall_back_when_combined_columns_exceed_sqlite_limit() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            id: ID!
            clubs: [Club!]! @belongsToMany(type: PAGINATOR) @orderBy(column: "id")
        }
        type Club { id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (batched, unbatched) = pagination_apps(provider, async || {
        let columns = (0..1_000)
            .map(|index| format!("wide_{index} INTEGER"))
            .collect::<Vec<_>>()
            .join(", ");
        // Each table fits by itself. Pivot paging combines both tables and metadata in one SELECT,
        // which exceeds SQLite's result-column limit.
        let sql = format!(
            "CREATE TABLE clubs (id INTEGER PRIMARY KEY, {columns});
             CREATE TABLE club_user (user_id INTEGER, club_id INTEGER, {columns});
             INSERT INTO clubs(id) VALUES (1);
             INSERT INTO club_user(user_id, club_id) VALUES (1, 1);"
        );
        db::default_connection()?
            .query(db::AssertSqlSafe(sql))
            .unprepared()
            .await?;
        Ok(())
    })
    .await;

    let query = r#"{
        users {
            id
            clubs(first: 1) { data { id } paginatorInfo { total } }
        }
    }"#;
    assert_same_page(&batched, &unbatched, query)
        .await
        .assert_json_path(
            "data.users.0.clubs",
            json!({"data": [{"id": "1"}], "paginatorInfo": {"total": 1}}),
        )
        .assert_json_path("data.users.1.clubs", json!({"data": [], "paginatorInfo": {"total": 0}}));
}

#[laravel::test]
async fn paginated_pivots_keep_the_loaders_key_matching_and_index_order() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            byId: [Role!]! @belongsToMany(type: PAGINATOR, relatedPivotKey: "code") @orderBy(column: "id")
            byName: [Role!]! @belongsToMany(type: PAGINATOR, relatedPivotKey: "code", relatedKey: "name")
        }
        type Role { id: ID! pivot: Membership! }
        type Membership { role_id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let (app, unbatched) = pagination_apps(provider, async || add_users_through(12).await).await;
    let change_both = async |sql: &'static str| {
        for fixture in [&app, &unbatched] {
            fixture
                .scope(async || db::default_connection()?.query(sql).unprepared().await)
                .await
                .unwrap();
        }
    };
    change_both("ALTER TABLE role_user ADD COLUMN code TEXT; UPDATE role_user SET code = role_id").await;
    let query = "{
        users {
            byId(first: 1) { data { id pivot { role_id } } paginatorInfo { total } }
            countOnly: byId(first: 0) { data { id } paginatorInfo { total } }
            past: byId(first: 1, page: 9) { data { id } paginatorInfo { total } }
        }
    }";
    assert_same_page(&app, &unbatched, query)
        .await
        .assert_json_path("data.users.0.byId.data.0.pivot.role_id", "1")
        .assert_json_path(
            "data.users.0.countOnly",
            json!({"data": [], "paginatorInfo": {"total": 2}}),
        )
        .assert_json_path("data.users.0.past.paginatorInfo.total", 2);
    assert_batch_reads_at_most(&app, &unbatched, query, 8).await;

    // SQLite can coerce '001' to 1, or miss a blob that the loader decodes as a key.
    for change in [
        "UPDATE role_user SET code = '001' WHERE role_id = 1",
        "UPDATE role_user SET code = x'31' WHERE role_id = 1",
    ] {
        change_both(change).await;
        assert_same_page(&app, &unbatched, query).await;
        // Only user 1 needs a retry, including for the count-only and past-end pages.
        assert_batch_reads_at_most(&app, &unbatched, query, 15).await;
    }

    // Column names, in contrast, affect the whole batch.
    change_both("UPDATE role_user SET code = role_id; ALTER TABLE role_user RENAME COLUMN code TO Code").await;
    assert_same_page(&app, &unbatched, query).await;

    // An index can change the order of a single parent's IN query.
    change_both(
        "ALTER TABLE role_user RENAME COLUMN Code TO code;
         UPDATE role_user SET code = (SELECT name FROM roles WHERE roles.id = role_user.role_id);
         CREATE INDEX roles_by_name ON roles(name);
         PRAGMA reverse_unordered_selects = ON;",
    )
    .await;
    assert_same_page(&app, &unbatched, "{ users { byName(first: 1) { data { id } } } }").await;
}

#[laravel::test]
async fn relations_are_batched_instead_of_one_query_per_parent() {
    let app = common::app().await;
    let queries = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&queries);
    let counting = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let enabled = Arc::clone(&counting);

    app.scope(async || {
        db::listen(move |_| {
            if enabled.load(Ordering::SeqCst) {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    // The first request reads the table columns once; count the queries of a warm request.
    app.graphql("{ allUsers { id } }").await.assert_graphql_ok();
    counting.store(true, Ordering::SeqCst);
    app.graphql("{ allUsers { posts { author { roles { name } } } postsCount } }")
        .await
        .assert_graphql_ok();
    counting.store(false, Ordering::SeqCst);

    // One query per relation level (users, posts, authors, role_user, roles) plus the grouped counts, which the
    // batch window may split in two. Without batching this query costs about twenty.
    let total = queries.load(Ordering::SeqCst);
    assert!(total <= 8, "expected batched relation queries, got {total}");
}

#[laravel::test]
async fn batching_can_be_turned_off() {
    let app = common::app_from(common::configure().with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", "false")).await;

    app.graphql("{ allUsers(ids: [1]) { posts { id author { name } } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.allUsers.0.posts",
            json!([{ "id": "1", "author": { "name": "Taylor" } }, { "id": "2", "author": { "name": "Taylor" } }]),
        );
}

// Partial PAGINATOR port of nuwave/lighthouse v6.77.1 (66fcd2d85abd64891ffed227ab884c2ce174ed7f),
// MorphManyDirectiveTest::testQueryMorphManyPaginator; adds morph isolation and ordered paging.
#[laravel::test]
async fn explicit_morph_many_paginator_keeps_parent_and_type_scope() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            post(id: ID! @eq): Post @find
            user(id: ID! @eq): User @find
            posts: [Post!]! @all @orderBy(column: "id")
            users: [User!]! @all @orderBy(column: "id")
        }
        type Post {
            id: ID!
            remarks: [Comment!]! @morphMany(type: PAGINATOR, morphName: "commentable") @orderBy(column: "id", direction: DESC)
        }
        type User {
            id: ID!
            remarks: [Comment!]! @morphMany(type: PAGINATOR, morphName: "commentable") @orderBy(column: "id", direction: DESC)
        }
        type Comment { id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .model::<common::User>();
    let (app, unbatched) = pagination_apps(provider, async || {
        db::table("comments")
            .insert([
                laravel::db::values! { id: 3, body: "Second", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 4, body: "Third", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 5, body: "Same key, other type", commentable_id: 1, commentable_type: "user" },
                laravel::db::values! { id: 6, body: "Other parent", commentable_id: 3, commentable_type: "post" },
            ])
            .await?;
        db::default_connection()?
            .query("CREATE INDEX comments_by_parent ON comments(commentable_id, id)")
            .statement()
            .await?;
        Ok(())
    })
    .await;

    assert_same_page(
        &app,
        &unbatched,
        "{ post(id: 1) { remarks(first: 1, page: 2) { data { id } paginatorInfo { total currentPage lastPage } } }
           user(id: 1) { remarks(first: 1) { data { id } paginatorInfo { total currentPage lastPage } } } }",
    )
    .await
    .assert_json_path(
        "data",
        json!({
            "post": { "remarks": { "data": [{ "id": "3" }], "paginatorInfo": { "total": 3, "currentPage": 2, "lastPage": 3 } } },
            "user": { "remarks": { "data": [{ "id": "5" }], "paginatorInfo": { "total": 1, "currentPage": 1, "lastPage": 1 } } }
        }),
    );

    let query = r#"{
        posts {
            id
            remarks(first: 1) { data { id } paginatorInfo { total } }
            past: remarks(first: 1, page: 9) { data { id } paginatorInfo { total } }
        }
        users { id remarks(first: 1) { data { id } paginatorInfo { total } } }
    }"#;
    assert_same_page(&app, &unbatched, query)
        .await
        .assert_json_path("data.posts.0.remarks.data", json!([{ "id": "4" }]))
        .assert_json_path("data.posts.0.remarks.paginatorInfo.total", 3)
        .assert_json_path("data.posts.0.past.data", json!([]))
        .assert_json_path("data.posts.1.remarks.paginatorInfo.total", 0)
        .assert_json_path("data.posts.2.remarks.data", json!([{ "id": "6" }]))
        .assert_json_path("data.users.0.remarks.data", json!([{ "id": "5" }]))
        .assert_json_path("data.users.1.remarks.data", json!([{ "id": "2" }]))
        .assert_json_path("data.users.2.remarks.paginatorInfo.total", 0);

    assert_batch_reads_at_most(
        &app,
        &unbatched,
        r#"{
            posts { remarks(first: 1) { data { id } } }
            users { remarks(first: 1) { data { id } } }
        }"#,
        8,
    )
    .await;
}

#[laravel::test]
async fn morph_many_paginator_defaults_and_limits_follow_directive_then_config() {
    let lighthouse = common::lighthouse()
        .scope("Comment", "visible", |query, _| {
            query.where_eq("body", "visible");
        })
        .schema_sdl(
            r#"
            type Query { post(id: ID! @eq): Post @find }
            type Post {
                remarks: [Comment!]! @morphMany(type: PAGINATOR, morphName: "commentable", scopes: ["visible"], defaultCount: 1, maxCount: 3) @orderBy(column: "id", direction: DESC)
                configured: [Comment!]! @morphMany(type: PAGINATOR, morphName: "commentable", scopes: ["visible"]) @orderBy(column: "id", direction: DESC)
                nullConfigured: [Comment!]! @morphMany(type: PAGINATOR, morphName: "commentable", scopes: ["visible"], defaultCount: null, maxCount: null) @orderBy(column: "id", direction: DESC)
            }
            type Comment { id: ID! }
            "#,
        );
    let app = common::app_from(
        common::configure_with(laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>())
            .with_env("LIGHTHOUSE_PAGINATION_DEFAULT_COUNT", "2")
            .with_env("LIGHTHOUSE_PAGINATION_MAX_COUNT", "2"),
    )
    .await;
    app.scope(async || {
        db::table("comments")
            .insert([
                laravel::db::values! { id: 3, body: "visible", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 4, body: "visible", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 5, body: "visible", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 6, body: "hidden", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 7, body: "visible", commentable_id: 1, commentable_type: "user" },
                laravel::db::values! { id: 8, body: "visible", commentable_id: 3, commentable_type: "post" },
            ])
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .expect("the scoped morph pagination fixtures should be inserted");

    app.graphql(
        "{ post(id: 1) {
            remarks { data { id } paginatorInfo { total perPage } }
            configured { data { id } paginatorInfo { total perPage } }
            nullConfigured { data { id } paginatorInfo { total perPage } }
            override: remarks(first: 3) { data { id } paginatorInfo { total perPage } }
        } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.post",
        json!({
            "remarks": { "data": [{ "id": "5" }], "paginatorInfo": { "total": 3, "perPage": 1 } },
            "configured": { "data": [{ "id": "5" }, { "id": "4" }], "paginatorInfo": { "total": 3, "perPage": 2 } },
            "nullConfigured": { "data": [{ "id": "5" }, { "id": "4" }], "paginatorInfo": { "total": 3, "perPage": 2 } },
            "override": { "data": [{ "id": "5" }, { "id": "4" }, { "id": "3" }], "paginatorInfo": { "total": 3, "perPage": 3 } }
        }),
    );
    for (field, first, message) in [
        (
            "remarks",
            4,
            "Maximum number of 3 requested items exceeded, got 4. Fetch smaller chunks.",
        ),
        (
            "configured",
            3,
            "Maximum number of 2 requested items exceeded, got 3. Fetch smaller chunks.",
        ),
        (
            "nullConfigured",
            3,
            "Maximum number of 2 requested items exceeded, got 3. Fetch smaller chunks.",
        ),
        (
            "remarks",
            -1,
            "Requested pagination amount must be non-negative, got -1.",
        ),
    ] {
        app.graphql(&format!(
            "{{ post(id: 1) {{ {field}(first: {first}) {{ data {{ id }} }} }} }}"
        ))
        .await
        .assert_graphql_error_message(message);
    }
}

#[laravel::test]
async fn negative_relation_page_size_reports_an_error_for_every_parent() {
    // PHP Lighthouse 6.79.0 stops at the first parent. This crate reports each failing field at its own path.
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            posts: [Post!]! @all @orderBy(column: "id")
            nullablePosts: [Post]! @all @orderBy(column: "id")
        }
        type Post {
            id: ID!
            remarks: [Comment!]! @morphMany(type: PAGINATOR, morphName: "commentable")
        }
        type Comment { id: ID! }
        "#,
    );
    let app = common::app_from(common::configure_with(
        laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>(),
    ))
    .await;
    let message = "Requested pagination amount must be non-negative, got -1.";

    let response = app.graphql("{ posts { id remarks(first: -1) { data { id } } } }").await;
    let body = response.json();
    let errors = body["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 4);
    for (index, error) in errors.iter().enumerate() {
        assert_eq!(error["message"], message);
        assert_eq!(error["path"], json!(["posts", index, "remarks"]));
    }
    assert_eq!(body.get("data"), Some(&serde_json::Value::Null));

    // The paginator field is non-null, so a nullable parent absorbs the error and its siblings still resolve.
    let response = app
        .graphql("{ nullablePosts { id remarks(first: -1) { data { id } } } }")
        .await;
    let body = response.json();
    assert_eq!(body["errors"].as_array().unwrap().len(), 4);
    assert_eq!(body["data"]["nullablePosts"], json!([null, null, null, null]));
}

#[laravel::test]
async fn morph_many_simple_and_connection_pagination_keep_parent_and_type_scope() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            post(id: ID! @eq): Post @find
            posts(ids: [ID!] @whereKey): [Post!]! @all @orderBy(column: "id")
        }
        type Post {
            id: ID!
            simple: [Comment!]! @morphMany(type: SIMPLE, morphName: "commentable") @orderBy(column: "id", direction: DESC)
            connection: [Comment!]! @morphMany(type: CONNECTION, morphName: "commentable") @orderBy(column: "id", direction: DESC)
        }
        type Comment { id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let (app, unbatched) = pagination_apps(provider, async || {
        db::table("comments")
            .insert([
                laravel::db::values! { id: 3, body: "Second", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 4, body: "Third", commentable_id: 1, commentable_type: "post" },
                laravel::db::values! { id: 5, body: "Same key, other type", commentable_id: 1, commentable_type: "user" },
                laravel::db::values! { id: 6, body: "Other parent", commentable_id: 3, commentable_type: "post" },
            ])
            .await?;
        Ok(())
    })
    .await;

    // Two SIMPLE lookups already cost as little as a layout check plus a page query.
    let pair = "{ posts(ids: [1, 3]) { simple(first: 1) { data { id } } } }";
    assert_same_page(&app, &unbatched, pair).await;
    assert_eq!(count_query_reads(&app, pair).await, 3, "posts and two direct lookups");

    for fixture in [&app, &unbatched] {
        fixture
            .scope(async || {
                db::default_connection()?
                    .query("CREATE INDEX comments_by_parent ON comments(commentable_id, id)")
                    .statement()
                    .await
            })
            .await
            .unwrap();
    }

    assert_same_page(
        &app,
        &unbatched,
        "{ post(id: 1) {
            simple(first: 2, page: 2) { data { id } paginatorInfo { currentPage hasMorePages } }
            connection(first: 2) { edges { node { id } } pageInfo { total hasNextPage } }
        } }",
    )
    .await
    .assert_json_path(
        "data.post",
        json!({
            "simple": { "data": [{ "id": "1" }], "paginatorInfo": { "currentPage": 2, "hasMorePages": false } },
            "connection": {
                "edges": [{ "node": { "id": "4" } }, { "node": { "id": "3" } }],
                "pageInfo": { "total": 3, "hasNextPage": true }
            }
        }),
    );

    let query = r#"{
        posts {
            id
            simple(first: 1) { data { id } paginatorInfo { hasMorePages } }
            connection(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
        }
    }"#;
    assert_same_page(&app, &unbatched, query)
        .await
        .assert_json_path("data.posts.0.simple.data", json!([{ "id": "4" }]))
        .assert_json_path("data.posts.0.connection.pageInfo.total", 3)
        .assert_json_path("data.posts.1.simple.data", json!([]))
        .assert_json_path("data.posts.1.connection.pageInfo.total", 0)
        .assert_json_path("data.posts.2.simple.data", json!([{ "id": "6" }]))
        .assert_json_path("data.posts.2.connection.pageInfo.total", 1);

    assert_batch_reads_at_most(&app, &unbatched, query, 6).await;
}

#[laravel::test]
async fn paginated_morph_to_many_and_inverse_keep_the_right_pivot_rows() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            post(id: ID! @eq): Post @find
            tag(id: ID! @eq): Tag @find
            posts: [Post!]! @all @orderBy(column: "id")
            tags: [Tag!]! @all @orderBy(column: "id")
        }
        type Post {
            id: ID!
            pivot: Taggable!
            paged: [Tag!]! @morphToMany(morphName: "taggable", type: PAGINATOR, defaultCount: 1) @orderBy(column: "id")
            simple: [Tag!]! @morphToMany(morphName: "taggable", type: SIMPLE) @orderBy(column: "id")
            connection: [Tag!]! @morphToMany(morphName: "taggable", type: CONNECTION) @orderBy(column: "id")
        }
        type Tag {
            id: ID!
            pivot: Taggable!
            paged: [Post!]! @morphedByMany(morphName: "taggable", type: PAGINATOR, defaultCount: 1) @orderBy(column: "id")
            simple: [Post!]! @morphedByMany(morphName: "taggable", type: SIMPLE) @orderBy(column: "id")
            connection: [Post!]! @morphedByMany(morphName: "taggable", type: CONNECTION) @orderBy(column: "id")
        }
        type Taggable { tag_id: ID! taggable_id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let (app, unbatched) = pagination_apps(provider, async || {
        // Same keys, different morph type. Tag 3 is excluded by the global scope.
        db::table("taggables")
            .insert([
                laravel::db::values! { tag_id: 1, taggable_id: 3, taggable_type: "user" },
                laravel::db::values! { tag_id: 3, taggable_id: 3, taggable_type: "post" },
                // Repeat the same link so both directions page memberships instead of distinct rows.
                laravel::db::values! { tag_id: 2, taggable_id: 2, taggable_type: "post" },
                laravel::db::values! { tag_id: 2, taggable_id: 2, taggable_type: "post" },
            ])
            .await?;
        Ok(())
    })
    .await;

    let tag = json!({"id": "2", "pivot": {"tag_id": "2", "taggable_id": "3"}});
    let post = json!({"id": "3", "pivot": {"tag_id": "1", "taggable_id": "3"}});
    assert_same_page(
        &app,
        &unbatched,
        r#"{
            post(id: 3) {
                paged(page: 2) { data { id pivot { tag_id taggable_id } } paginatorInfo { total } }
                simple(first: 1, page: 2) { data { id pivot { tag_id taggable_id } } paginatorInfo { hasMorePages } }
                connection(first: 1, after: "MQ==") { edges { node { id pivot { tag_id taggable_id } } } pageInfo { total hasNextPage } }
            }
            tag(id: 1) {
                paged(page: 2) { data { id pivot { tag_id taggable_id } } paginatorInfo { total } }
                simple(first: 1, page: 2) { data { id pivot { tag_id taggable_id } } paginatorInfo { hasMorePages } }
                connection(first: 1, after: "MQ==") { edges { node { id pivot { tag_id taggable_id } } } pageInfo { total hasNextPage } }
            }
        }"#,
    )
    .await
    .assert_json_path(
        "data",
        json!({
            "post": {
                "paged": {"data": [tag], "paginatorInfo": {"total": 2}},
                "simple": {"data": [tag], "paginatorInfo": {"hasMorePages": false}},
                "connection": {"edges": [{"node": tag}], "pageInfo": {"total": 2, "hasNextPage": false}}
            },
            "tag": {
                "paged": {"data": [post], "paginatorInfo": {"total": 2}},
                "simple": {"data": [post], "paginatorInfo": {"hasMorePages": false}},
                "connection": {"edges": [{"node": post}], "pageInfo": {"total": 2, "hasNextPage": false}}
            }
        }),
    );

    let query = r#"{
        posts {
            id
            paged(first: 1) { data { id pivot { tag_id taggable_id } } paginatorInfo { total } }
            simple(first: 1) { data { id } paginatorInfo { hasMorePages } }
            connection(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
        }
        tags {
            id
            paged(first: 1) { data { id pivot { tag_id taggable_id } } paginatorInfo { total } }
            simple(first: 1) { data { id } paginatorInfo { hasMorePages } }
            connection(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
            past: paged(first: 1, page: 9) { data { id } paginatorInfo { total } }
        }
    }"#;
    let response = assert_same_page(&app, &unbatched, query).await;
    response
        .assert_json_path("data.posts.1.paged.paginatorInfo.total", 2)
        .assert_json_path("data.posts.1.simple.paginatorInfo.hasMorePages", true)
        .assert_json_path("data.posts.2.paged.paginatorInfo.total", 2)
        .assert_json_path("data.tags.1.paged.paginatorInfo.total", 3)
        .assert_json_path("data.tags.1.past.data", json!([]));
    assert_eq!(response.json()["data"]["tags"].as_array().unwrap().len(), 2);

    assert_batch_reads_at_most(&app, &unbatched, query, 17).await;

    let empty = json!({"data": [], "paginatorInfo": {"hasMorePages": false}});
    app.graphql(
        "{
            post(id: 2) {
                simple(first: 0) { data { id } paginatorInfo { hasMorePages } }
                first: simple(first: 1) { data { id } paginatorInfo { hasMorePages } }
                paged(first: 0) { data { id } paginatorInfo { total } }
                connection(first: 0) { edges { node { id } } pageInfo { total } }
            }
            tag(id: 2) { simple(first: 0) { data { id } paginatorInfo { hasMorePages } } }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({
            "post": {
                "simple": empty,
                "first": {"data": [{"id": "2"}], "paginatorInfo": {"hasMorePages": true}},
                "paged": {"data": [], "paginatorInfo": {"total": 2}},
                "connection": {"edges": [], "pageInfo": {"total": 2}}
            },
            "tag": {"simple": empty}
        }),
    );
}

#[laravel::test]
async fn indexed_simple_through_pages_respect_sqlites_binding_limit() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { countries: [Country!]! @all @orderBy(column: "id") }
        type Country {
            posts: [Post!]! @hasManyThrough(through: "Author", secondKey: "user_id", type: SIMPLE, scopes: ["published"])
                @orderBy(column: "id", direction: DESC)
        }
        type Post { id: ID! pivot: Author! }
        type Author { id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let (batched, unbatched) = pagination_apps(provider, async || {
        // The keys alone fit. The published filter needs one more binding.
        db::default_connection()?
            .query(
                "INSERT INTO countries(name) VALUES ('Second');
                 CREATE INDEX posts_by_user ON posts(user_id);
                 CREATE TABLE authors(id INTEGER PRIMARY KEY, country_id INTEGER);
                 WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM ids WHERE id < 32766)
                 INSERT INTO authors SELECT id, 1 FROM ids;
                 UPDATE posts SET user_id = 32766, published = 1 WHERE id = 4;",
            )
            .unprepared()
            .await?;
        Ok(())
    })
    .await;

    let query = "{
        countries {
            posts(first: 2) { data { id pivot { id } } paginatorInfo { hasMorePages } }
            last: posts(first: 2, page: 2) { data { id } paginatorInfo { hasMorePages } }
        }
    }";
    assert_same_page(&batched, &unbatched, query)
        .await
        .assert_json_path(
            "data.countries.0.posts.data",
            json!([{ "id": "4", "pivot": { "id": "32766" } }, { "id": "3", "pivot": { "id": "2" } }]),
        )
        .assert_json_path("data.countries.0.posts.paginatorInfo.hasMorePages", true)
        .assert_json_path("data.countries.0.last.data", json!([{ "id": "1" }]))
        .assert_json_path("data.countries.0.last.paginatorInfo.hasMorePages", false)
        .assert_json_path("data.countries.1.posts.data", json!([]))
        .assert_json_path("data.countries.1.posts.paginatorInfo.hasMorePages", false);
}

#[laravel::test]
async fn oversized_through_keys_keep_integer_precision_and_text_comparisons() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { country: Country @first }
        type Country {
            numeric: [Article!]! @hasManyThrough(through: "Author", secondKey: "number", type: SIMPLE)
                @orderBy(column: "id", direction: DESC)
            text: [Article!]! @hasManyThrough(through: "Author", secondKey: "code", type: SIMPLE)
        }
        type Article { id: ID! }
        "#,
    );
    let app = common::app_from(common::configure_with(LighthouseServiceProvider::new(lighthouse))).await;
    app.scope(async || {
        // The REAL value is one less than the large author ID. The TEXT value matches integer key 1.
        db::default_connection()?
            .query(
                "CREATE TABLE authors(id PRIMARY KEY, country_id INTEGER);
                 WITH RECURSIVE ids(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM ids WHERE id < 32765)
                 INSERT INTO authors SELECT id, 1 FROM ids;
                 INSERT INTO authors VALUES (9007199254740993, 1), ('abc', 1);
                 CREATE TABLE articles(id INTEGER PRIMARY KEY, number REAL, code TEXT);
                 CREATE INDEX articles_by_number ON articles(number);
                 INSERT INTO articles VALUES (3, 9007199254740992.0, '1'), (2, 'abc', NULL), (1, 'abc', NULL);",
            )
            .unprepared()
            .await
    })
    .await
    .unwrap();

    app.graphql(
        "{ country {
            numeric(first: 1) { data { id } paginatorInfo { hasMorePages } }
            last: numeric(first: 1, page: 2) { data { id } }
            text(first: 1) { data { id } }
        } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.country.numeric.data", json!([{ "id": "2" }]))
    .assert_json_path("data.country.numeric.paginatorInfo.hasMorePages", true)
    .assert_json_path("data.country.last.data", json!([{ "id": "1" }]))
    .assert_json_path("data.country.text.data", json!([{ "id": "3" }]));
}

#[laravel::test]
async fn paginated_has_many_through_applies_the_parent_and_scope_before_paging() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            country(id: ID! @eq): Country @find
            countries: [Country!]! @all @orderBy(column: "id")
        }
        type Country {
            id: ID!
            paged: [Post!]! @hasManyThrough(through: "User", scopes: ["published"], type: PAGINATOR, defaultCount: 1, maxCount: 2)
                @orderBy(column: "id", direction: DESC)
            simple: [Post!]! @hasManyThrough(through: "User", scopes: ["published"], type: SIMPLE)
                @orderBy(column: "id", direction: DESC)
            connection: [Post!]! @hasManyThrough(through: "User", scopes: ["published"], type: CONNECTION)
                @orderBy(column: "id", direction: DESC)
        }
        type Post { id: ID! pivot: User! }
        type User { id: ID! country_id: ID! }
        "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::User>()
        .model::<common::Post>();
    let (app, unbatched) = pagination_apps(provider, async || {
        // User 3 has no country. User 2 now has two published posts in country 1.
        db::table("posts")
            .insert([
                laravel::db::values! { id: 5, user_id: 3, title: "Other author", published: true },
                laravel::db::values! { id: 6, user_id: 2, title: "Another post", published: true },
            ])
            .await?;
        db::table("countries")
            .insert(
                (2..=40)
                    .map(|id| db::values! { id: id, name: format!("Country {id}") })
                    .collect::<Vec<_>>(),
            )
            .await?;
        db::table("users")
            .insert([
                db::values! { name: "Fourth", email: "fourth@example.test", password: "x", country_id: 2 },
                db::values! { name: "Fifth", email: "fifth@example.test", password: "x", country_id: 3 },
            ])
            .await?;
        db::table("posts")
            .insert([
                db::values! { id: 7, user_id: 4, title: "Second country", published: true },
                db::values! { id: 8, user_id: 5, title: "Third country", published: false },
            ])
            .await?;
        db::table("posts")
            .insert(
                db::values! { user_id: 4, title: "Deleted post", published: true, deleted_at: "2025-01-01 00:00:00" },
            )
            .await?;
        Ok(())
    })
    .await;

    assert_same_page(
        &app,
        &unbatched,
        r#"{
            country(id: 1) {
                paged(page: 2) { data { id pivot { id country_id } } paginatorInfo { total currentPage } }
                simple(first: 2, page: 2) { data { id } paginatorInfo { hasMorePages } }
                connection(first: 2) { edges { node { id } } pageInfo { total hasNextPage } }
            }
        }"#,
    )
    .await
    .assert_json_path(
        "data.country",
        json!({
            "paged": {
                "data": [{"id": "3", "pivot": {"id": "2", "country_id": "1"}}],
                "paginatorInfo": {"total": 3, "currentPage": 2}
            },
            "simple": {"data": [{"id": "1"}], "paginatorInfo": {"hasMorePages": false}},
            "connection": {
                "edges": [{"node": {"id": "6"}}, {"node": {"id": "3"}}],
                "pageInfo": {"total": 3, "hasNextPage": true}
            }
        }),
    );
    app.graphql("{ country(id: 1) { paged(first: 3) { data { id } } } }")
        .await
        .assert_graphql_error_message("Maximum number of 2 requested items exceeded, got 3. Fetch smaller chunks.");

    let query = r#"{
        countries {
            id
            paged(first: 1) { data { id pivot { id country_id } } paginatorInfo { total } }
            simple(first: 1) { data { id } paginatorInfo { hasMorePages } }
            connection(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
        }
    }"#;
    assert_same_page(&app, &unbatched, query)
        .await
        .assert_json_path("data.countries.0.paged.paginatorInfo.total", 3)
        .assert_json_path(
            "data.countries.0.paged.data",
            json!([{ "id": "6", "pivot": { "id": "2", "country_id": "1" } }]),
        )
        .assert_json_path(
            "data.countries.1.paged.data",
            json!([{ "id": "7", "pivot": { "id": "4", "country_id": "2" } }]),
        )
        .assert_json_path("data.countries.2.paged.paginatorInfo.total", 0)
        .assert_json_path("data.countries.2.connection.pageInfo.total", 0);

    assert_batch_reads_at_most(&app, &unbatched, query, 8).await;
}

#[laravel::test]
async fn indexed_has_many_through_pages_keep_totals_and_pivot_rows() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { countries: [Country!]! @all @orderBy(column: "id") }
        type Country {
            paged(id: ID @eq): [Article!]! @hasManyThrough(through: "Author", type: PAGINATOR)
                @orderBy(column: "id", direction: DESC)
            connection: [Article!]! @hasManyThrough(through: "Author", type: CONNECTION)
                @orderBy(column: "id")
            grouped: [Article!]! @hasManyThrough(through: "Author", type: PAGINATOR)
                @orderBy(column: "author_id")
            viaPivot: [Article!]! @belongsToMany(type: PAGINATOR, table: "authors",
                foreignPivotKey: "country_id", relatedPivotKey: "id", relatedKey: "author_id")
                @orderBy(column: "id")
        }
        type Article { id: ID! pivot: Author! }
        type Author { id: ID! country_id: ID! }
        "#,
    );
    let (app, unbatched) = pagination_apps(LighthouseServiceProvider::new(lighthouse), async || {
        // Interleave the first country's authors. Country 2 has one article, 3 no authors and 4 no articles.
        db::default_connection()?
            .query(
                "INSERT INTO countries VALUES (2, 'B'), (3, 'C'), (4, 'D');
                 CREATE TABLE authors (id INTEGER PRIMARY KEY, country_id INTEGER);
                 INSERT INTO authors VALUES (8, 1), (4, 1), (9, 2), (10, 4);
                 CREATE TABLE articles (id INTEGER PRIMARY KEY, author_id INTEGER);
                 CREATE INDEX by_author ON articles(author_id);
                 INSERT INTO articles VALUES (1, 8), (2, 4), (3, 8), (4, 4), (5, 8), (6, 9), (7, NULL);",
            )
            .unprepared()
            .await?;
        Ok(())
    })
    .await;

    let query = r#"{
        countries {
            paged(first: 2, page: 2) { data { id pivot { id country_id } } paginatorInfo { total currentPage } }
            totals: paged(first: 0, page: 3) { data { id } paginatorInfo { total lastPage } }
            connection(first: 2, after: "Mg==") { edges { cursor node { id pivot { id } } } pageInfo { total hasNextPage } }
        }
    }"#;
    assert_same_page(&app, &unbatched, query)
        .await
        .assert_json_path(
            "data.countries.0.paged.data",
            json!([
                {"id": "3", "pivot": {"id": "8", "country_id": "1"}},
                {"id": "2", "pivot": {"id": "4", "country_id": "1"}}
            ]),
        )
        .assert_json_path("data.countries.0.connection.edges.1.node.id", "4")
        .assert_json_path(
            "data.countries.0.totals",
            json!({"data": [], "paginatorInfo": {"total": 5, "lastPage": 0}}),
        )
        .assert_json_path(
            "data.countries.1.paged",
            json!({"data": [], "paginatorInfo": {"total": 1, "currentPage": 2}}),
        )
        .assert_json_path("data.countries.1.connection.pageInfo.total", 1)
        .assert_json_path("data.countries.2.paged.paginatorInfo.total", 0)
        .assert_json_path("data.countries.3.paged.paginatorInfo.total", 0);

    // Check the actual plan as well as read counts. Both batching strategies use one read per page.
    let reads = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&reads);
    app.scope(async || {
        db::listen(move |info| {
            if info.read {
                recorded.lock().unwrap().push(info.sql.clone());
            }
        });
    })
    .await;
    let trace = async |document: &str| {
        assert_same_page(&app, &unbatched, document).await;
        std::mem::take(&mut *reads.lock().unwrap())
    };
    let sql = trace(query).await;
    assert_eq!(sql.len(), 7); // Countries and one layout + page per field.
    assert_eq!(sql.iter().filter(|s| s.contains("json_group_array")).count(), 3);
    assert!(!sql.iter().any(|s| s.contains("row_number() over")));

    // Keep ranking for filters, ties and a pivot with the same physical keys.
    let sql = trace(
        "{ countries {
            paged(first: 2, id: 2) { data { id } }
            grouped(first: 2) { data { id } }
            viaPivot(first: 2) { data { id } }
        } }",
    )
    .await;
    assert_eq!(sql.iter().filter(|s| s.contains("row_number() over")).count(), 3);

    // Neither a partial index nor a same-named index on an unrelated temporary table qualifies.
    for fixture in [&app, &unbatched] {
        fixture
            .scope(async || {
                db::default_connection()?
                    .query(
                        "DROP INDEX by_author;
                         CREATE INDEX partial_author ON articles(author_id) WHERE author_id < 0;
                         CREATE INDEX by_id ON articles(id);
                         CREATE TEMP TABLE drafts (author_id INTEGER);
                         CREATE INDEX temp.by_id ON drafts(author_id);",
                    )
                    .unprepared()
                    .await
            })
            .await
            .unwrap();
    }
    let sql = trace(query).await;
    assert_eq!(sql.iter().filter(|s| s.contains("row_number() over")).count(), 3);
}

#[laravel::test]
async fn paginated_has_many_sees_uncommitted_posts_in_the_callers_transaction() {
    use laravel::http::Request;
    use laravel_lighthouse::LighthouseServer;

    let app = common::app().await;
    app.scope(async || {
        let server = laravel::resolve::<LighthouseServer>().await?;
        let mut request = Request::from_http(laravel::axum::http::Request::new(laravel::axum::body::Body::empty()));
        let context = server.context(&mut request).await?;
        let query = "{ allUsers { id pagedPosts(first: 2) { data { id } paginatorInfo { total } } } }";

        // The context predates the transaction. Exercise both the first lookup and a subsequent one.
        for total in [1, 2] {
            let inside = db::transaction(async |_| {
                db::table("posts")
                    .insert(db::values! { user_id: 3, title: "New" })
                    .await?;
                Ok(server.execute(query, context.clone()).await)
            })
            .await?;
            let committed = server.execute(query, context.clone()).await;
            assert_eq!(
                committed["data"]["allUsers"][0]["pagedPosts"]["paginatorInfo"]["total"],
                total
            );
            assert_eq!(inside, committed);
        }
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[laravel::test]
async fn paginated_has_many_falls_back_when_field_middleware_opens_a_transaction() {
    use laravel_lighthouse::LighthouseServiceProvider;

    let sdl = r#"
        type Query { users: [User]! @all @orderBy(column: "id") }
        type User { id: ID! posts: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id") }
        type Post { id: ID! }
    "#;
    let query = "{ users { id posts(first: 1) { data { id } paginatorInfo { total } } } }";

    for batching in ["false", "true"] {
        let gate = Arc::new(tokio::sync::Barrier::new(3));
        let lighthouse = common::lighthouse()
            .schema_sdl(sdl)
            .field_middleware(move |info, next| {
                let gate = Arc::clone(&gate);
                Box::pin(async move {
                    if info.field_name() == "posts" {
                        if info.root.as_ref().unwrap()["id"] == 1 {
                            let source = info.context.source().clone();
                            return source
                                .transaction(Box::pin(async move {
                                    assert!(db::in_transaction().unwrap());
                                    db::table("posts")
                                        .insert(db::values! { user_id: 1, title: "Uncommitted" })
                                        .await
                                        .map_err(laravel_lighthouse::Error::internal)?;
                                    gate.wait().await;
                                    next.run(info).await
                                }))
                                .await;
                        }
                        gate.wait().await;
                    }
                    next.run(info).await
                })
            });
        let provider = LighthouseServiceProvider::new(lighthouse)
            .model::<common::User>()
            .model::<common::Post>();
        let app =
            common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching))
                .await;
        app.scope(async || {
            db::default_connection()?
                .query("CREATE INDEX posts_by_user ON posts(user_id,id)")
                .statement()
                .await
        })
        .await
        .unwrap();

        let body = tokio::time::timeout(std::time::Duration::from_secs(3), app.graphql(query))
            .await
            .expect("relation loading must finish inside field middleware's transaction")
            .assert_graphql_ok()
            .json();
        assert_eq!(body["data"]["users"][0]["posts"]["paginatorInfo"]["total"], 3);
        assert_eq!(body["data"]["users"][1]["posts"]["paginatorInfo"]["total"], 2);
        assert_eq!(body["data"]["users"][2]["posts"]["paginatorInfo"]["total"], 0);
    }
}

// The shared fixture already includes three users.
async fn add_users_through(last: usize) -> laravel::Result<()> {
    let users = (4..=last)
        .map(|id| db::values! { name: format!("User {id}"), email: format!("{id}@example.test"), password: "x" })
        .collect::<Vec<_>>();
    db::table("users").insert(users).await?;
    Ok(())
}

#[laravel::test]
async fn paginated_has_many_batches_reads_even_beyond_the_last_page() {
    let app = common::app().await;
    app.scope(async || add_users_through(100).await).await.unwrap();

    let query = "query ($ids: [ID!], $page: Int!) {
        allUsers(ids: $ids) {
            id
            pagedPosts(first: 2, page: $page) { data { id } paginatorInfo { total hasMorePages } }
        }
    }";
    // Warm up the table metadata before counting database reads.
    app.graphql_with(query, json!({ "ids": [1], "page": 1 }))
        .await
        .assert_graphql_ok();

    let reads = count_reads(&app).await;
    for page in [1, 15] {
        for (parents, budget) in [(1, 3), (4, 10), (20, 3), (100, 3)] {
            let ids: Vec<_> = (1..=parents).collect();
            let response = app.graphql_with(query, json!({ "ids": ids, "page": page })).await;
            let body = response.assert_graphql_ok().json();
            let users = body["data"]["allUsers"].as_array().unwrap();
            assert_eq!(users.len(), parents);
            // allUsers is sorted by descending ID. Only the first two IDs have any posts.
            for (user, ids) in users.iter().rev().zip([["1", "2"], ["3", "4"]]) {
                let posts = &user["pagedPosts"];
                assert_eq!(posts["paginatorInfo"]["total"], 2);
                let expected = if page == 1 {
                    json!([{"id": ids[0]}, {"id": ids[1]}])
                } else {
                    json!([])
                };
                assert_eq!(posts["data"], expected);
            }
            // A large list shares the layout and page queries, including totals past the end.
            // A small group can keep separate counts and pages after checking the layout.
            let count = reads.swap(0, Ordering::Relaxed);
            assert!(count <= budget, "{count} reads for {parents} users, page {page}");
        }
    }
}

fn page_builder(batching: &'static str) -> laravel::foundation::ApplicationBuilder {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query { users: [User]! @all @orderBy(column: "id") }
        type User {
            id: ID!
            unsorted: [Post!]! @hasMany(type: PAGINATOR)
            unsortedSimple: [Post!]! @hasMany(type: SIMPLE)
            invalid: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "missing_column")
            missing(n: Int @eq): [Post!]! @hasMany(type: PAGINATOR)
            ordered(tag: String @whereJsonContains(key: "tags")): [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id")
            byOwner: [Post!]! @hasMany(type: PAGINATOR, foreignKey: "owner") @orderBy(column: "id")
            tagged(tag: String @whereJsonContains(key: "tags")): [Post!]! @hasMany(type: SIMPLE) @orderBy(column: "id")
            ranked: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "votes", direction: DESC)
            simple: [Post!]! @hasMany(type: SIMPLE) @orderBy(column: "votes", direction: DESC)
            sorted(orderBy: _ @orderBy(columns: ["title", "votes"])): [Post!]! @hasMany(type: SIMPLE)
            filtered(ids: [ID!] @in(key: "id")): [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id")
        }
        type Post { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse)
        .model::<common::User>()
        .model::<common::Post>();
    common::configure_with(provider).with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching)
}

async fn page_app(batching: &'static str) -> Application {
    common::app_from(page_builder(batching)).await
}

#[laravel::test]
async fn paginated_has_many_bounds_pool_reads_and_avoids_incompatible_indexes() {
    let batched = common::app_from(page_builder("true").with_config(|config, _| {
        let mut pool = laravel::config::database::ConnectionConfig::new("sqlite::memory:?cache=shared");
        pool.max_connections = 12;
        config.database.add_connection("app", pool);
    }))
    .await;
    let unbatched = page_app("false").await;
    // Three parents fit in the pool. Inspecting the layout just to decline a batch would
    // cost an extra read on top of the original count and page queries.
    let small = "{ users { ordered(first: 1) { data { id } paginatorInfo { total } } } }";
    let expected = unbatched.graphql(small).await.assert_graphql_ok().json();
    batched.graphql(small).await.assert_graphql_ok();
    let reads = count_reads(&batched).await;
    assert_eq!(batched.graphql(small).await.assert_graphql_ok().json(), expected);
    assert!(reads.load(Ordering::Relaxed) <= 1 + 2 * 3);

    for app in [&batched, &unbatched] {
        app.scope(async || {
            add_users_through(100).await?;
            let db = db::default_connection()?;
            for sql in [
                "INSERT INTO posts(user_id, title) SELECT id, 'More' FROM users",
                "ALTER TABLE posts ADD COLUMN owner TEXT COLLATE NOCASE",
                "UPDATE posts SET owner = user_id",
                "CREATE INDEX posts_by_user ON posts(user_id, id)",
                "CREATE INDEX posts_by_owner ON posts(owner COLLATE BINARY, id)",
            ] {
                db.query(sql).statement().await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }

    // Include the users query and the layout check in the budget.
    for (field, first, max_reads) in [
        ("ordered", 1, 10),
        ("byOwner", 1, 3),
        // A zero-size page needs just the totals, even if the order column does not exist.
        ("invalid", 0, 10),
        ("byOwner", 0, 3),
    ] {
        let query =
            format!("{{ users {{ id {field}(first: {first}) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}");
        let expected = unbatched.graphql(&query).await.assert_graphql_ok().json();
        batched.graphql(&query).await.assert_graphql_ok();
        reads.store(0, Ordering::Relaxed);
        assert_eq!(batched.graphql(&query).await.assert_graphql_ok().json(), expected);
        let count = reads.load(Ordering::Relaxed);
        assert!((2..=max_reads).contains(&count), "{count} reads for {field}");
    }
}

#[laravel::test]
async fn paginated_has_many_handles_a_temporary_table_shadowing_the_original() {
    let app = page_app("true").await;
    let query = "{ users { ordered(first: 1) { data { id } paginatorInfo { total } } } }";
    let before = app.graphql(query).await;
    let expected = before.assert_graphql_ok().json();
    assert_eq!(expected["data"]["users"][1]["ordered"]["data"], json!([{ "id": "3" }]));

    for setup in [
        &["CREATE TEMP TABLE posts AS SELECT p.*, NULLIF(id, 3) AS _rowid_ FROM main.posts p"][..],
        &[
            "DROP TABLE temp.posts",
            "CREATE TEMP TABLE posts (id INTEGER PRIMARY KEY, user_id INTEGER, deleted_at TEXT) WITHOUT ROWID",
            "INSERT INTO temp.posts SELECT id, user_id, deleted_at FROM main.posts",
        ],
        &[
            "DROP TABLE temp.posts",
            "CREATE TEMP VIEW posts AS SELECT * FROM main.posts",
        ],
    ] {
        app.scope(async || {
            let db = db::default_connection()?;
            for &sql in setup {
                db.query(sql).statement().await?;
            }
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
        assert_eq!(
            app.graphql(query).await.assert_graphql_ok().json(),
            expected,
            "{setup:?}"
        );
    }
}

#[laravel::test]
async fn paginated_has_many_does_not_evaluate_virtual_columns_on_neighbouring_rows() {
    for schema in [
        &["ALTER TABLE posts ADD COLUMN score AS (CASE WHEN id = 2 THEN abs(-9223372036854775808) END)"][..],
        &[
            "ALTER TABLE posts RENAME TO stored_posts",
            "CREATE VIEW posts AS SELECT *, CASE WHEN id = 2 THEN abs(-9223372036854775808) END AS score FROM stored_posts",
        ][..],
        &[
            "CREATE TEMP TABLE posts AS SELECT p.* FROM main.posts p",
            "ALTER TABLE temp.posts ADD COLUMN score AS (CASE WHEN id = 2 THEN abs(-9223372036854775808) END)",
        ][..],
    ] {
        let batched = page_app("true").await;
        let unbatched = page_app("false").await;
        for app in [&batched, &unbatched] {
            app.scope(async || {
                let db = db::default_connection()?;
                db.query("CREATE INDEX posts_by_user ON posts(user_id, id)")
                    .statement()
                    .await?;
                Ok::<_, laravel::Error>(())
            })
            .await
            .unwrap();
            // The same server now sees a different table layout. The extra row must remain unevaluated.
            app.graphql("{ users { ordered(first: 1) { data { id } paginatorInfo { total } } } }")
                .await
                .assert_graphql_ok();
            app.scope(async || {
                let db = db::default_connection()?;
                for statement in schema {
                    db.query(*statement).statement().await?;
                }
                Ok::<_, laravel::Error>(())
            })
            .await
            .unwrap();
        }

        for first in [1, 0] {
            let query =
                format!("{{ users {{ ordered(first: {first}) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}");
            let expected = unbatched.graphql(&query).await.assert_graphql_ok().json();
            assert_eq!(batched.graphql(&query).await.assert_graphql_ok().json(), expected);
        }
        let second = "{ users { ordered(first: 1, page: 2) { data { id } } } }";
        let expected = unbatched.graphql(second).await.json();
        assert_eq!(expected["errors"].as_array().unwrap().len(), 1);
        assert_eq!(batched.graphql(second).await.json(), expected);
    }
}

#[laravel::test]
async fn paginated_has_many_avoids_sorting_twice_without_a_matching_index() {
    let batched = page_app("true").await;
    let unbatched = page_app("false").await;
    for app in [&batched, &unbatched] {
        app.scope(async || {
            let db = db::default_connection()?;
            db.query("CREATE INDEX posts_by_user ON posts(user_id)")
                .statement()
                .await?;
            db.query("CREATE INDEX posts_by_title ON posts(user_id, title DESC, votes ASC)")
                .statement()
                .await?;
            db.query("UPDATE posts SET votes = 1").statement().await?;
            db.query("INSERT INTO posts(user_id, title, votes) SELECT id, 'More', 1 FROM users UNION ALL SELECT 3, 'Another', 1")
                .statement()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
    let reads = count_reads(&batched).await;
    // Ordering by votes requires a sort for each user. A tie would repeat that sort on the retry.
    // The title index works in either direction, but not with both columns ascending.
    for (field, page_reads) in [
        ("simple(first: 1)", 3),
        ("ranked(first: 1)", 6),
        ("ordered(first: 1)", 1),
        (
            "sorted(first:1,orderBy:[{column:TITLE,order:DESC},{column:VOTES,order:ASC}])",
            1,
        ),
        (
            "sorted(first:1,orderBy:[{column:TITLE,order:ASC},{column:VOTES,order:DESC}])",
            1,
        ),
        (
            "sorted(first:1,orderBy:[{column:TITLE,order:ASC},{column:VOTES,order:ASC}])",
            3,
        ),
    ] {
        let query = format!("{{ users {{ {field} {{ data {{ id }} paginatorInfo {{ hasMorePages }} }} }} }}");
        let expected = unbatched.graphql(&query).await.assert_graphql_ok().json();
        batched.graphql(&query).await.assert_graphql_ok();
        reads.store(0, Ordering::Relaxed);
        assert_eq!(batched.graphql(&query).await.assert_graphql_ok().json(), expected);
        assert_eq!(
            reads.load(Ordering::Relaxed),
            2 + page_reads,
            "users + layout + pages for {field}"
        );
    }
}

#[laravel::test]
async fn simple_pages_stop_before_the_tail_of_an_unindexed_table() {
    let app = page_app("true").await;
    app.scope(async || {
        let db = db::default_connection()?;
        // All three users have a row and a lookahead before the last record. Only a
        // full scan would evaluate that record's overflowing soft-delete expression.
        for sql in [
            "INSERT INTO posts(user_id, title) VALUES(3, 'A'), (3, 'B'), (1, 'Later')",
            "ALTER TABLE posts RENAME COLUMN deleted_at TO stored_deleted_at",
            "ALTER TABLE posts ADD COLUMN deleted_at AS (CASE WHEN title = 'Later' THEN abs(-9223372036854775808) END)",
        ] {
            db.query(sql).statement().await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    // Both an unordered scan and an ascending primary key scan can stop early.
    app.graphql("{ users { id } }").await.assert_graphql_ok();
    let reads = count_reads(&app).await;
    for field in ["unsortedSimple", "tagged"] {
        let query =
            format!("{{ users {{ posts: {field}(first: 1) {{ data {{ id }} paginatorInfo {{ hasMorePages }} }} }} }}");
        reads.store(0, Ordering::Relaxed);
        let result = app.graphql(&query).await;
        let data = result.assert_graphql_ok().json();
        assert_eq!(data["data"]["users"].as_array().unwrap().len(), 3);
        for (index, id) in ["1", "3", "5"].into_iter().enumerate() {
            assert_eq!(
                data["data"]["users"][index]["posts"],
                json!({"data": [{"id": id}], "paginatorInfo": {"hasMorePages": true}})
            );
        }
        assert_eq!(
            reads.load(Ordering::Relaxed),
            4 + usize::from(field == "tagged"),
            "only the ordered field needs to inspect the layout before falling back"
        );
    }
}

#[laravel::test]
async fn indexed_simple_pages_stop_after_the_lookahead() {
    let app = page_app("true").await;
    app.scope(async || {
        let db = db::default_connection()?;
        db.query("CREATE INDEX posts_by_user_id ON posts(user_id, id)")
            .statement()
            .await?;
        db.query("UPDATE posts SET tags = '[\"rust\"]' WHERE id = 2")
            .statement()
            .await?;
        // Reading past the lookahead would hit invalid JSON and force per-parent retries.
        db.query("INSERT INTO posts(user_id, title, tags) VALUES(1, 'Later', 'broken')")
            .statement()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();

    let query = r#"{ users { tagged(first: 1, tag: "rust") { data { id } paginatorInfo { hasMorePages } } } }"#;
    app.graphql(query).await.assert_graphql_ok();
    let reads = count_reads(&app).await;
    let result = app.graphql(query).await;
    result.assert_graphql_ok().assert_json_path(
        "data.users.0.tagged",
        json!({"data": [{"id": "1"}], "paginatorInfo": {"hasMorePages": true}}),
    );
    assert_eq!(reads.load(Ordering::Relaxed), 3, "users + layout + one page query");
}

#[laravel::test]
async fn paginated_has_many_limits_fallback_to_visible_ties_for_one_parent() {
    let batched = page_app("true").await;
    let unbatched = page_app("false").await;
    for app in [&batched, &unbatched] {
        app.scope(async || {
            add_users_through(100).await?;
            // User 1 has [10, 5, 5]. The second row is a lookahead on page 1 and visible on page 2.
            db::table("posts")
                .insert(db::values! {user_id: 1, title: "Another five", votes: 5})
                .await?;
            db::default_connection()?
                .query("CREATE INDEX by_votes ON posts(user_id, votes)")
                .statement()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
    let scored = "{ users { ranked(first: 1, page: 2) { data { id } paginatorInfo { total hasMorePages } } } }";
    let simple = "{ users { simple(first: 1) { data { id } paginatorInfo { count hasMorePages } } } }";
    batched.graphql(scored).await.assert_graphql_ok();
    let reads = count_reads(&batched).await;
    let past_end = "{ users { unsorted(first: 1, page: 15) { data { id } paginatorInfo { total } } } }";
    let full = "{ users { ranked(first: 3) { data { id } paginatorInfo { total hasMorePages } } } }";
    for (query, retries) in [(scored, 1), (full, 1), (simple, 0), (past_end, 0)] {
        let expected = unbatched.graphql(query).await;
        let actual = batched.graphql(query).await;
        assert_eq!(actual.assert_graphql_ok().json(), expected.assert_graphql_ok().json());
        let count = reads.swap(0, Ordering::Relaxed);
        assert_eq!(count, 3 + retries, "{count} reads for {query}");
    }
}

#[laravel::test]
async fn paginated_has_many_preserves_the_single_parent_index_order() {
    // The two queries can pick different indexes or scan an index in opposite directions.
    // Adding a fixed id order to the batch alone would also change the page.
    const PARENTS: usize = 20;
    let fallback = 1 + 2 * PARENTS;
    for (indexes, budget, ordered_budget) in [
        (&["PRAGMA reverse_unordered_selects = ON"][..], 2, 2),
        (
            &[
                "CREATE INDEX by_votes ON posts(user_id, votes)",
                "CREATE INDEX by_deleted ON posts(deleted_at)",
            ][..],
            4,
            2,
        ),
        (&["CREATE INDEX by_user ON posts(user_id DESC)"][..], 4, 2),
        // A view may hide both an index and computed columns, so use the original queries.
        (
            &[
                "ALTER TABLE posts RENAME TO stored_posts",
                "CREATE INDEX by_votes ON stored_posts(user_id, votes)",
                "CREATE INDEX by_deleted ON stored_posts(deleted_at)",
                "CREATE VIEW posts AS SELECT * FROM stored_posts",
            ][..],
            fallback,
            fallback,
        ),
    ] {
        let batched = page_app("true").await;
        let unbatched = page_app("false").await;
        for app in [&batched, &unbatched] {
            app.scope(async || {
                add_users_through(PARENTS).await?;
                // Even with an index, a single matching row needs no retry.
                db::table("posts")
                    .insert(db::values! {user_id: 3, title: "Only post", votes: 1})
                    .await?;
                for &sql in indexes {
                    db::default_connection()?.query(sql).statement().await?;
                }
                Ok::<_, laravel::Error>(())
            })
            .await
            .unwrap();
        }
        let unsorted = "{ users { id unsorted(first: 1) { data { id } paginatorInfo { total } } } }";
        let ordered = "{ users { id ordered(first: 1) { data { id } paginatorInfo { total } } } }";
        let simple = "{ users { id unsortedSimple(first: 1) { data { id } paginatorInfo { hasMorePages } } } }";
        batched.graphql(unsorted).await.assert_graphql_ok();
        let reads = count_reads(&batched).await;
        // Unordered SIMPLE can stop after its lookahead with one limited read per user.
        // The two PAGINATOR fields also inspect the layout before selecting a plan.
        for (query, limit) in [
            (unsorted, 1 + budget),
            (simple, 1 + PARENTS),
            (ordered, 1 + ordered_budget),
        ] {
            assert_eq!(
                batched.graphql(query).await.assert_graphql_ok().json(),
                unbatched.graphql(query).await.assert_graphql_ok().json(),
                "{indexes:?}"
            );
            // On a batched table only the two parents with multiple matches may retry a row query.
            let count = reads.swap(0, Ordering::Relaxed);
            assert_eq!(count, limit, "{indexes:?} {count} reads for {query}");
        }
    }
}

#[laravel::test]
async fn paginated_has_many_keeps_json_filter_errors_local_to_the_parent() {
    let batched = page_app("true").await;
    let unbatched = page_app("false").await;
    for app in [&batched, &unbatched] {
        app.scope(async || add_users_through(20).await).await.unwrap();
    }
    let query = r#"{ users { id ordered(tag: "rust", first: 1) { data { id } paginatorInfo { total } } } }"#;
    batched.graphql(query).await.assert_graphql_ok();
    let reads = count_reads(&batched).await;
    batched.graphql(query).await.assert_graphql_ok();
    assert_eq!(reads.load(Ordering::Relaxed), 3, "users + layout + one page query");

    for app in [&batched, &unbatched] {
        app.scope(async || {
            let db = db::default_connection()?;
            db.query("CREATE INDEX by_user ON posts(user_id, id)")
                .statement()
                .await?;
            db.query("UPDATE posts SET tags = 'broken' WHERE id = 3")
                .statement()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
    let expected = unbatched.graphql(query).await.json();
    let actual = batched.graphql(query).await.json();
    assert_eq!(actual, expected);
    assert_eq!(actual["errors"].as_array().unwrap().len(), 1);
    assert_eq!(actual["data"]["users"][0]["id"], "1");
    assert_eq!(actual["data"]["users"][1], json!(null));
    assert_eq!(actual["data"]["users"][2]["id"], "3");
}

#[laravel::test]
async fn paginated_has_many_accepts_filters_too_large_to_bind_twice() {
    let batched = page_app("true").await;
    let unbatched = page_app("false").await;
    for app in [&batched, &unbatched] {
        app.scope(async || {
            add_users_through(12).await?;
            db::default_connection()?
                .query("CREATE INDEX by_user ON posts(user_id, id)")
                .statement()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
    let query = "query ($ids: [ID!]) {
        users { filtered(ids: $ids, first: 1) { data { id } paginatorInfo { total } } }
    }";
    batched
        .graphql_with(query, json!({ "ids": ["1"] }))
        .await
        .assert_graphql_ok();
    let reads = count_reads(&batched).await;

    // The batch binds the filter for both the count and the page. 20,000 values still fit in the
    // separate per-parent statements, but not twice in one.
    for (count, shared) in [(10_000, true), (20_000, false)] {
        let ids: Vec<_> = (1..=count).map(|id: u32| id.to_string()).collect();
        let actual = batched.graphql_with(query, json!({ "ids": ids })).await;
        actual.assert_graphql_ok();
        let batched_reads = reads.swap(0, Ordering::Relaxed);
        let expected = unbatched.graphql_with(query, json!({ "ids": ids })).await;
        expected.assert_graphql_ok();
        assert_eq!(actual.json(), expected.json(), "{count} values");
        if shared {
            assert_eq!(batched_reads, 3, "users + layout + one page query");
        } else {
            assert!(batched_reads > 12, "{batched_reads} reads for {count} values");
        }
    }
}

#[laravel::test]
async fn paginated_has_many_reports_sql_errors() {
    let app = page_app("true").await;
    app.scope(async || {
        db::default_connection()?
            .query("CREATE INDEX by_user ON posts(user_id)")
            .statement()
            .await
    })
    .await
    .unwrap();
    for query in [
        "{ users { invalid(first: 1) { data { id } } } }",
        "{ users { missing(first: 1, n: 1) { data { id } } } }",
    ] {
        app.graphql(query)
            .await
            .assert_graphql_error_message("Internal server error");
    }
}

#[laravel::test]
async fn shared_pivot_pages_keep_global_and_soft_delete_visibility() {
    use laravel::db::values;
    use laravel_lighthouse::Lighthouse;
    use laravel_lighthouse::query::{Condition, Operator};

    for batching in ["true", "false"] {
        let lighthouse = Lighthouse::new()
            .model_table("Parent", "r03_parents", "id")
            .model_table("Role", "r03_roles", "id")
            .schema_sdl(
                r#"type Query { parents: [Parent!]! @all @orderBy(column: "id") }
                type Parent {
                    id: ID!
                    selected: [Role!]!
                        @belongsToMany(type: PAGINATOR, table: "r03_memberships",
                            foreignPivotKey: "parent_id", relatedPivotKey: "role_id")
                        @orderBy(column: "id")
                }
                type Role { id: ID! pivot: Membership! }
                type Membership { label: String! }"#,
            )
            .global_scope("Role", "visible", |query| {
                query.filter(Condition::compare("visible", Operator::Eq, true));
            });
        let app = common::app_from(
            common::configure_with(LighthouseServiceProvider::new(lighthouse))
                .with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching)
                .with_env("LIGHTHOUSE_DEBUG", "false"),
        )
        .await;
        app.scope(async || {
            let connection = db::default_connection()?;
            connection
                .schema()
                .create("r03_parents", |table| {
                    table.big_integer("id");
                })
                .await?;
            connection
                .schema()
                .create("r03_roles", |table| {
                    table.big_integer("id");
                    table.boolean("visible");
                    table.timestamp("deleted_at").nullable();
                })
                .await?;
            connection
                .schema()
                .create("r03_memberships", |table| {
                    table.big_integer("parent_id");
                    table.big_integer("role_id");
                    table.string("label");
                })
                .await?;
            db::table("r03_parents")
                .insert([
                    values! { id: 1 },
                    values! { id: 2 },
                    values! { id: 3 },
                    values! { id: 4 },
                ])
                .await?;
            db::table("r03_roles")
                .insert([
                    values! { id: 10, visible: true, deleted_at: None::<String> },
                    values! { id: 20, visible: false, deleted_at: None::<String> },
                    values! { id: 30, visible: true, deleted_at: "2026-01-01 00:00:00" },
                    values! { id: 40, visible: true, deleted_at: None::<String> },
                    values! { id: 50, visible: true, deleted_at: None::<String> },
                    values! { id: 60, visible: true, deleted_at: None::<String> },
                ])
                .await?;
            db::table("r03_memberships")
                .insert([
                    values! { parent_id: 1, role_id: 10, label: "p1-r10" },
                    values! { parent_id: 1, role_id: 20, label: "hidden-1" },
                    values! { parent_id: 1, role_id: 30, label: "deleted-1" },
                    values! { parent_id: 1, role_id: 40, label: "p1-r40" },
                    values! { parent_id: 2, role_id: 20, label: "hidden-2" },
                    values! { parent_id: 2, role_id: 30, label: "deleted-2" },
                    values! { parent_id: 2, role_id: 40, label: "p2-r40" },
                    values! { parent_id: 2, role_id: 50, label: "p2-r50" },
                    values! { parent_id: 4, role_id: 20, label: "hidden-4" },
                    values! { parent_id: 4, role_id: 30, label: "deleted-4" },
                    values! { parent_id: 99, role_id: 60, label: "wrong-parent" },
                ])
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        let query = r#"{
            parents {
                id
                first: selected(first: 1) { data { id pivot { label } } paginatorInfo { total count } }
                second: selected(first: 1, page: 2) { data { id pivot { label } } paginatorInfo { total count } }
                beyond: selected(first: 1, page: 3) { data { id pivot { label } } paginatorInfo { total count } }
                countOnly: selected(first: 0) { data { id pivot { label } } paginatorInfo { total count } }
            }
        }"#;
        let empty = json!({"data":[], "paginatorInfo":{"total":0,"count":0}});
        let count_only = json!({"data":[], "paginatorInfo":{"total":2,"count":0}});
        let expected = json!({"parents":[
            {"id":"1",
                "first":{"data":[{"id":"10","pivot":{"label":"p1-r10"}}],"paginatorInfo":{"total":2,"count":1}},
                "second":{"data":[{"id":"40","pivot":{"label":"p1-r40"}}],"paginatorInfo":{"total":2,"count":1}},
                "beyond":count_only,"countOnly":count_only},
            {"id":"2",
                "first":{"data":[{"id":"40","pivot":{"label":"p2-r40"}}],"paginatorInfo":{"total":2,"count":1}},
                "second":{"data":[{"id":"50","pivot":{"label":"p2-r50"}}],"paginatorInfo":{"total":2,"count":1}},
                "beyond":count_only,"countOnly":count_only},
            {"id":"3","first":empty,"second":empty,"beyond":empty,"countOnly":empty},
            {"id":"4","first":empty,"second":empty,"beyond":empty,"countOnly":empty}
        ]});
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path("data", expected);
    }
}
