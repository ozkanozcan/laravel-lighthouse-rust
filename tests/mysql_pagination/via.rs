//! MySQL coverage for paginated pivot and through relations.

use super::{app_with_pool, assert_batched, assert_same_page, mysql_app, reads};
use laravel::db;
use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};
use serde_json::json;

const SCHEMA: &str = r#"
    type Query {
        parents: [Parent!]! @all @orderBy(column: "id")
        posts: [Post!]! @all @orderBy(column: "id")
        tags: [Tag!]! @all @orderBy(column: "id")
    }
    type Parent {
        id: ID!
        roles: [Role!]! @belongsToMany(table: "via_memberships", foreignPivotKey: "parent_id", relatedPivotKey: "role_id", scopes: ["visible"], type: PAGINATOR) @orderBy(column: "id")
        simpleRoles: [Role!]! @belongsToMany(relation: "roles", table: "via_memberships", foreignPivotKey: "parent_id", relatedPivotKey: "role_id", scopes: ["visible"], type: SIMPLE) @orderBy(column: "id")
        connectionRoles: [Role!]! @belongsToMany(relation: "roles", table: "via_memberships", foreignPivotKey: "parent_id", relatedPivotKey: "role_id", scopes: ["visible"], type: CONNECTION) @orderBy(column: "id")
        throughPosts: [Post!]! @hasManyThrough(through: "Author", firstKey: "parent_id", secondKey: "author_id", scopes: ["published"], type: PAGINATOR) @orderBy(column: "id")
        simpleThroughPosts: [Post!]! @hasManyThrough(through: "Author", firstKey: "parent_id", secondKey: "author_id", scopes: ["published"], type: SIMPLE) @orderBy(column: "id")
        connectionThroughPosts: [Post!]! @hasManyThrough(through: "Author", firstKey: "parent_id", secondKey: "author_id", scopes: ["published"], type: CONNECTION) @orderBy(column: "id")
    }
    type Post {
        id: ID!
        tags: [Tag!]! @morphToMany(morphName: "taggable", table: "via_taggables", foreignPivotKey: "taggable_id", relatedPivotKey: "tag_id", scopes: ["visible"], type: PAGINATOR) @orderBy(column: "id")
        simpleTags: [Tag!]! @morphToMany(morphName: "taggable", table: "via_taggables", foreignPivotKey: "taggable_id", relatedPivotKey: "tag_id", scopes: ["visible"], type: SIMPLE) @orderBy(column: "id")
        connectionTags: [Tag!]! @morphToMany(morphName: "taggable", table: "via_taggables", foreignPivotKey: "taggable_id", relatedPivotKey: "tag_id", scopes: ["visible"], type: CONNECTION) @orderBy(column: "id")
    }
    type Tag {
        id: ID!
        posts: [Post!]! @morphedByMany(morphName: "taggable", table: "via_taggables", foreignPivotKey: "tag_id", relatedPivotKey: "taggable_id", type: PAGINATOR) @orderBy(column: "id")
        simplePosts: [Post!]! @morphedByMany(morphName: "taggable", table: "via_taggables", foreignPivotKey: "tag_id", relatedPivotKey: "taggable_id", type: SIMPLE) @orderBy(column: "id")
        connectionPosts: [Post!]! @morphedByMany(morphName: "taggable", table: "via_taggables", foreignPivotKey: "tag_id", relatedPivotKey: "taggable_id", type: CONNECTION) @orderBy(column: "id")
    }
    type Role { id: ID! pivot: Membership }
    type Membership { label: String }
    type Author { id: ID! }
"#;

fn provider() -> LighthouseServiceProvider {
    let lighthouse = Lighthouse::new()
        .model_table("Parent", "via_parents", "id")
        .model_table("Post", "via_posts", "id")
        .model_table("Tag", "via_tags", "id")
        .model_table("Role", "via_roles", "id")
        .model_table("Author", "via_authors", "id")
        .scope("Role", "visible", |query, _| {
            query.where_eq("visible", true);
        })
        .scope("Tag", "visible", |query, _| {
            query.where_eq("visible", true);
        })
        .scope("Post", "published", |query, _| {
            query.where_eq("published", true);
            query.where_eq("deleted", false);
        })
        .schema_sdl(SCHEMA);

    LighthouseServiceProvider::new(lighthouse)
}

