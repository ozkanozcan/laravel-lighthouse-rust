//! Which rows native mutations write and delete, without a codec and with one registered on another argument.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::testing::prelude::*;
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{Error, LighthouseServiceProvider, MakesGraphQLRequests, ScalarCodec};
use serde_json::{Value as Json, json};

const SCHEMA: &str = r#"
    scalar Tag
    scalar Votes
    input EditPost { id: ID!, title: String, status: String = "draft" }
    input F { status: String = "draft" @eq, user_id: ID @eq }
    input D { votes: Int = 1, id: ID! }
    input Note { text: String = "x" }
    input Opt { size: Int = 5, nested: Inner }
    input Inner { flag: Boolean = true }
    input V { trashed: Trashed = WITHOUT @trashed }
    input VotesFilter { votes: Votes = "v:10" @eq }
    input EditVotes { id: ID!, votes: Votes = "v:99", title: String }
    type Query {
        posts(trashed: Trashed @trashed): [Post!]! @all @orderBy(column: "id")
        popular(filter: VotesFilter! @spread): [Post!]! @all @orderBy(column: "id")
        echo(opt: Opt, tag: Tag): String @field(resolver: "Echo")
    }
    type Mutation {
        echoWrite(opt: Opt, tag: Tag): String @field(resolver: "Echo")
        updatePost(input: EditPost! @spread, tag: Tag @drop): Post @update
        upsertPost(input: EditPost! @spread, tag: Tag @drop): Post @upsert
        deletePosts(filter: F! @spread, tag: Tag @drop): [Post!]! @delete
        deletePost(input: D! @spread, tag: Tag @drop): Post @delete
        archive(ids: [ID!] @whereKey): [Post!]! @delete
        purge(ids: [ID!]! @whereKey, trashed: Trashed = WITHOUT @trashed, note: Note, tag: Tag): [Post!]! @forceDelete
        purgeObj(ids: [ID!]! @whereKey, options: V = {trashed: WITHOUT} @spread, tag: Tag): [Post!]! @forceDelete
        archiveOnly(ids: [ID!] @whereKey, trashed: Trashed = ONLY @trashed, note: Note, tag: Tag): [Post!]! @delete
        setVotes(input: EditVotes! @spread): Post @update
        deleteByVotes(votes: Votes! @eq): [Post!]! @delete
        purgeByVotes(ids: [ID!]! @whereKey, filter: VotesFilter! @spread): [Post!]! @forceDelete
    }
    type Post { id: ID!, title: String, status: String, votes: Votes }
"#;

/// `"v:10"` in GraphQL, `10` in the database.
fn votes() -> ScalarCodec {
    ScalarCodec::new(
        |wire| match wire {
            Value::String(text) => text
                .strip_prefix("v:")
                .and_then(|votes| votes.parse::<i64>().ok())
                .map(Json::from)
                .ok_or_else(|| Error::client("Expected v:integer")),
            _ => Err(Error::client("Expected v:integer")),
        },
        |votes| Ok(Value::String(format!("v:{votes}"))),
    )
}

async fn app(codec: bool) -> Application {
    let mut lighthouse = common::lighthouse()
        .schema_sdl(SCHEMA)
        .resolver("Echo", |info| async move {
            Ok(json!(Json::Object(info.args.clone()).to_string()))
        });
    if codec {
        lighthouse = lighthouse
            .scalar_codec(
                "Tag",
                ScalarCodec::new(
                    |tag| Ok(json!(format!("in:{tag}"))),
                    |tag| Ok(Value::from_json(tag.clone())),
                ),
            )
            .scalar_codec("Votes", votes());
    }
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    common::app_from(common::configure_with(provider)).await
}

/// The ids and statuses of the rows still in the table, then the ids that are not soft-deleted.
async fn rows(app: &Application) -> (Vec<String>, Vec<String>) {
    let response = app
        .graphql("{ all: posts(trashed: WITH) { id status } visible: posts { id } }")
        .await;
    let body = response.json();
    assert!(body.get("errors").is_none(), "{body}");
    let list =
        |name: &str, print: fn(&Json) -> String| body["data"][name].as_array().unwrap().iter().map(print).collect();
    let id = |post: &Json| post["id"].as_str().unwrap().to_owned();
    (
        list("all", |post| {
            format!("{} {}", post["id"].as_str().unwrap(), post["status"].as_str().unwrap())
        }),
        list("visible", id),
    )
}

const SEEDED: [&str; 4] = ["1 published", "2 draft", "3 published", "4 draft"];
const WITHOUT_1: [&str; 3] = ["2 draft", "3 published", "4 draft"];

