//! Standalone conformance witnesses. No model access, shared fixture, or expected-failure suppression.

use std::future::poll_fn;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Value as SchemaValue;
use laravel_lighthouse::{
    Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row, ScalarCodec, Variables,
};
use serde_json::{Value, json};

struct NoData;

impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("conformance witnesses must not access a database")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("conformance witnesses must not access a database")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("conformance witnesses must not access a database")
    }
}

fn context() -> Context {
    Context::new(Arc::new(NoData))
}

fn output_graph(ty: &str, value: Value) -> GraphQL {
    GraphQL::build(
        Lighthouse::new()
            .schema_sdl(format!(
                "type Query {{ value: {ty} @field(resolver: \"Value\") sibling: Int! @field(resolver: \"Sibling\") }} \
                 enum Color {{ RED GREEN BLUE }} scalar Opaque"
            ))
            .resolver("Value", move |_| {
                let value = value.clone();
                async move { Ok(value) }
            })
            .resolver("Sibling", |_| async { Ok(json!(1)) })
            .scalar_codec(
                "Opaque",
                ScalarCodec::new(
                    |value| Ok(value.to_json()),
                    |value| Ok(SchemaValue::from_json(value.clone())),
                ),
            ),
    )
    .unwrap()
}

fn assert_field_error(response: &Value, path: Value) {
    let errors = response
        .get("errors")
        .and_then(Value::as_array)
        .expect("located field error");
    assert_eq!(errors.len(), 1, "{response}");
    assert_eq!(errors[0]["path"], path, "{response}");
    assert_eq!(
        errors[0]["locations"],
        json!([{ "line": 2, "column": 3 }]),
        "{response}"
    );
    assert!(
        errors[0]["message"].as_str().is_some_and(|message| !message.is_empty()),
        "{response}"
    );
}

const OUTPUT: &str = "{\n  visible: value\n  sibling\n}";

#[tokio::test]
async fn c02_object_string_result_is_a_located_field_error() {
    let response = output_graph("String", json!({ "text": "one" }))
        .execute_json(OUTPUT, context())
        .await;
    assert_eq!(
        response.get("data"),
        Some(&json!({ "visible": null, "sibling": 1 })),
        "{response}"
    );
    assert_field_error(&response, json!(["visible"]));
}

#[tokio::test]
async fn c02_existing_string_conversions_null_and_opaque_object_stay_valid() {
    for (ty, sent, expected) in [
        ("String", json!("one"), json!("one")),
        ("String", json!(7), json!("7")),
        ("String", json!(true), json!("1")),
        ("String", json!(false), json!("")),
        ("String", Value::Null, Value::Null),
        ("Opaque", json!({ "text": "one" }), json!({ "text": "one" })),
    ] {
        let response = output_graph(ty, sent).execute_json(OUTPUT, context()).await;
        assert_eq!(response, json!({ "data": { "visible": expected, "sibling": 1 } }));
    }
}

fn input_graph() -> (GraphQL, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"type Query { args(color: Color, point: Point): JSON @field(resolver: "Args") }
                   enum Color { RED GREEN BLUE }
                   input Point { x: Int! y: Int inner: Point }
                   scalar JSON"#,
            )
            .resolver("Args", move |info| {
                observed.fetch_add(1, Ordering::SeqCst);
                async move { Ok(Value::Object(info.args)) }
            }),
    )
    .unwrap();
    (graphql, calls)
}

fn request(query: &str, variables: Value) -> Request {
    Request::new(query).variables(Variables::from_json(variables))
}

async fn rejected_at_all_public_boundaries(query: &str, variables: Value) {
    let (graphql, calls) = input_graph();
    let request = request(query, variables);
    let errors = graphql
        .validate_request(request.clone())
        .await
        .expect_err("validation must reject input shape/type");
    assert!(!errors.is_empty());
    assert!(errors.iter().all(|error| error.path.is_empty()));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let prepared = graphql.prepare(request.clone(), context()).await;
    assert!(prepared.is_err(), "preparation must reject before a resolver can run");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let response = graphql.execute(request, context()).await;
    assert!(!response.errors.is_empty(), "execution must reject input: {response:?}");
    assert!(response.errors.iter().all(|error| error.path.is_empty()));
    assert!(response.data.is_null());
    assert_eq!(calls.load(Ordering::SeqCst), 0, "rejected request ran a resolver");
}

#[tokio::test]
async fn c03_quoted_enum_literal_is_rejected_before_resolvers() {
    rejected_at_all_public_boundaries(r#"{ args(color: "RED") }"#, json!({})).await;
}

#[tokio::test]
async fn c03_enum_literal_and_json_variable_string_remain_accepted() {
    let (graphql, calls) = input_graph();
    for request in [
        request("{ args(color: RED) }", json!({})),
        request("query($v: Color) { args(color: $v) }", json!({ "v": "RED" })),
    ] {
        let before = calls.load(Ordering::SeqCst);
        assert!(graphql.validate_request(request.clone()).await.is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), before);
        let prepared = graphql.prepare(request, context()).await.expect("valid enum input");
        assert_eq!(calls.load(Ordering::SeqCst), before);
        let response = prepared.execute().await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(response.data, json!({ "args": { "color": "RED" } }));
        assert_eq!(calls.load(Ordering::SeqCst), before + 1);
    }
}

#[tokio::test]
async fn c04_scalar_literal_is_not_an_input_object() {
    rejected_at_all_public_boundaries("{ args(point: 1) }", json!({})).await;
}

