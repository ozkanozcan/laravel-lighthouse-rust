//! Opt-in typed builder enhancement through the public HTTP/SQLite seam.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[laravel::test]
async fn custom_report_enhances_caller_builder_with_explicit_scopes() {
    use laravel::db::{self, values};

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { report: PublicationReport! @field(resolver: "Report") }
            type PublicationReport { rows: [Post!]! total: Int! }
            type Post { id: ID! }
            "#,
        )
        .scope("Post", "eligible", |query, _| {
            query.where_eq("published", true);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let query = info.enhance_builder(query, &["eligible"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({ "rows": rows, "total": total }))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id: 1, title: "Distinctive", body: None::<String>, votes: 10, published: true, status: "published", tags: None::<String> },
                values! { user_id: 1, title: "Unpublished", body: None::<String>, votes: 10, published: false, status: "draft", tags: None::<String> },
            ])
            .await
    }).await.expect("report alternatives should be inserted");

    let response = app.graphql("{ report { rows { id } total } }").await;
    response.assert_ok().assert_graphql_ok().assert_json_path(
        "data.report",
        json!({ "rows": [{ "id": "1" }, { "id": "5" }], "total": 2 }),
    );
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn custom_report_enhances_caller_builder_for_changed_input() {
    use laravel::db::{self, values};

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { report(title: String! @eq): PublicationReport! @field(resolver: "Report") }
            type PublicationReport { rows: [Post!]! total: Int! }
            type Post { id: ID! }
            "#,
        )
        .scope("Post", "eligible", |query, _| {
            query.where_eq("published", true);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let query = info.enhance_builder(query, &["eligible"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({ "rows": rows, "total": total }))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id: 1, title: "Distinctive", body: None::<String>, votes: 10, published: true, status: "published", tags: None::<String> },
                values! { user_id: 1, title: "Unpublished", body: None::<String>, votes: 10, published: false, status: "draft", tags: None::<String> },
            ])
            .await
    }).await.expect("report alternatives should be inserted");

    let response = app
        .graphql(r#"{ report(title: "Distinctive") { rows { id } total } }"#)
        .await;
    response
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({ "rows": [{ "id": "5" }], "total": 1 }));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

fn enhancement_lighthouse(arguments: &str) -> laravel_lighthouse::Lighthouse {
    let arguments = if arguments.is_empty() {
        String::new()
    } else {
        format!("({arguments})")
    };
    laravel_lighthouse::Lighthouse::new()
        .schema_sdl(format!(
            r#"type Query {{ report{arguments}: Report @field(resolver: "Report") }}
            type Report {{ rows: [Post!]! total: Int! }} type Post {{ id: ID! }}"#,
        ))
        .resolver("Report", |info| enhanced_post_report(info, &[]))
}

async fn enhanced_post_report(
    info: laravel_lighthouse::ResolveInfo,
    scopes: &[&str],
) -> laravel_lighthouse::Result<Value> {
    let query = common::Post::query()
        .filter(common::Post::user_id.eq(1))
        .order_by(common::Post::id);
    let query = info.enhance_builder(query, scopes)?;
    let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
    let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
    Ok(json!({ "rows": rows, "total": total }))
}

