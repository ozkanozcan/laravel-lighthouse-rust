//! The 0.2 directives end to end on in-memory SQLite: soft deletes, global scopes, through and polymorphic
//! relations, eager loading, condition trees, nested mutations, Relay nodes, abstract types, events, builders,
//! validators, namespaces, complexity, caching, cache control and uploads.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::http::client::Attachment;
use laravel::storage;
use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};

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
async fn soft_deletes_trashed_force_delete_and_restore() {
    let app = common::app().await;

    app.graphql("mutation { softDeletePost(id: 2) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.softDeletePost.id", "2");
    app.assert_database_count("posts", 4).await;

    let response = app.graphql("{ trashedPosts { id } }").await;
    assert_eq!(ids(&response, "data.trashedPosts"), ["1", "3", "4"]);
    let response = app.graphql("{ trashedPosts(trashed: ONLY) { id } }").await;
    assert_eq!(ids(&response, "data.trashedPosts"), ["2"]);
    let response = app.graphql("{ trashedPosts(trashed: WITH) { id } }").await;
    assert_eq!(ids(&response, "data.trashedPosts"), ["1", "2", "3", "4"]);
    let response = app.graphql("{ unscopedPosts(all: true) { id } }").await;
    assert_eq!(ids(&response, "data.unscopedPosts"), ["1", "2", "3", "4"]);
    let response = app.graphql("{ unscopedPosts { id } }").await;
    assert_eq!(ids(&response, "data.unscopedPosts"), ["1", "3", "4"]);

    // Relations hide trashed rows too.
    app.graphql("{ user(id: 1) { posts { id } postsCount } }")
        .await
        .assert_json_path("data.user", json!({ "posts": [{ "id": "1" }], "postsCount": 1 }));

    app.graphql("mutation { restorePost(id: 2) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.restorePost.id", "2");
    let response = app.graphql("{ trashedPosts { id } }").await;
    assert_eq!(ids(&response, "data.trashedPosts"), ["1", "2", "3", "4"]);

    app.graphql("mutation { forceDeletePost(id: 4) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.forceDeletePost.id", "4");
    app.assert_database_count("posts", 3).await;
}

#[laravel::test]
async fn global_scopes_and_without_global_scopes() {
    let app = common::app().await;

    let response = app.graphql("{ tagsAll { name } }").await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.tagsAll", json!([{ "name": "rust" }, { "name": "graphql" }]));
    app.graphql("{ tagsAll(all: true) { name } }").await.assert_json_path(
        "data.tagsAll",
        json!([{ "name": "rust" }, { "name": "graphql" }, { "name": "hidden" }]),
    );
}

#[laravel::test]
async fn has_many_through_and_has_one_through() {
    let app = common::app().await;

    app.graphql("{ countries { name users { id } posts { id } latestPost { id } postsCount } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.countries.0",
            json!({
                "name": "Turkey",
                "users": [{ "id": "1" }, { "id": "2" }],
                "posts": [{ "id": "1" }, { "id": "2" }, { "id": "3" }, { "id": "4" }],
                "latestPost": { "id": "1" },
                "postsCount": 4
            }),
        );
}

#[laravel::test]
async fn polymorphic_relations() {
    let app = common::app().await;

    app.graphql(
        "{ comments {
            body
            commentable {
                __typename
                ... on Post { title }
                ... on User { name }
            }
        } }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.comments",
        json!([
            { "body": "Nice post", "commentable": { "__typename": "Post", "title": "Rust tips" } },
            { "body": "Hello user", "commentable": { "__typename": "User", "name": "Abigail" } }
        ]),
    );

    app.graphql("{ postsByKey(ids: [1, 3]) { id comments { body } image { url } tags { name } commentsCount } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.postsByKey",
            json!([
                { "id": "1", "comments": [{ "body": "Nice post" }], "image": { "url": "cover.png" }, "tags": [{ "name": "rust" }], "commentsCount": 1 },
                { "id": "3", "comments": [], "image": null, "tags": [{ "name": "rust" }, { "name": "graphql" }], "commentsCount": 0 }
            ]),
        );

    app.graphql("{ tagsAll { name posts { id } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.tagsAll",
            json!([
                { "name": "rust", "posts": [{ "id": "1" }, { "id": "3" }] },
                { "name": "graphql", "posts": [{ "id": "3" }] }
            ]),
        );
}

