//! Native public-seam composition controls; no additional PHP method ports.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use laravel_lighthouse::lifecycle::ExecutionHooks;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Document;
use laravel_lighthouse::{
    Context, DataSource, DirectiveExtension, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row,
};
use serde_json::{Value, json};

struct NoData;

impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("composition controls must not access a database")
    }
    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("composition controls must not access a database")
    }
    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("composition controls must not access a database")
    }
}

fn tagged() -> Lighthouse {
    Lighthouse::new()
        .schema_sdl("type Query { foo: Int @field(resolver: \"Foo\") }")
        .resolver("Foo", |_| async { Ok(json!(42)) })
        .directive(DirectiveExtension::metadata(
            "directive @tag(n: Int!) on FIELD_DEFINITION",
        ))
}

#[test]
fn whole_document_replacement_preserves_registration_authority() {
    let mut lighthouse = Lighthouse::new()
        .schema_sdl("type Query { alive: Int hidden: Int @hide(env: [\"production\"]) @tag(n: \"bad\") }")
        .directive(DirectiveExtension::metadata(
            "directive @tag(n: Int!) on FIELD_DEFINITION",
        ))
        .manipulate_ast(|event| {
            assert_eq!(
                event.document.types["Query"]
                    .fields()
                    .iter()
                    .map(|field| field.name.as_str())
                    .collect::<Vec<_>>(),
                ["alive"]
            );
            *event.document = Document::parse("directive @tag(n: Int!) on FIELD_DEFINITION type Query { alive: Int }")?;
            Ok(())
        });
    lighthouse.settings_mut().environment = "production".to_owned();
    let error = GraphQL::build(lighthouse)
        .expect_err("whole-document replacement must not erase retained invalid registered usages");
    assert!(matches!(error, laravel_lighthouse::SchemaError::Definition(_)));
    assert_eq!(
        error.to_string(),
        "The directive @tag on [Query.hidden] has an invalid value for `n` (expected Int!)."
    );

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { alive: Int }")
            .directive(DirectiveExtension::metadata(
                "directive @tag(n: Int!) on FIELD_DEFINITION",
            ))
            .manipulate_ast(|event| {
                *event.document =
                    Document::parse("directive @tag(n: Int! = 1) on FIELD_DEFINITION type Query { alive: Int @tag }")?;
                Ok(())
            }),
    )
    .expect("valid whole-document replacement and registered argument-default repairs must remain supported");
    assert_eq!(
        graphql.document().directive_definitions["tag"].args[0].default,
        Some(1.into())
    );
}

#[test]
fn hook_removed_registered_definition_returns_schema_error() {
    for sdl in [
        "type Query { value: Int @tag }",
        "type Query { value: Int @tag @hide(env: [\"local\"]) alive: Int }",
        "type Query { value: Int }",
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(sdl)
                .directive(DirectiveExtension::metadata("directive @tag on FIELD_DEFINITION"))
                .manipulate_ast(|event| {
                    event.document.directive_definitions.shift_remove("tag");
                    Ok(())
                }),
        )
        .expect_err("removing a registered definition must return a schema error, not panic");
        assert!(matches!(error, laravel_lighthouse::SchemaError::Definition(_)));
        assert_eq!(
            error.to_string(),
            "No definition remains for registered directive @tag."
        );
    }

    let repaired = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { value: Int @tag }")
            .directive(DirectiveExtension::metadata(
                "directive @tag(n: Int!) on FIELD_DEFINITION",
            ))
            .manipulate_ast(|event| {
                event.document.directive_definitions.get_mut("tag").unwrap().args[0].default = Some(1.into());
                Ok(())
            }),
    );
    assert!(repaired.is_ok(), "{}", repaired.expect_err("checked repair result"));
}

