//! Scalar ports from nuwave/lighthouse v6.72.5,
//! 574cdcfe20331cb8bb8c3a82288a3d78f9656561. Synthetic reversible integer
//! codec replaces Carbon; no application scalar or PHP class emulation.
/*
MIT License

Copyright (c) 2018 Christopher Moore

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{
    Context, DataSource, Error, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row, ScalarCodec,
    Variables,
};
use serde_json::{Value as Json, json};
use std::sync::Arc;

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
fn codec() -> ScalarCodec {
    ScalarCodec::new(
        |value| match value {
            Value::String(text) => text
                .strip_prefix("n:")
                .and_then(|n| n.parse::<i64>().ok())
                .map(Json::from)
                .ok_or_else(|| Error::client("Expected n:integer")),
            _ => Err(Error::client("Expected n:integer")),
        },
        |value| {
            value
                .as_i64()
                .map(|n| Value::String(format!("n:{n}")))
                .ok_or_else(|| Error::internal("Invalid integer domain"))
        },
    )
}

// DateScalarTestBase.php::testCanonicalizesValidDateString: output domain integer
// becomes canonical wire text; list leaves use the same named scalar binding.
#[tokio::test]
async fn test_canonicalizes_valid_domain_output() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { foo: [Encoded!]! @field(resolver: "Foo") }"#)
            .scalar_codec("Encoded", codec())
            .resolver("Foo", |_| async { Ok(json!([42, 7])) }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data":{"foo":["n:42","n:7"]}})
    );
}

// TypeRegistryTest.php::{testPointToScalarClassThroughDirective,
// testPointToScalarClassThroughDirectiveWithoutNamespace}. Explicit aliases are
// an additional Rust binding contract, not PHP namespace autoloading.
#[tokio::test]
async fn test_named_and_explicit_scalar_bindings() {
    for declaration in [
        r#"scalar Encoded @scalar(class: "Codecs\\\\Integer")"#,
        r#"scalar Encoded @scalar(class: "Integer")"#,
        "scalar Encoded",
    ] {
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    r#"{declaration} type Query {{ foo(value: Encoded!): Encoded! @field(resolver: "Foo") }}"#
                ))
                .scalar_codec("Integer", codec())
                .scalar_alias("Encoded", "Integer")
                .resolver("Foo", |info| async move {
                    assert_eq!(info.args["value"], json!(42));
                    Ok(json!(7))
                }),
        )
        .unwrap();
        assert_eq!(
            graphql.execute_json(r#"{ foo(value: "n:42") }"#, context()).await,
            json!({"data":{"foo":"n:7"}})
        );
    }
}

// Not a PHP port: literals, variables and argument defaults are parsed inside
// nested lists and objects, exactly once per leaf.
#[tokio::test]
async fn nested_defaults_and_once_only_parsing() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let parses = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&parses);

    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl(r#"scalar Encoded input Item { value: Encoded! } type Query { foo(items: [Item!]! = [{value: "n:7"}]): Int! @field(resolver: "Foo") }"#)
        .scalar_codec("Encoded", ScalarCodec::new(move |value| { count.fetch_add(1, Ordering::SeqCst); match value { Value::String(text) => text.strip_prefix("n:").and_then(|n| n.parse::<i64>().ok()).map(Json::from).ok_or_else(|| Error::client("Expected n:integer")), _ => Err(Error::client("Expected n:integer")) } }, |_| unreachable!()))
        .resolver("Foo", |info| async move { Ok(info.args["items"][0]["value"].clone()) })).unwrap();
    for (query, vars, expected) in [
        ("{ foo }", json!({}), 7),
        (r#"{ foo(items: [{value: "n:42"}]) }"#, json!({}), 42),
        (
            r#"query($items: [Item!]! = [{value: "n:7"}]) { foo(items: $items) }"#,
            json!({}),
            7,
        ),
        (
            "query($items: [Item!]!) { foo(items: $items) }",
            json!({"items":[{"value":"n:9"}]}),
            9,
        ),
    ] {
        let result = graphql
            .execute_json(Request::new(query).variables(Variables::from_json(vars)), context())
            .await;
        assert_eq!(result, json!({"data":{"foo":expected}}));
    }
    assert_eq!(parses.load(Ordering::SeqCst), 4);
}

// DateScalarTestBase.php::{testThrowsIfParseValueInvalidDate,
// testThrowsIfParseLiteralNonString,testThrowsClientSafeErrorIfParseLiteralInvalidDate}.
// Preserve safe misuse errors before this field's business callback; null remains
// GraphQL's own non-null rejection rather than calling the codec on null.
#[tokio::test]
async fn invalid_inputs_never_reach_resolver() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { foo(value: Encoded!): Int! @field(resolver: "Foo") }"#)
            .scalar_codec("Encoded", codec())
            .resolver("Foo", |_| async { panic!("invalid input reached resolver") }),
    )
    .unwrap();
    for request in [
        Request::new("{ foo(value: 1) }"),
        Request::new(r#"{ foo(value: "rolf") }"#),
        Request::new("query($v: Encoded!) { foo(value: $v) }").variables(Variables::from_json(json!({"v":"rolf"}))),
    ] {
        let result = graphql.execute_json(request, context()).await;
        assert_eq!(result["errors"][0]["message"], "Expected n:integer");
        assert!(result["errors"][0].get("extensions").is_none());
    }
}

// DateScalarTestBase.php::testThrowsIfSerializingInvalidDates: invalid resolver
// domain output is hidden under normal debug policy, alias/nullability retained.
#[tokio::test]
async fn invalid_output_is_client_safe() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { foo: Encoded @field(resolver: "Foo") }"#)
            .scalar_codec("Encoded", codec())
            .resolver("Foo", |_| async { Ok(json!("private-invalid-domain")) }),
    )
    .unwrap();
    let response = graphql.execute_json("{ alias: foo }", context()).await;
    assert_eq!(response["data"], json!({"alias":null}));
    assert_eq!(response["errors"][0]["message"], "Internal server error");
    assert_eq!(response["errors"][0]["path"], json!(["alias"]));
    assert!(!response.to_string().contains("private-invalid-domain"));
}

// DateScalarTestBase::{invalidDateValues,validDates,canonicalizeDates}, with
// DateTest's literal date/canonicalization pair. Jiff replaces Carbon identity;
// GraphQL nullability (not a direct PHP serialize(null) call) owns null values.
#[tokio::test]
async fn date_scalar_provider_values_cross_the_public_execution_boundary() {
    let codec = ScalarCodec::new(
        |value| {
            let Value::String(text) = value else {
                return Err(Error::client("Invalid date"));
            };
            jiff::civil::Date::strptime("%Y-%m-%d", text)
                .map(|date| json!(date.to_string()))
                .map_err(|_| Error::client("Invalid date"))
        },
        |value| {
            value
                .as_str()
                .and_then(|text| jiff::civil::Date::strptime("%Y-%m-%d", text).ok())
                .map(|date| Value::String(date.to_string()))
                .ok_or_else(|| Error::internal("Invalid date domain"))
        },
    );
    let output = Arc::new(std::sync::Mutex::new(Json::Null));
    let resolved_output = output.clone();
    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl(r#"scalar Date type Query { echo(value: Date!): Date! @field(resolver: "Echo") output: Date @field(resolver: "Output") }"#)
        .scalar_codec("Date", codec)
        .resolver("Echo", |info| async move { Ok(info.args["value"].clone()) })
        .resolver("Output", move |_| { let value = resolved_output.lock().unwrap().clone(); async move { Ok(value) } }))
        .unwrap();
    for (value, literal) in [
        (json!(1), "1"),
        (json!("rolf"), "\"rolf\""),
        (Json::Null, "null"),
        (json!(""), "\"\""),
    ] {
        for request in [
            Request::new(format!("{{ echo(value: {literal}) }}")),
            Request::new("query($value: Date!) { echo(value: $value) }")
                .variables(Variables::from_json(json!({"value":value}))),
        ] {
            let response = graphql.execute_json(request, context()).await;
            assert_eq!(response["data"], Json::Null, "{value}: {response}");
            assert_eq!(response["errors"].as_array().unwrap().len(), 1, "{value}: {response}");
            assert!(response["errors"][0].get("extensions").is_none());
        }
        *output.lock().unwrap() = value.clone();
        let response = graphql.execute_json("{ output }", context()).await;
        assert_eq!(response["data"], json!({"output":null}));
        if value.is_null() {
            assert!(
                response.get("errors").is_none(),
                "GraphQL null bypasses scalar serialization"
            );
        } else {
            assert_eq!(response["errors"][0]["message"], "Internal server error");
            assert_eq!(response["errors"][0]["path"], json!(["output"]));
        }
    }
    for value in ["2020-04-20", "2020-4-20"] {
        for request in [
            Request::new(format!("{{ echo(value: {value:?}) }}")),
            Request::new("query($value: Date!) { echo(value: $value) }")
                .variables(Variables::from_json(json!({"value":value}))),
        ] {
            assert_eq!(
                graphql.execute_json(request, context()).await,
                json!({"data":{"echo":"2020-04-20"}})
            );
        }
        *output.lock().unwrap() = json!(value);
        assert_eq!(
            graphql.execute_json("{ output }", context()).await,
            json!({"data":{"output":"2020-04-20"}})
        );
    }
}

// Additional Rust contract: directions need not share wire domains; exact and
// basename @scalar bindings work without aliases. Legacy predicates still run.
#[tokio::test]
async fn asymmetric_directions_and_legacy_predicates() {
    for class in ["Integer", "Codecs\\\\Integer"] {
        let graphql = GraphQL::build(Lighthouse::new()
            .schema_sdl(format!(r#"scalar Encoded @scalar(class: {class:?}) type Query {{ foo(value: Encoded!): Encoded! @field(resolver: "Foo") }}"#))
            .scalar_codec("Integer", ScalarCodec::new(|v| match v { Value::String(s) if s == "forty-two" => Ok(json!(42)), _ => Err(Error::client("bad input")) }, |v| Ok(Value::from(v.as_i64().unwrap()))))
            .resolver("Foo", |info| async move { Ok(info.args["value"].clone()) })).unwrap();
        assert_eq!(
            graphql.execute_json(r#"{ foo(value: "forty-two") }"#, context()).await,
            json!({"data":{"foo":42}})
        );
    }
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Legacy type Query { foo(value: Legacy): Legacy @field(resolver: "Foo") }"#)
            .scalar("Legacy", |v| v == &json!("valid"))
            .resolver("Foo", |info| async move { Ok(info.args["value"].clone()) }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json(r#"{ foo(value: "valid") }"#, context()).await,
        json!({"data":{"foo":"valid"}})
    );
    assert!(
        graphql
            .execute_json(r#"{ foo(value: "invalid") }"#, context())
            .await
            .get("errors")
            .is_some()
    );
}

// Additional Rust type boundary: registering a codec name must not turn an
// input object or built-in scalar into a custom scalar leaf.
#[tokio::test]
async fn codecs_only_bind_declared_custom_scalar_leaves() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"input Item { n: Int! } type Query { foo(item: Item!, n: Int!): Int! @field(resolver: "Foo") }"#,
            )
            .scalar_codec(
                "Item",
                ScalarCodec::new(|_| Err(Error::client("not a scalar")), |_| unreachable!()),
            )
            .scalar_codec(
                "Int",
                ScalarCodec::new(|_| Err(Error::client("not custom")), |_| unreachable!()),
            )
            .resolver("Foo", |info| async move {
                Ok(json!(
                    info.args["item"]["n"].as_i64().unwrap() + info.args["n"].as_i64().unwrap()
                ))
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo(item: {n: 40}, n: 2) }", context()).await,
        json!({"data":{"foo":42}})
    );
}

// DateScalarTestBase.php::testParsesValueString and
// TypeRegistryTest.php::testTransformScalars: observe native domain conversion,
// not PHP object identity. DateTest's valid string role uses n:42 instead.
#[tokio::test]
async fn test_parses_value_string() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"scalar Encoded type Query { foo(value: Encoded!): Int! @field(resolver: "Foo") }"#)
            .scalar_codec("Encoded", codec())
            .resolver("Foo", |info| async move { Ok(info.args["value"].clone()) }),
    )
    .unwrap();
    let request =
        Request::new("query($v: Encoded!) { foo(value: $v) }").variables(Variables::from_json(json!({"v":"n:42"})));
    assert_eq!(
        graphql.execute_json(request, context()).await,
        json!({"data":{"foo":42}})
    );
}
