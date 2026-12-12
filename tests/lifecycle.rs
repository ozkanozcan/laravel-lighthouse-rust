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

fn foo() -> Lighthouse {
    Lighthouse::new()
        .schema_sdl(r#"type Query { foo: Int @field(resolver: "Foo") }"#)
        .resolver("Foo", |_| async { Ok(json!(42)) })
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

// tests/Unit/Events/ManipulateResultTest.php::testManipulateTheResult.
// Native adaptation: a lending async callback mutates async-graphql's response data.
#[tokio::test]
async fn test_manipulate_the_result() {
    let graphql = GraphQL::build(foo().lifecycle(|| {
        ExecutionHooks::new().manipulate_result(|event| {
            Box::pin(async move {
                event.response.data = async_graphql::value!({"foo": 43});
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
                            assert_eq!(event.response.data, async_graphql::value!({"foo": 42}));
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
                            assert_eq!(event.response.extensions["answer"], 2.into());
                            event.response.data = async_graphql::value!({"foo": 43});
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
                                event.response.data = async_graphql::value!({"foo": 43});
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

// Additional Rust case: lifecycle validation must inspect the engine's supplied parsed document,
// not unrelated source text retained in Request::query.
#[tokio::test]
async fn lifecycle_complexity_uses_the_supplied_parsed_operation() {
    let mut lighthouse = foo().lifecycle(ExecutionHooks::new);
    lighthouse.settings_mut().max_query_complexity = Some(1);
    let graphql = GraphQL::build(lighthouse).unwrap();
    let mut request = Request::new("{ foo }");
    request.set_parsed_query(async_graphql::parser::parse_query("{ a: foo b: foo }").unwrap());
    let response = graphql.execute_json(request, context()).await;
    assert_eq!(response["data"], Value::Null);
    assert_eq!(
        response["errors"][0]["message"],
        "Max query complexity should be 1 but got 2."
    );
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
                        event.response.data = async_graphql::value!({"foo": 43});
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
                                content: async_graphql::value!({"actor": state.actor.clone(), "name": state.operation.clone(), "n": state.number, "starts": state.starts}),
                            }))
                        })
                    })
                    .end_execution(move |event| {
                        let state = end_state.lock().unwrap();
                        assert_eq!(event.context.user().unwrap().downcast::<String>().unwrap().as_str(), state.actor);
                        assert_eq!(event.response.data, async_graphql::value!({"value": state.number}));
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
