//! Lifecycle ports use real schema build/execution with native callbacks, not Laravel's event dispatcher.
//!
//! Oracle: nuwave/lighthouse v6.72.5, commit 574cdcfe20331cb8bb8c3a82288a3d78f9656561.
//! Each port below names its original method; other cases are additional Rust contract tests.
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

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use laravel_lighthouse::lifecycle::{ExecutionHooks, ExtensionResponse};
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Document;
use laravel_lighthouse::{
    AuthUser, Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row, Variables,
};
use serde_json::{Value, json};

// Additional Rust control: no-hook execution must enforce complexity before resolver effects.
#[tokio::test]
async fn complexity_without_hooks_precedes_resolver_effects() {
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"type Query { foo: Int @field(resolver: "Foo") }"#)
        .resolver("Foo", move |_| {
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(json!(42)) }
        });
    lighthouse.settings_mut().max_query_complexity = Some(1);
    let graphql = GraphQL::build(lighthouse).unwrap();
    let response = graphql.execute_json("{ a: foo b: foo }", context()).await;
    assert_eq!(
        response,
        json!({"data": null, "errors": [{"message": "Max query complexity should be 1 but got 2."}]})
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

// Additional Rust control: selected-operation variable defaults participate in admission.
#[tokio::test]
async fn complexity_uses_selected_operation_variable_defaults() {
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"type Query { foo(n: Int!): Int @field(resolver: "Foo") @complexity(resolver: "Cost") }"#)
        .resolver("Foo", move |_| {
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(json!(42)) }
        })
        .complexity("Cost", |children, args| {
            usize::try_from(args["n"].as_u64().unwrap_or(0)).unwrap() + children
        });
    lighthouse.settings_mut().max_query_complexity = Some(2);
    let graphql = GraphQL::build(lighthouse).unwrap();
    let request = Request::new("query Cheap($n: Int! = 1) { foo(n: $n) } query Costly($n: Int! = 3) { foo(n: $n) }")
        .operation_name("Costly");
    let response = graphql.execute_json(request, context()).await;
    assert_eq!(
        response,
        json!({"data": null, "errors": [{"message": "Max query complexity should be 2 but got 3."}]})
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

// Additional Rust control: absent contributions differ from an explicit null overwrite.
#[tokio::test]
async fn extension_null_is_not_an_absent_contribution() {
    let graphql = GraphQL::build(foo().lifecycle(|| {
        let calls = std::cell::Cell::new(0);
        ExecutionHooks::new()
            .build_extensions_response(move |_| {
                calls.set(calls.get() + 1);
                assert_eq!(calls.get(), 1);
                Box::pin(async {
                    Ok(Some(ExtensionResponse {
                        key: "answer".into(),
                        content: 42.into(),
                    }))
                })
            })
            .build_extensions_response(|_| Box::pin(async { Ok(None) }))
            .build_extensions_response(|_| {
                Box::pin(async {
                    Ok(Some(ExtensionResponse {
                        key: "answer".into(),
                        content: Value::Null,
                    }))
                })
            })
            .manipulate_result(|event| {
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    assert!(event.response.extensions.contains_key("answer"));
                    assert_eq!(event.response.extensions["answer"], Value::Null);
                    Ok(())
                })
            })
    }))
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}, "extensions": {"answer": null}})
    );
}

// Additional Rust control: engine validation rejection still reaches ordinary finalization.
#[tokio::test]
async fn validation_rejection_finalizes_without_resolver_effects() {
    let ends = Arc::new(AtomicUsize::new(0));
    let factory_ends = Arc::clone(&ends);
    let graphql = GraphQL::build(foo().lifecycle(move || {
        let ends = Arc::clone(&factory_ends);
        ExecutionHooks::new().end_execution(move |event| {
            assert_eq!(event.response.errors.len(), 1);
            assert_eq!(event.response.data, Value::Null);
            ends.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })
    }))
    .unwrap();
    let response = graphql.execute_json("{ missing }", context()).await;
    assert_eq!(response["data"], Value::Null);
    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
    assert_eq!(
        response["errors"][0]["message"],
        r#"Unknown field "missing" on type "Query"."#
    );
    assert_eq!(ends.load(Ordering::SeqCst), 1);
}