#[laravel::test]
async fn with_with_count_and_lazy_load() {
    let app = common::app().await;

    app.graphql("{ user(id: 1) { postTitles postsTotal } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.user",
            json!({ "postTitles": "Rust tips, Laravel news", "postsTotal": 2 }),
        );

    app.graphql("{ lazyUsers { id posts { id } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.lazyUsers",
            json!([
                { "id": "1", "posts": [{ "id": "1" }, { "id": "2" }] },
                { "id": "2", "posts": [{ "id": "3" }, { "id": "4" }] },
                { "id": "3", "posts": [] }
            ]),
        );
}

#[laravel::test]
async fn where_conditions_and_where_has_conditions() {
    let app = common::app().await;

    let response = app
        .graphql(r#"{ usersWhere(where: { OR: [{ column: NAME, value: "Taylor" }, { column: ID, operator: GT, value: 2 }] }) { id } }"#)
        .await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.usersWhere"), ["1", "3"]);

    let response = app
        .graphql(r#"{ usersWhere(where: { AND: [{ column: ID, operator: IN, value: [1, 2, 3] }, { column: NAME, operator: LIKE, value: "%i%" }] }) { id } }"#)
        .await;
    assert_eq!(ids(&response, "data.usersWhere"), ["2", "3"]);

    // HAS with a minimum amount and a nested condition on the related table.
    let response = app
        .graphql(r#"{ usersAnyWhere(where: { HAS: { relation: "posts", amount: 2, condition: { column: "votes", operator: GTE, value: 1 } } }) { id } }"#)
        .await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.usersAnyWhere"), ["1", "2"]);

    // A count that zero satisfies finds users without posts.
    let response = app
        .graphql(r#"{ usersAnyWhere(where: { HAS: { relation: "posts", operator: LT, amount: 1 } }) { id } }"#)
        .await;
    assert_eq!(ids(&response, "data.usersAnyWhere"), ["3"]);

    let response = app
        .graphql("{ usersHaving(hasPost: { column: VOTES, operator: GTE, value: 20 }) { id } }")
        .await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.usersHaving"), ["2"]);

    app.graphql("{ usersWhere(where: { column: NAME }) { id } }")
        .await
        .assert_graphql_error_message("Did not receive a value to match the WhereConditions for column name.");
}

// Partial contract port of nuwave/lighthouse 66fcd2d85abd64891ffed227ab884c2ce174ed7f,
// WhereHasConditionsDirectiveTest::testWithoutRelationName; adds nonmatching parent fixtures.
#[laravel::test]
async fn where_has_conditions_infers_relation_from_has_argument() {
    let lighthouse = common::lighthouse().schema_sdl(
        r#"
        type Query {
            posts(hasCompany: _ @whereHasConditions(columns: ["name"])): [Post!]! @all @orderBy(column: "id")
        }
        type Post {
            id: ID!
            company: Company! @belongsTo(foreignKey: "user_id")
        }
        type Company @model(table: "users") { id: ID! name: String! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql(r#"{ posts(hasCompany: { column: NAME, value: "Taylor" }) { id } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{ "id": "1" }, { "id": "2" }]));
}

async fn where_has_naming_app(arguments: &str) -> Application {
    let lighthouse = common::lighthouse().schema_sdl(format!(
        r#"
        type Query {{ posts({arguments}): [Post!]! @all @orderBy(column: "id") }}
        type Post {{
            id: ID!
            company: Company! @belongsTo(foreignKey: "user_id")
            otherCompany: Company @belongsTo(foreignKey: "id")
            companyDetails: Company! @belongsTo(foreignKey: "user_id")
            hasCompany: Company @belongsTo(foreignKey: "id")
            cOMPANY: Company @belongsTo(foreignKey: "id")
            _Company: Company! @belongsTo(foreignKey: "user_id")
        }}
        type Company @model(table: "users") {{ id: ID! name: String! }}
        "#,
    ));
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    common::app_from(common::configure_with(provider)).await
}

#[laravel::test]
async fn where_has_conditions_explicit_relation_overrides_inference() {
    let app = where_has_naming_app(
        r#"
        hasCompany: _ @whereHasConditions(columns: ["name"])
        byCompany: _ @whereHasConditions(relation: "company", columns: ["name"])
        hasCompanyDetails: _ @whereHasConditions(relation: "otherCompany", columns: ["name"])
        verbatim: _ @whereHasConditions(relation: "hasCompany", columns: ["name"])
        "#,
    )
    .await;

    app.graphql(
        r#"{
            inferred: posts(hasCompany: { column: NAME, value: "Taylor" }) { id }
            explicit: posts(byCompany: { column: NAME, value: "Taylor" }) { id }
            overridden: posts(hasCompanyDetails: { column: NAME, value: "Taylor" }) { id }
            literal: posts(verbatim: { column: NAME, value: "Taylor" }) { id }
        }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({
            "inferred": [{ "id": "1" }, { "id": "2" }],
            "explicit": [{ "id": "1" }, { "id": "2" }],
            "overridden": [{ "id": "1" }],
            "literal": [{ "id": "1" }]
        }),
    );
}

#[laravel::test]
async fn where_has_conditions_uses_php_literal_after_and_ascii_first_case() {
    let app = where_has_naming_app(
        r#"
        Company: _ @whereHasConditions(columns: ["name"])
        beforehasCompany: _ @whereHasConditions(columns: ["name"])
        hasCompanyDetails: _ @whereHasConditions(columns: ["name"])
        hashasCompany: _ @whereHasConditions(columns: ["name"])
        HasCompany: _ @whereHasConditions(columns: ["name"])
        hasCOMPANY: _ @whereHasConditions(columns: ["name"])
        has_Company: _ @whereHasConditions(columns: ["name"])
        "#,
    )
    .await;

    for (argument, expected) in [
        ("Company", &["1", "2"][..]),
        ("beforehasCompany", &["1", "2"][..]),
        ("hasCompanyDetails", &["1", "2"][..]),
        ("hashasCompany", &["1"][..]),
        ("HasCompany", &["1"][..]),
        ("hasCOMPANY", &["1"][..]),
        ("has_Company", &["1", "2"][..]),
    ] {
        let response = app
            .graphql(&format!(
                r#"{{ posts({argument}: {{ column: NAME, value: "Taylor" }}) {{ id }} }}"#
            ))
            .await;
        response.assert_graphql_ok();
        assert_eq!(ids(&response, "data.posts"), expected, "argument {argument}");
    }
}

#[laravel::test]
async fn where_has_conditions_preserves_null_empty_and_missing_relations() {
    let app = where_has_naming_app(
        r#"
        hasCompany: _ @whereHasConditions(relation: null, columns: ["name"])
        empty: _ @whereHasConditions(relation: "", columns: ["name"])
        has: _ @whereHasConditions(columns: ["name"])
        hasMissingCompany: _ @whereHasConditions(columns: ["name"])
        explicitMissing: _ @whereHasConditions(relation: "missingCompany", columns: ["name"])
        "#,
    )
    .await;

    app.graphql(r#"{ posts(hasCompany: { column: NAME, value: "Taylor" }) { id } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{ "id": "1" }, { "id": "2" }]));
    for query in [
        "{ posts { id } }",
        "{ posts(hasCompany: null, empty: null, has: null, hasMissingCompany: null, explicitMissing: null) { id } }",
    ] {
        let response = app.graphql(query).await;
        response.assert_graphql_ok();
        assert_eq!(ids(&response, "data.posts"), ["1", "2", "3", "4"]);
    }
    for (argument, relation) in [
        ("empty", ""),
        ("has", ""),
        ("hasMissingCompany", "missingCompany"),
        ("explicitMissing", "missingCompany"),
    ] {
        app.graphql(&format!(
            r#"{{ posts({argument}: {{ column: NAME, value: "Taylor" }}) {{ id }} }}"#
        ))
        .await
        .assert_graphql_error_message(&format!("The relation {relation} does not exist on Post."));
    }
}

#[laravel::test]
async fn where_conditions_handler_preserves_scopes_order_and_filtered_pagination() {
    use laravel::db::{self, values};
    use laravel_lighthouse::query::{Condition, Operator};
    use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};

    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"
            type User { id: ID! }
            type Query {
                users(exclude: ID @neq(key: "id"),
                    where: _ @whereConditions(columns: ["name"], handler: "Contains")): [User!]!
                    @paginate(defaultCount: 2, scopes: ["eligible"])
                    @where(key: "id", operator: "!=", value: 5)
                    @orderBy(column: "id", direction: DESC)
            }
            "#,
        )
        .scope("User", "eligible", |query, _| {
            query.filter(Condition::compare("id", Operator::Gt, 2));
        })
        .global_scope("User", "hideFourth", |query| {
            query.filter(Condition::compare("id", Operator::Ne, 4));
        })
        .builder_method("Contains", |query, conditions| {
            let column = conditions["column"].as_str().unwrap();
            let value = conditions["value"].as_str().unwrap();
            query.filter(Condition::compare(column, Operator::Like, format!("%{value}%")));
            query.order_by("id", false);
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("users")
            .insert([
                values! { name: "Abigail", email: "four@example.com", password: "x" },
                values! { name: "Abigail", email: "five@example.com", password: "x" },
                values! { name: "Abigail", email: "six@example.com", password: "x" },
                values! { name: "Abigail", email: "seven@example.com", password: "x" },
                values! { name: "Abigail", email: "eight@example.com", password: "x" },
                values! { name: "Abigail", email: "nine@example.com", password: "x" },
            ])
            .await
    })
    .await
    .unwrap();

    for (page, expected_rows) in [(1, json!([{ "id": "8" }, { "id": "7" }])), (2, json!([{ "id": "6" }]))] {
        app.graphql(&format!(
            r#"{{ users(exclude: 9, where: {{ column: NAME, value: "Abi" }}, page: {page}) {{
                paginatorInfo {{ total lastPage }} data {{ id }}
            }} }}"#,
        ))
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.users",
            json!({
                "paginatorInfo": { "total": 3, "lastPage": 2 },
                "data": expected_rows
            }),
        );
    }
}