#[laravel::test]
async fn enhancement_rebinding_requires_fresh_canonical_provenance() {
    use laravel_lighthouse::LighthouseServiceProvider;

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("").resolver("Report", move |info| {
        calls.fetch_add(1, Ordering::SeqCst);
        enhanced_post_report(info, &[])
    });
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .model_as::<common::Post>("Post");
    let app = common::app_from(common::configure_with(provider)).await;
    let response = app.graphql("{ report { rows { id } total } }").await;
    response
        .assert_ok()
        .assert_graphql_error_message("Internal server error");
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

async fn enhancement_read_counter(
    app: &laravel::foundation::Application,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    app.graphql("{ __typename }").await.assert_graphql_ok();
    let reads = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&reads);
    app.scope(async || {
        laravel::db::listen(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
        });
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    reads
}

#[laravel::test]
async fn enhancement_provenance_reconciliation_preserves_no_helper_paths() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::atomic::Ordering;

    for mode in 0..9 {
        let lighthouse = if mode == 8 {
            enhancement_lighthouse("").schema_sdl(
                r#"type Query { report: Report @field(resolver: "Report") }
                type Report { rows: [Post!]! total: Int! } type Post @model(table: "users") { id: ID! }"#,
            )
        } else {
            enhancement_lighthouse("")
        };
        let provider = LighthouseServiceProvider::new(lighthouse);
        let provider = match mode {
            0 => provider.model::<common::Post>(),
            1 => provider,
            2 => provider.model_as::<common::Post>("Alias"),
            3 => provider
                .model::<common::Post>()
                .configure(|l| l.model_table("Post", "users", "id")),
            4 => provider
                .model::<common::Post>()
                .configure(|l| l.model_table("Post", "posts", "user_id")),
            5 => provider.model_as::<common::Post>("Post").model::<common::Post>(),
            6 => provider
                .model::<common::Post>()
                .configure(|l| l.model_table("Post", "posts", "id")),
            7 => provider.model::<common::Post>().model_as::<common::User>("Post"),
            _ => provider.model::<common::Post>(),
        };
        let app = common::app_from(common::configure_with(provider)).await;
        let reads = enhancement_read_counter(&app).await;
        let response = app.graphql("{ report { rows { id } total } }").await;
        if mode == 0 || mode == 5 {
            response.assert_graphql_ok().assert_json_path("data.report.total", 2);
            assert_eq!(reads.load(Ordering::SeqCst), 2);
        } else {
            response.assert_graphql_error_message("Internal server error");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "mode {mode} must reject before reads");
        }
    }

    let lighthouse = enhancement_lighthouse("").schema_sdl(
        r#"
        type Query {
            report: Report @field(resolver: "Report")
            native: [Post!]! @all(model: "Alias")
        }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model_as::<common::Post>("Alias");
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql("{ native { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.native", json!([{"id":"1"},{"id":"2"},{"id":"3"},{"id":"4"}]));
}

#[laravel::test]
async fn enhancement_scopes_deletion_and_independent_queries_preserve_caller_state() {
    use laravel::db::{self, values};
    use laravel_lighthouse::{
        LighthouseServiceProvider,
        query::{Condition, Operator},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let named = Arc::new(AtomicUsize::new(0));
    let global = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&named);
    let g = Arc::clone(&global);
    let lighthouse = enhancement_lighthouse("")
        .scope("Post", "eligible", move |q, args| {
            assert_eq!(args, &json!({}));
            n.fetch_add(1, Ordering::SeqCst);
            q.where_eq("published", true);
        })
        .global_scope("Post", "visible", move |q| {
            g.fetch_add(1, Ordering::SeqCst);
            q.filter(Condition::compare("votes", Operator::Ge, 0));
        })
        .resolver("Report", |info| async move {
            let base = common::Post::query()
                .filter(common::Post::user_id.eq(1))
                .order_by(common::Post::id.desc());
            let count = info.enhance_builder(base.clone(), &["eligible"])?;
            let rows = info.enhance_builder(base.limit(1).offset(1), &["eligible"])?;
            let total = count.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = rows.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts").insert([
            values! { user_id: 1, title: "Hidden", votes: -1, published: true, status: "published", deleted_at: None::<String> },
            values! { user_id: 1, title: "Deleted", votes: 10, published: true, status: "published", deleted_at: Some("2026-12-01 00:00:00") },
            values! { user_id: 1, title: "Draft", votes: 10, published: false, status: "draft", deleted_at: None::<String> },
            values! { user_id: 2, title: "Other owner", votes: 10, published: true, status: "published", deleted_at: None::<String> },
            values! { user_id: 1, title: "Second", votes: 10, published: true, status: "published", deleted_at: None::<String> },
        ]).await
    }).await.unwrap();
    let reads = enhancement_read_counter(&app).await;
    app.graphql("{ report { rows { id } total } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":2}));
    assert_eq!(named.load(Ordering::SeqCst), 2);
    assert_eq!(global.load(Ordering::SeqCst), 2);
    assert_eq!(reads.load(Ordering::SeqCst), 2, "enhancement must not add reads");

    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"type Query { report: UserReport! @field(resolver: "Users") }
            type UserReport { rows: [User!]! total: Int! } type User { id: ID! }"#,
        )
        .global_scope("User", "visible", |q| {
            q.filter(Condition::compare("id", Operator::Le, 2));
        })
        .resolver("Users", |info| async move {
            let query = info.enhance_builder(common::User::query().order_by(common::User::id), &[])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql("{ report { rows { id } total } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"},{"id":"2"}],"total":2}));
}