// Additional Rust control: final validation accepts only the built-in generated Relay marker.
#[tokio::test]
async fn ast_hook_preserves_generated_relay_node_fields() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(r#"type Query { foo: Int @field(resolver: "Foo") } type User @node { id: ID! }"#)
        .resolver("Foo", |_| async { Ok(json!(42)) });
    let original = GraphQL::build(lighthouse.clone()).unwrap().sdl();
    let graphql = GraphQL::build(lighthouse.manipulate_ast(|event| {
        assert!(
            event.document.types["Query"]
                .fields()
                .iter()
                .any(|field| field.name == "node")
        );
        Ok(())
    }))
    .unwrap();
    assert_eq!(graphql.sdl(), original);
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
    assert!(GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: Int @lighthouseNodeField }")).is_err());
    assert!(
        GraphQL::build(foo().manipulate_ast(|event| {
            let replacement = Document::parse("type Query { foo: Int @lighthouseNodeField }")?;
            event
                .document
                .types
                .insert("Query".into(), replacement.types["Query"].clone());
            Ok(())
        }))
        .is_err()
    );
}

// Native review regression: private resolver syntax is not proof of builtin generation.
#[test]
fn relay_private_marker_requires_builtin_generation() {
    const AUTHORED: &str = "interface Node { id: ID! } type User implements Node { id: ID! } type Query { node(id: ID!): Node @lighthouseNodeField }";
    const GENUINE: &str = "type Query { foo: Int } type User @node { id: ID! }";
    let source = GraphQL::build(Lighthouse::new().schema_sdl(AUTHORED));
    let noop = GraphQL::build(Lighthouse::new().schema_sdl(AUTHORED).manipulate_ast(|_| Ok(())));
    let hidden = GraphQL::build(Lighthouse::new().schema_sdl("interface Node { id: ID! } type User implements Node { id: ID! } type Query { foo: Int node(id: ID!): Node @hide(env: [\"production\"]) @lighthouseNodeField }").manipulate_ast(|_| Ok(())));
    let forged = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("interface Node { id: ID! } type User implements Node { id: ID! } type Query { foo: Int }")
            .manipulate_ast(|event| {
                let fake = Document::parse(AUTHORED)?;
                event
                    .document
                    .types
                    .get_mut("Query")
                    .unwrap()
                    .fields_mut()
                    .unwrap()
                    .push(fake.types["Query"].fields()[0].clone());
                Ok(())
            }),
    );
    let altered_generated = GraphQL::build(Lighthouse::new().schema_sdl(GENUINE).manipulate_ast(|event| {
        let node = event
            .document
            .types
            .get_mut("Query")
            .unwrap()
            .fields_mut()
            .unwrap()
            .iter_mut()
            .find(|field| field.name == "node")
            .unwrap();
        node.args[0].default = Some("forged-default".into());
        Ok(())
    }));
    let genuine = GraphQL::build(Lighthouse::new().schema_sdl(GENUINE).manipulate_ast(|_| Ok(())));
    assert_eq!(
        [
            source.is_err(),
            noop.is_err(),
            hidden.is_err(),
            forged.is_err(),
            altered_generated.is_err(),
            genuine.is_ok()
        ],
        [true, true, true, true, true, true],
        "baseline source / no-op source / hidden source / hook-forged / altered generated / genuine generated"
    );
}