#[laravel::test]
async fn mutations_touch_the_same_rows_with_and_without_a_codec() {
    let archived = |call: &str| format!("mutation {{ archive(ids: [2]) {{ id }} r: {call} {{ id }} }}");
    let cases: Vec<(String, Json, &[&str], &[&str])> = vec![
        (
            r#"mutation { r: updatePost(input: {id: 1, title: "x"}) { id status } }"#.into(),
            json!({"id":"1","status":"published"}),
            &SEEDED,
            &["1", "2", "3", "4"],
        ),
        (
            r#"mutation { r: upsertPost(input: {id: 1, title: "x"}) { id status } }"#.into(),
            json!({"id":"1","status":"published"}),
            &SEEDED,
            &["1", "2", "3", "4"],
        ),
        (
            "mutation { r: deletePosts(filter: {}) { id } }".into(),
            json!([]),
            &SEEDED,
            &["1", "2", "3", "4"],
        ),
        (
            "mutation { r: deletePost(input: {id: 3}) { id } }".into(),
            json!({"id":"3"}),
            &SEEDED,
            &["1", "2", "4"],
        ),
        (
            archived("purge(ids: [1, 2])"),
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["3", "4"],
        ),
        (
            "mutation ($t: Trashed) { archive(ids: [2]) { id } r: purge(ids: [1, 2], trashed: $t) { id } }".into(),
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["3", "4"],
        ),
        (
            archived("purge(ids: [1, 2], note: {})"),
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["3", "4"],
        ),
        (
            archived(r#"purge(ids: [1, 2], tag: "a")"#),
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["3", "4"],
        ),
        (
            archived("purgeObj(ids: [1, 2])"),
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["3", "4"],
        ),
        (
            archived(r#"purgeObj(ids: [1, 2], options: {}, tag: "a")"#),
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["3", "4"],
        ),
        (
            archived("archiveOnly(ids: [1, 2])"),
            json!([{"id":"2"}]),
            &SEEDED,
            &["1", "3", "4"],
        ),
        (
            archived("archiveOnly(ids: [1, 2], note: {})"),
            json!([{"id":"2"}]),
            &SEEDED,
            &["1", "3", "4"],
        ),
    ];
    for codec in [false, true] {
        for (query, result, all, visible) in &cases {
            let app = app(codec).await;
            assert_eq!(rows(&app).await.0, SEEDED);
            let body = app.graphql(query).await.json();
            assert!(body.get("errors").is_none(), "codec={codec} {query}: {body}");
            assert_eq!(body["data"]["r"], *result, "codec={codec} {query}");
            let (kept, shown) = rows(&app).await;
            assert_eq!(kept, *all, "codec={codec} {query}");
            assert_eq!(shown, *visible, "codec={codec} {query}");
        }
    }
}

#[laravel::test]
async fn resolvers_receive_the_same_arguments_with_and_without_a_codec() {
    for codec in [false, true] {
        let app = app(codec).await;
        for (arguments, expected) in [
            ("(opt: {})", json!({"opt":{}})),
            ("(opt: {nested: {}})", json!({"opt":{"nested":{}}})),
            ("", json!({})),
            (
                r#"(opt: {}, tag: "a")"#,
                json!({"opt":{},"tag": if codec { "in:\"a\"" } else { "a" }}),
            ),
        ] {
            for field in ["{ r: echo", "mutation { r: echoWrite"] {
                let body = app.graphql(&format!("{field}{arguments} }}")).await.json();
                let received: Json = serde_json::from_str(body["data"]["r"].as_str().unwrap()).unwrap();
                assert_eq!(received, expected, "codec={codec} {field}{arguments}");
            }
        }
    }
}

#[laravel::test]
async fn parsed_values_are_written_and_filter_the_right_rows() {
    for (query, result, all, visible) in [
        (
            r#"mutation { r: setVotes(input: {id: 1, votes: "v:42"}) { id votes } }"#,
            json!({"id":"1","votes":"v:42"}),
            &SEEDED[..],
            &["1", "2", "3", "4"][..],
        ),
        // The input default is not written.
        (
            r#"mutation { r: setVotes(input: {id: 1, title: "x"}) { id votes } }"#,
            json!({"id":"1","votes":"v:10"}),
            &SEEDED,
            &["1", "2", "3", "4"],
        ),
        (
            r#"mutation { r: deleteByVotes(votes: "v:20") { id } }"#,
            json!([{"id":"3"}]),
            &SEEDED,
            &["1", "2", "4"],
        ),
        // These defaults do apply without a codec, so they are parsed too.
        (
            "mutation { r: purgeByVotes(ids: [1, 3], filter: {}) { id } }",
            json!([{"id":"1"}]),
            &WITHOUT_1,
            &["2", "3", "4"],
        ),
        (
            "{ r: popular(filter: {}) { id } }",
            json!([{"id":"1"}]),
            &SEEDED,
            &["1", "2", "3", "4"],
        ),
    ] {
        let app = app(true).await;
        let body = app.graphql(query).await.json();
        assert!(body.get("errors").is_none(), "{query}: {body}");
        assert_eq!(body["data"]["r"], result, "{query}");
        let (kept, shown) = rows(&app).await;
        assert_eq!(kept, all, "{query}");
        assert_eq!(shown, visible, "{query}");
    }

    let app = app(true).await;
    let body = app
        .graphql(r#"mutation { r: deleteByVotes(votes: "20") { id } }"#)
        .await
        .json();
    assert_eq!(body["errors"][0]["message"], "Expected v:integer");
    assert_eq!(rows(&app).await.1, ["1", "2", "3", "4"]);
}