#[test]
fn hook_added_directive_constants_are_validated_on_final_ast() {
    let result = GraphQL::build(tagged().manipulate_ast(|event| {
        let mut replacement =
            Document::parse("type Query { foo: Int @field(resolver: \"Foo\") @tag(n: \"invalid\") }")?;
        event
            .document
            .types
            .insert("Query".into(), replacement.types.shift_remove("Query").unwrap());
        Ok(())
    }));
    let error = result
        .expect_err("hook-added invalid directive constant must fail")
        .to_string();
    assert!(
        error.contains("@tag on [Query.foo] has an invalid value for `n`"),
        "{error}"
    );
}

#[test]
fn hook_repairs_surviving_directive_constants_before_final_validation() {
    let result = GraphQL::build(
        tagged()
            .schema_sdl("type Query { foo: Int @field(resolver: \"Foo\") @tag(n: \"invalid\") }")
            .manipulate_ast(|event| {
                let mut replacement = Document::parse("type Query { foo: Int @field(resolver: \"Foo\") @tag(n: 1) }")?;
                event
                    .document
                    .types
                    .insert("Query".into(), replacement.types.shift_remove("Query").unwrap());
                Ok(())
            }),
    );
    assert!(result.is_ok(), "{}", result.err().unwrap());
}

#[test]
fn hidden_directive_constants_still_fail_with_ast_hooks() {
    let result = GraphQL::build(tagged()
        .schema_sdl("type Query { foo: Int @field(resolver: \"Foo\") hidden: Int @hide(env: [\"local\"]) @tag(n: \"invalid\") }")
        .manipulate_ast(|_| Ok(())));
    let error = result
        .expect_err("builtin visibility must not erase invalid constants")
        .to_string();
    assert!(
        error.contains("@tag on [Query.hidden] has an invalid value for `n`"),
        "{error}"
    );
}

#[test]
fn hook_cannot_move_executable_directives_to_type_locations() {
    use async_graphql::parser::types::DirectiveLocation;
    use laravel_lighthouse::schema::Directive;

    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let middleware_calls = Arc::clone(&calls);
    let mut errors = Vec::new();
    for extension in [
        DirectiveExtension::resolver("directive @answer on FIELD_DEFINITION", move |_, _| {
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(json!(42)) }
        }),
        DirectiveExtension::middleware("directive @answer on FIELD_DEFINITION", move |_, info, next| {
            middleware_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { next.run(info).await })
        }),
    ] {
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { value: Int }")
                .directive(extension)
                .manipulate_ast(|event| {
                    event
                        .document
                        .directive_definitions
                        .get_mut("answer")
                        .unwrap()
                        .locations = vec![DirectiveLocation::Object];
                    event
                        .document
                        .types
                        .get_mut("Query")
                        .unwrap()
                        .directives
                        .push(Directive::new("answer"));
                    Ok(())
                }),
        );
        errors.push(result.err());
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        errors
            .iter()
            .all(|error| matches!(error, Some(laravel_lighthouse::SchemaError::Definition(_)))),
        "{errors:?}"
    );
    assert_eq!(
        errors
            .iter()
            .map(|error| error.as_ref().unwrap().to_string())
            .collect::<Vec<_>>(),
        vec!["Executable @answer supports only FIELD_DEFINITION."; 2]
    );

    let metadata = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { value: Int }")
            .directive(DirectiveExtension::metadata("directive @tag on FIELD_DEFINITION"))
            .manipulate_ast(|event| {
                event.document.directive_definitions.get_mut("tag").unwrap().locations =
                    vec![DirectiveLocation::Object];
                event
                    .document
                    .types
                    .get_mut("Query")
                    .unwrap()
                    .directives
                    .push(Directive::new("tag"));
                Ok(())
            }),
    );
    assert!(metadata.is_ok(), "{}", metadata.expect_err("checked metadata result"));
    let default_repair = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { value: Int @answer }")
            .directive(DirectiveExtension::resolver(
                "directive @answer(n: Int!) on FIELD_DEFINITION",
                |_, _| async { Ok(json!(42)) },
            ))
            .manipulate_ast(|event| {
                event.document.directive_definitions.get_mut("answer").unwrap().args[0].default = Some(1.into());
                Ok(())
            }),
    );
    assert!(
        default_repair.is_ok(),
        "{}",
        default_repair.expect_err("checked executable default repair")
    );
}