// Native review regression: builtin removal must not erase source directive failures.
#[test]
fn ast_hooks_do_not_hide_invalid_discarded_directives() {
    let cases = [
        (
            "type Query { foo: Int bad: Int @hide(env: [\"production\"]) @nope }",
            "No directive found for `nope` on [Query.bad].",
        ),
        (
            "type Query { foo: Int bad: Int @hide(env: [\"production\"], unexpected: true) }",
            "The directive @hide on [Query.bad] has no argument `unexpected`.",
        ),
        (
            "type Query { foo: Int bad: Int @hide(env: [\"production\"]) @field(resolver: \"Foo\", unexpected: true) }",
            "The directive @field on [Query.bad] has no argument `unexpected`.",
        ),
        (
            "type Query { foo: Int bad(value: Int @nope): Int @hide(env: [\"production\"]) }",
            "No directive found for `nope` on [Query.bad(value:)].",
        ),
        (
            "type Query { foo: Int bad: Int @show(env: [\"development\"]) @nope }",
            "No directive found for `nope` on [Query.bad].",
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(sdl, _)| {
            let source = GraphQL::build(Lighthouse::new().schema_sdl(*sdl))
                .err()
                .map(|error| error.to_string());
            let hooked = GraphQL::build(Lighthouse::new().schema_sdl(*sdl).manipulate_ast(|_| Ok(())))
                .err()
                .map(|error| error.to_string());
            (source, hooked)
        })
        .collect();
    let expected: Vec<_> = cases
        .iter()
        .map(|(_, message)| (Some((*message).to_owned()), Some((*message).to_owned())))
        .collect();
    assert_eq!(
        actual, expected,
        "hidden unknown / invalid hide args / invalid field args / hidden argument / show-filtered unknown"
    );
}

struct NoData;

impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("lifecycle fixtures must not access a database")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("lifecycle fixtures must not access a database")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("lifecycle fixtures must not access a database")
    }
}

fn context() -> Context {
    Context::new(Arc::new(NoData))
}

// tests/Unit/Events/ManipulateASTTest.php::testManipulateTheAST.
// Native adaptation: replace Query through Document; explicit resolver replaces PHP's Foo class.
#[tokio::test]
async fn test_manipulate_the_ast() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { bar: String }")
            .manipulate_ast(|event| {
                let replacement = Document::parse(r#"type Query { foo: Int @field(resolver: "Foo") }"#)?;
                event
                    .document
                    .types
                    .insert("Query".to_owned(), replacement.types["Query"].clone());
                Ok(())
            })
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();

    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
}
#[derive(Clone, Copy, Debug)]
enum FailingStage {
    Start,
    Extensions,
    Result,
    End,
}