#[laravel::test]
async fn enhancement_rejects_unsupported_operations_before_scopes_or_reads() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    for (argument, supplied) in [
        (
            r#"title: String @where(operator: "=")"#,
            r#"(title: "private-marker-987")"#,
        ),
        ("mode: String @trashed", r#"(mode: "WITH")"#),
        (
            r#"disabled: Boolean @withoutGlobalScopes(names: ["visible"])"#,
            "(disabled: true)",
        ),
        ("take: Int @limit", "(take: 2)"),
        (r#"where: _ @whereConditions(columns: ["title"])"#, ""),
        (
            r#"title: String @eq(key: "not_a_column")"#,
            r#"(title: "private-marker-987")"#,
        ),
        ("title: String @neq", r#"(title: "private-marker-987")"#),
        (r#"sort: _ @orderBy(columns: ["id"])"#, ""),
        ("empty: Boolean @whereNull(key: \"body\")", "(empty: true)"),
    ] {
        for debug in [false, true] {
            let entered = Arc::new(AtomicUsize::new(0));
            let scopes = Arc::new(AtomicUsize::new(0));
            let calls = Arc::clone(&entered);
            let applied = Arc::clone(&scopes);
            let lighthouse = enhancement_lighthouse(argument)
                .global_scope("Post", "visible", move |_| {
                    applied.fetch_add(1, Ordering::SeqCst);
                })
                .resolver("Report", move |info| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    enhanced_post_report(info, &[])
                });
            let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
            let app = common::app_from(
                common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", if debug { "true" } else { "false" }),
            )
            .await;
            let reads = enhancement_read_counter(&app).await;
            let response = app
                .graphql(&format!("{{ report{supplied} {{ rows {{ id }} total }} }}"))
                .await;
            response
                .assert_ok()
                .assert_graphql_error_message("Internal server error");
            assert_eq!(entered.load(Ordering::SeqCst), 1, "must reach callback: {argument}");
            assert_eq!(scopes.load(Ordering::SeqCst), 0);
            assert_eq!(reads.load(Ordering::SeqCst), 0);
            let result = response.json();
            assert!(!result.to_string().contains("private-marker-987"));
            if !debug {
                assert!(result["errors"][0]["extensions"]["debugMessage"].is_null());
            }
        }
    }
}

#[laravel::test]
async fn enhancement_rejects_scope_mutation_and_unknown_columns_before_reads() {
    use laravel_lighthouse::{
        LighthouseServiceProvider,
        query::{Condition, Order, Trashed},
    };
    use std::sync::atomic::Ordering;

    for mode in 0..12 {
        let lighthouse = enhancement_lighthouse("title: String @eq")
            .scope("Post", "checked", move |q, _| match mode {
                0 => q.conditions.clear(),
                1 => q.conditions[0] = Condition::eq("title", "different"),
                2 => q.table = "users".into(),
                3 => q.trashed = Trashed::With,
                4 => q.limit = Some(1),
                5 => q.offset = Some(1),
                6 => q.orders.push(Order {
                    column: "id".into(),
                    descending: true,
                }),
                7 => q.conditions.push(Condition::eq("missing_column", 1)),
                8 => q
                    .conditions
                    .push(Condition::Any(vec![Condition::eq("published", true)])),
                _ => {
                    q.where_eq("published", true);
                }
            })
            .global_scope("Post", "global", move |q| {
                if mode == 10 {
                    q.conditions.clear();
                }
            })
            .resolver("Report", move |info| async move {
                enhanced_post_report(info, &[if mode == 11 { "missing" } else { "checked" }]).await
            });
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider)).await;
        let reads = enhancement_read_counter(&app).await;
        let response = app
            .graphql(r#"{ report(title: "Rust tips") { rows { id } total } }"#)
            .await;
        if mode == 9 {
            response
                .assert_graphql_ok()
                .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
            assert_eq!(reads.load(Ordering::SeqCst), 2);
        } else {
            response.assert_graphql_error_message("Internal server error");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "scope mode {mode}");
        }
    }
}

