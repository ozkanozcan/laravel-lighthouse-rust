//! Built-in Float result completion must distinguish nonfinite text from an explicit null.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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
        panic!("Float result tests must not access a database")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("Float result tests must not access a database")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("Float result tests must not access a database")
    }
}

fn context() -> Context {
    Context::new(Arc::new(NoData))
}

fn graph(ty: &str, value: Value, debug: bool) -> GraphQL {
    let stored = value.clone();
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(format!(
            r#"
            type Query {{
                value: {ty} @field(resolver: "Value")
                node: Node! @field(resolver: "Node")
                sibling: Int! @field(resolver: "Sibling")
            }}
            type Node {{ value: {ty} }}
            "#,
        ))
        .resolver("Value", move |_| {
            let value = value.clone();
            async move { Ok(value) }
        })
        .resolver("Node", move |_| {
            let value = stored.clone();
            async move { Ok(json!({"value": value})) }
        })
        .resolver("Sibling", |_| async { Ok(json!(1)) });
    lighthouse.settings_mut().debug = debug;
    GraphQL::build(lighthouse).unwrap()
}

fn assert_float_error(response: &Value, path: Value, line: usize, column: usize, debug: bool) {
    let mut error = json!({
        "message": "Internal server error",
        "locations": [{"line": line, "column": column}],
        "path": path
    });
    if debug {
        error["extensions"] = json!({"debugMessage": "Float result is not finite."});
    }
    assert_eq!(response.get("errors"), Some(&json!([error])), "{response}");
}

#[tokio::test]
async fn nonfinite_float_result_is_a_located_field_error() {
    // A JSON string is intentional: a JSON number cannot represent IEEE NaN.
    for debug in [false, true] {
        let graphql = graph("Float", json!("NaN"), debug);
        let response = graphql
            .execute_json("{\n  visible: value\n  sibling\n}", context())
            .await;
        assert_eq!(response.get("data"), Some(&json!({"visible": null, "sibling": 1})));
        assert_float_error(&response, json!(["visible"]), 2, 3, debug);
    }
}

#[tokio::test]
async fn nonfinite_text_and_stored_float_use_the_same_completion() {
    for text in ["inf", "-inf", "1e9999", " \tNaN "] {
        let response = graph("Float", json!(text), false)
            .execute_json("{\n  visible: value\n  sibling\n}", context())
            .await;
        assert_eq!(response.get("data"), Some(&json!({"visible": null, "sibling": 1})));
        assert_float_error(&response, json!(["visible"]), 2, 3, false);
    }
    let response = graph("Float", json!("NaN"), false)
        .execute_json("{\n  outer: node {\n    visible: value\n  }\n  sibling\n}", context())
        .await;
    assert_eq!(
        response.get("data"),
        Some(&json!({"outer": {"visible": null}, "sibling": 1}))
    );
    assert_float_error(&response, json!(["outer", "visible"]), 3, 5, false);
}

#[tokio::test]
async fn nonfinite_float_items_keep_indices_and_nullable_boundaries() {
    for (ty, expected) in [
        ("[Float]", json!({"visible": [1.25, null, 2.5], "sibling": 1})),
        ("[Float!]", json!({"visible": null, "sibling": 1})),
        ("[Float!]!", Value::Null),
    ] {
        let response = graph(ty, json!([1.25, "NaN", 2.5]), false)
            .execute_json("{\n  visible: value\n  sibling\n}", context())
            .await;
        assert_eq!(response.get("data"), Some(&expected), "{ty}: {response}");
        assert_float_error(&response, json!(["visible", 1]), 2, 3, false);
    }
}

#[tokio::test]
async fn finite_float_and_explicit_null_results_are_unchanged() {
    for nonfinite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(serde_json::Number::from_f64(nonfinite).is_none());
    }
    for (value, expected) in [
        (json!(1.25), json!(1.25)),
        (json!(3), json!(3)),
        (json!(" 1.25 "), json!(1.25)),
        (json!("1e2"), json!(100.0)),
        (Value::Null, Value::Null),
    ] {
        let response = graph("Float", value, false)
            .execute_json("{ visible: value sibling }", context())
            .await;
        assert_eq!(response, json!({"data": {"visible": expected, "sibling": 1}}));
    }
}

#[tokio::test]
async fn float_input_validation_is_unchanged() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar JSON type Query { echo(value: Float): JSON @field(resolver: "Echo") }"#)
            .resolver("Echo", move |info| {
                observed.fetch_add(1, Ordering::SeqCst);
                async move { Ok(Value::Object(info.args)) }
            }),
    )
    .unwrap();
    for request in [
        Request::new("{ echo(value: 1.25) }"),
        Request::new("query($v: Float) { echo(value: $v) }").variables(Variables::from_json(json!({"v": 1.25}))),
    ] {
        let response = graphql.execute_json(request, context()).await;
        assert_eq!(response, json!({"data": {"echo": {"value": 1.25}}}));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    for request in [
        Request::new(r#"{ echo(value: "NaN") }"#),
        Request::new("query($v: Float) { echo(value: $v) }").variables(Variables::from_json(json!({"v": "NaN"}))),
    ] {
        let response = graphql.execute_json(request, context()).await;
        assert!(!response["errors"].as_array().unwrap().is_empty(), "{response}");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "invalid input ran the resolver");
    }
}

#[tokio::test]
async fn custom_scalar_may_serialize_nan_text() {
    let serializations = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&serializations);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Opaque type Query { value: Opaque @field(resolver: "Value") }"#)
            .scalar_codec(
                "Opaque",
                ScalarCodec::new(
                    |_| unreachable!("output-only control"),
                    move |domain| {
                        observed.fetch_add(1, Ordering::SeqCst);
                        Ok(SchemaValue::String(domain.as_str().unwrap().to_owned()))
                    },
                ),
            )
            .resolver("Value", |_| async { Ok(json!("NaN")) }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ visible: value }", context()).await,
        json!({"data": {"visible": "NaN"}})
    );
    assert_eq!(serializations.load(Ordering::SeqCst), 1);
}