// Additional Rust policy: fail-fast non-final hooks, preserve partial effects and primary errors,
// then attempt every end callback exactly once and append all finalization errors.
#[tokio::test]
async fn finalizes_ordinary_failures_without_hiding_primary_errors() {
    for stage in [
        FailingStage::Start,
        FailingStage::Extensions,
        FailingStage::Result,
        FailingStage::End,
    ] {
        let stages = Arc::new(Mutex::new(Vec::new()));
        let factory_stages = Arc::clone(&stages);
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(r#"type Query { foo: Int @field(resolver: "Fail") }"#)
                .resolver("Fail", |_| async {
                    Err(laravel_lighthouse::Error::client("resolver failed"))
                })
                .lifecycle(move || {
                    let start = Arc::clone(&factory_stages);
                    let extensions = Arc::clone(&factory_stages);
                    let result = Arc::clone(&factory_stages);
                    let later_result = Arc::clone(&factory_stages);
                    let end = Arc::clone(&factory_stages);
                    let later_end = Arc::clone(&factory_stages);
                    ExecutionHooks::new()
                        .start_execution(move |_| {
                            start.lock().unwrap().push("start");
                            Box::pin(async move {
                                if matches!(stage, FailingStage::Start) {
                                    Err(laravel_lighthouse::Error::client("start failed"))
                                } else {
                                    Ok(())
                                }
                            })
                        })
                        .build_extensions_response(|_| {
                            Box::pin(async {
                                Ok(Some(ExtensionResponse {
                                    key: "retained".into(),
                                    content: true.into(),
                                }))
                            })
                        })
                        .build_extensions_response(move |_| {
                            extensions.lock().unwrap().push("extensions");
                            Box::pin(async move {
                                if matches!(stage, FailingStage::Extensions) {
                                    Err(laravel_lighthouse::Error::client("extensions failed"))
                                } else {
                                    Ok(None)
                                }
                            })
                        })
                        .manipulate_result(move |event| {
                            result.lock().unwrap().push("result");
                            Box::pin(async move {
                                event.response.data = json!({"foo": 43});
                                if matches!(stage, FailingStage::Result) {
                                    Err(laravel_lighthouse::Error::client("result failed"))
                                } else {
                                    Ok(())
                                }
                            })
                        })
                        .manipulate_result(move |_| {
                            later_result.lock().unwrap().push("later result");
                            Box::pin(async { Ok(()) })
                        })
                        .end_execution(move |_| {
                            end.lock().unwrap().push("end");
                            Box::pin(async { Err(laravel_lighthouse::Error::client("end failed")) })
                        })
                        .end_execution(move |_| {
                            later_end.lock().unwrap().push("later end");
                            Box::pin(async { Err(laravel_lighthouse::Error::client("later end failed")) })
                        })
                }),
        )
        .unwrap();
        let response = graphql.execute_json("{ foo }", context()).await;
        let messages: Vec<_> = response["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|error| error["message"].as_str().unwrap())
            .collect();
        let (expected_messages, expected_stages, expected_data) = match stage {
            FailingStage::Start => (
                vec!["start failed", "end failed", "later end failed"],
                vec!["start", "end", "later end"],
                Value::Null,
            ),
            FailingStage::Extensions => (
                vec!["resolver failed", "extensions failed", "end failed", "later end failed"],
                vec!["start", "extensions", "end", "later end"],
                json!({"foo": null}),
            ),
            FailingStage::Result => (
                vec!["resolver failed", "result failed", "end failed", "later end failed"],
                vec!["start", "extensions", "result", "end", "later end"],
                json!({"foo": 43}),
            ),
            FailingStage::End => (
                vec!["resolver failed", "end failed", "later end failed"],
                vec!["start", "extensions", "result", "later result", "end", "later end"],
                json!({"foo": 43}),
            ),
        };
        assert_eq!(messages, expected_messages, "{stage:?}");
        assert_eq!(*stages.lock().unwrap(), expected_stages, "{stage:?}");
        assert_eq!(response["data"], expected_data, "{stage:?}");
        if !matches!(stage, FailingStage::Start) {
            assert_eq!(response["extensions"]["retained"], true, "{stage:?}");
        }
    }
}
// Additional missing-reference regression extending
// tests/Unit/Events/ManipulateASTTest.php::testManipulateTheAST.
// Native adaptation: insert the missing object before final validation, not a PHP event listener.
#[tokio::test]
async fn ast_hooks_can_repair_missing_references() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Foo @field(resolver: "Foo") }"#)
            .manipulate_ast(|event| {
                let addition = Document::parse("type Foo { id: String! }")?;
                event.document.types.insert("Foo".into(), addition.types["Foo"].clone());
                Ok(())
            })
            .resolver("Foo", |_| async { Ok(json!({"id": "foo"})) }),
    )
    .expect("AST hook must repair the missing Foo reference before validation");

    assert_eq!(
        graphql.execute_json("{ foo { id } }", context()).await,
        json!({"data": {"foo": {"id": "foo"}}})
    );
}
// Additional Rust contract: final mutated references are still checked; no-hook diagnostics stay exact.
#[test]
fn validates_final_references_and_preserves_no_hook_diagnostics() {
    let sdl = r#"type Query { foo: Missing @field(resolver: "Foo") }"#;
    let plain = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(sdl)
            .resolver("Foo", |_| async { Ok(Value::Null) }),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        plain,
        "The type [Missing] of [Query.foo] is not defined or is not an output type."
    );
    let mutated = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String }")
            .manipulate_ast(|event| {
                event.document.types["Query"].fields_mut().unwrap()[0].ty =
                    laravel_lighthouse::schema::Ty::named("Missing");
                Ok(())
            }),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(mutated, plain);
}
// Additional Rust case: final AST checks reject inserted unsupported directives and missing resolvers;
// baseline directive checks must not reject a placeholder that the manipulator replaces.
#[tokio::test]
async fn validates_manipulated_ast_before_freezing_plans() {
    let graphql = GraphQL::build(
        foo()
            .schema_sdl("type Query { placeholder: String @replaceMe }")
            .manipulate_ast(|event| {
                let replacement = Document::parse(r#"type Query { foo: Int @field(resolver: "Foo") }"#)?;
                event
                    .document
                    .types
                    .insert("Query".into(), replacement.types["Query"].clone());
                Ok(())
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
    for sdl in [
        "type Query { foo: Int @nope }",
        r#"type Query { foo: Int @field(resolver: "Missing") }"#,
        "type Query { foo: Missing }",
    ] {
        let sdl = sdl.to_owned();
        let result = GraphQL::build(foo().manipulate_ast(move |event| {
            let replacement = Document::parse(&sdl)?;
            event
                .document
                .types
                .insert("Query".into(), replacement.types["Query"].clone());
            Ok(())
        }));
        assert!(result.is_err(), "invalid manipulated schema was accepted");
    }
}
fn foo() -> Lighthouse {
    Lighthouse::new()
        .schema_sdl(r#"type Query { foo: Int @field(resolver: "Foo") }"#)
        .resolver("Foo", |_| async { Ok(json!(42)) })
}
// Additional Rust case: custom AST hooks see generated pagination types, then their added fields are planned.
#[tokio::test]
async fn ast_hooks_follow_builtin_manipulation() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { users: [User!]! @paginate(defaultCount: 2) } type User { id: ID! }")
            .resolver("Foo", |_| async { Ok(json!(42)) })
            .manipulate_ast(|event| {
                assert!(event.document.get("UserPaginator").is_some());
                let addition = Document::parse(r#"type Query { foo: Int @field(resolver: "Foo") }"#)?;
                let fields = event.document.types.get_mut("Query").unwrap().fields_mut().unwrap();
                fields.push(addition.types["Query"].fields()[0].clone());
                Ok(())
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
}
// tests/Unit/Events/ManipulateResultTest.php::testManipulateTheResult.
// Native adaptation: a lending async callback mutates async-graphql's response data.
#[tokio::test]
async fn test_manipulate_the_result() {
    let graphql = GraphQL::build(foo().lifecycle(|| {
        ExecutionHooks::new().manipulate_result(|event| {
            Box::pin(async move {
                event.response.data = json!({"foo": 43});
                Ok(())
            })
        })
    }))
    .unwrap();

    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 43}})
    );
}

#[tokio::test]
async fn execute_json_reuses_the_data_seen_by_end_hooks() {
    let address = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&address);
    let graphql = GraphQL::build(foo().lifecycle(move || {
        let observed = Arc::clone(&observed);
        ExecutionHooks::new().end_execution(move |event| {
            let name = event.response.data["__typename"].as_str().unwrap();
            observed.store(name.as_ptr().addr(), Ordering::Relaxed);
            Box::pin(async { Ok(()) })
        })
    }))
    .unwrap();

    let response = graphql.execute_json("{ __typename }", context()).await;
    let name = response["data"]["__typename"].as_str().unwrap();
    assert_eq!(name, "Query");
    assert_eq!(name.as_ptr().addr(), address.load(Ordering::Relaxed));
}

// tests/Integration/LifecycleEventsTest.php::testDispatchesProperLifecycleEvents.
// Project onto the five supported events; Rust adds extension collision/null and final-result assertions.
#[tokio::test]
async fn test_dispatches_proper_lifecycle_events() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let end_result = Arc::new(Mutex::new(None));
    let ast_trace = Arc::clone(&trace);
    let factory_trace = Arc::clone(&trace);
    let factory_result = Arc::clone(&end_result);
    let graphql = GraphQL::build(
        foo()
            .manipulate_ast(move |_| {
                ast_trace.lock().unwrap().push("ManipulateAST");
                Ok(())
            })
            .lifecycle(move || {
                let start_trace = Arc::clone(&factory_trace);
                let extensions_trace = Arc::clone(&factory_trace);
                let result_trace = Arc::clone(&factory_trace);
                let end_trace = Arc::clone(&factory_trace);
                let end_result = Arc::clone(&factory_result);
                ExecutionHooks::new()
                    .start_execution(move |_| {
                        start_trace.lock().unwrap().push("StartExecution");
                        Box::pin(async { Ok(()) })
                    })
                    .build_extensions_response(move |event| {
                        extensions_trace.lock().unwrap().push("BuildExtensionsResponse");
                        Box::pin(async move {
                            assert_eq!(event.response.data, json!({"foo": 42}));
                            Ok(Some(ExtensionResponse {
                                key: "answer".into(),
                                content: 1.into(),
                            }))
                        })
                    })
                    .build_extensions_response(|_| Box::pin(async { Ok(None) }))
                    .manipulate_result(move |event| {
                        result_trace.lock().unwrap().push("ManipulateResult");
                        Box::pin(async move {
                            tokio::task::yield_now().await;
                            assert_eq!(event.response.extensions["answer"], json!(2));
                            event.response.data = json!({"foo": 43});
                            Ok(())
                        })
                    })
                    .end_execution(move |event| {
                        end_trace.lock().unwrap().push("EndExecution");
                        *end_result.lock().unwrap() = Some(serde_json::to_value(event.response).unwrap());
                        Box::pin(async { Ok(()) })
                    })
            })
            .lifecycle(|| {
                ExecutionHooks::new().build_extensions_response(|_| {
                    Box::pin(async {
                        Ok(Some(ExtensionResponse {
                            key: "answer".into(),
                            content: 2.into(),
                        }))
                    })
                })
            }),
    )
    .unwrap();

    let response = graphql.execute_json("{ foo }", context()).await;
    assert_eq!(response, json!({"data": {"foo": 43}, "extensions": {"answer": 2}}));
    assert_eq!(*end_result.lock().unwrap(), Some(response));
    assert_eq!(
        *trace.lock().unwrap(),
        [
            "ManipulateAST",
            "StartExecution",
            "BuildExtensionsResponse",
            "ManipulateResult",
            "EndExecution"
        ]
    );
}
// Additional Rust case: syntax rejection does not fabricate execution events or create hook state.
#[tokio::test]
async fn parse_rejection_does_not_start_execution() {
    let created = Arc::new(AtomicUsize::new(0));
    let factory_created = Arc::clone(&created);
    let graphql = GraphQL::build(foo().lifecycle(move || {
        factory_created.fetch_add(1, Ordering::SeqCst);
        ExecutionHooks::new()
    }))
    .unwrap();
    let response = graphql.execute_json("{", context()).await;
    assert!(response["errors"].is_array(), "{response}");
    assert_eq!(created.load(Ordering::SeqCst), 0);
}
// Additional Rust case: a parsed operation rejected by complexity limits still finalizes once.
#[tokio::test]
async fn complexity_rejection_finalizes_execution() {
    let stages = Arc::new(Mutex::new(Vec::new()));
    let factory_stages = Arc::clone(&stages);
    let mut lighthouse = foo().lifecycle(move || {
        let start = Arc::clone(&factory_stages);
        let extensions = Arc::clone(&factory_stages);
        let result = Arc::clone(&factory_stages);
        let end = Arc::clone(&factory_stages);
        ExecutionHooks::new()
            .start_execution(move |_| {
                start.lock().unwrap().push("start");
                Box::pin(async { Ok(()) })
            })
            .build_extensions_response(move |_| {
                extensions.lock().unwrap().push("extensions");
                Box::pin(async { Ok(None) })
            })
            .manipulate_result(move |_| {
                result.lock().unwrap().push("result");
                Box::pin(async { Ok(()) })
            })
            .end_execution(move |event| {
                end.lock().unwrap().push("end");
                assert_eq!(event.response.errors.len(), 1);
                Box::pin(async { Ok(()) })
            })
    });
    lighthouse.settings_mut().max_query_complexity = Some(0);
    let response = GraphQL::build(lighthouse)
        .unwrap()
        .execute_json("{ foo }", context())
        .await;
    assert_eq!(
        response["errors"][0]["message"],
        "Max query complexity should be 0 but got 1."
    );
    assert_eq!(*stages.lock().unwrap(), ["start", "extensions", "result", "end"]);
}
// Additional Rust case: hook errors use safe error formatting without inventing query locations.
#[tokio::test]
async fn hook_errors_have_no_fabricated_source_location() {
    let graphql = GraphQL::build(foo().lifecycle(|| {
        ExecutionHooks::new()
            .manipulate_result(|_| Box::pin(async { Err(laravel_lighthouse::Error::internal("private diagnostic")) }))
    }))
    .unwrap();
    let response = graphql.execute_json("{ foo }", context()).await;
    assert_eq!(
        response,
        json!({"data": {"foo": 42}, "errors": [{"message": "Internal server error"}]})
    );
}
// Additional Rust case: cancellation drops operation-owned state, without async finalization guarantees.
#[tokio::test]
async fn cancellation_drops_state_without_running_end_hooks() {
    struct DropProbe(Arc<AtomicUsize>);
    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let ended = Arc::new(AtomicUsize::new(0));
    let factory_dropped = Arc::clone(&dropped);
    let factory_ended = Arc::clone(&ended);
    let graphql = GraphQL::build(foo().lifecycle(move || {
        let guard = DropProbe(Arc::clone(&factory_dropped));
        let ended = Arc::clone(&factory_ended);
        ExecutionHooks::new()
            .start_execution(move |_| {
                let _guard = &guard;
                Box::pin(std::future::pending())
            })
            .end_execution(move |_| {
                ended.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            })
    }))
    .unwrap();
    let mut execution = Box::pin(graphql.execute("{ foo }", context()));
    std::future::poll_fn(|cx| {
        assert!(execution.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(execution);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert_eq!(ended.load(Ordering::SeqCst), 0);
}
#[derive(Default)]
struct OperationIdentity {
    actor: String,
    operation: String,
    number: i64,
    starts: usize,
}

// Additional Rust case: concurrent named operations carry different variables/actors through fresh hooks.
#[tokio::test]
async fn isolates_concurrent_operation_state() {
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let created = Arc::new(AtomicUsize::new(0));
    let factory_created = Arc::clone(&created);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { value(n: Int!): Int! @field(resolver: "Value") }"#)
            .resolver("Value", |info| async move { Ok(info.args["n"].clone()) })
            .lifecycle(move || {
                factory_created.fetch_add(1, Ordering::SeqCst);
                let state = Arc::new(Mutex::new(OperationIdentity::default()));
                let start_state = Arc::clone(&state);
                let end_state = Arc::clone(&state);
                let barrier = Arc::clone(&barrier);
                ExecutionHooks::new()
                    .start_execution(move |event| {
                        let mut state = start_state.lock().unwrap();
                        state.actor = event.context.user().unwrap().downcast::<String>().unwrap().as_ref().clone();
                        state.operation = event.request.operation_name.clone().unwrap();
                        state.number = event.request.variables.get("n").unwrap().to_string().parse().unwrap();
                        state.starts += 1;
                        Box::pin(async { Ok(()) })
                    })
                    .build_extensions_response(move |_| {
                        let barrier = Arc::clone(&barrier);
                        let state = Arc::clone(&state);
                        Box::pin(async move {
                            barrier.wait().await;
                            let state = state.lock().unwrap();
                            Ok(Some(ExtensionResponse {
                                key: "operation".into(),
                                content: json!({"actor": state.actor.clone(), "name": state.operation.clone(), "n": state.number, "starts": state.starts}),
                            }))
                        })
                    })
                    .end_execution(move |event| {
                        let state = end_state.lock().unwrap();
                        assert_eq!(event.context.user().unwrap().downcast::<String>().unwrap().as_str(), state.actor);
                        assert_eq!(event.response.data, json!({"value": state.number}));
                        Box::pin(async { Ok(()) })
                    })
            }),
    ).unwrap();
    fn operation(name: &str, n: i64) -> Request {
        Request::new("query One($n: Int!) { value(n: $n) } query Two($n: Int!) { value(n: $n) }")
            .operation_name(name)
            .variables(Variables::from_json(json!({"n": n})))
    }
    let first_context = context().with_user(Some(AuthUser::new(Row::new(), "alice".to_owned())));
    let second_context = context().with_user(Some(AuthUser::new(Row::new(), "bob".to_owned())));
    let first_graphql = graphql.clone();
    let mut first = tokio::spawn(async move { first_graphql.execute_json(operation("One", 7), first_context).await });
    let mut second = tokio::spawn(async move { graphql.execute_json(operation("Two", 9), second_context).await });
    let outcome = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(&mut first, &mut second) }).await;
    if outcome.is_err() {
        first.abort();
        second.abort();
        let (first, second) = tokio::join!(first, second);
        for result in [first, second] {
            if let Err(error) = result {
                assert!(error.is_cancelled(), "unexpected task failure: {error}");
            }
        }
        panic!("concurrent lifecycle operations did not finish");
    }
    let (first, second) = outcome.unwrap();
    assert_eq!(
        first.unwrap(),
        json!({"data": {"value": 7}, "extensions": {"operation": {"actor": "alice", "name": "One", "n": 7, "starts": 1}}})
    );
    assert_eq!(
        second.unwrap(),
        json!({"data": {"value": 9}, "extensions": {"operation": {"actor": "bob", "name": "Two", "n": 9, "starts": 1}}})
    );
    assert_eq!(created.load(Ordering::SeqCst), 2);
}
#[cfg(feature = "laravel")]
mod http {
    use super::*;
    use laravel::config::database::ConnectionConfig;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::LighthouseServiceProvider;

    // tests/Integration/ErrorTest.php::testSplitsErrorsForMultipleOperations.
    // Native errors are returned, not thrown; data:null is explicit. Also test a rejected batch member,
    // successful response mutation, fresh callback state, and successive HTTP calls.
    #[laravel::test]
    async fn test_splits_errors_for_multiple_operations() {
        let created = Arc::new(AtomicUsize::new(0));
        let ended = Arc::new(AtomicUsize::new(0));
        let factory_created = Arc::clone(&created);
        let factory_ended = Arc::clone(&ended);
        let provider = LighthouseServiceProvider::new(foo().lifecycle(move || {
            factory_created.fetch_add(1, Ordering::SeqCst);
            let ended = Arc::clone(&factory_ended);
            let mut starts = 0;
            ExecutionHooks::new()
                .start_execution(move |event| {
                    starts += 1;
                    assert_eq!(starts, 1);
                    let operation = event.request.operation_name.clone();
                    Box::pin(async move {
                        match operation.as_deref() {
                            Some("Foo" | "Bar") => Err(laravel_lighthouse::Error::internal(operation.unwrap())),
                            _ => Ok(()),
                        }
                    })
                })
                .manipulate_result(|event| {
                    Box::pin(async move {
                        event.response.data = json!({"foo": 43});
                        Ok(())
                    })
                })
                .end_execution(move |_| {
                    ended.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async { Ok(()) })
                })
        }));
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_DEBUG", "true"),
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "sync"),
                ("BROADCAST_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "memory"),
                ("FEATURE_STORE", "memory"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(|config, _| {
                config.database.default = "lifecycle".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("lifecycle", connection);
            })
            .with_providers(move |providers| {
                providers.add(provider);
            })
            .create();
        let response = app
            .post("/graphql")
            .json(json!([
                {"query": "query Foo { foo }", "operationName": "Foo"},
                {"query": "query Bar { foo }", "operationName": "Bar"},
                "not an operation",
                {"query": "{ foo }"},
            ]))
            .await;
        response.assert_ok();
        assert_eq!(
            response.json(),
            json!([
                {"data": null, "errors": [{"message": "Internal server error", "extensions": {"debugMessage": "Foo"}}]},
                {"data": null, "errors": [{"message": "Internal server error", "extensions": {"debugMessage": "Bar"}}]},
                {"errors": [{"message": "The batched operation is not a GraphQL operation.", "extensions": {"category": "request"}}]},
                {"data": {"foo": 43}},
            ])
        );
        assert_eq!(created.load(Ordering::SeqCst), 3);
        assert_eq!(ended.load(Ordering::SeqCst), 3);
        app.post("/graphql")
            .json(json!({"query": "{ foo }"}))
            .await
            .assert_ok()
            .assert_json_path("data.foo", 43);
        assert_eq!(created.load(Ordering::SeqCst), 4);
        assert_eq!(ended.load(Ordering::SeqCst), 4);
    }
}
