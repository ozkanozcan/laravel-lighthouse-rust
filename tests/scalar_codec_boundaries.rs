//! Where scalar codecs parse and serialize: each leaf once, with exact error paths, after guards.
//! The tests ported from PHP Lighthouse are in scalars.rs.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{
    Context, DataSource, Error, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row, ScalarCodec,
    Variables,
};
use serde_json::{Value as Json, json};

struct NoData;
impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("no database")
    }
    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
        panic!("no database")
    }
    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("no database")
    }
}
fn context() -> Context {
    Context::new(Arc::new(NoData))
}

fn counted_codec(parses: Arc<AtomicUsize>, serializations: Arc<AtomicUsize>) -> ScalarCodec {
    ScalarCodec::new(
        move |wire| {
            parses.fetch_add(1, Ordering::SeqCst);
            match wire {
                Value::String(text) => text
                    .strip_prefix("in:")
                    .and_then(|text| text.parse::<i64>().ok())
                    .map(Json::from)
                    .ok_or_else(|| Error::client("Expected in:integer")),
                _ => Err(Error::client("Expected in:integer")),
            }
        },
        move |domain| {
            serializations.fetch_add(1, Ordering::SeqCst);
            domain
                .as_i64()
                .map(|integer| Value::String(format!("out:{integer}")))
                .ok_or_else(|| Error::internal("private_scalar_domain_marker"))
        },
    )
}

#[tokio::test]
async fn directional_codec_converts_both_domains_before_resolver_and_at_stored_output_leaves() {
    let parses = Arc::new(AtomicUsize::new(0));
    let serializations = Arc::new(AtomicUsize::new(0));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
            scalar Encoded
            scalar Mixed
            type Query { echo(value: Encoded = "in:0007"): Payload! @field(resolver: "Echo") }
            type Payload { direct: Encoded values: [Encoded] opaque: Mixed }
        "#,
            )
            .scalar_codec("IntegerCodec", counted_codec(parses.clone(), serializations.clone()))
            .scalar_alias("Encoded", "IntegerCodec")
            .resolver("Echo", |info| async move {
                assert!(
                    info.args["value"] == json!(7) || info.args["value"].is_null(),
                    "wire value reached resolver: {:?}",
                    info.args
                );
                Ok(json!({
                    "direct": if info.args["value"].is_null() { Json::Null } else { json!(42) },
                    "values": [7, null, 9],
                    "opaque": {"untouched": ["in:0007", null, 42]}
                }))
            }),
    )
    .unwrap();
    for (query, variables, direct, parse_count, serialize_count) in [
        (
            r#"{ echo(value: "in:0007") { direct values opaque } }"#,
            json!({}),
            json!("out:42"),
            1,
            3,
        ),
        (
            "query($v: Encoded) { echo(value: $v) { direct values opaque } }",
            json!({"v":"in:0007"}),
            json!("out:42"),
            1,
            3,
        ),
        (
            r#"query($v: Encoded = "in:0007") { echo(value: $v) { direct values opaque } }"#,
            json!({}),
            json!("out:42"),
            1,
            3,
        ),
        ("{ echo { direct values opaque } }", json!({}), json!("out:42"), 1, 3),
        (
            // An omitted variable arrives as null, with or without a codec.
            "query($v: Encoded) { echo(value: $v) { direct values opaque } }",
            json!({}),
            Json::Null,
            0,
            2,
        ),
        (
            "{ echo(value: null) { direct values opaque } }",
            json!({}),
            Json::Null,
            0,
            2,
        ),
    ] {
        let before_parse = parses.load(Ordering::SeqCst);
        let before_serialize = serializations.load(Ordering::SeqCst);
        let response = graphql
            .execute_json(
                Request::new(query).variables(Variables::from_json(variables)),
                context(),
            )
            .await;
        assert_eq!(
            response,
            json!({"data":{"echo":{"direct":direct,"values":["out:7",null,"out:9"],"opaque":{"untouched":["in:0007",null,42]}}}})
        );
        assert_eq!(parses.load(Ordering::SeqCst) - before_parse, parse_count);
        assert_eq!(
            serializations.load(Ordering::SeqCst) - before_serialize,
            serialize_count
        );
    }
}

