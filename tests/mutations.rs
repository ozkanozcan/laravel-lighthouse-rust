//! Mutation directives: @create, @createMany, @update, @updateMany, @upsert, @delete with @spread, @rename, @hash,
//! @drop, @inject and @rules, all in transactions.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::db::{self, col};
use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
use serde_json::Value;

async fn password_of(app: &Application, email: &str) -> String {
    app.scope(async || {
        Ok::<_, laravel::Error>(
            db::table("users")
                .filter(col("email").eq(email))
                .value::<String>("password")
                .await?
                .unwrap_or_default(),
        )
    })
    .await
    .unwrap()
}

#[laravel::test]
async fn create_spreads_input_hashes_passwords_and_sets_timestamps() {
    let app = common::app().await;

    let response = app
        .graphql(
            r#"mutation { createUser(input: { name: "  Jess  ", email: "jess@example.com", password: "secret" }) {
                id name email created_at
            } }"#,
        )
        .await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.createUser.id", "4")
        .assert_json_path("data.createUser.name", "Jess");
    assert!(response.json()["data"]["createUser"]["created_at"].is_string());

    let hash = password_of(&app, "jess@example.com").await;
    assert!(hash.starts_with("$2"), "the password should be hashed, got {hash}");

    app.assert_database_has("users", json!({ "email": "jess@example.com", "name": "Jess" }))
        .await;
}

#[laravel::test]
async fn validation_errors_use_paths_attributes_and_custom_messages() {
    let app = common::app().await;

    let response = app
        .graphql(
            r#"mutation { createUser(input: { name: "A name that is far too long", email: "nope", password: "x" }) { id } }"#,
        )
        .await;
    response
        .assert_ok()
        .assert_graphql_error_message("Validation failed for the field [createUser].")
        .assert_graphql_validation_keys(&["input.name", "input.email"])
        .assert_graphql_validation_error("input.email", "Give us a real email.");

    let name_message = response.json()["errors"][0]["extensions"]["validation"]["input.name"][0]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(name_message.contains("full name"), "{name_message}");
    assert_eq!(response.json()["data"]["createUser"], Value::Null);

    app.assert_database_missing("users", json!({ "email": "nope" })).await;
}

#[laravel::test]
async fn create_many_update_many_and_rename() {
    let app = common::app().await;

    app.graphql(
        r#"mutation { createUsers(inputs: [
            { name: "One", email: "one@example.com", password: "a" },
            { name: "Two", email: "two@example.com", password: "b" }
        ]) { id name } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.createUsers",
        json!([{ "id": "4", "name": "One" }, { "id": "5", "name": "Two" }]),
    );

    app.graphql(r#"mutation { updateUser(id: 1, displayName: "Otwell") { id name } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.updateUser", json!({ "id": "1", "name": "Otwell" }));

    app.graphql(r#"mutation { updateUser(id: 42, displayName: "Nobody") { id } }"#)
        .await
        .assert_graphql_error_message("No query results for model [User] 42");

    app.graphql(r#"mutation { updateUsers(inputs: [{ id: 2, name: "Abby" }, { id: 3, name: "Root" }]) { name } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.updateUsers", json!([{ "name": "Abby" }, { "name": "Root" }]));
}

#[laravel::test]
async fn failed_batches_roll_back() {
    let app = common::app().await;

    // The second row reuses a unique email, so the whole mutation rolls back.
    app.graphql(
        r#"mutation { createUsers(inputs: [
            { name: "Kept", email: "kept@example.com", password: "a" },
            { name: "Dup", email: "taylor@example.com", password: "b" }
        ]) { id } }"#,
    )
    .await
    .assert_graphql_error_message("Internal server error");

    app.assert_database_missing("users", json!({ "email": "kept@example.com" }))
        .await;
}

#[laravel::test]
async fn upsert_by_key_and_by_identifying_columns() {
    let app = common::app().await;

    app.graphql(
        r#"mutation { upsertUser(id: 2, name: "Abigail O", email: "abigail@example.com", password: "p") { id name } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.upsertUser", json!({ "id": "2", "name": "Abigail O" }));

    app.graphql(r#"mutation { upsertUser(name: "New", email: "new@example.com", password: "p") { id } }"#)
        .await
        .assert_json_path("data.upsertUser.id", "4");

    app.graphql(
        r#"mutation { upsertByEmail(name: "Admin 2", email: "admin@example.com", password: "p") { id name } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.upsertByEmail", json!({ "id": "3", "name": "Admin 2" }));
}

async fn post_upsert_app() -> Application {
    let schema = Lighthouse::new().schema_sdl(
        r#"
        type Query { posts: [Post!]! @all }
        type User { id: ID!, posts: [Post!]! @hasMany }
        type Post { id: ID!, title: String!, votes: Int!, user: User! @belongsTo }
        input UserLink { connect: ID! }
        input PostInput { id: ID, user_id: ID, title: String!, text: String @rename(attribute: "body"), votes: Int! }
        type Mutation {
            save(input: PostInput! @spread): Post! @upsert(identifyingColumns: ["title", "body"])
            batch(inputs: [PostInput!]!): [Post!]! @upsertMany(identifyingColumns: ["title", "body"])
            edit(id: ID!, name: String!, posts: [PostInput!]! @upsert(identifyingColumns: ["title", "body"])): User! @update
            editByUser(id: ID!, posts: [PostInput!]! @upsert(identifyingColumns: ["user_id", "title"])): User! @update
            saveByUser(user_id: ID, title: String!, votes: Int!, user: UserLink!): Post! @upsert(identifyingColumns: ["user_id", "title"])
        }
        "#,
    );
    common::app_from(common::configure_with(LighthouseServiceProvider::new(schema))).await
}

#[laravel::test]
async fn upsert_requires_every_configured_column_after_argument_preparation() {
    let app = post_upsert_app().await;

    for mutation in [
        r#"mutation { save(input: {user_id: 1, title: "Draft", votes: 1}) { id } }"#,
        r#"mutation { save(input: {id: 1, user_id: 1, title: "Draft", text: null, votes: 1}) { id } }"#,
        r#"mutation { saveByUser(user: {connect: 1}, title: "Rust tips", votes: 42) { id } }"#,
        r#"mutation { batch(inputs: [
            {user_id: 1, title: "Rust tips", text: "Borrow wisely", votes: 42}
            {user_id: 1, title: "Draft", votes: 1}
        ]) { id } }"#,
        r#"mutation { edit(id: 1, name: "Changed", posts: [
            {title: "Rust tips", text: "Borrow wisely", votes: 42}
            {title: "Draft", text: null, votes: 1}
        ]) { id } }"#,
    ] {
        app.graphql(mutation).await.assert_graphql_error_message(
            "All configured identifying columns must be present and non-null for upsert.",
        );
        app.assert_database_count("posts", 4).await;
        app.assert_database_has("posts", json!({"id": 1, "votes": 10})).await;
        app.assert_database_has("users", json!({"id": 1, "name": "Taylor"}))
            .await;
    }

    app.graphql(
        r#"mutation { save(input: {user_id: 1, title: "Rust tips", text: "Borrow wisely", votes: 0}) { id votes } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.save", json!({"id": "1", "votes": 0}));
}