async fn create_via_fixture() -> laravel::Result<()> {
    let connection = db::default_connection()?;
    for sql in [
        "CREATE TABLE via_parents (id BIGINT PRIMARY KEY)",
        "CREATE TABLE via_authors (id BIGINT UNSIGNED PRIMARY KEY, parent_id BIGINT NOT NULL, deleted_at DATETIME NULL)",
        "CREATE TABLE via_posts (id BIGINT PRIMARY KEY, author_id BIGINT NOT NULL, published TINYINT NOT NULL, deleted TINYINT NOT NULL)",
        "CREATE TABLE via_roles (id BIGINT PRIMARY KEY, visible TINYINT NOT NULL)",
        "CREATE TABLE via_tags (id BIGINT PRIMARY KEY, visible TINYINT NOT NULL)",
        "CREATE TABLE via_memberships (id BIGINT PRIMARY KEY AUTO_INCREMENT, parent_id BIGINT NOT NULL, role_id BIGINT NOT NULL, label VARCHAR(100) NOT NULL)",
        "CREATE TABLE via_taggables (id BIGINT PRIMARY KEY AUTO_INCREMENT, tag_id BIGINT NOT NULL, taggable_id BIGINT NOT NULL, taggable_type VARCHAR(32) NOT NULL, label VARCHAR(100) NOT NULL)",
        "INSERT INTO via_parents (id) VALUES (1),(2),(3),(4),(5),(6),(7),(8),(9),(10),(11),(12)",
        "INSERT INTO via_authors (id,parent_id,deleted_at) VALUES (1,1,NULL),(2,1,NULL),(3,2,NULL),(4,2,'2026-03-01 00:00:00')",
        "INSERT INTO via_posts (id,author_id,published,deleted) VALUES (10,1,1,0),(11,1,1,0),(12,2,1,0),(13,3,1,0),(14,4,1,0),(15,2,0,0)",
        "INSERT INTO via_roles (id,visible) VALUES (1,1),(2,1),(3,0)",
        "INSERT INTO via_tags (id,visible) VALUES (1,1),(2,1),(3,0),(4,1),(5,1),(6,1),(7,1),(8,1),(9,1),(10,1),(11,1),(12,1)",
        "INSERT INTO via_memberships (parent_id,role_id,label) VALUES (1,1,'p1-r1'),(1,2,'p1-r2'),(1,3,'hidden'),(2,2,'p2-r2')",
        "INSERT INTO via_taggables (tag_id,taggable_id,taggable_type,label) VALUES (1,10,'post','p10-t1'),(2,10,'post','p10-t2'),(3,10,'post','hidden'),(2,11,'post','p11-t2'),(1,10,'parent','same-id-other-type')",
        "INSERT INTO via_posts (id,author_id,published,deleted) VALUES (16,2,1,0),(17,2,1,0),(18,2,1,0),(19,2,1,0),(20,2,1,0),(21,2,1,0)",
        "INSERT INTO via_parents (id) VALUES (13),(14),(15),(16),(17),(18),(19),(20),(21),(22),(23),(24)",
    ] {
        connection.query(sql).unprepared().await?;
    }

    Ok(())
}

async fn assert_join_size_fallback() {
    let batched = app_with_pool(provider(), "true", 1).await;
    let individual = app_with_pool(provider(), "false", 1).await;
    let query = "{ parents { roles(first: 1) { data { id } paginatorInfo { total } } } }";
    assert_same_page(&batched, &individual, query).await;

    // The server can reject the layout read or the combined page while
    // allowing every individual lookup. Keep each app on its own session.
    let count = reads(&batched).await;
    for sql in ["SET SESSION max_join_size = 200", "SET SESSION max_join_size = 50"] {
        for app in [&batched, &individual] {
            app.scope(async || db::default_connection().unwrap().query(sql).unprepared().await.unwrap())
                .await;
        }
        count.store(0, std::sync::atomic::Ordering::Relaxed);
        assert_same_page(&batched, &individual, query)
            .await
            .assert_json_path("data.parents.0.roles.paginatorInfo.total", 2);
    }
    // At the lower limit expect one root read plus links, count and page for all 24 parents.
    assert!(count.load(std::sync::atomic::Ordering::Relaxed) >= 73);
}