#[laravel::test]
async fn nested_belongs_to_morph_to_many_and_morph_many_creates() {
    let app = common::app().await;

    app.graphql(
        r#"mutation { createPostNested(input: {
            title: "Nested"
            author: { connect: 2 }
            tags: { connect: [2], create: [{ name: "fresh" }] }
            comments: { create: [{ body: "First!" }] }
        }) { id author { name } tags { name } comments { body } } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.createPostNested",
        json!({
            "id": "5",
            "author": { "name": "Abigail" },
            "tags": [{ "name": "graphql" }, { "name": "fresh" }],
            "comments": [{ "body": "First!" }]
        }),
    );

    app.graphql(
        r#"mutation { createPostNested(input: {
            title: "With new author"
            author: { create: { name: "Nina", email: "nina@example.com", password: "secret" } }
        }) { author { name } } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.createPostNested.author.name", "Nina");

    // A failing nested operation rolls the whole mutation back.
    app.graphql(r#"mutation { createPostNested(input: { title: "Orphan", author: { connect: 99 } }) { id } }"#)
        .await
        .assert_graphql_error_message("No query results for model [User] 99");
    app.assert_database_missing("posts", json!({ "title": "Orphan" })).await;

    app.graphql(r#"mutation { commentOnPost(body: "Morphed", commentable: { connect: { type: "Post", id: 3 } }) { commentable { ... on Post { id } } } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.commentOnPost.commentable.id", "3");
}

#[laravel::test]
async fn nested_has_many_and_belongs_to_many_updates() {
    let app = common::app().await;

    app.graphql(
        r#"mutation { updateUserNested(id: 3,
            posts: { create: [{ title: "Admin post" }], connect: [4] }
            roles: { connect: [1], create: [{ name: "admin" }] }
        ) { posts { title } roles { name } } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.updateUserNested",
        json!({
            "posts": [{ "title": "  Spaced  " }, { "title": "Admin post" }],
            "roles": [{ "name": "editor" }, { "name": "admin" }]
        }),
    );

    app.graphql(
        r#"mutation { updateUserNested(id: 3,
            posts: { update: [{ id: 4, title: "Renamed" }] }
            roles: { sync: [2] }
        ) { posts { title } roles { name } } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.updateUserNested",
        json!({ "posts": [{ "title": "Renamed" }, { "title": "Admin post" }], "roles": [{ "name": "author" }] }),
    );

    app.graphql("mutation { updateUserNested(id: 3, posts: { delete: [4] }, roles: { disconnect: [2] }) { posts { id } roles { id } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.updateUserNested", json!({ "posts": [{ "id": "5" }], "roles": [] }));
}

