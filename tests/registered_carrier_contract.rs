//! Native carrier admission is distinct from typed-helper lowering; these are native Rust contracts, not PHP ports.

#[cfg(all(feature = "laravel", feature = "search"))]
mod common;

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, Condition, HasCondition, Operator, QuerySpec, TextPosition};
use laravel_lighthouse::{Context, DataSource, Error, GraphQL, Lighthouse, Mutation, MutationOutput, Row};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const CARRIERS: [&str; 8] = [
    "not",
    "has",
    "json_contains",
    "json_key",
    "json_length",
    "text",
    "qualified",
    "object_compare",
];
const WRAPPERS: [&str; 3] = ["direct", "true_or", "false_and"];
#[cfg(all(feature = "laravel", feature = "search"))]
const UNSUPPORTED: &str = "Query enhancement produced an unsupported registered condition.";

fn boundary_condition(column: &str, value: Option<&Value>) -> laravel_lighthouse::Result<Condition> {
    assert_eq!(column, "id");
    let value = value.expect("boundary fixture supplies an opaque object");
    let node = match value["carrier"].as_str().unwrap() {
        "not" => Condition::Not(Box::new(Condition::eq("id", 2))),
        "has" => Condition::Has(Box::new(HasCondition {
            column: "id".into(),
            related: QuerySpec::table("comments"),
            foreign: "commentable_id".into(),
            pivot: None,
            operator: Operator::Ge,
            amount: 1,
        })),
        // `body` is a known Post column. Its contents are never sent to SQLite's JSON functions here.
        "json_contains" => Condition::JsonContains {
            column: "body".into(),
            value: json!({"key": null}),
        },
        "json_key" => Condition::JsonHasKey { column: "body".into() },
        "json_length" => Condition::JsonLength {
            column: "body".into(),
            operator: Operator::Ge,
            value: json!(1),
        },
        "text" => Condition::Text {
            column: "title".into(),
            position: TextPosition::Contains,
            value: "%_".into(),
        },
        "qualified" => Condition::eq("posts.id", 1),
        "object_compare" => Condition::eq("id", json!({"opaque": 1})),
        other => panic!("unexpected boundary carrier: {other}"),
    };
    Ok(match value["wrap"].as_str().unwrap() {
        "direct" => node,
        "true_or" => Condition::Any(vec![Condition::All(Vec::new()), node]),
        "false_and" => Condition::All(vec![Condition::Any(Vec::new()), node]),
        other => panic!("unexpected boundary wrapper: {other}"),
    })
}

#[derive(Default)]
struct RecordingSource {
    queries: Mutex<Vec<(bool, QuerySpec)>>,
}

impl DataSource for RecordingSource {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
        self.queries.lock().unwrap().push((false, query));
        Box::pin(async { Ok(Vec::new()) })
    }

    fn aggregate(
        &self,
        query: QuerySpec,
        function: Aggregate,
        column: String,
        group_by: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        assert_eq!(function, Aggregate::Count);
        assert_eq!(column, "*");
        assert_eq!(group_by, None);
        self.queries.lock().unwrap().push((true, query));
        Box::pin(async { Ok(vec![(Value::Null, json!(0))]) })
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
        Box::pin(async {
            Err(Error::internal(
                "Read-only recording fixture does not implement mutations.",
            ))
        })
    }
}