#[tokio::test]
async fn output_conversion_does_not_depend_on_an_input_codec_call() {
    let serializations = Arc::new(AtomicUsize::new(0));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"scalar Encoded type Query { node: Node! @field(resolver: "Node") } type Node { value: Encoded! }"#,
            )
            .scalar_codec(
                "Encoded",
                counted_codec(Arc::new(AtomicUsize::new(0)), serializations.clone()),
            )
            .resolver("Node", |_| async { Ok(json!({"value":42})) }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ node { alias: value } }", context()).await,
        json!({"data":{"node":{"alias":"out:42"}}})
    );
    assert_eq!(serializations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn indexed_errors_preserve_nullable_siblings_and_bubble_non_null_ancestors() {
    for (ty, values, query, data, path, conversions) in [
        (
            "[Encoded]",
            json!([42, "invalid", 7]),
            "{ sibling visible: values }",
            json!({"sibling":1,"visible":["out:42",null,"out:7"]}),
            json!(["visible", 1]),
            3,
        ),
        (
            "[Encoded!]",
            json!([42, "invalid", 7]),
            "{ sibling visible: values }",
            json!({"sibling":1,"visible":null}),
            json!(["visible", 1]),
            3,
        ),
        (
            "[Encoded!]!",
            json!([42, "invalid", 7]),
            "{ sibling visible: values }",
            Json::Null,
            json!(["visible", 1]),
            3,
        ),
        (
            "[[Encoded]]!",
            json!([[42, "invalid", 7], [9]]),
            "{ outer: node { matrix: values } }",
            json!({"outer":{"matrix":[["out:42",null,"out:7"],["out:9"]]}}),
            json!(["outer", "matrix", 0, 1]),
            4,
        ),
        (
            "[[Encoded!]!]",
            json!([[42, "invalid", 7], [9]]),
            "{ outer: node { matrix: values } }",
            json!({"outer":{"matrix":null}}),
            json!(["outer", "matrix", 0, 1]),
            4,
        ),
    ] {
        let serializations = Arc::new(AtomicUsize::new(0));
        let nested = values.clone();
        let graphql = GraphQL::build(Lighthouse::new()
            .schema_sdl(format!(r#"scalar Encoded type Query {{ sibling: Int! @field(resolver: "Sibling") values: {ty} @field(resolver: "Values") node: Node! @field(resolver: "Node") }} type Node {{ values: {ty} }}"#))
            .scalar_codec("Encoded", counted_codec(Arc::new(AtomicUsize::new(0)), serializations.clone()))
            .resolver("Sibling", |_| async { Ok(json!(1)) })
            .resolver("Values", move |_| { let values = values.clone(); async move { Ok(values) } })
            .resolver("Node", move |_| { let values = nested.clone(); async move { Ok(json!({"values":values})) } })).unwrap();
        let response = graphql.execute_json(query, context()).await;
        assert_eq!(response["data"], data, "{ty}: {response}");
        assert_eq!(response["errors"].as_array().unwrap().len(), 1, "{response}");
        assert_eq!(response["errors"][0]["message"], "Internal server error");
        assert_eq!(response["errors"][0]["path"], path);
        assert_eq!(response["errors"][0]["locations"].as_array().unwrap().len(), 1);
        assert!(response["errors"][0].get("extensions").is_none());
        assert!(!response.to_string().contains("private_scalar_domain_marker"));
        assert_eq!(serializations.load(Ordering::SeqCst), conversions);
        assert_eq!(
            graphql.execute_json("{ sibling }", context()).await,
            json!({"data":{"sibling":1}})
        );
    }
}

#[tokio::test]
async fn structured_errors_and_serialized_null_use_the_actual_item_boundary() {
    for (non_null, serialized_null) in [(false, false), (true, false), (false, true), (true, true)] {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let graphql = GraphQL::build(Lighthouse::new()
            .schema_sdl(format!(r#"scalar Encoded type Query {{ values: [Encoded{}] @field(resolver: "Values") sibling: Int! @field(resolver: "Sibling") }}"#, if non_null { "!" } else { "" }))
            .scalar_codec("Encoded", ScalarCodec::new(|_| unreachable!("output only"), move |domain| {
                seen.fetch_add(1, Ordering::SeqCst);
                if domain == &json!(-1) {
                    if serialized_null { return Ok(Value::Null); }
                    return Err(Error::validation([("value".into(), vec!["Outside allowed domain".into()])].into_iter().collect()));
                }
                Ok(Value::String(format!("out:{}", domain.as_i64().unwrap())))
            }))
            .resolver("Values", |_| async { Ok(json!([7,-1,9])) })
            .resolver("Sibling", |_| async { Ok(json!(1)) })).unwrap();
        let response = graphql.execute_json("{ alias: values sibling }", context()).await;
        assert_eq!(
            response["data"],
            if non_null {
                json!({"alias":null,"sibling":1})
            } else {
                json!({"alias":["out:7",null,"out:9"],"sibling":1})
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        if serialized_null && !non_null {
            assert!(response.get("errors").is_none(), "{response}");
        } else {
            assert_eq!(response["errors"].as_array().unwrap().len(), 1);
            assert_eq!(response["errors"][0]["path"], json!(["alias", 1]));
            assert_eq!(response["errors"][0]["locations"], json!([{"line":1,"column":3}]));
            if !serialized_null {
                assert_eq!(
                    response["errors"][0]["extensions"],
                    json!({"validation":{"value":["Outside allowed domain"]}})
                );
            } else {
                assert_eq!(response["errors"][0]["message"], "Internal server error");
                assert!(response["errors"][0].get("extensions").is_none());
            }
        }
    }
}

#[tokio::test]
async fn input_errors_precede_business_and_guards_precede_parsing() {
    let parses = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = calls.clone();
    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl(r#"scalar Encoded type Query { value(input: Encoded!): Int @field(resolver: "Value") guarded(input: Encoded!): Int @guard @field(resolver: "Value") sibling: Int! @field(resolver: "Sibling") }"#)
        .scalar_codec("Encoded", counted_codec(parses.clone(), Arc::new(AtomicUsize::new(0))))
        .resolver("Value", move |_| { effects.fetch_add(1, Ordering::SeqCst); async { Ok(json!(7)) } })
        .resolver("Sibling", |_| async { Ok(json!(1)) })).unwrap();
    for request in [
        Request::new("{ alias: value(input: 7) sibling }"),
        Request::new("query($v: Encoded!) { alias: value(input: $v) sibling }")
            .variables(Variables::from_json(json!({"v":"invalid"}))),
    ] {
        let response = graphql.execute_json(request, context()).await;
        assert_eq!(response["data"], json!({"alias":null,"sibling":1}));
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
        assert_eq!(response["errors"][0]["message"], "Expected in:integer");
        assert_eq!(response["errors"][0]["path"], json!(["alias"]));
        assert!(response["errors"][0].get("extensions").is_none());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let before = parses.load(Ordering::SeqCst);
    let rejected = graphql
        .execute_json(r#"{ guarded(input: "in:7") sibling }"#, context())
        .await;
    assert_eq!(rejected["errors"][0]["message"], "Unauthenticated.");
    assert_eq!(parses.load(Ordering::SeqCst), before);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        graphql.execute_json(r#"{ value(input: "in:7") }"#, context()).await,
        json!({"data":{"value":7}})
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn recursive_input_defaults_build_and_stay_unapplied() {
    for input in [
        "input Item { token: Encoded next: Item = {} }",
        "input Item { next: Other = {} } input Other { token: Encoded next: Item = {} }",
        "input Item { token: Encoded next: [Item] = [{}] }",
    ] {
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    r#"scalar Encoded scalar Mixed {input} type Query {{ value(input: Item!): Mixed @field(resolver: "Value") }}"#
                ))
                .scalar_codec("Encoded", counted_codec(Arc::default(), Arc::default()))
                .resolver("Value", |info| async move { Ok(json!(info.args)) }),
        )
        .unwrap();
        assert_eq!(
            graphql.execute_json("{ value(input: {}) }", context()).await,
            json!({"data":{"value":{"input":{}}}}),
            "{input}"
        );
    }
}

#[tokio::test]
async fn aliases_override_qualified_then_basename_then_conventional_bindings() {
    fn named(label: &'static str) -> ScalarCodec {
        ScalarCodec::new(|_| Ok(json!(7)), move |_| Ok(Value::from(label)))
    }
    for (class, alias, expected) in [
        (Some("Codecs\\Integer"), true, "alias"),
        (Some("Codecs\\Integer"), false, "qualified"),
        (Some("Other\\Integer"), false, "basename"),
        (None, false, "convention"),
    ] {
        let declaration = class.map_or("scalar Encoded".into(), |class| {
            format!("scalar Encoded @scalar(class: {class:?})")
        });
        let mut lighthouse = Lighthouse::new()
            .schema_sdl(format!(
                r#"{declaration} type Query {{ value: Encoded @field(resolver: "Value") }}"#
            ))
            .scalar_codec("Encoded", named("convention"))
            .scalar_codec("Codecs\\Integer", named("qualified"))
            .scalar_codec("Integer", named("basename"))
            .scalar_codec("Alias", named("alias"))
            .scalar("Encoded", |_| false)
            .resolver("Value", |_| async { Ok(json!(42)) });
        if alias {
            lighthouse = lighthouse.scalar_alias("Encoded", "Alias");
        }
        let graphql = GraphQL::build(lighthouse).unwrap();
        assert_eq!(
            graphql.execute_json("{ value }", context()).await,
            json!({"data":{"value":expected}})
        );
    }
    let invalid = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { value: Encoded @field(resolver: "Value") }"#)
            .scalar_alias("Encoded", "missing")
            .resolver("Value", |_| async { Ok(json!(7)) }),
    );
    assert!(invalid.is_err(), "missing explicit alias target was silently ignored");
}

#[test]
fn codec_callbacks_are_shared_without_requiring_clone_captures() {
    fn shared<T: Send + Sync>() {}
    shared::<ScalarCodec>();
    let domain = std::sync::Mutex::new(7_i64);
    let codec = ScalarCodec::new(
        move |_| Ok(json!(*domain.lock().unwrap())),
        |_| Ok(Value::from("out:7")),
    );
    let _registration = Lighthouse::new()
        .scalar_codec("Encoded", codec.clone())
        .scalar_codec("Other", codec);
}

#[tokio::test]
async fn parsing_keeps_enum_values_single_items_omissions_and_opaque_values() {
    let calls = Arc::new(AtomicUsize::new(0));
    let parsed = calls.clone();
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
            scalar Token
            scalar Opaque
            scalar Mixed
            input Item { token: Token = DEFAULT }
            type Query {
                values(items: [[Item]], optional: Token): Mixed @field(resolver: "Values")
                defaulted(token: Token = DEFAULT): Mixed @field(resolver: "Values")
                spread(item: Item! @spread): Mixed @field(resolver: "Values")
                opaque(value: Opaque!): Opaque! @field(resolver: "Opaque")
            }
        "#,
            )
            .scalar_codec(
                "Token",
                ScalarCodec::new(
                    move |wire| {
                        parsed.fetch_add(1, Ordering::SeqCst);
                        match wire {
                            Value::Enum(name) => Ok(json!({"kind":"enum","text":name})),
                            Value::String(text) => Ok(json!({"kind":"string","text":text})),
                            _ => Err(Error::client("Expected token")),
                        }
                    },
                    |_| unreachable!("Token is input only"),
                ),
            )
            .scalar_codec(
                "Opaque",
                ScalarCodec::new(
                    |wire| {
                        assert!(matches!(wire, Value::Object(_)));
                        Ok(json!({"domain":["  untouched  ",null,{"token":"not an input field"}]}))
                    },
                    |domain| {
                        assert_eq!(
                            domain,
                            &json!({"domain":["  untouched  ",null,{"token":"not an input field"}]})
                        );
                        Ok(Value::from_json(json!({"wire":[7,null,{"token":"unchanged"}]})))
                    },
                ),
            )
            .resolver("Values", |info| async move { Ok(json!(info.args)) })
            .resolver("Opaque", |info| async move { Ok(info.args["value"].clone()) }),
    )
    .unwrap();
    for (query, variables, expected, parses) in [
        (
            "{ values(items: {token: LITERAL}) }",
            json!({}),
            json!({"items":[[{"token":{"kind":"enum","text":"LITERAL"}}]]}),
            1,
        ),
        (
            r#"{ values(items: {token: "LITERAL"}) }"#,
            json!({}),
            json!({"items":[[{"token":{"kind":"string","text":"LITERAL"}}]]}),
            1,
        ),
        (
            "query($v: Token) { values(items: [[{token: $v}]]) }",
            json!({}),
            json!({"items":[[{"token":null}]]}),
            0,
        ),
        (
            "query($v: Token) { values(items: [[{token: $v}]]) }",
            json!({"v":null}),
            json!({"items":[[{"token":null}]]}),
            0,
        ),
        (
            "query($items: [[Item]]) { values(items: $items) }",
            json!({"items":{"token":"LITERAL"}}),
            json!({"items":[[{"token":{"kind":"string","text":"LITERAL"}}]]}),
            1,
        ),
        (
            "query($v: Token) { values(optional: $v) }",
            json!({}),
            json!({"optional":null}),
            0,
        ),
        ("{ values(items: {}) }", json!({}), json!({"items":[[{}]]}), 0),
        ("{ values(optional: null) }", json!({}), json!({"optional":null}), 0),
    ] {
        let before = calls.load(Ordering::SeqCst);
        assert_eq!(
            graphql
                .execute_json(
                    Request::new(query).variables(Variables::from_json(variables)),
                    context()
                )
                .await,
            json!({"data":{"values":expected}})
        );
        assert_eq!(calls.load(Ordering::SeqCst) - before, parses);
    }
    // Defaults that apply without a codec are parsed once, and keep their enum values.
    for (query, field) in [("{ defaulted }", "defaulted"), ("{ spread(item: {}) }", "spread")] {
        let before = calls.load(Ordering::SeqCst);
        assert_eq!(
            graphql.execute_json(query, context()).await,
            json!({"data":{field:{"token":{"kind":"enum","text":"DEFAULT"}}}})
        );
        assert_eq!(calls.load(Ordering::SeqCst) - before, 1);
    }
    assert_eq!(
        graphql
            .execute_json("{ opaque(value: {token: [1, null]}) }", context())
            .await,
        json!({"data":{"opaque":{"wire":[7,null,{"token":"unchanged"}]}}})
    );
}

#[tokio::test]
async fn nested_guards_deny_before_parsing_and_non_null_input_errors_bubble() {
    let parses = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = calls.clone();
    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl(r#"scalar Encoded type Query { node: Node! @field(resolver: "Node") sibling: Int! @field(resolver: "Sibling") } type Node { guarded(input: Encoded!): Int @guard @field(resolver: "Value") required(input: Encoded!): Int! @field(resolver: "Value") }"#)
        .scalar_codec("Encoded", counted_codec(parses.clone(), Arc::new(AtomicUsize::new(0))))
        .resolver("Node", |_| async { Ok(json!({})) })
        .resolver("Sibling", |_| async { Ok(json!(1)) })
        .resolver("Value", move |_| { effects.fetch_add(1, Ordering::SeqCst); async { Ok(json!(7)) } })).unwrap();
    let denied = graphql
        .execute_json(
            r#"{ outer: node { alias: guarded(input: "in:7") } sibling }"#,
            context(),
        )
        .await;
    assert_eq!(denied["data"], json!({"outer":{"alias":null},"sibling":1}));
    assert_eq!(denied["errors"][0]["message"], "Unauthenticated.");
    assert_eq!(denied["errors"][0]["path"], json!(["outer", "alias"]));
    assert_eq!(parses.load(Ordering::SeqCst), 0);
    let rejected = graphql
        .execute_json("{ outer: node { alias: required(input: 7) } sibling }", context())
        .await;
    assert_eq!(rejected["data"], Json::Null);
    assert_eq!(rejected["errors"].as_array().unwrap().len(), 1);
    assert_eq!(rejected["errors"][0]["path"], json!(["outer", "alias"]));
    assert_eq!(parses.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let null = graphql
        .execute_json("{ node { required(input: null) } }", context())
        .await;
    assert!(null.get("errors").is_some());
    assert_eq!(
        parses.load(Ordering::SeqCst),
        1,
        "engine rejects non-null null before parsing"
    );
}

#[tokio::test]
async fn separate_item_errors_keep_real_indices_and_all_successful_siblings() {
    let calls = Arc::new(AtomicUsize::new(0));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { values: [Encoded] @field(resolver: "Values") }"#)
            .scalar_codec("Encoded", counted_codec(Arc::new(AtomicUsize::new(0)), calls.clone()))
            .resolver("Values", |_| async { Ok(json!(["bad", 7, "bad", 9])) }),
    )
    .unwrap();
    let response = graphql.execute_json("{ alias: values }", context()).await;
    assert_eq!(response["data"], json!({"alias":[null,"out:7",null,"out:9"]}));
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2);
    for index in [0, 2] {
        let error = errors
            .iter()
            .find(|error| error["path"] == json!(["alias", index]))
            .unwrap();
        assert_eq!(error["message"], "Internal server error");
        assert_eq!(error["locations"], json!([{"line":1,"column":3}]));
        assert!(error.get("extensions").is_none());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn a_scalar_check_neither_parses_input_nor_serializes_output() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                scalar Encoded
                type Query {
                    inspect(value: Encoded = "in:0007"): Encoded @field(resolver: "Inspect")
                    sibling: Int! @field(resolver: "Sibling")
                }
                "#,
            )
            .scalar("Encoded", |value| value.is_string() || value.is_i64())
            .resolver("Inspect", |info| async move {
                assert_eq!(info.args["value"], json!("in:0007"));
                Ok(json!(42))
            })
            .resolver("Sibling", |_| async { Ok(json!(1)) }),
    )
    .unwrap();

    for (query, variables) in [
        (r#"{ alias: inspect(value: "in:0007") sibling }"#, json!({})),
        (
            "query($v: Encoded) { alias: inspect(value: $v) sibling }",
            json!({"v":"in:0007"}),
        ),
        (
            r#"query($v: Encoded = "in:0007") { alias: inspect(value: $v) sibling }"#,
            json!({}),
        ),
        ("{ alias: inspect sibling }", json!({})),
    ] {
        let response = graphql
            .execute_json(
                Request::new(query).variables(Variables::from_json(variables)),
                context(),
            )
            .await;
        assert_eq!(response, json!({"data":{"alias":42,"sibling":1}}));
    }
}

#[tokio::test]
async fn a_rejected_scalar_check_never_reaches_the_resolver() {
    let calls = Arc::new(AtomicUsize::new(0));
    let resolved = Arc::clone(&calls);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { inspect(value: Encoded!): Int @field(resolver: "Inspect") }"#)
            .scalar("Encoded", |value| {
                value.as_str().is_some_and(|text| text.starts_with("in:"))
            })
            .resolver("Inspect", move |_| {
                resolved.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!(1)) }
            }),
    )
    .unwrap();

    for request in [
        Request::new("{ inspect(value: 7) }"),
        Request::new("query($v: Encoded!) { inspect(value: $v) }").variables(Variables::from_json(json!({"v":7}))),
    ] {
        let response = graphql.execute_json(request, context()).await;
        assert!(!response["errors"].as_array().unwrap().is_empty(), "{response}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn a_single_item_is_wrapped_before_it_is_parsed_and_sanitizers_run_after() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                scalar Csv
                scalar Mixed
                type Query {
                    lists(values: [Csv]): Mixed @field(resolver: "Args")
                    cleaned(value: Csv @trim @convertEmptyStringsToNull): Mixed @field(resolver: "Args")
                }
                "#,
            )
            .scalar_codec(
                "Csv",
                ScalarCodec::new(
                    |wire| match wire {
                        Value::String(text) if text.contains(',') => Ok(json!(text.split(',').collect::<Vec<_>>())),
                        Value::String(text) => Ok(json!(text.trim_start_matches('#'))),
                        _ => Err(Error::client("Expected text")),
                    },
                    |_| unreachable!("input only"),
                ),
            )
            .resolver("Args", |info| async move { Ok(json!(info.args)) }),
    )
    .unwrap();
    for (query, expected) in [
        (r#"{ lists(values: "a,b") }"#, json!({"lists":{"values":[["a","b"]]}})),
        (r#"{ lists(values: ["a,b"]) }"#, json!({"lists":{"values":[["a","b"]]}})),
        (r##"{ cleaned(value: "#  a ") }"##, json!({"cleaned":{"value":"a"}})),
        (r##"{ cleaned(value: "#  ") }"##, json!({"cleaned":{"value":null}})),
    ] {
        assert_eq!(
            graphql.execute_json(query, context()).await,
            json!({ "data": expected }),
            "{query}"
        );
    }
}