#[laravel::test]
async fn nest_groups_arg_resolvers() {
    let app = common::app().await;

    app.graphql(
        r#"mutation { createUserWithNest(name: "Nest", email: "nest@example.com", password: "x",
            ops: { newPosts: [{ title: "One" }, { title: "Two" }] }) { name posts { title } } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.createUserWithNest",
        json!({ "name": "Nest", "posts": [{ "title": "One" }, { "title": "Two" }] }),
    );
}

#[laravel::test]
async fn relay_nodes_and_global_ids() {
    let app = common::app().await;

    let response = app.graphql("{ countries { id } }").await;
    let id = response.json()["data"]["countries"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // base64("Country:1")
    assert_eq!(id, "Q291bnRyeTox");

    app.graphql_with(
        "query ($id: ID!) { node(id: $id) { id ... on Country { name } } }",
        json!({ "id": id }),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.node.name", "Turkey");

    app.graphql_with(
        "query ($id: ID!) { countryByGlobalId(id: $id) { name } }",
        json!({ "id": id }),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.countryByGlobalId.name", "Turkey");
}

#[laravel::test]
async fn interfaces_and_unions_with_type_resolvers() {
    let app = common::app().await;

    app.graphql("{ named { __typename name } searchAll { __typename ... on Post { title } ... on User { email } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data",
            json!({
                "named": [{ "__typename": "Country", "name": "Turkey" }, { "__typename": "Tag", "name": "rust" }],
                "searchAll": [{ "__typename": "Post", "title": "Found post" }, { "__typename": "User", "email": "f@example.com" }]
            }),
        );
}

#[laravel::test]
async fn events_builders_namespaces_and_validators() {
    let app = common::app().await;

    app.graphql(r#"mutation { createPostEvent(title: "Evented", user_id: 1) { id } }"#)
        .await
        .assert_graphql_ok();
    let seen = common::EVENTS.lock().map(|events| events.clone()).unwrap_or_default();
    assert!(seen.iter().any(|post| post["title"] == "Evented"), "{seen:?}");

    let response = app.graphql("{ postsBuilt(min: 5) { id } }").await;
    response.assert_graphql_ok();
    assert_eq!(ids(&response, "data.postsBuilt"), ["1", "2", "3"]);

    app.graphql("{ admin { userCount countries { name } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.admin",
            json!({ "userCount": 3, "countries": [{ "name": "Turkey" }] }),
        );

    app.graphql(r#"{ validated(input: { email: "nope" }) }"#)
        .await
        .assert_graphql_validation_keys(&["input.email"]);
    app.graphql(r#"{ validated(input: { email: "ok@example.com" }) }"#)
        .await
        .assert_graphql_ok();
    app.graphql("{ validatedField }")
        .await
        .assert_graphql_validation_keys(&["email"]);

    // @rules checks each item; @rulesForArray checks the list.
    app.graphql(r#"{ checkTags(tags: ["ab", "abcd", "abcde"]) }"#)
        .await
        .assert_graphql_validation_keys(&["tags", "tags.0"]);
    app.graphql(r#"{ checkTags(tags: ["abc", "abcd"]) }"#)
        .await
        .assert_graphql_ok();
}

#[laravel::test]
async fn complexity_functions_count_toward_the_limit() {
    let app = common::app_from(common::configure().with_env("LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY", "9")).await;

    app.graphql("{ expensive }")
        .await
        .assert_graphql_error_message("Max query complexity should be 9 but got 10.");
    app.graphql("{ hello(name: \"x\") }").await.assert_graphql_ok();
}

#[laravel::test]
async fn cache_and_clear_cache() {
    let app = common::app().await;
    let before = common::COUNTER.load(std::sync::atomic::Ordering::SeqCst);

    let first = app.graphql(r#"{ counter(name: "a") }"#).await.json()["data"]["counter"].clone();
    let second = app.graphql(r#"{ counter(name: "a") }"#).await.json()["data"]["counter"].clone();
    assert_eq!(first, second, "the second call should come from the cache");
    assert_eq!(common::COUNTER.load(std::sync::atomic::Ordering::SeqCst), before + 1);

    app.graphql("mutation { bumpCache }").await.assert_graphql_ok();
    let third = app.graphql(r#"{ counter(name: "a") }"#).await.json()["data"]["counter"].clone();
    assert_ne!(first, third, "@clearCache retires the cached value");

    app.graphql("{ user(id: 1) { cachedShout } }")
        .await
        .assert_json_path("data.user.cachedShout", "TAYLOR");
    app.graphql(r#"mutation { renameUser(id: 1, name: "Tay") { id } }"#)
        .await
        .assert_graphql_ok();
    app.graphql("{ user(id: 1) { cachedShout } }")
        .await
        .assert_json_path("data.user.cachedShout", "TAY");
}

#[laravel::test]
async fn cache_control_headers() {
    let app = common::app().await;

    let response = app.graphql("{ publicPosts { id title } }").await;
    assert_eq!(response.header("cache-control"), Some("max-age=60, public"));

    let user = common::user(&app, 1).await;
    let response = app.graphql("{ privateMe { id } }").acting_as(&user).await;
    assert_eq!(response.header("cache-control"), Some("max-age=30, private"));

    let response = app.graphql("{ user(id: 1) { id } }").await;
    assert_eq!(response.header("cache-control"), Some("no-cache, private"));
}

#[laravel::test]
async fn uploads_through_multipart_requests() {
    let app = common::app().await;
    let disk = app
        .scope(async || storage::fake("local"))
        .await
        .expect("the local disk should be faked");

    let response = app
        .post("/graphql")
        .attach("0", Attachment::from_data(b"avatar bytes".to_vec(), "avatar.txt"))
        .form([
            (
                "operations",
                r#"{ "query": "mutation ($file: Upload!) { uploadAvatar(file: $file) }", "variables": { "file": null } }"#,
            ),
            ("map", r#"{ "0": ["variables.file"] }"#),
        ])
        .await;
    response.assert_ok().assert_graphql_ok();

    let path = response.json()["data"]["uploadAvatar"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(path.starts_with("avatars/"), "{path}");
    app.scope(async || {
        disk.assert_exists(&path).await;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
}

#[laravel::test]
async fn cache_keys_choose_the_identifying_field() {
    let app = common::app().await;

    app.graphql("{ countries { cachedUserCount } }")
        .await
        .assert_json_path("data.countries.0.cachedUserCount", 2);

    app.scope(async || {
        laravel::db::table("users")
            .insert(laravel::db::values! { name: "Late", email: "late@example.com", password: "x", country_id: 1 })
            .await
    })
    .await
    .unwrap();

    app.graphql("{ countries { cachedUserCount } }")
        .await
        .assert_json_path("data.countries.0.cachedUserCount", 2);

    // The cache key of a Country is its name (`@cacheKey`), so clearing by name retires it.
    app.graphql(r#"mutation { touchCountry(name: "Turkey") }"#)
        .await
        .assert_graphql_ok();
    app.graphql("{ countries { cachedUserCount } }")
        .await
        .assert_json_path("data.countries.0.cachedUserCount", 3);
}

#[laravel::test]
async fn where_auth_limits_rows_to_the_signed_in_user() {
    let app = common::app().await;

    let response = app.graphql("{ myPosts { id } }").await;
    response.assert_graphql_ok();
    assert!(ids(&response, "data.myPosts").is_empty());

    let abigail = common::user(&app, 2).await;
    let response = app.graphql("{ myPosts { id } }").acting_as(&abigail).await;
    assert_eq!(ids(&response, "data.myPosts"), ["3", "4"]);
}

#[laravel::test]
async fn registered_where_operator_preserves_nested_related_and_paginated_constraints() {
    use laravel::db::{self, values};
    use laravel_lighthouse::query::{Condition, Operator};
    use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_calls = std::sync::Arc::clone(&calls);
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"
        type Query {
            posts(where: _ @whereConditions(columns: ["votes", "published"])): [Post!]!
                @paginate(defaultCount: 1, scopes: ["published"]) @where(key: "user_id", value: 1)
                @orderBy(column: "id", direction: DESC)
            users(where: _ @whereConditions): [User!]! @all @orderBy(column: "id")
            usersHaving(hasPosts: _ @whereHasConditions(relation: "posts", columns: ["votes", "published"])): [User!]!
                @paginate(defaultCount: 10) @orderBy(column: "id")
        }
        type User { id: ID! posts: [Post!]! @hasMany }
        type Post { id: ID! }
    "#,
        )
        .where_operator("DOUBLE_GT", move |column, value| {
            callback_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let value = value
                .and_then(serde_json::Value::as_i64)
                .and_then(|value| value.checked_mul(2))
                .ok_or_else(|| laravel_lighthouse::Error::client("DOUBLE_GT requires an integer."))?;
            Ok(Condition::compare(column, Operator::Gt, value))
        })
        .scope("Post", "published", |query, _| {
            query.where_eq("published", true);
        })
        .global_scope("Post", "visible", |query| {
            query.filter(Condition::compare("id", Operator::Ne, 3));
            query.filter(Condition::compare("id", Operator::Ne, 6));
            query.filter(Condition::compare("id", Operator::Ne, 10));
        });
    let app = common::app_from(common::configure_with(
        LighthouseServiceProvider::new(lighthouse)
            .model::<common::User>()
            .model::<common::Post>(),
    ))
    .await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id: 1, title: "Twelve", votes: 12, published: true },
                values! { user_id: 1, title: "Hidden fourteen", votes: 14, published: true },
                values! { user_id: 1, title: "Sixteen", votes: 16, published: true },
                values! { user_id: 1, title: "Unpublished alternative", votes: 999, published: false },
                values! { user_id: 2, title: "Other parent alternative", votes: 12, published: true },
                values! { user_id: 3, title: "Only hidden match", votes: 12, published: true },
            ])
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    app.graphql(
        r#"{
        posts(first: 1, page: 2, where: {AND: [
            {column: VOTES, operator: DOUBLE_GT, value: 5},
            {OR: [{column: VOTES, value: 5}, {column: VOTES, value: 12},
                {column: VOTES, value: 16}, {column: VOTES, value: 999}]}
        ]}) {data {id} paginatorInfo {total count currentPage}}
        users(where: {HAS: {relation: "posts", condition: {AND: [
            {column: "votes", operator: DOUBLE_GT, value: 5}, {column: "published", value: true}
        ]}}}) {id}
        usersHaving(hasPosts: {AND: [
            {column: VOTES, operator: DOUBLE_GT, value: 5}, {column: PUBLISHED, value: true}
        ]}) {data {id} paginatorInfo {total count}}
    }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({
            "posts": {"data":[{"id":"5"}],"paginatorInfo":{"total":2,"count":1,"currentPage":2}},
            "users":[{"id":"1"},{"id":"2"}],
            "usersHaving":{"data":[{"id":"1"},{"id":"2"}],"paginatorInfo":{"total":2,"count":2}}
        }),
    );
    for (query, message) in [
        (
            "{users(where: {HAS: {relation: \"posts\", operator: DOUBLE_GT, amount: 1}}) {id}}",
            "The operator DOUBLE_GT is not supported.",
        ),
        (
            "{posts(where: {column: VOTES, operator: DOUBLE_GT, value: \"bad\"}) {data {id}}}",
            "DOUBLE_GT requires an integer.",
        ),
    ] {
        let before = calls.load(std::sync::atomic::Ordering::SeqCst);
        let response = app.graphql(query).await;
        response.assert_graphql_error_message(message);
        assert!(response.json()["data"].is_null(), "{}", response.json());
        if query.contains("amount: 1") {
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), before);
        }
    }
}