#[laravel::test]
async fn enhancement_preserves_prepared_spread_rename_and_immutable_scope_arguments() {
    use laravel_lighthouse::LighthouseServiceProvider;

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            type Query { report(input: ReportFilter! @spread): Report @field(resolver: "Report") }
            input ReportFilter { requested: String! @eq(key: "title") @rename(attribute: "title") }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scope("Post", "eligible", |q, args| {
            assert_eq!(args, &json!({"title":"Rust tips"}));
            q.where_eq("published", true);
        })
        .resolver("Report", move |mut info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(info.args, json!({"title":"Rust tips"}).as_object().unwrap().clone());
                info.args
                    .insert("title".into(), json!("mutated after native preparation"));
                enhanced_post_report(info, &["eligible"]).await
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let response = app
        .graphql_with(
            "query($filter: ReportFilter!) { aliased: report(input: $filter) { rows { id } total } }",
            json!({"filter":{"requested":"Rust tips"}}),
        )
        .await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.aliased", json!({"rows":[{"id":"1"}],"total":1}));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn enhancement_values_preserve_null_omission_defaults_and_bound_json() {
    use laravel::db::{self, values};
    use laravel_lighthouse::LighthouseServiceProvider;

    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            scalar Any @scalar(class: "Any")
            type Query {
                report(body: Any @eq, votes: Float @eq, published: Boolean @eq): Report @field(resolver: "Report")
                defaulted(body: String = "Borrow wisely" @eq): Report @field(resolver: "Report")
            }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scalar("Any", |_| true);
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts").insert(values! { user_id: 1, title: "Structured", body: r#"{"k":1}"#, votes: 7, published: true, status: "published" }).await
    }).await.unwrap();
    for (query, path, expected) in [
        (
            "{ report { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"1"},{"id":"2"},{"id":"5"}],"total":3}),
        ),
        (
            "{ report(body: null) { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"2"}],"total":1}),
        ),
        (
            "{ report(body: {k: 1}) { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"5"}],"total":1}),
        ),
        (
            "{ report(votes: 10.0, published: true) { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"1"}],"total":1}),
        ),
        (
            "{ report(votes: -2) { rows { id } total } }",
            "report",
            json!({"rows":[],"total":0}),
        ),
        (
            "{ defaulted { rows { id } total } }",
            "defaulted",
            json!({"rows":[{"id":"1"}],"total":1}),
        ),
        (
            "{ defaulted(body: null) { rows { id } total } }",
            "defaulted",
            json!({"rows":[{"id":"2"}],"total":1}),
        ),
    ] {
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path(&format!("data.{path}"), expected);
    }
    for (value, id) in [(json!({"k":1}), "5"), (json!(" Borrow wisely "), "1"), (json!(""), "2")] {
        app.graphql_with(
            "query($body: Any) { report(body: $body) { rows { id } total } }",
            json!({"body":value}),
        )
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":id}],"total":1}));
    }
}