#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
#[laravel::test]
async fn pivot_and_through_pages_match_the_real_server_reference() {
    let batched = mysql_app(provider(), "true").await;
    let unbatched = mysql_app(provider(), "false").await;
    batched.scope(create_via_fixture).await.unwrap();

    let query = r#"{
        parents {
            id
            roles(first: 1) { data { id pivot { label } } paginatorInfo { total } }
            secondRole: roles(first: 1, page: 2) { data { id pivot { label } } }
            simpleRoles(first: 1) { data { id } paginatorInfo { hasMorePages } }
            secondSimpleRole: simpleRoles(first: 1, page: 2) { data { id } }
            connectionRoles(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
            secondConnectionRole: connectionRoles(first: 1, after: "MQ==") { edges { node { id } } }
            throughPosts(first: 1) { data { id } paginatorInfo { total } }
            secondThroughPost: throughPosts(first: 1, page: 2) { data { id } }
            simpleThroughPosts(first: 1) { data { id } paginatorInfo { hasMorePages } }
            secondSimpleThroughPost: simpleThroughPosts(first: 1, page: 2) { data { id } }
            connectionThroughPosts(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
            secondConnectionThroughPost: connectionThroughPosts(first: 1, after: "MQ==") { edges { node { id } } }
        }
        posts {
            id
            tags(first: 1) { data { id } paginatorInfo { total } }
            secondTag: tags(first: 1, page: 2) { data { id } }
            simpleTags(first: 1) { data { id } paginatorInfo { hasMorePages } }
            secondSimpleTag: simpleTags(first: 1, page: 2) { data { id } }
            connectionTags(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
            secondConnectionTag: connectionTags(first: 1, after: "MQ==") { edges { node { id } } }
        }
        tags {
            id
            posts(first: 1) { data { id } paginatorInfo { total } }
            secondPost: posts(first: 1, page: 2) { data { id } }
            simplePosts(first: 1) { data { id } paginatorInfo { hasMorePages } }
            secondSimplePost: simplePosts(first: 1, page: 2) { data { id } }
            connectionPosts(first: 1) { edges { node { id } } pageInfo { total hasNextPage } }
            secondConnectionPost: connectionPosts(first: 1, after: "MQ==") { edges { node { id } } }
        }
    }"#;

    let response = assert_same_page(&batched, &unbatched, query).await;
    response
        .assert_json_path("data.parents.0.roles.paginatorInfo.total", 2)
        .assert_json_path(
            "data.parents.0.roles.data",
            json!([{ "id": "1", "pivot": { "label": "p1-r1" } }]),
        )
        .assert_json_path(
            "data.parents.0.secondRole.data",
            json!([{ "id": "2", "pivot": { "label": "p1-r2" } }]),
        )
        .assert_json_path("data.parents.0.secondSimpleRole.data", json!([{ "id": "2" }]))
        .assert_json_path("data.parents.0.secondConnectionRole.edges.0.node.id", "2")
        .assert_json_path("data.parents.0.simpleRoles.paginatorInfo.hasMorePages", true)
        .assert_json_path("data.parents.1.connectionRoles.edges.0.node.id", "2")
        .assert_json_path("data.parents.0.throughPosts.paginatorInfo.total", 9)
        .assert_json_path("data.parents.0.throughPosts.data", json!([{ "id": "10" }]))
        .assert_json_path("data.parents.0.secondThroughPost.data", json!([{ "id": "11" }]))
        .assert_json_path("data.parents.1.throughPosts.paginatorInfo.total", 1)
        .assert_json_path("data.parents.2.throughPosts.paginatorInfo.total", 0)
        .assert_json_path("data.parents.0.simpleThroughPosts.paginatorInfo.hasMorePages", true)
        .assert_json_path("data.parents.0.secondSimpleThroughPost.data", json!([{ "id": "11" }]))
        .assert_json_path("data.parents.0.connectionThroughPosts.pageInfo.total", 9)
        .assert_json_path("data.parents.0.secondConnectionThroughPost.edges.0.node.id", "11")
        .assert_json_path("data.posts.0.tags.paginatorInfo.total", 2)
        .assert_json_path("data.posts.0.tags.data", json!([{ "id": "1" }]))
        .assert_json_path("data.posts.0.secondTag.data", json!([{ "id": "2" }]))
        .assert_json_path("data.posts.0.secondSimpleTag.data", json!([{ "id": "2" }]))
        .assert_json_path("data.posts.0.secondConnectionTag.edges.0.node.id", "2")
        .assert_json_path("data.posts.1.simpleTags.paginatorInfo.hasMorePages", false)
        .assert_json_path("data.tags.1.posts.paginatorInfo.total", 2)
        .assert_json_path("data.tags.1.posts.data", json!([{ "id": "10" }]))
        .assert_json_path("data.tags.1.secondPost.data", json!([{ "id": "11" }]))
        .assert_json_path("data.tags.1.simplePosts.paginatorInfo.hasMorePages", true)
        .assert_json_path("data.tags.1.secondSimplePost.data", json!([{ "id": "11" }]))
        .assert_json_path("data.tags.1.secondConnectionPost.edges.0.node.id", "11")
        .assert_json_path("data.tags.3.posts.paginatorInfo.total", 0);

    assert_batched(
        &batched,
        &unbatched,
        &[
            ("parents", ["roles", "simpleRoles", "connectionRoles"]),
            (
                "parents",
                ["throughPosts", "simpleThroughPosts", "connectionThroughPosts"],
            ),
            ("posts", ["tags", "simpleTags", "connectionTags"]),
            ("tags", ["posts", "simplePosts", "connectionPosts"]),
        ],
    )
    .await;

    assert_join_size_fallback().await;

    // Duplicate pivot rows must still represent separate page entries and keep their own payload.
    batched
        .scope(async || {
            db::table("via_memberships")
                .insert(db::values! { parent_id: 1, role_id: 1, label: "p1-r1-duplicate" })
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    let duplicates = assert_same_page(
        &batched,
        &unbatched,
        "{ parents { roles(first: 1) { data { id pivot { label } } paginatorInfo { total } }
                     next: roles(first: 1, page: 2) { data { id pivot { label } } }
                     last: roles(first: 1, page: 3) { data { id pivot { label } } }
                     beyond: roles(first: 1, page: 4) { data { id } paginatorInfo { total } } } }",
    )
    .await;
    duplicates
        .assert_json_path("data.parents.0.roles.paginatorInfo.total", 3)
        .assert_json_path("data.parents.0.last.data.0.pivot.label", "p1-r2")
        .assert_json_path("data.parents.0.beyond.data", json!([]))
        .assert_json_path("data.parents.0.beyond.paginatorInfo.total", 3);
    let first = &duplicates.json()["data"]["parents"][0];
    let mut labels = ["roles", "next"].map(|field| first[field]["data"][0]["pivot"]["label"].as_str().unwrap());
    labels.sort();
    assert_eq!(labels, ["p1-r1", "p1-r1-duplicate"]);

    // More models than the indexed through probe accepts. The fallback must
    // retain the total and return the same slice even far from the first page.
    batched
        .scope(async || {
            let db = db::default_connection()?;
            db.query("CREATE INDEX via_author ON via_posts (author_id, id)")
                .unprepared()
                .await?;
            db.query(
                "INSERT INTO via_posts SELECT 10000 + a.id*10000 + b.id*100 + c.id, 1, 1, 0
                  FROM via_parents a CROSS JOIN via_parents b CROSS JOIN via_parents c WHERE a.id <= 5",
            )
            .unprepared()
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    let count = reads(&batched).await;
    assert_same_page(
        &batched,
        &unbatched,
        "{ parents { throughPosts(first: 2, page: 1000) { data { id } paginatorInfo { total } } } }",
    )
    .await
    .assert_json_path("data.parents.0.throughPosts.paginatorInfo.total", 2889);
    assert!(count.load(std::sync::atomic::Ordering::Relaxed) >= 73);

    // A temporary link table can hide the integer column from the layout
    // check. In SQL '01' matches 1, but PivotRows preserves the text key.
    let shadow = app_with_pool(provider(), "true", 1).await;
    let individual = app_with_pool(provider(), "false", 1).await;
    for app in [&shadow, &individual] {
        app.scope(async || {
            let db = db::default_connection()?;
            db.query("CREATE TEMPORARY TABLE via_memberships (parent_id BIGINT, role_id VARCHAR(8), label TEXT)")
                .unprepared()
                .await?;
            db.query("INSERT INTO via_memberships VALUES (1, '01', 'shadow')")
                .unprepared()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
    assert_same_page(
        &shadow,
        &individual,
        "{ parents { roles(first: 1) { data { id } paginatorInfo { total } } } }",
    )
    .await
    .assert_json_path("data.parents.0.roles.data", json!([]));
}
