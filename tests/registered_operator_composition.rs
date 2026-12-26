//! Residual registered-operator composition through public HTTP and typed-builder seams.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use common::query_event_counter as read_counter;
use laravel::testing::prelude::*;
use laravel_lighthouse::query::{Condition, Operator};
use laravel_lighthouse::{
    AssertsGraphQL, Error, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests, ResolveInfo,
};
use serde_json::Value;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

fn capture_schema() -> Lighthouse {
    Lighthouse::new().schema_sdl(
        r#"type Query {
            keep(where: _ @whereConditions(columns: ["id"])): Boolean! @field(resolver: "Keep")
        } type Post { id: ID! }"#,
    )
}

#[laravel::test]
async fn registered_escaped_clones_retry_after_callback_error_without_losing_snapshot() {
    let saved = Arc::new(Mutex::new(Vec::<ResolveInfo>::new()));
    let captured = Arc::clone(&saved);
    let reject = Arc::new(AtomicBool::new(true));
    let rejecting = Arc::clone(&reject);
    let callbacks = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&callbacks);
    let scopes = Arc::new(AtomicUsize::new(0));
    let scoped = Arc::clone(&scopes);
    let lighthouse = capture_schema()
        .where_operator("MATCH", move |column, value| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            assert_eq!(column, "id");
            assert_eq!(value, Some(&json!(1)));
            if rejecting.load(Ordering::SeqCst) {
                return Err(Error::client("Retryable callback rejection."));
            }
            Ok(Condition::eq(column, value.cloned().unwrap()))
        })
        .scope("Post", "original", move |query, args| {
            scoped.fetch_add(1, Ordering::SeqCst);
            assert_eq!(args["where"]["value"], 1);
            query.where_eq("published", true);
        })
        .resolver("Keep", move |mut info| {
            let original = info.clone();
            info.args.clear();
            captured.lock().unwrap().extend([info, original]);
            async { Ok(json!(true)) }
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let reads = read_counter(&app).await;
    app.graphql("{ keep(where: {column: ID, operator: MATCH, value: 1}) }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.keep", json!(true));
    assert_eq!(callbacks.load(Ordering::SeqCst), 0, "capture is not helper execution");
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let mut infos = std::mem::take(&mut *saved.lock().unwrap());
    assert_eq!(infos.len(), 2);
    app.scope(async || {
        let result = infos[0].enhance_builder(common::Post::query(), &["original"]);
        match result {
            Err(Error::Client(message)) => assert_eq!(message, "Retryable callback rejection."),
            Err(other) => panic!("unexpected callback error: {other}"),
            Ok(_) => panic!("registered callback rejection must not produce a fallback builder"),
        }
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(scopes.load(Ordering::SeqCst), 0, "callback error precedes scopes");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "callback error must not read");

    reject.store(false, Ordering::SeqCst);
    for (index, info) in infos.iter_mut().enumerate() {
        info.args
            .insert("where".into(), json!({"column":"id", "operator":"MATCH", "value":3}));
        for invocation in 1..=2 {
            let info = &*info;
            let ids = app
                .scope(async move || {
                    let base = common::Post::query()
                        .filter(common::Post::user_id.eq(1))
                        .order_by(common::Post::id);
                    let query = info
                        .enhance_builder(base, &["original"])
                        .expect("captured inputs remain reusable");
                    Ok::<_, laravel::Error>(query.get().await?.into_iter().map(|post| post.id).collect::<Vec<_>>())
                })
                .await
                .unwrap();
            assert_eq!(ids, [1], "mutated public args must not replace the captured input");
            let successes = index * 2 + invocation;
            assert_eq!(callbacks.load(Ordering::SeqCst), 1 + successes);
            assert_eq!(scopes.load(Ordering::SeqCst), successes);
            assert_eq!(reads.load(Ordering::SeqCst), successes);
        }
    }
}

#[laravel::test]
async fn registered_escaped_info_defers_depth_admission_until_helper_and_keeps_rejection_local() {
    let saved = Arc::new(Mutex::new(Vec::<ResolveInfo>::new()));
    let captured = Arc::clone(&saved);
    let callbacks = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&callbacks);
    let scopes = Arc::new(AtomicUsize::new(0));
    let scoped = Arc::clone(&scopes);
    let lighthouse = capture_schema()
        .where_operator("MATCH", move |column, value| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            Ok(Condition::eq(column, value.cloned().unwrap()))
        })
        .scope("Post", "tracked", move |_, _| {
            scoped.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Keep", move |info| {
            captured.lock().unwrap().push(info);
            async { Ok(json!(true)) }
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let reads = read_counter(&app).await;
    let shallow = json!({"column":"ID", "operator":"MATCH", "value":1});
    let mut deep = shallow.clone();
    for _ in 1..17 {
        deep = json!({"AND":[deep]});
    }
    let request = "query($w: QueryKeepWhereWhereConditions) { keep(where: $w) }";
    app.graphql_with(request, json!({"w":deep}))
        .await
        .assert_graphql_ok()
        .assert_json_path("data.keep", json!(true));
    let mut info = saved
        .lock()
        .unwrap()
        .pop()
        .expect("deep request must reach capture resolver");
    info.args.insert("where".into(), shallow.clone());
    for _ in 0..2 {
        app.scope(async || {
            match info.enhance_builder(common::Post::query(), &["tracked"]) {
                Err(Error::Client(message)) => {
                    assert_eq!(message, "Query enhancement input nesting exceeds supported depth.");
                }
                Err(other) => panic!("unexpected depth error: {other}"),
                Ok(_) => panic!("changing public args must not bypass captured depth admission"),
            }
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();
    }
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    app.graphql_with(request, json!({"w":shallow}))
        .await
        .assert_graphql_ok()
        .assert_json_path("data.keep", json!(true));
    let info = saved.lock().unwrap().pop().expect("fresh shallow capture");
    let ids = app
        .scope(async move || {
            let query = info
                .enhance_builder(common::Post::query(), &["tracked"])
                .expect("fresh shallow inputs");
            Ok::<_, laravel::Error>(query.get().await?.into_iter().map(|post| post.id).collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(ids, [1]);
    assert_eq!(callbacks.load(Ordering::SeqCst), 1);
    assert_eq!(scopes.load(Ordering::SeqCst), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn registered_spread_and_middleware_keep_immutable_scope_args_and_per_call_order() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let record = |name: &'static str| {
        let trace = Arc::clone(&trace);
        move || trace.lock().unwrap().push(name)
    };
    let (leaf, first, second, global_one, global_two) = (
        record("leaf"),
        record("first"),
        record("second"),
        record("global_one"),
        record("global_two"),
    );
    let expected_args = json!({
        "title":"Rust tips",
        "where":{"column":"id", "operator":"MATCH", "value":1}
    });
    let first_args = expected_args.clone();
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                report(input: Filter! @spread, where: _ @whereConditions(columns: ["id"])): Report! @field(resolver: "Report")
            }
            input Filter {
                requested: String! @eq(key: "title") @rename(attribute: "title")
            }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
        )
        .where_operator("MATCH", move |column, value| {
            leaf();
            assert_eq!(column, "id");
            assert_eq!(value, Some(&json!(1)));
            Ok(Condition::eq(column, value.cloned().unwrap()))
        })
        .scope("Post", "first", move |query, args| {
            first();
            assert_eq!(args, &first_args);
            query.where_eq("published", true);
        })
        .scope("Post", "second", move |query, args| {
            second();
            assert_eq!(args, &expected_args);
            query.where_eq("status", "published");
        })
        .global_scope("Post", "one", move |query| {
            global_one();
            query.filter(Condition::compare("votes", Operator::Ge, 0));
        })
        .global_scope("Post", "two", move |query| {
            global_two();
            query.filter(Condition::compare("id", Operator::Ne, 999));
        })
        .field_middleware(|mut info, next| {
            Box::pin(async move {
                if info.parent_type() == "Query" && info.field_name() == "report" {
                    assert_eq!(info.args["title"], "Rust tips");
                    info.root = Some(json!({"forwarded":true}).as_object().unwrap().clone());
                }
                next.run(info).await
            })
        })
        .resolver("Report", |mut info| async move {
            assert_eq!(info.root.as_ref().unwrap()["forwarded"], true);
            assert_eq!(info.args, json!({
                "title":"Rust tips", "where":{"column":"id", "operator":"MATCH", "value":1}
            }).as_object().unwrap().clone());
            info.args.clear();
            let count = info.enhance_builder(
                common::Post::query().filter(common::Post::user_id.eq(1)),
                &["first", "second"],
            )?;
            let total = count.count().await.map_err(Error::internal)?;
            let rows = info.enhance_builder(
                common::Post::query().filter(common::Post::user_id.eq(1)).order_by(common::Post::id),
                &["first", "second"],
            )?;
            let rows = rows.get().await.map_err(Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let reads = read_counter(&app).await;
    app.graphql(
        r#"{ out: report(input: {requested: "Rust tips"}, where: {column: ID, operator: MATCH, value: 1}) {
        rows { id } total
    } }"#,
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.out", json!({"rows":[{"id":"1"}],"total":1}));
    assert_eq!(
        *trace.lock().unwrap(),
        [
            "leaf",
            "first",
            "second",
            "global_one",
            "global_two",
            "leaf",
            "first",
            "second",
            "global_one",
            "global_two"
        ],
        "one serialized resolver: callbacks, explicit scopes, then insertion-ordered globals per helper call"
    );
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn registered_overlapping_aliases_keep_user_context_and_independent_count_data_fences() {
    tokio::task_local! {
        static INVOCATION: (String, &'static str, AtomicUsize);
    }
    let barrier = Arc::new(tokio::sync::Barrier::new(4));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let dispatched = Arc::clone(&seen);
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                report(slot: Int!, where: _ @whereConditions(columns: ["id"])): Report! @field(resolver: "Report")
            } type Report { rows: [Post!]! total: Int! owner: Int! } type Post { id: ID! }"#,
        )
        .where_operator("WIDE", move |column, value| {
            assert_eq!(column, "id");
            let marker = value.and_then(Value::as_str).unwrap();
            INVOCATION.with(|(expected, phase, calls)| {
                assert_eq!(marker, expected, "{phase} callback must belong to this alias/user");
                assert_eq!(
                    calls.fetch_add(1, Ordering::SeqCst),
                    0,
                    "exactly one callback per {phase} invocation"
                );
            });
            dispatched.lock().unwrap().push(marker.to_owned());
            // A true returned predicate makes the caller's owner and pagination fences decisive.
            Ok(Condition::All(Vec::new()))
        })
        .resolver("Report", move |mut info| {
            let barrier = Arc::clone(&barrier);
            async move {
                let owner = info.context.user().unwrap().attributes()["id"].as_i64().unwrap();
                let slot = info.args["slot"].as_u64().unwrap();
                let marker = info.args["where"]["value"].as_str().unwrap().to_owned();
                assert_eq!(marker, format!("u{owner}s{slot}"));
                info.args.clear();
                barrier.wait().await;
                assert_eq!(info.context.user().unwrap().attributes()["id"], owner);
                let count = INVOCATION.sync_scope((marker.clone(), "count", AtomicUsize::new(0)), || {
                    let query =
                        info.enhance_builder(common::Post::query().filter(common::Post::user_id.eq(owner)), &[])?;
                    INVOCATION.with(|(_, _, calls)| assert_eq!(calls.load(Ordering::SeqCst), 1));
                    Ok::<_, Error>(query)
                })?;
                let total = count.count().await.map_err(Error::internal)?;
                let rows = INVOCATION.sync_scope((marker, "data", AtomicUsize::new(0)), || {
                    let query = info.enhance_builder(
                        common::Post::query()
                            .filter(common::Post::user_id.eq(owner))
                            .order_by(common::Post::id.desc())
                            .limit(1)
                            .offset(slot),
                        &[],
                    )?;
                    INVOCATION.with(|(_, _, calls)| assert_eq!(calls.load(Ordering::SeqCst), 1));
                    Ok::<_, Error>(query)
                })?;
                let rows = rows.get().await.map_err(Error::internal)?;
                Ok(json!({"rows":rows,"total":total,"owner":owner}))
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .auth::<common::User>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let first = common::user(&app, 1).await;
    let second = common::user(&app, 2).await;
    let request = |owner: i64| {
        format!(
        "{{ last: report(slot: 0, where: {{column: ID, operator: WIDE, value: \"u{owner}s0\"}}) {{ rows {{id}} total owner }}
            first: report(slot: 1, where: {{column: ID, operator: WIDE, value: \"u{owner}s1\"}}) {{ rows {{id}} total owner }} }}"
    )
    };
    let a = request(1);
    let b = request(2);
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(app.graphql(&a).acting_as(&first), app.graphql(&b).acting_as(&second))
    })
    .await
    .expect("four aliases must overlap and finish within the bounded test");
    a.assert_graphql_ok()
        .assert_json_path("data.last", json!({"rows":[{"id":"2"}],"total":2,"owner":1}))
        .assert_json_path("data.first", json!({"rows":[{"id":"1"}],"total":2,"owner":1}));
    b.assert_graphql_ok()
        .assert_json_path("data.last", json!({"rows":[{"id":"4"}],"total":2,"owner":2}))
        .assert_json_path("data.first", json!({"rows":[{"id":"3"}],"total":2,"owner":2}));
    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(seen, ["u1s0", "u1s0", "u1s1", "u1s1", "u2s0", "u2s0", "u2s1", "u2s1"]);
}

#[laravel::test]
async fn registered_native_and_helper_match_identical_supported_inputs() {
    let callbacks = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&callbacks);
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                native(owner: Int! @eq(key: "user_id"), where: _ @whereConditions(columns: ["id", "published"]),
                    sort: _ @orderBy(columns: ["id"])): [Post!]! @all(model: "Post")
                report(owner: Int! @eq(key: "user_id"), where: _ @whereConditions(columns: ["id", "published"]),
                    sort: _ @orderBy(columns: ["id"])): Report! @field(resolver: "Report")
            } type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
        )
        .where_operator("MATCH", move |column, value| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            Ok(Condition::eq(column, value.cloned().unwrap()))
        })
        .resolver("Report", |info| async move {
            let count = info.enhance_builder(common::Post::query(), &[])?;
            let total = count.count().await.map_err(Error::internal)?;
            let rows = info.enhance_builder(common::Post::query(), &[])?;
            let rows = rows.get().await.map_err(Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    for (arguments, expected_rows, leaves) in [
        (
            "owner: 1, where: {column: ID, operator: MATCH, value: 2}, sort: {column: ID, order: DESC}",
            json!([{"id":"2"}]),
            1,
        ),
        (
            "owner: 1, where: {OR: [{column: ID, operator: MATCH, value: 1}, {column: ID, operator: MATCH, value: 2}]}, sort: {column: ID, order: DESC}",
            json!([{"id":"2"},{"id":"1"}]),
            2,
        ),
        (
            "owner: 2, where: {AND: [{column: PUBLISHED, operator: MATCH, value: true}, {column: ID, operator: GTE, value: 1}]}, sort: {column: ID, order: DESC}",
            json!([{"id":"3"}]),
            1,
        ),
        (
            "owner: 2, where: {AND: [{column: PUBLISHED, operator: MATCH, value: true}, {column: ID, operator: GTE, value: 4}]}, sort: {column: ID, order: DESC}",
            json!([]),
            1,
        ),
        (
            "owner: 1, where: {column: ID, operator: MATCH, value: 99}, sort: {column: ID, order: DESC}",
            json!([]),
            1,
        ),
    ] {
        let before = callbacks.load(Ordering::SeqCst);
        let response = app
            .graphql(&format!(
                "{{ baseline: native({arguments}) {{ id }} enhanced: report({arguments}) {{ rows {{ id }} total }} }}"
            ))
            .await;
        response.assert_graphql_ok();
        let result = response.json();
        assert_eq!(result["data"]["baseline"], expected_rows, "{arguments}: {result}");
        assert_eq!(
            result["data"]["enhanced"]["rows"], result["data"]["baseline"],
            "{arguments}: {result}"
        );
        assert_eq!(
            result["data"]["enhanced"]["total"],
            json!(expected_rows.as_array().unwrap().len())
        );
        assert_eq!(
            callbacks.load(Ordering::SeqCst) - before,
            leaves * 3,
            "one native query and two independently enhanced builders; no cross-field ordering claim"
        );
    }
}