#[laravel::test]
async fn relation_links_cannot_change_an_explicit_upsert_key() {
    let app = post_upsert_app().await;
    for mutation in [
        r#"mutation { editByUser(id: 1, posts: [{user_id: 2, title: "Rust tips", votes: 42}]) { id } }"#,
        r#"mutation { saveByUser(user_id: 2, user: {connect: 1}, title: "Rust tips", votes: 42) { id } }"#,
    ] {
        app.graphql(mutation)
            .await
            .assert_graphql_error_message("The relation conflicts with upsert identifying column user_id.");
        app.assert_database_count("posts", 4).await;
        app.assert_database_has("posts", json!({"id": 1, "user_id": 1, "votes": 10}))
            .await;
    }

    app.graphql(r#"mutation { editByUser(id: 1, posts: [{user_id: 1, title: "Rust tips", votes: 42}]) { id } }"#)
        .await
        .assert_graphql_ok();
    app.assert_database_has("posts", json!({"id": 1, "user_id": 1, "votes": 42}))
        .await;
}

#[laravel::test]
async fn nested_upsert_takes_identifying_parent_key_from_the_parent() {
    let app = post_upsert_app().await;

    app.graphql(r#"mutation { editByUser(id: 1, posts: [{ title: "Rust tips", votes: 42 }]) { id } }"#)
        .await
        .assert_graphql_ok();
    app.graphql(r#"mutation { editByUser(id: 2, posts: [{ title: "Rust tips", votes: 7 }]) { id } }"#)
        .await
        .assert_graphql_ok();

    app.assert_database_count("posts", 5).await;
    app.assert_database_has(
        "posts",
        json!({ "id": 1, "user_id": 1, "title": "Rust tips", "votes": 42 }),
    )
    .await;
    app.assert_database_has(
        "posts",
        json!({ "id": 5, "user_id": 2, "title": "Rust tips", "votes": 7 }),
    )
    .await;
}

async fn parent_upsert_app() -> Application {
    let schema = Lighthouse::new().schema_sdl(
        r#"
        type Query { users: [User!]! @all }
        type Mutation { editUser(input: UserInput! @spread): User! @update }
        input UserInput {
            id: ID!
            posts: [PostInput!] @upsert(identifyingColumns: ["title"])
            comments: [CommentInput!] @upsert(identifyingColumns: ["body"])
        }
        input PostInput { id: ID, title: String!, body: String! }
        input CommentInput { body: String! }
        type User {
            id: ID!
            posts: [Post!]! @hasMany
            comments: [Comment!]! @morphMany(morphName: "commentable")
        }
        type Post { id: ID! }
        type Comment { id: ID! }
        "#,
    );
    common::app_from(common::configure_with(LighthouseServiceProvider::new(schema))).await
}

#[laravel::test]
async fn nested_upsert_only_matches_the_parents_rows() {
    let app = parent_upsert_app().await;

    app.graphql(r#"mutation { editUser(input: { id: 2, posts: [{ title: "Rust tips", body: "Hijacked" }] }) { id } }"#)
        .await
        .assert_graphql_ok();
    app.assert_database_count("posts", 5).await;
    app.assert_database_has(
        "posts",
        json!({ "id": 1, "user_id": 1, "title": "Rust tips", "body": "Borrow wisely" }),
    )
    .await;
    app.assert_database_has(
        "posts",
        json!({ "id": 5, "user_id": 2, "title": "Rust tips", "body": "Hijacked" }),
    )
    .await;

    app.graphql(r#"mutation { editUser(input: { id: 1, posts: [{ title: "Rust tips", body: "Updated" }] }) { id } }"#)
        .await
        .assert_graphql_ok();
    app.assert_database_count("posts", 5).await;
    app.assert_database_has("posts", json!({ "id": 1, "user_id": 1, "body": "Updated" }))
        .await;
    app.assert_database_has("posts", json!({ "id": 5, "user_id": 2, "body": "Hijacked" }))
        .await;
}

#[laravel::test]
async fn nested_upsert_rejects_another_parents_primary_key() {
    let app = parent_upsert_app().await;

    app.graphql(
        r#"mutation { editUser(input: { id: 2, posts: [{ id: 1, title: "Taken", body: "Hijacked" }] }) { id } }"#,
    )
    .await
    .assert_graphql_error_message("The Post 1 belongs to another parent and cannot be upserted through this relation.");
    app.assert_database_count("posts", 4).await;
    app.assert_database_has(
        "posts",
        json!({ "id": 1, "user_id": 1, "title": "Rust tips", "body": "Borrow wisely" }),
    )
    .await;

    app.graphql(
        r#"mutation { editUser(input: { id: 2, posts: [{ id: 3, title: "Retitled", body: "Own" }] }) { id } }"#,
    )
    .await
    .assert_graphql_ok();
    app.assert_database_count("posts", 4).await;
    app.assert_database_has(
        "posts",
        json!({ "id": 3, "user_id": 2, "title": "Retitled", "body": "Own" }),
    )
    .await;
}

#[laravel::test]
async fn nested_morph_many_upsert_matches_the_morph_type() {
    let app = parent_upsert_app().await;

    // Comment 1 belongs to post 1, which shares its key with user 1.
    app.graphql(r#"mutation { editUser(input: { id: 1, comments: [{ body: "Nice post" }] }) { id } }"#)
        .await
        .assert_graphql_ok();
    app.assert_database_count("comments", 3).await;
    app.assert_database_has(
        "comments",
        json!({ "id": 1, "body": "Nice post", "commentable_id": 1, "commentable_type": "post" }),
    )
    .await;
    app.assert_database_has(
        "comments",
        json!({ "id": 3, "body": "Nice post", "commentable_id": 1, "commentable_type": "user" }),
    )
    .await;
}

#[laravel::test]
async fn delete_by_where_key_and_by_id_list() {
    let app = common::app().await;

    app.graphql("mutation { deleteUser(id: 3) { id name } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.deleteUser", json!({ "id": "3", "name": "Admin" }));
    app.assert_database_missing("users", json!({ "id": 3 })).await;

    app.graphql("mutation { deleteUser(id: 3) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.deleteUser", Value::Null);

    app.graphql("mutation { deletePosts(ids: [1, 2]) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.deletePosts", json!([{ "id": "1" }, { "id": "2" }]));
    // Posts soft delete: the rows stay, and queries no longer see them.
    app.assert_database_count("posts", 4).await;
    app.graphql("{ postsByKey(ids: [1, 2, 3, 4]) { id } }")
        .await
        .assert_json_path("data.postsByKey", json!([{ "id": "3" }, { "id": "4" }]));
}

async fn key_mutations() -> Application {
    let lighthouse = common::lighthouse()
        .gate("never", |_| async { Ok(false) })
        .gate("published", |check| async move {
            Ok(check.subject.is_some_and(|row| row["status"] == "published"))
        })
        .gate("first", |check| async move {
            // Model a vote that changes the first result while the gate is awaiting a decision.
            db::table("posts").filter(col("id").eq(2_i64)).update(db::values! {votes: 99_i64}).await.unwrap();
            Ok(check.subject.is_some_and(|row| row["id"] == 1))
        })
        .schema_sdl(
        r#"
        type Query { posts: [Post!]! @all @orderBy(column: "id") }
        input Filter {
            ids: [ID!] @whereKey
            status: String @eq
            take: Int @limit
            except: [ID!] @notIn(key: "id")
            tags: [String!] @whereJsonContains
        }
        input Selection { ids: [ID!]! @whereKey @rulesForArray(apply: ["max:1"]) }
        input Window { filter: Filter!, take: Int @limit }
        input Options { ids: [ID!] }
        input Visibility { trashed: Trashed = WITHOUT @trashed }
        input Scope { visibility: Visibility = {} @spread }
        input ArchivedScope { visibility: Visibility = {trashed: ONLY} @spread }
        input OptionalVisibility { trashed: Trashed @trashed }
        input KeyVisibility { id: ID, trashed: Trashed = WITHOUT @trashed }
        input DraftVisibility { status: String = "draft" @eq, trashed: Trashed @trashed }
        input DraftScope { visibility: DraftVisibility = {trashed: ONLY} @spread }
        input OptionalScope {
            ids: [ID!] @in(key: "id")
            status: String = "draft" @eq
            visibility: OptionalVisibility @spread
            patch: Patch @update(relation: "user")
        }
        input Patch { id: ID! @whereKey, country_id: Int = 42 }
        input Related { patch: Patch = {id: 1, country_id: 42} @update(relation: "user") }
        input Edit { title: String = "Unexpected title", votes: Int }
        type Mutation {
            archive(
                ids: [ID!] @whereKey, status: String @eq, filter: Filter, note: String,
                where: _ @whereConditions(columns: ["id"]), patch: Patch @update(relation: "user"), related: Related @spread
            ): [Post!] @delete @orderBy(column: "id")
            archiveDrafts(ids: [ID!] @whereKey): [Post!]! @delete @where(key: "status", value: "draft")
            archiveWithTrashedDefault(ids: [ID!] @whereKey, trashed: Trashed = ONLY @trashed): [Post!]! @delete
            validated(filters: [[Selection!]!]!): [Post!] @delete
            limited(window: Window!): [Post!] @delete @orderBy(column: "votes", direction: DESC) @canQuery(ability: "first")
            published(ids: [ID!]! @whereKey, options: Options @spread): [Post!] @delete @canFind(ability: "published", find: "ids")
            restore(ids: [ID!] @whereKey, status: String @eq): [Post!]! @restore
            purge(ids: [ID!] @whereKey, status: String @eq): [Post!]! @forceDelete
            purgeActive(
                ids: [ID!] @whereKey, mode: Trashed @trashed, trashed: Trashed = WITHOUT @trashed,
                unscoped: Boolean @withoutGlobalScopes(names: ["SoftDeletingScope"])
            ): [Post!]! @forceDelete @canFind(ability: "published", find: "ids", findOrFail: false)
            purgeArchived(status: String! @eq, mode: Trashed = ONLY @trashed): [Post!]! @forceDelete
            purgeVisible(ids: [ID!] @whereKey, options: Visibility @spread): [Post!]! @forceDelete
            purgeVisibleByDefault(ids: [ID!] @whereKey, options: Visibility = {} @spread): [Post!]! @forceDelete
            purgeVisibleDrafts(status: String! @eq, options: Visibility = {} @spread): [Post!]! @forceDelete
            purgeScoped(ids: [ID!] @whereKey, scope: Scope @spread): [Post!]! @forceDelete
            purgeArchivedByDefault(ids: [ID!] @whereKey, options: Visibility = {trashed: ONLY} @spread): [Post!]! @forceDelete
            purgeScopedArchive(ids: [ID!] @whereKey, scope: ArchivedScope @spread): [Post!]!
                @forceDelete @canFind(ability: "published", find: "ids", findOrFail: false)
            purgeArchivedDrafts(
                scope: OptionalScope = {ids: [1, 2, 4], visibility: {trashed: ONLY}, patch: {id: 1, country_id: 42}} @spread
            ): [Post!]! @forceDelete
            purgeDraftsInSelection(ids: [ID!]! @in(key: "id"), scope: DraftScope @spread): [Post!]! @forceDelete
            purgeById(
                id: ID, ids: [ID!] @in(key: "id"), take: Int @limit
                except: [ID!] @notIn(key: "id"), tags: [String!] @whereJsonContains
                where: _ @whereConditions(columns: ["id"])
                options: DraftVisibility = {trashed: WITHOUT} @spread
            ): Post @forceDelete
            purgeByDefaultId(options: KeyVisibility = {id: 1, trashed: WITHOUT} @spread): Post @forceDelete
            purgeMyDrafts(id: ID, take: Int @limit, options: DraftVisibility = {trashed: WITHOUT} @spread): [Post!]!
                @forceDelete @whereAuth(relation: "user") @orderBy(column: "id")
            archiveByDefault(ids: [ID!] @whereKey, options: Visibility = {trashed: ONLY} @spread): [Post!]! @delete
            purgeNote(id: ID, mode: Trashed = WITHOUT @trashed @rename(attribute: "visibility")): Note @forceDelete
            purgeNoteWithOptions(id: ID, options: OptionalVisibility = {trashed: WITHOUT} @spread): Note @forceDelete
            guarded(ids: [ID!] @whereKey): [Post!] @delete @where(key: "status", value: "draft")
                @canFind(ability: "never", find: "ids")
            checked(id: ID!, ids: [ID!] @whereKey): [Post!] @delete
                @canFind(ability: "never", find: "id", findOrFail: false)
            guardedRestore(filter: Filter): [Post!] @restore @canQuery(ability: "never")
            guardedPurge(filter: Filter): [Post!] @forceDelete @canQuery(ability: "never")
            purgePublished(filter: Filter): [Post!] @forceDelete @softDeletes
                @canFind(ability: "published", find: "filter.ids", findOrFail: false)
            change(id: ID! @whereKey, input: Edit! @spread): Post! @update
            guardedChange(id: ID! @whereKey, ids: [ID!] @whereKey @drop, title: String!): Post @update @canQuery(ability: "never")
        }
        type Post { id: ID!, user: User! @belongsTo }
        type Note { id: ID! }
        type User { id: ID!, country_id: Int }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .model::<common::User>()
        .auth::<common::User>();
    common::app_from(common::configure_with(provider)).await
}

#[laravel::test]
async fn where_key_rejects_writes_without_an_effective_filter() {
    let app = key_mutations().await;
    for args in [
        r#"note: "1""#,
        "where: {}",
        "where: {AND: [{}]}",
        "where: {OR: [{}, {column: ID, value: 1}]}",
        "filter: {except: []}",
        "filter: {tags: []}",
        "filter: {take: 1}",
    ] {
        let response = app.graphql(&format!("mutation {{ archive({args}) {{ id }} }}")).await;
        response
            .assert_graphql_error_message("Would modify all models, use an argument to filter.")
            .assert_json_path("data", json!({"archive": null}));
        assert_eq!(response.json()["errors"].as_array().unwrap().len(), 1);
    }

    app.graphql("{ posts { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"1"}, {"id":"2"}, {"id":"3"}, {"id":"4"}]));
}

#[laravel::test]
async fn where_key_distinguishes_empty_and_omitted_selections_on_writes() {
    let app = key_mutations().await;

    app.graphql(
        r#"mutation {
            empty: archive(ids: [], status: "draft") { id }
            selected: archive(ids: [1, 2, 4], filter: {ids: [1, 2], status: "draft"}) { id }
            restore(ids: null, status: "draft") { id }
            purge(ids: [], status: "draft") { id }
        }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({"empty": [], "selected": [{"id":"2"}], "restore": [], "purge": []}),
    );

    app.assert_database_count("posts", 4).await;
    app.graphql("{ posts { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"1"}, {"id":"3"}, {"id":"4"}]));

    // A fixed condition must not silently substitute for a missing key.
    app.graphql("mutation { archiveDrafts { id } }")
        .await
        .assert_graphql_error_message("Provide a key for this mutation.");
    app.graphql("{ posts { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"1"}, {"id":"3"}, {"id":"4"}]));
}

#[laravel::test]
async fn where_key_delete_does_not_apply_trashed_default_to_missing_variable() {
    let app = key_mutations().await;
    let response = app
        .graphql_with(
            r#"mutation ($trashed: Trashed) {
                archived: archive(ids: [2]) { id }
                guarded: archiveWithTrashedDefault(ids: [1, 2], trashed: $trashed) { id }
            }"#,
            json!({}),
        )
        .await;
    response.assert_graphql_ok().assert_json_path(
        "data",
        json!({ "archived": [{ "id": "2" }], "guarded": [{ "id": "1" }] }),
    );

    app.graphql("{ posts { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{ "id": "3" }, { "id": "4" }]));
    app.assert_database_count("posts", 4).await;
}

#[laravel::test]
async fn force_delete_uses_the_trashed_default_for_authorization_and_deletion() {
    let app = key_mutations().await;

    // The gate would reject the archived draft if it were still in the selection.
    app.graphql_with(
        "mutation ($trashed: Trashed) {
            archive(ids: [2]) { id }
            purgeActive(ids: [1, 2], trashed: $trashed) { id }
        }",
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data", json!({"archive": [{"id":"2"}], "purgeActive": [{"id":"1"}]}));

    app.assert_database_count("posts", 3).await;
    app.assert_database_missing("posts", json!({"id": 1})).await;
}

#[laravel::test]
async fn force_delete_keeps_without_when_the_soft_delete_scope_is_disabled() {
    let app = key_mutations().await;
    app.graphql(
        "mutation {
            archive(ids: [2]) { id }
            purgeActive(ids: [1, 2], trashed: WITHOUT, unscoped: true) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.purgeActive", json!([{"id":"1"}]));

    app.assert_database_count("posts", 3).await;
    app.assert_database_missing("posts", json!({"id": 1})).await;
}

#[laravel::test]
async fn force_delete_intersects_trashed_filters_before_authorization() {
    let app = key_mutations().await;
    app.graphql_with(
        "mutation ($trashed: Trashed) {
            archive(ids: [2]) { id }
            purgeActive(ids: [1, 2], mode: ONLY, trashed: $trashed) { id }
        }",
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.purgeActive", json!([]));

    app.assert_database_count("posts", 4).await;
}

#[laravel::test]
async fn force_delete_keeps_the_trashed_default_without_where_key() {
    let app = key_mutations().await;
    app.graphql_with(
        r#"mutation ($trashed: Trashed) {
            archive(ids: [2]) { id }
            purgeArchived(status: "draft", mode: $trashed) { id }
        }"#,
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data", json!({"archive": [{"id":"2"}], "purgeArchived": [{"id":"2"}]}));

    app.assert_database_count("posts", 3).await;
    app.assert_database_missing("posts", json!({"id": 2})).await;
}

#[laravel::test]
async fn force_delete_keeps_a_spread_trashed_default() {
    // Post 2 is soft deleted first. A `WITHOUT` default inside a spread input must keep it out of the purge.
    for (signature, field, variables) in [
        ("", "purgeVisible(ids: [1, 2], options: {})", json!({})),
        (
            "($trashed: Trashed)",
            "purgeVisible(ids: [1, 2], options: {trashed: $trashed})",
            json!({}),
        ),
        (
            "($options: Visibility)",
            "purgeVisible(ids: [1, 2], options: $options)",
            json!({"options": {}}),
        ),
        ("", "purgeVisibleByDefault(ids: [1, 2])", json!({})),
        ("", "purgeScoped(ids: [1, 2], scope: {})", json!({})),
        ("", "purgeScoped(ids: [1, 2], scope: {visibility: {}})", json!({})),
        (
            "($options: Visibility)",
            "purgeVisibleByDefault(ids: [1, 2], options: $options)",
            json!({}),
        ),
    ] {
        let app = key_mutations().await;
        app.graphql_with(
            &format!(
                "mutation {signature} {{
                    archive(ids: [2]) {{ id }}
                    purged: {field} {{ id }}
                }}"
            ),
            variables,
        )
        .await
        .assert_graphql_ok()
        .assert_json_path("data.purged", json!([{"id":"1"}]));

        app.assert_database_count("posts", 3).await;
        app.assert_database_has("posts", json!({"id": 2})).await;
    }
}

#[laravel::test]
async fn force_delete_keeps_a_spread_trashed_default_without_where_key() {
    for (signature, options) in [
        ("", ""),
        ("", ", options: {}"),
        ("($trashed: Trashed)", ", options: {trashed: $trashed}"),
        ("($options: Visibility)", ", options: $options"),
    ] {
        let app = key_mutations().await;
        app.graphql_with(
            &format!(
                r#"mutation {signature} {{
                    archive(ids: [2]) {{ id }}
                    purgeVisibleDrafts(status: "draft"{options}) {{ id }}
                }}"#
            ),
            json!({}),
        )
        .await
        .assert_graphql_ok()
        .assert_json_path("data.purgeVisibleDrafts", json!([{"id":"4"}]));

        app.assert_database_count("posts", 3).await;
        app.assert_database_has("posts", json!({"id": 2})).await;
    }
}

#[laravel::test]
async fn force_delete_preserves_the_spread_object_default_for_an_omitted_variable() {
    let app = key_mutations().await;
    app.graphql_with(
        "mutation ($options: Visibility) {
            archive(ids: [2]) { id }
            purgeArchivedByDefault(ids: [1, 2], options: $options) { id }
        }",
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.purgeArchivedByDefault", json!([{"id":"2"}]));

    app.assert_database_count("posts", 3).await;
    app.assert_database_missing("posts", json!({"id": 2})).await;
    app.assert_database_has("posts", json!({"id": 1, "deleted_at": null}))
        .await;
}

#[laravel::test]
async fn force_delete_uses_the_nested_object_default_before_authorization() {
    let app = key_mutations().await;
    // The active draft would fail the gate. The archived published post is the only match.
    app.graphql(
        "mutation {
            archive(ids: [1]) { id }
            purgeScopedArchive(ids: [1, 2], scope: {}) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.purgeScopedArchive", json!([{"id":"1"}]));

    app.assert_database_count("posts", 3).await;
    app.assert_database_missing("posts", json!({"id": 1})).await;
    app.assert_database_has("posts", json!({"id": 2, "deleted_at": null}))
        .await;
}

#[laravel::test]
async fn force_delete_ignores_a_selector_that_only_the_object_default_sets() {
    for (signature, field, removed) in [
        ("($scope: OptionalScope)", "purgeArchivedDrafts(scope: $scope)", None),
        ("", "purgeArchivedDrafts", None),
        (
            "",
            "purgeArchivedDrafts(scope: {ids: [1, 2], visibility: {trashed: ONLY}})",
            Some("2"),
        ),
    ] {
        let app = key_mutations().await;
        app.graphql_with(
            &format!(
                "mutation {signature} {{
                    archive(ids: [1, 2]) {{ id }}
                    purged: {field} {{ id }}
                }}"
            ),
            json!({}),
        )
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.purged",
            json!(removed.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()),
        );

        app.assert_database_count("posts", if removed.is_some() { 3 } else { 4 })
            .await;
        app.assert_database_has("posts", json!({"id": 1})).await;
        app.assert_database_has("posts", json!({"id": 4, "deleted_at": null}))
            .await;
        // Restoring the visibility filter must not start a nested update from the same default.
        app.assert_database_has("users", json!({"id": 1, "country_id": 1}))
            .await;
    }
}

#[laravel::test]
async fn force_delete_keeps_the_filter_next_to_the_nested_visibility_default() {
    let app = key_mutations().await;
    app.graphql(
        "mutation {
            archive(ids: [1, 2]) { id }
            purgeDraftsInSelection(ids: [1, 2, 4], scope: {}) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.purgeDraftsInSelection", json!([{"id":"2"}]));

    app.assert_database_count("posts", 3).await;
    app.assert_database_has("posts", json!({"id": 1})).await;
    app.assert_database_missing("posts", json!({"id": 2})).await;
    app.assert_database_has("posts", json!({"id": 4, "deleted_at": null}))
        .await;
}

#[laravel::test]
async fn force_delete_does_not_replace_an_implicit_id_with_a_filter_default() {
    let app = key_mutations().await;
    app.graphql(
        "mutation {
            absent: purgeById { id }
            single: purgeById(ids: 1) { id }
            list: purgeById(ids: [1]) { id }
            selected: purgeById(id: 2) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({"absent": null, "single": null, "list": null, "selected": {"id":"2"}}),
    );

    app.assert_database_count("posts", 3).await;
    app.assert_database_missing("posts", json!({"id": 2})).await;
    app.assert_database_has("posts", json!({"id": 4, "deleted_at": null}))
        .await;
}

#[laravel::test]
async fn force_delete_does_not_take_the_implicit_id_from_the_object_default() {
    let app = key_mutations().await;
    app.graphql("mutation { absent: purgeByDefaultId { id } sent: purgeByDefaultId(options: {id: 2}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data", json!({"absent": null, "sent": {"id":"2"}}));

    app.assert_database_count("posts", 3).await;
    app.assert_database_has("posts", json!({"id": 1})).await;
}

#[laravel::test]
async fn force_delete_requires_an_effective_filter_before_replacing_an_implicit_id() {
    let app = key_mutations().await;
    for args in [
        "take: 1",
        "where: {}",
        "where: {AND: [{}]}",
        "where: {OR: [{}, {column: ID, value: 1}]}",
        "where: {column: ID, operator: NOT_IN, value: []}",
        "except: []",
        "tags: []",
    ] {
        app.graphql(&format!("mutation {{ purgeById(id: 1, {args}) {{ id }} }}"))
            .await
            .assert_graphql_error_message("Would modify all models, use an argument to filter.");
    }

    // A real condition still intersects the default status. Post 1 is published.
    app.graphql("mutation { purgeById(where: {column: ID, value: 1}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.purgeById", Value::Null);

    app.assert_database_count("posts", 4).await;
}

#[laravel::test]
async fn force_delete_keeps_the_user_filter_alongside_spread_defaults() {
    let app = key_mutations().await;
    let user = common::user(&app, 1).await;
    app.graphql("mutation { limited: purgeMyDrafts(take: 2) { id } rest: purgeMyDrafts { id } }")
        .acting_as(&user)
        .await
        .assert_graphql_ok()
        .assert_json_path("data", json!({"limited": [{"id":"2"}], "rest": []}));

    app.assert_database_count("posts", 3).await;
    app.assert_database_has("posts", json!({"id": 1})).await;
    app.assert_database_missing("posts", json!({"id": 2})).await;
    app.assert_database_has("posts", json!({"id": 4})).await;
}

#[laravel::test]
async fn force_delete_checks_a_custom_selector_once_before_applying_spread_defaults() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let lighthouse = common::lighthouse()
        .where_operator("MATCH", move |column, value| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(laravel_lighthouse::query::Condition::eq(column, value.cloned().unwrap()))
        })
        .schema_sdl(
            r#"
            type Query { posts: [Post!]! @all @softDeletes }
            type Post { id: ID! }
            input Selection { status: String = "draft" @eq }
            input Drafts { selection: Selection = {} @spread, trashed: Trashed @trashed }
            type Mutation {
                purge(id: ID, where: _ @whereConditions(columns: ["id"]), options: Drafts = {trashed: WITH} @spread): Post @forceDelete
            }
            "#,
        );
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;

    app.graphql("mutation { purge(where: {column: ID, operator: MATCH, value: 1}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.purge", Value::Null);
    app.assert_database_count("posts", 4).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn soft_delete_does_not_inherit_trashed_from_a_spread_object_default() {
    let app = key_mutations().await;
    app.graphql_with(
        "mutation ($options: Visibility) {
            archive(ids: [2]) { id }
            archiveByDefault(ids: [1, 2], options: $options) { id }
        }",
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.archiveByDefault", json!([{"id":"1"}]));

    app.assert_database_count("posts", 4).await;
    app.graphql("{ posts { id } }")
        .await
        .assert_json_path("data.posts", json!([{"id":"3"}, {"id":"4"}]));
}

/// Archives posts 2 (draft) and 3 (published), then runs `query` as user 1 against the mutation `m`. Posts
/// 1 (published) and 4 (draft) stay active. Returns the error, if any, and the IDs that `m` changed.
async fn run_default_case(field: &str, query: &str, variables: Value) -> (Option<String>, Vec<String>) {
    use laravel_lighthouse::ScalarCodec;
    use laravel_lighthouse::schema::Value as Input;

    let lighthouse = common::lighthouse()
        .gate("published", |check| async move {
            Ok(check.subject.is_some_and(|row| row["status"] == "published"))
        })
        .scalar_codec(
            "Encoded",
            ScalarCodec::new(
                |value| {
                    Ok(match value {
                        Input::String(text) if text == "none" => json!([]),
                        value => value.clone().into_json(),
                    })
                },
                |value| Ok(Input::from_json(value.clone())),
            ),
        )
        .schema_sdl(format!(
            r#"
            scalar Encoded
            type Query {{ posts(trashed: Trashed @trashed): [Post!]! @all @orderBy(column: "id") }}
            type Post {{ id: ID!, user: User @belongsTo }}
            type User {{ id: ID! }}
            input V {{ trashed: Trashed @trashed }}
            input C {{ status: String = "draft" @eq, trashed: Trashed @trashed }}
            input Limited {{ take: Int = 1 @limit, trashed: Trashed @trashed }}
            input Keyed {{ id: ID, trashed: Trashed @trashed }}
            input Range {{ from: ID, to: ID = 2 }}
            type Mutation {{
                archive(ids: [ID!] @whereKey): [Post!]! @delete
                {field}
            }}
            "#
        ));
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .model::<common::User>()
        .auth::<common::User>();
    let app = common::app_from(common::configure_with(provider)).await;
    let user = common::user(&app, 1).await;
    app.graphql("mutation { archive(ids: [2, 3]) { id } }")
        .await
        .assert_graphql_ok();

    let state = async || {
        let body = app
            .graphql("{ all: posts(trashed: WITH) { id } active: posts { id } }")
            .await
            .json();
        let ids = |name: &str| {
            let rows = body["data"][name].as_array().unwrap();
            rows.iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        (ids("all"), ids("active"))
    };
    let before = state().await;
    let response = app.graphql_with(query, variables).acting_as(&user).await.json();
    let after = state().await;
    let changed = before
        .0
        .iter()
        .filter(|id| !after.0.contains(id) || before.1.contains(id) != after.1.contains(id))
        .cloned()
        .collect();
    let error = response["errors"][0]["message"].as_str().map(str::to_owned);
    (error, changed)
}

async fn assert_default_cases(field: &str, cases: &[(&str, &[&str])]) {
    for (query, expected) in cases {
        let (error, changed) = run_default_case(field, query, json!({})).await;
        assert_eq!(error, None, "{field}: {query}");
        assert_eq!(changed, *expected, "{field}: {query}");
    }
}

const GUARD: &str = "Would modify all models, use an argument to filter.";

#[laravel::test]
async fn force_delete_without_a_selection_ignores_the_condition_defaults() {
    assert_default_cases(
        r#"m(ids: [ID!] @in(key: "id"), o: C = {trashed: WITH} @spread): [Post!]! @forceDelete"#,
        &[
            ("mutation { m { id } }", &[]),
            ("mutation { m(ids: null) { id } }", &[]),
            ("mutation ($ids: [ID!]) { m(ids: $ids) { id } }", &[]),
            ("mutation { m(ids: [1, 2, 3]) { id } }", &["2"]),
        ],
    )
    .await;
    assert_default_cases(
        "m(id: ID @drop, o: C = {trashed: WITH} @spread): [Post!]! @forceDelete",
        &[("mutation { m(id: 1) { id } }", &[])],
    )
    .await;
}

#[laravel::test]
async fn force_delete_rejects_an_unrestricted_selection_despite_condition_defaults() {
    for (field, query) in [
        (
            "m(take: Int @limit, o: C = {trashed: WITH} @spread): [Post!]! @forceDelete",
            "mutation { m(take: 4) { id } }",
        ),
        (
            r#"m(except: [ID!] @notIn(key: "id"), s: String = "draft" @eq(key: "status")): [Post!]! @forceDelete"#,
            "mutation { m(except: []) { id } }",
        ),
        // The guard sees the parsed value, an empty list.
        (
            "m(id: ID, tags: Encoded @whereJsonContains, o: C = {trashed: WITH} @spread): [Post!]! @forceDelete",
            r#"mutation { m(id: 1, tags: "none") { id } }"#,
        ),
    ] {
        let (error, changed) = run_default_case(field, query, json!({})).await;
        assert_eq!(error.as_deref(), Some(GUARD), "{query}");
        assert!(changed.is_empty(), "{query}: {changed:?}");
    }
}

#[laravel::test]
async fn condition_defaults_only_narrow_the_implicit_id() {
    assert_default_cases(
        r#"m(id: ID, o: C = {trashed: WITH, status: "draft"} @spread): [Post!]! @forceDelete"#,
        &[
            ("mutation { m(id: 1) { id } }", &[]),
            ("mutation ($o: C) { m(id: 1, o: $o) { id } }", &[]),
            ("mutation { m(id: 2) { id } }", &["2"]),
            ("mutation { m(id: 1, o: {status: \"published\"}) { id } }", &["1", "3"]),
        ],
    )
    .await;
    assert_default_cases(
        r#"m(id: ID, s: String = "draft" @eq(key: "status"), o: V = {trashed: WITH} @spread): [Post!]! @forceDelete"#,
        &[
            ("mutation { m(id: 1) { id } }", &[]),
            ("mutation ($s: String) { m(id: 1, s: $s) { id } }", &[]),
            ("mutation ($s: String) { m(id: 4, s: $s) { id } }", &["4"]),
        ],
    )
    .await;
}

#[laravel::test]
async fn an_injected_id_is_not_replaced_by_a_condition_default() {
    assert_default_cases(
        r#"m(o: V = {trashed: WITH} @spread): [Post!]! @forceDelete @inject(context: "user.id", name: "id")"#,
        &[
            ("mutation { m { id } }", &["1"]),
            ("mutation ($o: V) { m(o: $o) { id } }", &["1"]),
        ],
    )
    .await;
    // The default status excludes post 1. It must not select the drafts 2 and 4.
    assert_default_cases(
        r#"m(o: C = {trashed: WITH} @spread): [Post!]! @forceDelete @inject(context: "user.id", name: "id")"#,
        &[
            ("mutation { m { id } }", &[]),
            ("mutation ($o: C) { m(o: $o) { id } }", &[]),
        ],
    )
    .await;
}

#[laravel::test]
async fn force_delete_keeps_the_only_default_next_to_an_implicit_id() {
    assert_default_cases(
        "m(id: ID!, options: V = {trashed: ONLY} @spread): [Post!]! @forceDelete",
        &[
            ("mutation { m(id: 1) { id } }", &[]),
            ("mutation ($o: V) { m(id: 1, options: $o) { id } }", &[]),
            ("mutation { m(id: 2) { id } }", &["2"]),
            ("mutation ($o: V) { m(id: 2, options: $o) { id } }", &["2"]),
        ],
    )
    .await;
}

#[laravel::test]
async fn delete_and_restore_use_condition_defaults_only_to_narrow() {
    for (directive, draft, published) in [("delete", "4", "1"), ("restore", "2", "3")] {
        let field = format!(r#"m(id: ID, s: String = "draft" @eq(key: "status")): [Post!]! @{directive}"#);
        assert_default_cases(
            &field,
            &[
                ("mutation { m { id } }", &[]),
                (&format!("mutation {{ m(id: {published}) {{ id }} }}"), &[]),
                (&format!("mutation {{ m(id: {draft}) {{ id }} }}"), &[draft]),
                (
                    &format!("mutation ($s: String) {{ m(id: {draft}, s: $s) {{ id }} }}"),
                    &[draft],
                ),
            ],
        )
        .await;
    }
}

#[laravel::test]
async fn a_limit_default_caps_the_selection_of_the_client() {
    assert_default_cases(
        r#"m(id: ID, ids: [ID!] @in(key: "id"), o: Limited = {trashed: WITH} @spread): [Post!]! @forceDelete @orderBy(column: "id")"#,
        &[
            ("mutation { m(ids: [2, 3, 4]) { id } }", &["2"]),
            ("mutation { m(id: 3) { id } }", &["3"]),
        ],
    )
    .await;
}

#[laravel::test]
async fn a_default_inside_a_filter_input_does_not_complete_the_selection() {
    assert_default_cases(
        r#"m(ids: [ID!] @in(key: "id"), range: Range @whereBetween(key: "id")): [Post!]! @forceDelete"#,
        &[
            ("mutation { m(range: {from: 1}) { id } }", &[]),
            ("mutation { m(ids: [1, 2, 3], range: {from: 1}) { id } }", &["1", "2"]),
        ],
    )
    .await;
}

#[laravel::test]
async fn an_omitted_id_is_not_replaced_by_a_later_argument() {
    assert_default_cases(
        "m(id: ID, reason: String): [Post!]! @forceDelete",
        &[(r#"mutation ($id: ID) { m(id: $id, reason: "1") { id } }"#, &[])],
    )
    .await;
}

#[laravel::test]
async fn an_implicit_id_restricts_a_delete_with_where_auth() {
    // User 1 owns posts 1 and 2.
    assert_default_cases(
        r#"m(id: ID, o: V = {trashed: WITH} @spread): [Post!]! @forceDelete @whereAuth(relation: "user")"#,
        &[
            ("mutation { m(id: 1) { id } }", &["1"]),
            ("mutation { m(id: 4) { id } }", &[]),
        ],
    )
    .await;

    // Neither a limit nor an empty filter may let the default select the user's other post.
    assert_default_cases(
        r#"m(take: Int @limit, where: _ @whereConditions(columns: ["id"]), id: ID, o: C = {trashed: WITH} @spread):
            [Post!]! @forceDelete @whereAuth(relation: "user")"#,
        &[
            ("mutation { m(id: 1, take: 1) { id } }", &[]),
            ("mutation { m(id: 1, where: {}) { id } }", &[]),
            ("mutation { m(id: null, take: 1) { id } }", &[]),
            ("mutation { m(id: 4, take: 1) { id } }", &[]),
            ("mutation { m(id: 2, take: 1) { id } }", &["2"]),
            ("mutation { m(take: 1) { id } }", &["2"]),
        ],
    )
    .await;
}

#[laravel::test]
async fn authorization_checks_the_sent_id_when_a_default_shares_its_name() {
    // The gate rejects drafts. Post 3 is published, and the default names draft 4.
    assert_default_cases(
        r#"m(id: ID, o: Keyed = {id: 4, trashed: WITH} @spread): [Post!]!
            @forceDelete @canFind(ability: "published", find: "id")"#,
        &[
            ("mutation { m(id: 3) { id } }", &["3"]),
            ("mutation ($o: Keyed) { m(id: 3, o: $o) { id } }", &["3"]),
        ],
    )
    .await;
}

#[laravel::test]
async fn force_delete_keeps_an_explicit_spread_trashed_value() {
    let app = key_mutations().await;
    app.graphql(
        "mutation {
            archive(ids: [2]) { id }
            purgeVisible(ids: [1, 2], options: {trashed: ONLY}) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.purgeVisible", json!([{"id":"2"}]));

    app.assert_database_count("posts", 3).await;
    app.assert_database_has("posts", json!({"id": 1})).await;
}

#[laravel::test]
async fn force_delete_without_a_spread_input_still_reaches_trashed_rows() {
    // An absent or null input has no field defaults, and an explicit value overrides the default.
    for field in [
        "purgeVisible(ids: [1, 2])",
        "purgeVisible(ids: [1, 2], options: null)",
        "purgeVisible(ids: [1, 2], options: {trashed: null})",
        "purgeVisible(ids: [1, 2], options: {trashed: WITH})",
        "purgeVisibleByDefault(ids: [1, 2], options: null)",
    ] {
        let app = key_mutations().await;
        app.graphql(&format!(
            "mutation {{
                archive(ids: [2]) {{ id }}
                purged: {field} {{ id }}
            }}"
        ))
        .await
        .assert_graphql_ok()
        .assert_json_path("data.purged", json!([{"id":"1"}, {"id":"2"}]));

        app.assert_database_count("posts", 2).await;
    }
}

#[laravel::test]
async fn force_delete_does_not_use_the_trashed_default_as_an_implicit_key() {
    let app = key_mutations().await;
    app.scope(async || {
        db::default_connection()
            .unwrap()
            .query(
                "CREATE TABLE notes (id TEXT PRIMARY KEY, deleted_at TEXT);
                    INSERT INTO notes VALUES ('without', NULL), ('selected', NULL), ('another', NULL)",
            )
            .unprepared()
            .await
            .unwrap();
    })
    .await;

    app.graphql_with(
        r#"mutation ($mode: Trashed, $options: OptionalVisibility) {
            omitted: purgeNote(mode: $mode) { id }
            spread: purgeNoteWithOptions(options: $options) { id }
            explicit: purgeNoteWithOptions(options: {trashed: WITHOUT}) { id }
            selected: purgeNote(id: "selected", mode: $mode) { id }
            another: purgeNoteWithOptions(id: "another", options: $options) { id }
        }"#,
        json!({}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({
            "omitted": null, "spread": null, "explicit": null,
            "selected": {"id":"selected"}, "another": {"id":"another"}
        }),
    );

    app.assert_database_count("notes", 1).await;
    app.assert_database_has("notes", json!({"id":"without"})).await;
}

#[laravel::test]
async fn where_key_validates_filters_inside_lists_before_writing() {
    let app = key_mutations().await;
    app.graphql("mutation { validated(filters: [[{ids: [2]}], [{ids: [1, 2]}]]) { id } }")
        .await
        .assert_graphql_validation_keys(&["filters.1.0.ids"]);
    app.graphql("mutation { validated(filters: [[{ids: [2]}]]) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.validated", json!([{"id": "2"}]));
}

#[laravel::test]
async fn where_key_limits_the_actual_write_and_skips_nested_writes_without_a_parent() {
    let app = key_mutations().await;
    app.graphql(
        "mutation {
            empty: archive(ids: [], patch: {id: 1, country_id: 42}) { id }
            missing: archive(ids: [99], patch: {id: 1, country_id: 42}) { id }
            zero: archive(filter: {ids: [1, 2], take: 0}) { id }
            one: archive(filter: {ids: [1, 2], take: 1}, related: {}) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data",
        json!({"empty": [], "missing": [], "zero": [], "one": [{"id":"1"}]}),
    );

    app.assert_database_has("users", json!({"id": 1, "country_id": 1}))
        .await;
    app.graphql("{ posts { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"2"}, {"id":"3"}, {"id":"4"}]));

    // A user key is not a second filter on posts.
    app.graphql("mutation { archive(ids: [2], patch: {id: 1, country_id: 2}) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.archive", json!([{"id":"2"}]));
    app.assert_database_has("users", json!({"id": 1, "country_id": 2}))
        .await;
}

#[laravel::test]
async fn where_key_authorizes_omitted_keys_and_soft_deleted_targets() {
    let app = key_mutations().await;
    for field in ["guarded", "guarded(ids: [2])", "guarded(ids: [2, 2])"] {
        app.graphql(&format!("mutation {{ {field} {{ id }} }}"))
            .await
            .assert_graphql_error_message("This action is unauthorized.");
    }
    app.graphql("mutation { checked(id: 99, ids: [2]) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.checked", json!([]));
    app.graphql("mutation { archive(ids: [2, 4]) { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.archive", json!([{"id":"2"}, {"id":"4"}]));
    for field in ["guardedRestore", "guardedPurge"] {
        app.graphql(&format!("mutation {{ {field}(filter: {{ids: [2]}}) {{ id }} }}"))
            .await
            .assert_graphql_error_message("This action is unauthorized.");
    }
    app.graphql("mutation { purgePublished(filter: {ids: [3, 4]}, trashed: ONLY) { id } }")
        .await
        .assert_graphql_error_message("This action is unauthorized.");
    app.assert_database_count("posts", 4).await;
    app.graphql("{ posts { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.posts", json!([{"id":"1"}, {"id":"3"}]));
}

#[laravel::test]
async fn where_key_writes_only_the_rows_seen_by_the_gate() {
    let app = key_mutations().await;
    app.graphql(
        "mutation {
            published(ids: [2], options: {ids: [1]}) { id }
            limited(window: {filter: {ids: [1, 2]}, take: 1}) { id }
        }",
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data", json!({"published": [], "limited": [{"id":"1"}]}));
    app.assert_database_has("posts", json!({"id": 2, "votes": 99, "deleted_at": null}))
        .await;
}

#[laravel::test]
async fn where_key_does_not_add_omitted_attributes_to_updates() {
    let app = key_mutations().await;
    app.graphql(r#"mutation { guardedChange(id: 1, ids: [], title: "Unexpected title") { id } }"#)
        .await
        .assert_graphql_error_message("This action is unauthorized.");
    app.graphql("mutation { change(id: 1, input: {votes: 22}) { id } }")
        .await
        .assert_graphql_ok();
    app.assert_database_has("posts", json!({"id": 1, "title": "Rust tips", "votes": 22}))
        .await;
}

#[laravel::test]
async fn deletes_and_restores_without_where_key_require_a_filter_and_honor_limits() {
    for resolver in ["delete", "forceDelete", "restore"] {
        let lighthouse = common::lighthouse().schema_sdl(format!(
            r#"
            type Query {{ posts: [Post!]! @all @orderBy(column: "id") }}
            type Post {{ id: ID! }}
            type Mutation {{
                archive(ids: [ID!]!): [Post!]! @delete
                change(
                    status: String @eq, take: Int @limit,
                    orderBy: _ @orderBy(columns: ["id"]), where: _ @whereConditions(columns: ["id"])
                ): [Post!] @{resolver}
            }}
            "#,
        ));
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider)).await;

        if resolver == "restore" {
            app.graphql("mutation { archive(ids: [2, 4]) { id } }")
                .await
                .assert_graphql_ok()
                .assert_json_path("data.archive", json!([{"id":"2"}, {"id":"4"}]));
        }

        for args in ["orderBy: [{column: ID, order: ASC}]", "where: {}", "take: 1"] {
            app.graphql(&format!("mutation {{ change({args}) {{ id }} }}"))
                .await
                .assert_graphql_error_message("Would modify all models, use an argument to filter.")
                .assert_json_path("data.change", Value::Null);
        }

        app.graphql(r#"mutation { change(status: "draft", orderBy: [{column: ID, order: ASC}], take: 1) { id } }"#)
            .await
            .assert_graphql_ok()
            .assert_json_path("data.change", json!([{"id":"2"}]));

        let visible = if resolver == "restore" {
            json!([{"id":"1"}, {"id":"2"}, {"id":"3"}])
        } else {
            json!([{"id":"1"}, {"id":"3"}, {"id":"4"}])
        };
        app.graphql("{ posts { id } }")
            .await
            .assert_graphql_ok()
            .assert_json_path("data.posts", visible);
        app.assert_database_count("posts", if resolver == "forceDelete" { 3 } else { 4 })
            .await;
    }
}

#[laravel::test]
async fn guarded_create_injects_the_user_and_drops_arguments() {
    let app = common::app().await;

    app.graphql(r#"mutation { createPost(title: "Hello") { id } }"#)
        .await
        .assert_graphql_error_message("Unauthenticated.")
        .assert_json_path("errors.0.extensions.guards", json!([]));

    let user = common::user(&app, 2).await;
    app.graphql(r#"mutation { createPost(title: "Hello", ignored: "not a column") { id title author { name } } }"#)
        .acting_as(&user)
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.createPost",
            json!({ "id": "5", "title": "Hello", "author": { "name": "Abigail" } }),
        );

    app.graphql(r#"mutation { createPost(title: "Hi") { id } }"#)
        .acting_as(&user)
        .await
        .assert_graphql_validation_keys(&["title"]);
}

#[laravel::test]
async fn upsert_many_updates_and_creates_in_one_transaction() {
    let app = common::app().await;

    app.graphql(
        r#"mutation { upsertUsers(inputs: [
            { id: 1, name: "Taylor O", email: "taylor@example.com", password: "a" },
            { name: "Fresh", email: "fresh@example.com", password: "b" }
        ]) { id name } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.upsertUsers",
        json!([{ "id": "1", "name": "Taylor O" }, { "id": "4", "name": "Fresh" }]),
    );
}

#[laravel::test]
async fn upsert_only_falls_back_to_the_primary_key_when_identifying_columns_miss() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let app = post_upsert_app().await;

    app.graphql(
        r#"mutation { save(input: { id: 1, title: "GraphQL 101", text: "Schemas", votes: 42 }) { id votes } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.save", json!({ "id": "3", "votes": 42 }));

    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    app.scope(async || {
        db::listen(move |query| {
            if query.read {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
    })
    .await;

    app.graphql(r#"mutation { save(input: { id: 1, title: "Retitled", text: "Root", votes: 11 }) { id title } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.save", json!({ "id": "1", "title": "Retitled" }));
    // One identifying lookup, one primary-key lookup and one read of the saved row.
    assert_eq!(reads.load(Ordering::Relaxed), 3);

    app.graphql(
        r#"mutation { batch(inputs: [
            { id: 1, title: "Renamed", text: "Batch", votes: 12 }
            { id: 99, user_id: 1, title: "New post", text: "Created", votes: 0 }
        ]) { id title } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path(
        "data.batch",
        json!([{ "id": "1", "title": "Renamed" }, { "id": "99", "title": "New post" }]),
    );

    app.assert_database_count("posts", 5).await;
    app.assert_database_has("posts", json!({ "id": 1, "title": "Renamed", "votes": 12 }))
        .await;
    app.assert_database_has("posts", json!({ "id": 3, "votes": 42 })).await;
}