#[laravel::test]
async fn enhancement_preserves_native_scope_conventions_and_middleware_forwarding() {
    use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&seen);
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
            report(marker: String!): Report @field(resolver: "Report")
            native(marker: Int @scope(name: "seen")): [Post!]! @all(scopes: ["seen"])
        } type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
        )
        .scope("Post", "seen", move |_, args| {
            observed.lock().unwrap().push(args.clone());
        })
        .field_middleware(|mut info, next| {
            Box::pin(async move {
                if info.parent_type() == "Query" && info.field_name() == "report" {
                    info.root = Some(json!({"forwarded":true}).as_object().unwrap().clone());
                }
                next.run(info).await
            })
        })
        .resolver("Report", |info| async move {
            assert_eq!(info.root.as_ref().unwrap()["forwarded"], true);
            enhanced_post_report(info, &["seen"]).await
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql(r#"{ report(marker: "custom") { total } native(marker: 9) { id } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report.total", 2);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen.contains(&Value::Null));
    assert!(seen.contains(&json!(9)));
    assert!(seen.contains(&json!({"marker":"custom"})));
}

#[laravel::test]
async fn enhancement_isolates_overlapping_authenticated_requests_and_aliases() {
    use laravel_lighthouse::{LighthouseServiceProvider, query::Condition};
    use std::sync::Arc;

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let lighthouse = enhancement_lighthouse("title: String! @eq")
        .scope("Post", "eligible", |q, args| {
            assert!(args["title"] == "Rust tips" || args["title"] == "GraphQL 101");
            q.filter(Condition::eq("published", true));
        })
        .resolver("Report", move |info| {
            let barrier = Arc::clone(&barrier);
            async move {
                let owner = info.context.user().unwrap().attributes()["id"].as_i64().unwrap();
                let base = common::Post::query()
                    .filter(common::Post::user_id.eq(owner))
                    .order_by(common::Post::id);
                let query = info.enhance_builder(base, &["eligible"])?;
                barrier.wait().await;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .auth::<common::User>();
    let app = common::app_from(common::configure_with(provider)).await;
    let first = common::user(&app, 1).await;
    let second = common::user(&app, 2).await;
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(
            app.graphql_with(
                "query($title: String!) { alpha: report(title: $title) { rows { id } total } }",
                json!({"title":"Rust tips"})
            )
            .acting_as(&first),
            app.graphql_with(
                "query($title: String!) { beta: report(title: $title) { rows { id } total } }",
                json!({"title":"GraphQL 101"})
            )
            .acting_as(&second),
        )
    })
    .await
    .expect("both requests must overlap and complete");
    a.assert_graphql_ok()
        .assert_json_path("data.alpha", json!({"rows":[{"id":"1"}],"total":1}));
    b.assert_graphql_ok()
        .assert_json_path("data.beta", json!({"rows":[{"id":"3"}],"total":1}));
}

#[laravel::test]
async fn enhancement_keeps_admission_guards_and_resolver_overrides_separate() {
    use laravel_lighthouse::{DirectiveExtension, GraphQL, LighthouseServiceProvider, SchemaError};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let error = GraphQL::build(
        enhancement_lighthouse(r#"scope: Boolean @scope(name: "eligible")"#).scope("Post", "eligible", |_, _| {}),
    )
    .unwrap_err();
    assert!(matches!(error, SchemaError::Definition(_)));
    assert!(error.to_string().contains("model [Report]"));

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
        type Query { report: Report @field(resolver: "Report") @guard }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
        )
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &[])
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    app.graphql("{ report { total } }")
        .await
        .assert_graphql_error_message("Unauthenticated.");
    assert_eq!(entered.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    for builtin in [false, true] {
        let mut lighthouse = enhancement_lighthouse("");
        if builtin {
            lighthouse = lighthouse.directive(
                DirectiveExtension::resolver("directive @field(resolver: String!) on FIELD_DEFINITION", |_, info| {
                    enhanced_post_report(info, &[])
                })
                .override_builtin(),
            );
        } else {
            lighthouse = lighthouse
                .schema_sdl(
                    r#"
                type Query { report: Report @replacement }
                type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
            "#,
                )
                .directive(DirectiveExtension::resolver(
                    "directive @replacement on FIELD_DEFINITION",
                    |_, info| enhanced_post_report(info, &[]),
                ));
        }
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider)).await;
        let reads = enhancement_read_counter(&app).await;
        app.graphql("{ report { total } }")
            .await
            .assert_graphql_error_message("Internal server error");
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
}

#[laravel::test]
async fn enhancement_qualifies_only_canonical_columns_on_joined_model_queries() {
    use laravel::db::{self, col, values};
    use laravel_lighthouse::{
        LighthouseServiceProvider,
        query::{Condition, Operator},
    };

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("minimum: Int!, id: Int @eq")
        .scope("Post", "minimum", |query, args| {
            query.filter(Condition::compare("id", Operator::Ge, args["minimum"].clone()));
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .join("users", col("users.id").eq(col("posts.user_id")))
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::votes.desc());
                let query = info.enhance_builder(query, &["minimum"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert(values! {user_id:1,title:"Joined",votes:30,published:true,status:"published"})
            .await
    })
    .await
    .unwrap();
    let response = app.graphql("{ ranged: report(minimum: 2) { rows { id } total } exact: report(minimum: 1, id: 5) { rows { id } total } }").await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.ranged", json!({"rows":[{"id":"5"},{"id":"2"}],"total":2}))
        .assert_json_path("data.exact", json!({"rows":[{"id":"5"}],"total":1}));
    assert_eq!(entered.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_rejects_nonspread_recursive_eq_before_scopes_or_reads() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let entered = Arc::new(AtomicUsize::new(0));
    let scopes = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let named = Arc::clone(&scopes);
    let global = Arc::clone(&scopes);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            input Filter { title: String @eq next: Filter }
            type Query { report(input: Filter @spread): Report @field(resolver: "Report") }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scope("Post", "eligible", move |_, _| {
            named.fetch_add(1, Ordering::SeqCst);
        })
        .global_scope("Post", "visible", move |_| {
            global.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &["eligible"])
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    let response = app
        .graphql(r#"{ report(input: {next: {title: "Nested filter"}}) { rows { id } total } }"#)
        .await;
    response
        .assert_ok()
        .assert_graphql_error_message("Internal server error");
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn enhancement_preserves_recursive_plain_inputs_and_shared_input_types() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let scopes = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&scopes);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            input Plain { title: String next: Plain left: Leaf right: Leaf }
            input Leaf { note: String }
            type Query { report(input: Plain @spread): Report @field(resolver: "Report") }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scope("Post", "observed", move |query, args| {
            assert_eq!(
                args,
                &json!({"title":"Outer","next":{"title":"Inner"},"left":{"note":"L"},"right":{"note":"R"}})
            );
            observed.fetch_add(1, Ordering::SeqCst);
            query.where_eq("published", true);
        })
        .resolver("Report", |info| enhanced_post_report(info, &["observed"]));
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    app.graphql(r#"{ report(input: {title: "Outer", next: {title: "Inner"}, left: {note: "L"}, right: {note: "R"}}) { rows { id } total } }"#)
        .await.assert_ok().assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
    assert_eq!(scopes.load(Ordering::SeqCst), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_debug_excludes_private_captured_arguments() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const PRIVATE_MARKER: &str = "captured-only-value-417";
    const PUBLIC_CONTROL: &str = "visible-public-control";
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            type Query { report(title: String! @eq): DebugReport! @field(resolver: "Report") }
            type DebugReport {
                received: Boolean! publicVisible: Boolean! argsEmpty: Boolean!
                privateLeaked: Boolean! cloneLeaked: Boolean!
            }
        "#,
        )
        .resolver("Report", move |mut info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let received = info.args.get("title").and_then(Value::as_str) == Some(PRIVATE_MARKER);
                info.args.insert("public_control".to_owned(), json!(PUBLIC_CONTROL));
                let public_visible = format!("{info:?}").contains(PUBLIC_CONTROL);
                info.args.clear();
                let rendered = format!("{info:?}");
                let cloned = format!("{:?}", info.clone());
                Ok(json!({
                    "received": received, "publicVisible": public_visible, "argsEmpty": info.args.is_empty(),
                    "privateLeaked": rendered.contains(PRIVATE_MARKER), "cloneLeaked": cloned.contains(PRIVATE_MARKER)
                }))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = format!(
        r#"{{ report(title: "{PRIVATE_MARKER}") {{ received publicVisible argsEmpty privateLeaked cloneLeaked }} }}"#
    );
    app.graphql(&query)
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.report",
            json!({"received":true,"publicVisible":true,"argsEmpty":true,"privateLeaked":false,"cloneLeaked":false}),
        );
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}