#[test]
fn hook_added_interface_callbacks_are_rejected() {
    let mut errors = Vec::new();
    for extension in [
        DirectiveExtension::resolver("directive @answer on FIELD_DEFINITION", |_, _| async { Ok(json!(42)) }),
        DirectiveExtension::middleware("directive @answer on FIELD_DEFINITION", |_, info, next| {
            Box::pin(async move { next.run(info).await })
        }),
    ] {
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { foo: Int @field(resolver: \"Foo\") } interface Item { value: Int }")
                .resolver("Foo", |_| async { Ok(json!(42)) })
                .directive(extension)
                .manipulate_ast(|event| {
                    let mut replacement = Document::parse("interface Item { value: Int @answer }")?;
                    event
                        .document
                        .types
                        .insert("Item".into(), replacement.types.shift_remove("Item").unwrap());
                    Ok(())
                }),
        );
        errors.push(result.err().map(|error| error.to_string()));
    }
    assert_eq!(
        errors,
        vec![Some("Executable @answer is not supported on interface field [Item.value].".into()); 2]
    );
}

#[tokio::test]
async fn generated_input_ast_hooks_directives_and_operation_hooks_compose_once() {
    let starts = Arc::new(AtomicUsize::new(0));
    let ends = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let wrapped = Arc::new(AtomicUsize::new(0));
    let factory_starts = Arc::clone(&starts);
    let factory_ends = Arc::clone(&ends);
    let resolver_calls = Arc::clone(&calls);
    let middleware_calls = Arc::clone(&wrapped);
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"
            directive @tag(order: [QueryUsersOrderByOrderByClause!] = [{column: ID, order: ASC}]) on FIELD_DEFINITION
            type User { id: ID! }
            type Query { users(orderBy: _ @orderBy(columns: ["id"])): [User!]! @all @tag foo(n: Int! = 2): Int @answer @wrap @complexity(resolver: "Cost") }
        "#)
        .directive(DirectiveExtension::metadata("directive @tag(order: [QueryUsersOrderByOrderByClause!] = [{column: ID, order: ASC}]) on FIELD_DEFINITION"))
        .directive(DirectiveExtension::resolver("directive @answer on FIELD_DEFINITION", move |_, info| {
            assert_eq!(info.args["n"], json!(2));
            resolver_calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(json!(42)) }
        }))
        .directive(DirectiveExtension::middleware("directive @wrap on FIELD_DEFINITION", move |_, info, next| {
            middleware_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { next.run(info).await })
        }))
        .complexity("Cost", |children, args| usize::try_from(args.get("n").and_then(Value::as_u64).unwrap_or(2)).unwrap() + children)
        .manipulate_ast(|event| {
            assert!(event.document.types.contains_key("QueryUsersOrderByOrderByClause"));
            Ok(())
        })
        .lifecycle(move || {
            let starts = Arc::clone(&factory_starts);
            let ends = Arc::clone(&factory_ends);
            ExecutionHooks::new()
                .start_execution(move |_| { starts.fetch_add(1, Ordering::SeqCst); Box::pin(async { Ok(()) }) })
                .end_execution(move |_| { ends.fetch_add(1, Ordering::SeqCst); Box::pin(async { Ok(()) }) })
        });
    lighthouse.settings_mut().max_query_complexity = Some(2);
    let graphql = GraphQL::build(lighthouse).unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", Context::new(Arc::new(NoData))).await,
        json!({"data":{"foo":42}})
    );
    let mut request = Request::new("{");
    request.set_parsed_query(async_graphql::parser::parse_query("query($n: Int! = 3) { foo(n: $n) }").unwrap());
    let response = graphql.execute_json(request, Context::new(Arc::new(NoData))).await;
    assert_eq!(
        response["errors"][0]["message"],
        "Max query complexity should be 2 but got 3."
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(wrapped.load(Ordering::SeqCst), 1);
    assert_eq!(starts.load(Ordering::SeqCst), 2);
    assert_eq!(ends.load(Ordering::SeqCst), 2);
}