#[tokio::test]
async fn c04_scalar_variable_is_not_an_input_object() {
    rejected_at_all_public_boundaries("query($v: Point) { args(point: $v) }", json!({ "v": 1 })).await;
}

#[tokio::test]
async fn c04_missing_unknown_null_required_and_invalid_nested_fields_are_rejected() {
    for literal in ["{y: 1}", "{x: null}", "{x: 1, z: 1}", r#"{x: 1, inner: {x: "1"}}"#] {
        rejected_at_all_public_boundaries(&format!("{{ args(point: {literal}) }}"), json!({})).await;
    }
    for value in [json!({ "y": 1 }), json!({ "x": 1, "z": 1 })] {
        rejected_at_all_public_boundaries("query($v: Point) { args(point: $v) }", json!({ "v": value })).await;
    }
}

#[tokio::test]
async fn c04_valid_objects_absence_and_explicit_null_remain_distinct() {
    let (graphql, calls) = input_graph();
    for (query, variables, expected) in [
        (
            "{ args(point: {x: 1, y: 2, inner: {x: 3}}) }",
            json!({}),
            json!({ "point": { "x": 1, "y": 2, "inner": { "x": 3 } } }),
        ),
        (
            "query($v: Point) { args(point: $v) }",
            json!({ "v": { "x": 1, "y": 2 } }),
            json!({ "point": { "x": 1, "y": 2 } }),
        ),
        ("{ args }", json!({}), json!({})),
        ("{ args(point: null) }", json!({}), json!({ "point": null })),
        (
            "query($v: Point) { args(point: $v) }",
            json!({ "v": null }),
            json!({ "point": null }),
        ),
        (
            "{ args(point: {x: 1, y: null}) }",
            json!({}),
            json!({ "point": { "x": 1, "y": null } }),
        ),
    ] {
        let before = calls.load(Ordering::SeqCst);
        let response = graphql.execute_json(request(query, variables), context()).await;
        assert_eq!(response, json!({ "data": { "args": expected } }));
        assert_eq!(calls.load(Ordering::SeqCst), before + 1);
    }
}

#[tokio::test]
async fn c05_unknown_enum_item_preserves_indexed_siblings() {
    let response = output_graph("[Color]", json!(["RED", "PINK", "BLUE"]))
        .execute_json(OUTPUT, context())
        .await;
    assert_eq!(
        response.get("data"),
        Some(&json!({ "visible": ["RED", null, "BLUE"], "sibling": 1 })),
        "{response}"
    );
    assert_field_error(&response, json!(["visible", 1]));
}

#[tokio::test]
async fn c05_valid_enum_items_null_item_and_scalar_error_remain_distinct() {
    for value in [json!(["RED", "BLUE"]), json!(["RED", null, "BLUE"])] {
        let response = output_graph("[Color]", value.clone())
            .execute_json(OUTPUT, context())
            .await;
        assert_eq!(response, json!({ "data": { "visible": value, "sibling": 1 } }));
    }
    let response = output_graph("Color", json!("PINK"))
        .execute_json(OUTPUT, context())
        .await;
    assert_eq!(response.get("data"), Some(&json!({ "visible": null, "sibling": 1 })));
    assert_field_error(&response, json!(["visible"]));
}

async fn yield_turns() {
    for _ in 0..3 {
        let mut yielded = false;
        poll_fn(|cx| {
            if std::mem::replace(&mut yielded, true) {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
    }
}

fn order_graph() -> GraphQL {
    GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                       slow: Int @field(resolver: "Slow")
                       one: Int @field(resolver: "One")
                       box: Box @field(resolver: "Box")
                   }
                   type Box { slow: Int @field(resolver: "Slow") a: Int b: Int }"#,
            )
            .resolver("Slow", |_| async {
                yield_turns().await;
                Ok(json!(10))
            })
            .resolver("One", |_| async { Ok(json!(1)) })
            .resolver("Box", |_| async { Ok(json!({ "a": 1, "b": 2 })) }),
    )
    .unwrap()
}

fn assert_serialized_keys(body: &Value, root: &[&str], child: &[&str]) {
    let keys = |value: &Value| {
        value
            .as_object()
            .expect("response object")
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(&body["data"]), root);
    assert_eq!(keys(&body["data"]["box"]), child);
}

#[tokio::test]
async fn c07_serialized_root_and_nested_keys_follow_query_order() {
    let response = order_graph().execute("{ slow one box { slow a } }", context()).await;
    let wire = serde_json::to_string(&response).unwrap();
    let body: Value = serde_json::from_str(&wire).unwrap();
    assert_eq!(
        body,
        json!({ "data": { "slow": 10, "one": 1, "box": { "slow": 10, "a": 1 } } })
    );
    assert_serialized_keys(&body, &["slow", "one", "box"], &["slow", "a"]);
}

#[tokio::test]
async fn c07_aliases_and_merged_fields_keep_first_response_key_order() {
    let response = order_graph()
        .execute("{ z: slow one box { z: slow a } z: slow box { b z: slow } }", context())
        .await;
    let wire = serde_json::to_string(&response).unwrap();
    let body: Value = serde_json::from_str(&wire).unwrap();
    assert_eq!(
        body,
        json!({ "data": { "z": 10, "one": 1, "box": { "z": 10, "a": 1, "b": 2 } } })
    );
    assert_serialized_keys(&body, &["z", "one", "box"], &["z", "a", "b"]);
}
