//! Ordinary relation fields and lazy preloads remain independent of a sibling's scoped eager loads.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::testing::prelude::*;
use laravel_lighthouse::query::{Condition, Operator};
use laravel_lighthouse::{AssertsGraphQL, LighthouseServiceProvider, MakesGraphQLRequests};
use serde_json::Value;

fn sort_post_lists(users: &mut Value, fields: &[&str]) {
    for user in users.as_array_mut().expect("users must be a list") {
        for field in fields {
            // The plain relation deliberately has no ordering constraint; retain duplicates when comparing it.
            user[*field]
                .as_array_mut()
                .expect("a selected posts field must be a list")
                .sort_unstable_by(|left, right| {
                    left["id"]
                        .as_str()
                        .expect("post IDs must be GraphQL strings")
                        .cmp(right["id"].as_str().expect("post IDs must be GraphQL strings"))
                });
        }
    }
}

#[laravel::test]
async fn repeated_scoped_method_preserves_ordinary_and_lazy_relation_siblings() {
    for batching in ["true", "false"] {
        for reverse_entries in [false, true] {
            let entries = if reverse_entries {
                r#"@with(relation: "posts", scopes: ["draftOnly"]) @with(relation: "posts", scopes: ["publishedOnly"])"#
            } else {
                r#"@with(relation: "posts", scopes: ["publishedOnly"]) @with(relation: "posts", scopes: ["draftOnly"])"#
            };
            let lighthouse = common::lighthouse()
                .schema_sdl(format!(
                    r#"type Query {{
                        users: [User!]! @all @orderBy(column: "id", direction: ASC)
                        lazyUsers: [User!]! @all @orderBy(column: "id", direction: ASC) @lazyLoad(relations: ["posts"])
                    }}
                    type User {{
                        id: ID!
                        posts: [Post!]! @hasMany
                        last: Summary! {entries} @withCount(relation: "posts") @method(name: "summary")
                        peek: [Post!]! @method(name: "peekPosts")
                    }}
                    type Summary {{ owner: ID! ids: [ID!]! total: Int! }}
                    type Post {{ id: ID! }}"#,
                ))
                .global_scope("Post", "visible", |query| {
                    query.filter(Condition::compare("status", Operator::Ne, "hidden"));
                })
                .scope("Post", "publishedOnly", |query, _| {
                    query.where_eq("published", true);
                })
                .scope("Post", "draftOnly", |query, _| {
                    query.where_eq("published", false);
                })
                .method("User", "summary", |row, _| {
                    let mut ids: Vec<_> = row["posts"]
                        .as_array()
                        .expect("scoped posts must be loaded before the method")
                        .iter()
                        .map(|post| post["id"].as_i64().expect("fixture post IDs must be integers"))
                        .collect();
                    ids.sort_unstable();
                    let total = row["posts_count"]
                        .as_u64()
                        .expect("the independent eager count must be loaded before the method");
                    Ok(json!({"owner": row["id"], "ids": ids, "total": total}))
                })
                .method("User", "peekPosts", |row, _| Ok(row["posts"].clone()));
            let provider = LighthouseServiceProvider::new(lighthouse)
                .model::<common::User>()
                .model::<common::Post>();
            let app =
                common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching))
                    .await;
            app.scope(async || {
                laravel::db::table("posts").insert([
                    laravel::db::values! { user_id: 1, title: "Hidden published", published: true, status: "hidden", deleted_at: None::<String> },
                    laravel::db::values! { user_id: 1, title: "Hidden draft", published: false, status: "hidden", deleted_at: None::<String> },
                    laravel::db::values! { user_id: 1, title: "Deleted published", published: true, status: "published", deleted_at: "2026-01-01 00:00:00" },
                    laravel::db::values! { user_id: 1, title: "Deleted draft", published: false, status: "draft", deleted_at: "2026-01-01 00:00:00" },
                ]).await?;
                Ok::<_, laravel::Error>(())
            }).await.unwrap();

            let last1 = if reverse_entries { "1" } else { "2" };
            let last2 = if reverse_entries { "3" } else { "4" };
            let expected_users = json!([
                {
                    "id": "1",
                    "before": [{"id": "1"}, {"id": "2"}],
                    "last": {"owner": "1", "ids": [last1], "total": 2},
                    "after": [{"id": "1"}, {"id": "2"}]
                },
                {
                    "id": "2",
                    "before": [{"id": "3"}, {"id": "4"}],
                    "last": {"owner": "2", "ids": [last2], "total": 2},
                    "after": [{"id": "3"}, {"id": "4"}]
                },
                {
                    "id": "3",
                    "before": [],
                    "last": {"owner": "3", "ids": [], "total": 0},
                    "after": []
                }
            ]);
            let mut expected_lazy_users = expected_users.clone();
            for user in expected_lazy_users.as_array_mut().unwrap() {
                user["peek"] = user["before"].clone();
            }
            let expected = json!({"users": expected_users, "lazyUsers": expected_lazy_users});
            let fields = [
                "before: posts { id }",
                "last { owner ids total }",
                "after: posts { id }",
            ];
            for reverse_siblings in [false, true] {
                let selection = if reverse_siblings {
                    fields.iter().rev().copied().collect::<Vec<_>>().join(" ")
                } else {
                    fields.join(" ")
                };
                let lazy_selection = if reverse_siblings {
                    format!("peek {{ id }} {selection}")
                } else {
                    format!("{selection} peek {{ id }}")
                };
                let response = app
                    .graphql(&format!(
                        "{{ users {{ id {selection} }} lazyUsers {{ id {lazy_selection} }} }}"
                    ))
                    .await;
                response.assert_ok().assert_graphql_ok();
                let mut data = response.json()["data"].clone();
                sort_post_lists(&mut data["users"], &["before", "after"]);
                sort_post_lists(&mut data["lazyUsers"], &["before", "after", "peek"]);
                assert_eq!(
                    data, expected,
                    "batching={batching}, reverse_entries={reverse_entries}, reverse_siblings={reverse_siblings}"
                );
            }
        }
    }
}