#[tokio::test]
async fn registered_native_delivers_helper_rejected_carriers_unchanged_to_select_and_count() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type Query {
                    rows(where: _ @whereConditions(columns: ["id"])): [Post!]! @all(model: "Post")
                    total(where: _ @whereConditions(columns: ["id"])): Int! @count(model: "Post")
                }
                type Post { id: ID! }
            "#,
            )
            .where_operator("CARRIER", boundary_condition),
    )
    .unwrap();
    let source = Arc::new(RecordingSource::default());
    for carrier in CARRIERS {
        for wrap in WRAPPERS {
            let payload = json!({"carrier": carrier, "wrap": wrap});
            let expected = Condition::All(vec![boundary_condition("id", Some(&payload)).unwrap()]);
            for variable in [false, true] {
                let literal = format!("{{carrier: \"{carrier}\", wrap: \"{wrap}\"}}");
                let value = if variable { "$payload" } else { &literal };
                let prefix = if variable { "query($payload: Mixed)" } else { "" };
                let request = laravel_lighthouse::Request::new(format!(
                    "{prefix} {{ rows(where: {{column: ID, operator: CARRIER, value: {value}}}) {{ id }} \
                     total(where: {{column: ID, operator: CARRIER, value: {value}}}) }}"
                ))
                .variables(laravel_lighthouse::Variables::from_json(json!({"payload": payload})));
                let response = graphql.execute_json(request, Context::new(source.clone())).await;
                assert_eq!(
                    response,
                    json!({"data": {"rows": [], "total": 0}}),
                    "{carrier}/{wrap}/{variable}"
                );
                let queries = std::mem::take(&mut *source.queries.lock().unwrap());
                assert_eq!(queries.len(), 2, "one select and one independent aggregate");
                assert_eq!(queries.iter().filter(|(count, _)| *count).count(), 1);
                for (_, query) in queries {
                    assert_eq!(query.table, "posts");
                    assert_eq!(query.conditions, vec![expected.clone()], "{carrier}/{wrap}/{variable}");
                }
            }
        }
    }
    // This source records admission only. It neither evaluates these predicates nor proves SQL/driver support.
}

#[cfg(all(feature = "laravel", feature = "search"))]
mod http {
    use super::{CARRIERS, UNSUPPORTED, WRAPPERS, boundary_condition, common};
    use common::read_query_counter as read_counter;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::query::{Condition, Operator};
    use laravel_lighthouse::{AssertsGraphQL, Error, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
    use serde_json::Value;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    fn shifted_window(column: &str, value: Option<&Value>) -> laravel_lighthouse::Result<Condition> {
        assert_eq!(column, "votes");
        let low = value
            .and_then(|value| value["start"].as_i64())
            .and_then(|value| value.checked_add(5));
        let high = low
            .zip(value.and_then(|value| value["width"].as_i64()))
            .and_then(|(low, width)| low.checked_add(width));
        let (Some(low), Some(high)) = (low, high) else {
            return Err(Error::client("SHIFT_WINDOW needs safe integer start and width."));
        };
        Ok(Condition::Any(vec![
            Condition::Between {
                column: column.into(),
                low: json!(low),
                high: json!(high),
                negate: false,
            },
            Condition::is_in("id", vec![json!(4), json!(10)]),
        ]))
    }

    #[laravel::test]
    async fn registered_transformed_window_matches_native_helper_parent_totals_and_pages() {
        let lighthouse = Lighthouse::new()
            .schema_sdl(
                r#"
                type Query {
                    native(owner: Int! @eq(key: "user_id"), where: _ @whereConditions(columns: ["votes"])):
                        [Post!]! @paginate(model: "Post", defaultCount: 1, scopes: ["published"])
                        @orderBy(column: "id")
                    report(owner: Int!, page: Int!, where: _ @whereConditions(columns: ["votes"])):
                        Report! @field(resolver: "Report")
                    user(id: ID! @eq): User @find
                }
                type User {
                    id: ID!
                    posts(where: _ @whereConditions(columns: ["votes"])): [Post!]!
                        @hasMany(type: PAGINATOR, defaultCount: 1, scopes: ["published"]) @orderBy(column: "id")
                }
                type Post { id: ID! }
                type Report { rows: [Post!]! total: Int! }
            "#,
            )
            .where_operator("SHIFT_WINDOW", shifted_window)
            .scope("Post", "published", |query, _| {
                query.where_eq("published", true);
            })
            .global_scope("Post", "visible", |query| {
                query.filter(Condition::compare("id", Operator::Ne, 7));
            })
            .resolver("Report", |info| async move {
                let owner = info.args["owner"].as_i64().unwrap();
                let page = info.args["page"].as_u64().unwrap();
                let count = info.enhance_builder(
                    common::Post::query().filter(common::Post::user_id.eq(owner)),
                    &["published"],
                )?;
                let total = count.count().await.map_err(Error::internal)?;
                let rows = info.enhance_builder(
                    common::Post::query()
                        .filter(common::Post::user_id.eq(owner))
                        .order_by(common::Post::id)
                        .limit(1)
                        .offset(page - 1),
                    &["published"],
                )?;
                let rows = rows.get().await.map_err(Error::internal)?;
                Ok(json!({"rows": rows, "total": total}))
            });
        let provider = LighthouseServiceProvider::new(lighthouse)
            .model::<common::User>()
            .model::<common::Post>();
        let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
        app.scope(async || {
            laravel::db::table("posts").insert([
                laravel::db::values! { user_id: 1, title: "Second visible", votes: 12, published: true },
                laravel::db::values! { user_id: 2, title: "Other parent", votes: 12, published: true },
                laravel::db::values! { user_id: 1, title: "Hidden match", votes: 12, published: true },
                laravel::db::values! { user_id: 1, title: "Outside shifted window", votes: 999, published: true },
                                laravel::db::values! { user_id: 1, title: "Inside window but outside explicit OR", votes: 14, published: true },
                                laravel::db::values! { user_id: 1, title: "Visible fallback outside window", votes: 30, published: true },
            ]).await?;
            Ok::<_, laravel::Error>(())
        }).await.unwrap();
        for (owner, page, expected_rows, total) in [
            (1, 1, json!([{"id":"1"}]), 3),
            (1, 2, json!([{"id":"5"}]), 3),
            (1, 3, json!([{"id":"10"}]), 3),
            (1, 4, json!([]), 3),
            (2, 1, json!([{"id":"6"}]), 1),
            (2, 2, json!([]), 1),
            (3, 1, json!([]), 0),
        ] {
            for variable in [false, true] {
                let payload = if variable { "$payload" } else { "{start: 0, width: 10}" };
                let prefix = if variable { "query($payload: Mixed)" } else { "" };
                let where_input = format!(
                    "{{AND: [{{column: VOTES, operator: SHIFT_WINDOW, value: {payload}}}, \
                    {{OR: [{{column: VOTES, value: 10}}, {{column: VOTES, value: 12}}, {{column: VOTES, value: 1}}, {{column: VOTES, value: 20}}, {{column: VOTES, value: 999}}, {{column: VOTES, value: 30}}]}}]}}"
                );
                let request = format!(
                    "{prefix} {{
                    baseline: native(owner: {owner}, first: 1, page: {page}, where: {where_input})
                        {{ data {{ id }} paginatorInfo {{ total }} }}
                    enhanced: report(owner: {owner}, page: {page}, where: {where_input}) {{ rows {{ id }} total }}
                    parent: user(id: {owner}) {{ posts(first: 1, page: {page}, where: {where_input})
                        {{ data {{ id }} paginatorInfo {{ total }} }} }}
                }}"
                );
                let response = app
                    .graphql_with(&request, json!({"payload": {"start":0, "width":10}}))
                    .await;
                response.assert_graphql_ok();
                let result = response.json();
                assert_eq!(
                    result["data"]["baseline"]["data"], expected_rows,
                    "owner={owner}, page={page}, variable={variable}: {result}"
                );
                assert_eq!(result["data"]["baseline"]["paginatorInfo"]["total"], total);
                assert_eq!(
                    result["data"]["enhanced"],
                    json!({"rows": expected_rows, "total": total})
                );
                assert_eq!(result["data"]["parent"]["posts"], result["data"]["baseline"]);
            }
        }
    }

    #[laravel::test]
    async fn registered_null_presence_and_trusted_output_columns_match_but_input_columns_stay_closed() {
        let callbacks = Arc::new(AtomicUsize::new(0));
        let dispatched = Arc::clone(&callbacks);
        let entered = Arc::new(AtomicUsize::new(0));
        let reached = Arc::clone(&entered);
        let lighthouse = Lighthouse::new()
            .schema_sdl(
                r#"
                type Query {
                    native(where: _ @whereConditions(columns: ["id"])): [Post!]!
                        @all(model: "Post") @where(key: "user_id", value: 1) @orderBy(column: "id")
                    report(where: _ @whereConditions(columns: ["id"])): Report! @field(resolver: "Report")
                }
                type Post { id: ID! } type Report { rows: [Post!]! total: Int! }
            "#,
            )
            .where_operator("PRESENCE", move |column, value| {
                dispatched.fetch_add(1, Ordering::SeqCst);
                assert_eq!(column, "id");
                assert!(value.is_none() || value == Some(&Value::Null));
                // The callback is trusted code: `body` is canonical model metadata, not a client enum choice.
                Ok(Condition::Null {
                    column: "body".into(),
                    negate: value.is_none(),
                })
            })
            .resolver("Report", move |info| {
                reached.fetch_add(1, Ordering::SeqCst);
                async move {
                    let count = info.enhance_builder(common::Post::query().filter(common::Post::user_id.eq(1)), &[])?;
                    let total = count.count().await.map_err(Error::internal)?;
                    let rows = info.enhance_builder(
                        common::Post::query()
                            .filter(common::Post::user_id.eq(1))
                            .order_by(common::Post::id),
                        &[],
                    )?;
                    let rows = rows.get().await.map_err(Error::internal)?;
                    Ok(json!({"rows": rows, "total": total}))
                }
            });
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
        let reads = read_counter(&app).await;
        for (suffix, leaf, expected) in [
            ("", json!({"column":"ID", "operator":"PRESENCE"}), json!([{"id":"1"}])),
            (
                ", value: null",
                json!({"column":"ID", "operator":"PRESENCE", "value":null}),
                json!([{"id":"2"}]),
            ),
        ] {
            for variable in [false, true] {
                let before = callbacks.load(Ordering::SeqCst);
                let request = if variable {
                    "query($n: QueryNativeWhereWhereConditions, $h: QueryReportWhereWhereConditions) {
                        baseline: native(where: $n) { id } enhanced: report(where: $h) { rows { id } total }
                    }"
                    .to_owned()
                } else {
                    let input = format!("{{column: ID, operator: PRESENCE{suffix}}}");
                    format!(
                        "{{ baseline: native(where: {input}) {{ id }} enhanced: report(where: {input}) {{ rows {{ id }} total }} }}"
                    )
                };
                let response = app.graphql_with(&request, json!({"n": leaf, "h": leaf})).await;
                response.assert_graphql_ok();
                assert_eq!(
                    response.json()["data"],
                    json!({"baseline":expected, "enhanced":{"rows":expected,"total":1}})
                );
                assert_eq!(
                    callbacks.load(Ordering::SeqCst) - before,
                    3,
                    "native plus independent helper count/data"
                );
            }
        }
        for arguments in ["", "(where: null)"] {
            let before = callbacks.load(Ordering::SeqCst);
            app.graphql(&format!(
                "{{ baseline: native{arguments} {{ id }} enhanced: report{arguments} {{ rows {{ id }} total }} }}"
            ))
            .await
            .assert_graphql_ok()
            .assert_json_path(
                "data",
                json!({
                    "baseline":[{"id":"1"},{"id":"2"}],
                    "enhanced":{"rows":[{"id":"1"},{"id":"2"}],"total":2}
                }),
            );
            assert_eq!(callbacks.load(Ordering::SeqCst), before);
        }
        for field in ["native", "report"] {
            for variable in [false, true] {
                let before = (
                    callbacks.load(Ordering::SeqCst),
                    entered.load(Ordering::SeqCst),
                    reads.load(Ordering::SeqCst),
                );
                let selection = if field == "native" { "id" } else { "rows { id } total" };
                let input_type = if field == "native" {
                    "QueryNativeWhereWhereConditions"
                } else {
                    "QueryReportWhereWhereConditions"
                };
                let request = if variable {
                    format!("query($w: {input_type}) {{ {field}(where: $w) {{ {selection} }} }}")
                } else {
                    format!("{{ {field}(where: {{column: BODY, operator: PRESENCE}}) {{ {selection} }} }}")
                };
                let response = app
                    .graphql_with(&request, json!({"w":{"column":"BODY","operator":"PRESENCE"}}))
                    .await;
                let result = response.json();
                assert!(
                    result["errors"].as_array().is_some_and(|errors| !errors.is_empty()),
                    "{result}"
                );
                assert!(
                    result["data"].is_null(),
                    "invalid input enum must not execute: {result}"
                );
                assert_eq!(
                    (
                        callbacks.load(Ordering::SeqCst),
                        entered.load(Ordering::SeqCst),
                        reads.load(Ordering::SeqCst)
                    ),
                    before
                );
            }
        }
    }

    #[laravel::test]
    async fn registered_helper_rejects_native_carriers_even_behind_constants_before_scopes_or_reads() {
        for debug in [false, true] {
            let callbacks = Arc::new(AtomicUsize::new(0));
            let dispatched = Arc::clone(&callbacks);
            let scopes = Arc::new(AtomicUsize::new(0));
            let scoped = Arc::clone(&scopes);
            let global = Arc::clone(&scopes);
            let entered = Arc::new(AtomicUsize::new(0));
            let reached = Arc::clone(&entered);
            let continued = Arc::new(AtomicUsize::new(0));
            let proceeded = Arc::clone(&continued);
            let lighthouse = Lighthouse::new()
                .schema_sdl(
                    r#"
                    type Query {
                        report(where: _ @whereConditions(columns: ["id"])): Report @field(resolver: "Report")
                        sibling: Boolean! @field(resolver: "Sibling")
                    }
                    type Report { total: Int! } type Post { id: ID! }
                "#,
                )
                .where_operator("CARRIER", move |column, value| {
                    dispatched.fetch_add(1, Ordering::SeqCst);
                    boundary_condition(column, value)
                })
                .scope("Post", "tracked", move |_, _| {
                    scoped.fetch_add(1, Ordering::SeqCst);
                })
                .global_scope("Post", "tracked", move |_| {
                    global.fetch_add(1, Ordering::SeqCst);
                })
                .resolver("Sibling", |_| async { Ok(json!(true)) })
                .resolver("Report", move |info| {
                    reached.fetch_add(1, Ordering::SeqCst);
                    let proceeded = Arc::clone(&proceeded);
                    async move {
                        let query = info
                            .enhance_builder(common::Post::query().filter(common::Post::user_id.eq(1)), &["tracked"])?;
                        proceeded.fetch_add(1, Ordering::SeqCst);
                        let total = query.count().await.map_err(Error::internal)?;
                        Ok(json!({"total":total}))
                    }
                });
            let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
            let app = common::app_from(
                common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", if debug { "true" } else { "false" }),
            )
            .await;
            let reads = read_counter(&app).await;
            for carrier in CARRIERS {
                for wrap in WRAPPERS {
                    let before = callbacks.load(Ordering::SeqCst);
                    let entered_before = entered.load(Ordering::SeqCst);
                    let response = app.graphql_with(
                        "query($w: QueryReportWhereWhereConditions) { failed: report(where: $w) { total } sibling }",
                        json!({"w":{"column":"ID","operator":"CARRIER","value":{"carrier":carrier,"wrap":wrap}}}),
                    ).await;
                    let result = response.json();
                    assert_eq!(
                        result["data"],
                        json!({"failed":null,"sibling":true}),
                        "{carrier}/{wrap}/{debug}: {result}"
                    );
                    let errors = result["errors"].as_array().expect("unsupported helper carrier fails");
                    assert_eq!(errors.len(), 1, "{result}");
                    assert_eq!(errors[0]["path"], json!(["failed"]));
                    assert_eq!(errors[0]["message"], "Internal server error");
                    let extensions = debug.then(|| json!({"debugMessage":UNSUPPORTED}));
                    assert_eq!(
                        errors[0].get("extensions"),
                        extensions.as_ref(),
                        "{carrier}/{wrap}/{debug}: {result}"
                    );
                    assert_eq!(callbacks.load(Ordering::SeqCst) - before, 1);
                    assert_eq!(entered.load(Ordering::SeqCst) - entered_before, 1);
                    assert_eq!(continued.load(Ordering::SeqCst), 0);
                    assert_eq!(scopes.load(Ordering::SeqCst), 0);
                    assert_eq!(reads.load(Ordering::SeqCst), 0);
                }
            }
        }
    }

    #[laravel::test]
    async fn registered_explicit_capability_refusal_is_safe_on_native_and_helper_without_fallback() {
        // This fixed test-owned admission flag is not a driver detector or request-scoped metadata provider.
        let available = Arc::new(AtomicBool::new(false));
        let admitted = Arc::clone(&available);
        let callbacks = Arc::new(AtomicUsize::new(0));
        let dispatched = Arc::clone(&callbacks);
        let lighthouse = Lighthouse::new()
            .schema_sdl(
                r#"
                type Query {
                    native(where: _ @whereConditions(columns: ["id"])): [Post!] @all(model: "Post")
                    report(where: _ @whereConditions(columns: ["id"])): Report @field(resolver: "Report")
                    sibling: Boolean! @field(resolver: "Sibling")
                }
                type Post { id: ID! } type Report { rows: [Post!]! total: Int! }
            "#,
            )
            .where_operator("SOURCE_ONLY", move |column, value| {
                dispatched.fetch_add(1, Ordering::SeqCst);
                if !admitted.load(Ordering::SeqCst) {
                    return Err(Error::client(
                        "Requested operator is unavailable for this configured source.",
                    ));
                }
                Ok(Condition::eq(column, value.cloned().unwrap()))
            })
            .resolver("Sibling", |_| async { Ok(json!(true)) })
            .resolver("Report", |info| async move {
                let count = info.enhance_builder(common::Post::query().filter(common::Post::user_id.eq(1)), &[])?;
                let total = count.count().await.map_err(Error::internal)?;
                let rows = info.enhance_builder(common::Post::query().filter(common::Post::user_id.eq(1)), &[])?;
                let rows = rows.get().await.map_err(Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            });
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
        let reads = read_counter(&app).await;
        let request = "{ n: native(where: {column: ID, operator: SOURCE_ONLY, value: 1}) { id }
            h: report(where: {column: ID, operator: SOURCE_ONLY, value: 1}) { rows { id } total } sibling }";
        let response = app.graphql(request).await;
        let result = response.json();
        assert_eq!(result["data"], json!({"n":null,"h":null,"sibling":true}));
        let errors = result["errors"].as_array().expect("both callers must receive refusal");
        assert_eq!(errors.len(), 2);
        for alias in ["n", "h"] {
            let matching: Vec<_> = errors.iter().filter(|error| error["path"] == json!([alias])).collect();
            assert_eq!(matching.len(), 1, "no cross-field error ordering assumption: {result}");
            assert_eq!(
                matching[0]["message"],
                "Requested operator is unavailable for this configured source."
            );
            assert!(matching[0].get("extensions").is_none());
        }
        assert_eq!(callbacks.load(Ordering::SeqCst), 2);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        available.store(true, Ordering::SeqCst);
        app.graphql(request).await.assert_graphql_ok().assert_json_path(
            "data",
            json!({
                "n":[{"id":"1"}],"h":{"rows":[{"id":"1"}],"total":1},"sibling":true
            }),
        );
        assert_eq!(
            callbacks.load(Ordering::SeqCst),
            5,
            "fresh native plus independent count/data dispatch"
        );
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    }
}
