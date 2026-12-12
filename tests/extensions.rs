//! Executable extension ports through real schema build and GraphQL execution.
//!
//! Oracle: nuwave/lighthouse v6.72.5, commit 574cdcfe20331cb8bb8c3a82288a3d78f9656561.
//! Original methods are identified per test; other tests are additional Rust contracts.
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

use std::sync::Arc;

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Document;
use laravel_lighthouse::{Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row};
use serde_json::{Value, json};

struct NoData;

impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("extension fixtures must not access a database")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("extension fixtures must not access a database")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("extension fixtures must not access a database")
    }
}

fn context() -> Context {
    Context::new(Arc::new(NoData))
}

// tests/Integration/FieldMiddlewareTest.php::testFieldMiddlewareResolveInDefinitionOrder.
// Preserve the original guard-before-can-before-custom denial; callback replaces @mock.
#[tokio::test]
async fn test_field_middleware_resolve_in_definition_order() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
            type Query { user: User! @guard @can(ability: "adminOnly") @mock }
            type User { name: String }
        "#,
            )
            .gate("adminOnly", |_| async { panic!("guard must deny before gate") })
            .directive(DirectiveExtension::middleware(
                "directive @mock on FIELD_DEFINITION",
                |_, _, _| Box::pin(async { panic!("guard must deny before custom middleware") }),
            )),
    )
    .unwrap();
    let response = graphql.execute_json("{ user { name } }", context()).await;
    assert_eq!(response["errors"][0]["message"], "Unauthenticated.");
}

// Additional Rust contract: global configuration order, SDL (not registration) order,
// reverse unwind and modified argument forwarding are observable in the returned value.
#[tokio::test]
async fn middleware_order_and_forwarded_inputs() {
    use laravel_lighthouse::{
        ResolveInfo,
        schema::extensions::{DirectiveExtension, Next},
    };
    fn wrap<'a>(label: &'static str, mut info: ResolveInfo, next: Next<'a>) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            let previous = info.args["text"].as_str().unwrap();
            info.args.insert("text".into(), json!(format!("{previous}/{label}")));
            let result = next.run(info).await?;
            Ok(json!(format!("{label}({})", result.as_str().unwrap())))
        })
    }
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(text: String!): String @field(resolver: "Foo") @wrapSecond @wrapFirst }"#)
            .resolver("Foo", |info| async move { Ok(info.args["text"].clone()) })
            .field_middleware(|info, next| wrap("g1", info, next))
            .field_middleware(|info, next| wrap("g2", info, next))
            .directive(DirectiveExtension::middleware(
                "directive @wrapFirst on FIELD_DEFINITION",
                |_, info, next| wrap("first", info, next),
            ))
            .directive(DirectiveExtension::middleware(
                "directive @wrapSecond on FIELD_DEFINITION",
                |_, info, next| wrap("second", info, next),
            )),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json(r#"{ foo(text: " start ") }"#, context()).await,
        json!({"data": {"foo": "g1(g2(second(first(start/g1/g2/second/first))))"}})
    );
}

// tests/Integration/FieldMiddlewareTest.php::testHydratesGlobalFieldMiddleware.
// Native adaptation: inspect ResolveInfo identity rather than a hydrated PHP definitionNode.
#[tokio::test]
async fn test_hydrates_global_field_middleware() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Boolean }")
            .field_middleware(|info, _next| {
                Box::pin(async move {
                    Ok(json!(
                        info.parent_type == "Query" && info.field_name == "foo" && info.args.is_empty()
                    ))
                })
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": true}})
    );
}

// tests/Integration/FieldMiddlewareTest.php::testTransformsArgsBeforeCustomFieldMiddleware.
// Native callback returns processed args just as the original custom middleware does.
#[tokio::test]
async fn test_transforms_args_before_custom_field_middleware() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                directive @customFieldMiddleware on FIELD_DEFINITION
                type Query { foo(id: ID! @trim): Foo @customFieldMiddleware }
                type Foo { id: String! }
            "#,
            )
            .directive(DirectiveExtension::middleware(
                "directive @customFieldMiddleware on FIELD_DEFINITION",
                |_, info, _next| Box::pin(async move { Ok(Value::Object(info.args)) }),
            )),
    )
    .unwrap();
    assert_eq!(
        graphql
            .execute_json(r#"{ foo(id: "   foo   ") { id } }"#, context())
            .await,
        json!({"data": {"foo": {"id": "foo"}}})
    );
}

// tests/Unit/Schema/Factories/DirectiveFactoryTest.php::testConvertDirectiveFromNodeToExecutable.
// Native metadata preserves the declaration rather than a PHP executable/AST object identity.
#[test]
fn test_convert_directive_from_node_to_executable() {
    let document = Document::parse(
        r#"
        "foo description"
        directive @foo(
            """
            baz
            description
            """
            baz: Int
        ) repeatable on OBJECT
    "#,
    )
    .unwrap();
    let definition = &document.directive_definitions["foo"];
    assert_eq!(definition.name, "foo");
    assert_eq!(definition.description.as_deref(), Some("foo description"));
    assert!(definition.repeatable);
    assert_eq!(
        definition.locations,
        [async_graphql::parser::types::DirectiveLocation::Object]
    );
    assert_eq!(definition.args.len(), 1);
    assert_eq!(definition.args[0].name, "baz");
    assert_eq!(definition.args[0].description.as_deref(), Some("baz\ndescription"));
    assert_eq!(definition.args[0].ty.to_string(), "Int");
}

// Additional Rust safety contract: SDL declaration alone is not executable registration.
#[test]
fn rejects_inert_executable_annotations() {
    let error = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        directive @noop on FIELD_DEFINITION
        type Query { foo: String @noop }
    "#,
    ))
    .expect_err("an unregistered annotation must not silently do nothing");
    assert!(
        error
            .to_string()
            .contains("No executable directive registered for @noop"),
        "{error}"
    );
}

// Additional Rust contract: schema and native registration may not disagree about metadata.
#[test]
fn rejects_conflicting_directive_metadata() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        directive @wrap(amount: String) on FIELD_DEFINITION
        type Query { foo: String @wrap }
    "#,
            )
            .directive(DirectiveExtension::middleware(
                "directive @wrap(amount: Int) on FIELD_DEFINITION",
                |_, info, next| next.run(info),
            )),
    )
    .expect_err("conflicting metadata must fail build");
    assert!(
        error.to_string().contains("Conflicting definitions for @wrap"),
        "{error}"
    );
}

// Additional Rust contract: executable registrations do not bypass declared SDL locations.
#[test]
fn validates_registered_directive_locations() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query @wrap { foo: String }")
            .directive(DirectiveExtension::middleware(
                "directive @wrap on FIELD_DEFINITION",
                |_, info, next| next.run(info),
            )),
    )
    .expect_err("field middleware cannot execute on an object");
    assert!(error.to_string().contains("can not be used"), "{error}");
}

// Additional Rust contract: directive arguments obey their definitions, not name-only acceptance.
#[test]
fn validates_registered_directive_arguments() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    for (usage, message) in [
        ("@wrap(amount: \"wrong\")", "invalid value"),
        ("@wrap", "requires the argument `amount`"),
        ("@wrap(amount: null)", "invalid value"),
        ("@wrap(amount: 1, bogus: true)", "has no argument `bogus`"),
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!("type Query {{ foo: String {usage} }}"))
                .directive(DirectiveExtension::middleware(
                    "directive @wrap(amount: Int!) on FIELD_DEFINITION",
                    |_, info, next| next.run(info),
                )),
        )
        .expect_err("invalid directive arguments must fail before execution");
        assert!(error.to_string().contains(message), "{usage}: {error}");
    }
}

// Additional Rust contract: retained repeatability is enforced per annotation location.
#[test]
fn rejects_repeated_nonrepeatable_directive() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String @wrap @wrap }")
            .directive(DirectiveExtension::middleware(
                "directive @wrap on FIELD_DEFINITION",
                |_, info, next| next.run(info),
            )),
    )
    .expect_err("non-repeatable directive must not run twice");
    assert!(error.to_string().contains("not repeatable"), "{error}");
}

// Additional parser contract: preserve occurrences and non-repeatable metadata.
#[test]
fn preserves_directive_occurrences_and_nonrepeatability() {
    let document =
        Document::parse("directive @wrap on FIELD_DEFINITION type Query { foo: String @wrap @wrap }").unwrap();
    assert!(!document.directive_definitions["wrap"].repeatable);
    assert_eq!(document.types["Query"].fields()[0].directives.len(), 2);
}

// Additional Rust contract: hydrate defaults and each repeatable occurrence independently.
#[tokio::test]
async fn hydrates_repeatable_directive_arguments() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { foo: String @field(resolver: "Foo") @wrap @wrap(prefix: "B") }
    "#,
            )
            .resolver("Foo", |_| async { Ok(json!("foo")) })
            .directive(DirectiveExtension::middleware(
                r#"directive @wrap(prefix: String! = "A") repeatable on FIELD_DEFINITION"#,
                |directive, info, next| {
                    Box::pin(async move {
                        let result = next.run(info).await?;
                        Ok(json!(format!(
                            "{}({})",
                            directive.string("prefix").unwrap_or("missing"),
                            result.as_str().unwrap()
                        )))
                    })
                },
            )),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": "A(B(foo))"}})
    );
}

// tests/Unit/Schema/DirectiveLocatorTest.php::testCreateSingleDirective.
// Native adaptation: a named resolver callback, not a PHP FieldResolver class.
#[tokio::test]
async fn test_create_single_directive() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int @answer }")
            .directive(DirectiveExtension::resolver(
                "directive @answer on FIELD_DEFINITION",
                |directive, info| async move {
                    assert_eq!(directive.name, "answer");
                    assert_eq!((info.parent_type.as_str(), info.field_name.as_str()), ("Query", "foo"));
                    Ok(json!(42))
                },
            )),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
}

// Additional Rust safety contract: a native name collision is not an implicit builtin override.
#[test]
fn requires_explicit_builtin_override() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int @field }")
            .directive(DirectiveExtension::resolver(
                "directive @field on FIELD_DEFINITION",
                |_, _| async { Ok(json!(42)) },
            )),
    )
    .expect_err("builtin replacement must be explicit");
    assert!(error.to_string().contains("explicit builtin override"), "{error}");
}

// tests/Unit/Schema/DirectiveLocatorTest.php::testResolvesExplicitlySetClassInsteadOfScannedNamespaces.
// Native adaptation: opt-in @field callback override, with later registration taking precedence.
#[tokio::test]
async fn test_resolves_explicitly_set_callback_instead_of_builtin() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int @field }")
            .directive(
                DirectiveExtension::resolver("directive @field on FIELD_DEFINITION", |_, _| async { Ok(json!(41)) })
                    .override_builtin(),
            )
            .directive(
                DirectiveExtension::resolver("directive @field on FIELD_DEFINITION", |_, _| async { Ok(json!(42)) })
                    .override_builtin(),
            ),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
}

// Additional Rust safety contract: callbacks may not claim locations the native engine cannot execute.
#[test]
fn rejects_non_field_executable_registration() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query @wrap { foo: String }")
            .directive(DirectiveExtension::middleware(
                "directive @wrap on OBJECT",
                |_, info, next| next.run(info),
            )),
    )
    .expect_err("object annotations must not silently become inert middleware");
    assert!(error.to_string().contains("only FIELD_DEFINITION"), "{error}");
}

// Additional Rust contract: intentional metadata-only annotations require explicit registration.
#[tokio::test]
async fn explicitly_registered_declarative_metadata() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query @tag(label: "root") { foo: Int @field(resolver: "Foo") }
    "#,
            )
            .resolver("Foo", |_| async { Ok(json!(42)) })
            .directive(DirectiveExtension::metadata("directive @tag(label: String!) on OBJECT")),
    )
    .unwrap();
    assert_eq!(
        graphql.document().directive_definitions["tag"].args[0].ty.to_string(),
        "String!"
    );
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
}

// Additional Rust contract: Next forwards all modified ResolveInfo fields, not only args.
#[tokio::test]
async fn next_forwards_modified_resolve_info() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(text: String!): [String!] @field(resolver: "Foo") }"#)
            .field_middleware(|mut info, next| {
                Box::pin(async move {
                    info.parent_type = "MiddlewareParent".into();
                    info.field_name = "renamed".into();
                    info.args.insert("text".into(), json!("forwarded"));
                    info.root = Some(json!({"value": "changed"}).as_object().unwrap().clone());
                    info.context = info.context.with_ip("127.0.0.2");
                    next.run(info).await
                })
            })
            .resolver("Foo", |info| async move {
                Ok(json!([
                    info.parent_type,
                    info.field_name,
                    info.args["text"],
                    info.root.unwrap()["value"],
                    info.context.ip()
                ]))
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json(r#"{ foo(text: "original") }"#, context()).await,
        json!({"data": {"foo": ["MiddlewareParent", "renamed", "forwarded", "changed", "127.0.0.2"]}})
    );
}

// Additional Rust safety contract: preserve native pre-resolution authorization before callbacks.
#[tokio::test]
async fn native_authorization_precedes_short_circuiting_middleware() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo: Int @can(ability: "deny") @mock }"#)
            .gate("deny", |_| async { Ok(false) })
            .directive(DirectiveExtension::middleware(
                "directive @mock on FIELD_DEFINITION",
                |_, _, _| Box::pin(async { Ok(json!(42)) }),
            )),
    )
    .unwrap();
    let response = graphql.execute_json("{ foo }", context()).await;
    assert_eq!(response["data"]["foo"], Value::Null);
    assert_eq!(response["errors"][0]["message"], "This action is unauthorized.");
}

// Additional Rust contract: an invalid declared default cannot bypass argument validation.
#[test]
fn rejects_invalid_directive_defaults() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String @wrap }")
            .directive(DirectiveExtension::middleware(
                r#"directive @wrap(amount: Int = "bad") on FIELD_DEFINITION"#,
                |_, info, next| next.run(info),
            )),
    )
    .expect_err("invalid defaults must fail at build");
    assert!(error.to_string().contains("invalid default"), "{error}");
}

// tests/Unit/Schema/DirectiveLocatorTest.php::testThrowsIfDirectiveNameCanNotBeResolved.
#[test]
fn test_throws_if_directive_name_cannot_be_resolved() {
    let error = GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: String @foobar }")).unwrap_err();
    assert!(error.to_string().contains("No directive found for `foobar`"), "{error}");
}

// tests/Unit/Schema/DirectiveLocatorTest.php::testThrowsExceptionWhenMultipleFieldResolverDirectives.
// Native resolver registrations participate in the same exclusive resolver rule as builtins.
#[test]
fn test_throws_when_multiple_field_resolver_directives() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    for annotations in [r#"@answer @field(resolver: "Foo")"#, "@answer @other"] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!("type Query {{ foo: Int {annotations} }}"))
                .resolver("Foo", |_| async { Ok(json!(1)) })
                .directive(DirectiveExtension::resolver(
                    "directive @answer on FIELD_DEFINITION",
                    |_, _| async { Ok(json!(42)) },
                ))
                .directive(DirectiveExtension::resolver(
                    "directive @other on FIELD_DEFINITION",
                    |_, _| async { Ok(json!(43)) },
                )),
        )
        .unwrap_err();
        assert!(error.to_string().contains("only one resolver directive"), "{error}");
    }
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

// Additional Rust parser regression: keywords in comments/strings are not declaration modifiers.
#[test]
fn repeatability_ignores_comments_and_strings() {
    let doc = Document::parse("\"unicode λ\" directive @a(text: String = \"repeatable on\") # repeatable\r\non OBJECT\r\ndirective @b(text: String = \"\\\"on\") repeatable # retained\r\non OBJECT\r\n\"\"\"repeatable on\"\"\" directive @c on OBJECT").unwrap();
    assert!(!doc.directive_definitions["a"].repeatable);
    assert!(doc.directive_definitions["b"].repeatable);
    assert!(!doc.directive_definitions["c"].repeatable);
}

// Additional Rust contract: variable coercion/defaults and native transforms precede callbacks.
#[tokio::test]
async fn middleware_receives_transformed_variable_inputs() {
    use laravel_lighthouse::{Request, Variables, schema::extensions::DirectiveExtension};
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { foo(input: Input! @spread): Foo @inspect }
        input Input { text: String! @trim @rename(attribute: "id"), unused: String @drop }
        type Foo { id: String! }
    "#,
            )
            .directive(DirectiveExtension::middleware(
                "directive @inspect on FIELD_DEFINITION",
                |_, info, _| {
                    Box::pin(async move {
                        assert_eq!(info.args, json!({"id": "foo"}).as_object().unwrap().clone());
                        Ok(Value::Object(info.args))
                    })
                },
            )),
    )
    .unwrap();
    let response = graphql
        .execute(
            Request::new("query($input: Input!) { foo(input: $input) { id } }").variables(Variables::from_json(
                json!({"input": {"text": "  foo  ", "unused": "ignored"}}),
            )),
            context(),
        )
        .await;
    assert_eq!(
        serde_json::to_value(response).unwrap(),
        json!({"data": {"foo": {"id": "foo"}}})
    );
}

// Additional Rust contract: builtin resolvers, attribute fast paths and cache hits all execute wrappers.
#[tokio::test]
async fn middleware_wraps_builtins_attributes_and_cache_hits() {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    #[derive(Default)]
    struct FixtureSource {
        cache: Mutex<std::collections::HashMap<String, Value>>,
    }
    impl DataSource for FixtureSource {
        fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
            Box::pin(async {
                Ok(vec![
                    json!({"name": "alice"}).as_object().unwrap().clone(),
                    json!({"name": "bob"}).as_object().unwrap().clone(),
                ])
            })
        }
        fn aggregate(
            &self,
            _: QuerySpec,
            _: Aggregate,
            _: String,
            _: Option<String>,
        ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
            panic!("not an aggregate fixture")
        }
        fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
            panic!("not a mutation fixture")
        }
        fn cache_get(&self, key: String) -> BoxFuture<'_, Result<Option<Value>>> {
            Box::pin(async move { Ok(self.cache.lock().unwrap().get(&key).cloned()) })
        }
        fn cache_put(&self, key: String, value: Value, _: Option<std::time::Duration>) -> BoxFuture<'_, Result<()>> {
            Box::pin(async move {
                self.cache.lock().unwrap().insert(key, value);
                Ok(())
            })
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { foo: Int @field(resolver: "Foo") @cache users: [User!] @all }
        type User { name: String! }
    "#,
            )
            .resolver("Foo", move |_| {
                resolver_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!(42)) }
            })
            .field_middleware(|info, next| {
                Box::pin(async move {
                    let name = info.field_name.clone();
                    let mut result = next.run(info).await?;
                    match name.as_str() {
                        "foo" => result = json!(result.as_i64().unwrap() + 1),
                        "users" => result.as_array_mut().unwrap().reverse(),
                        "name" => result = json!(result.as_str().unwrap().to_uppercase()),
                        _ => panic!("unexpected fixture field"),
                    }
                    Ok(result)
                })
            }),
    )
    .unwrap();
    let context = Context::new(Arc::new(FixtureSource::default()));
    for _ in 0..2 {
        assert_eq!(
            graphql.execute_json("{ foo users { name } }", context.clone()).await,
            json!({"data": {"foo": 43, "users": [{"name": "BOB"}, {"name": "ALICE"}]}})
        );
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "second execution must hit native field cache"
    );
}

// Additional Rust schema contract: retained declaration arguments must reference input types.
#[test]
fn validates_directive_definition_references() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    for input_type in ["Missing", "Query"] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { foo: String @wrap }")
                .directive(DirectiveExtension::middleware(
                    format!("directive @wrap(amount: {input_type}) on FIELD_DEFINITION"),
                    |_, info, next| next.run(info),
                )),
        )
        .expect_err("an unknown or output-only directive argument type is invalid");
        assert!(error.to_string().contains("not an input type"), "{error}");
    }
}

// Additional Rust schema contract: declarations cannot contain ambiguous argument/location entries.
#[test]
fn rejects_ambiguous_directive_declarations() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    for definition in [
        "directive @wrap(amount: Int, amount: Int) on FIELD_DEFINITION",
        "directive @wrap on FIELD_DEFINITION | FIELD_DEFINITION",
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { foo: String @wrap }")
                .directive(DirectiveExtension::middleware(definition, |_, info, next| {
                    next.run(info)
                })),
        )
        .expect_err("duplicate declaration entries are ambiguous");
        assert!(error.to_string().contains("defined more than once"), "{error}");
    }
}

// Additional Rust contract: metadata distinguishes ENUM from OBJECT locations.
#[tokio::test]
async fn declarative_enum_location_is_not_object() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { state: State @field(resolver: "State") }
        enum State @tag { READY }
    "#,
            )
            .resolver("State", |_| async { Ok(json!("READY")) })
            .directive(DirectiveExtension::metadata("directive @tag on ENUM")),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ state }", context()).await,
        json!({"data": {"state": "READY"}})
    );
}

// Additional Rust contract: the existing native guard stage precedes globals and SDL callbacks,
// even when a custom annotation is textually before @guard.
#[tokio::test]
async fn native_guard_precedes_global_and_custom_middleware() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int @mock @guard }")
            .field_middleware(|_, _| Box::pin(async { panic!("native guard must run before global middleware") }))
            .directive(laravel_lighthouse::DirectiveExtension::middleware(
                "directive @mock on FIELD_DEFINITION",
                |_, _, _| Box::pin(async { Ok(json!(42)) }),
            )),
    )
    .unwrap();
    let response = graphql.execute_json("{ foo }", context()).await;
    assert_eq!(response["errors"][0]["message"], "Unauthenticated.");
}

// Additional Rust contract: middleware does not erase downstream errors or nullable sibling data.
#[tokio::test]
async fn middleware_preserves_downstream_errors() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { foo: Int @field(resolver: "Fail") success: Int @field(resolver: "Success") }
    "#,
            )
            .resolver("Fail", |_| async { Err(laravel_lighthouse::Error::client("denied")) })
            .resolver("Success", |_| async { Ok(json!(42)) })
            .field_middleware(|info, next| Box::pin(async move { next.run(info).await })),
    )
    .unwrap();
    let response = graphql.execute_json("{ failure: foo success }", context()).await;
    assert_eq!(response["data"], json!({"failure": null, "success": 42}));
    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
    assert_eq!(response["errors"][0]["message"], "denied");
    assert_eq!(response["errors"][0]["path"], json!(["failure"]));
}

// Additional Rust safety characterization: metadata cannot hide unsupported engine behavior.
#[test]
fn rejects_unsupported_and_executable_location_metadata() {
    use laravel_lighthouse::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new().schema_sdl("directive @broadcast on FIELD_DEFINITION type Query { foo: Int @broadcast }"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("not supported"), "{error}");
    for definition in [
        "directive @tag on FIELD",
        "directive @tag on QUERY",
        "directive @tag on SCHEMA",
    ] {
        assert!(
            GraphQL::build(
                Lighthouse::new()
                    .schema_sdl("type Query { foo: Int }")
                    .directive(DirectiveExtension::metadata(definition))
            )
            .is_err()
        );
    }
    for definition in [
        "directive @oneOf on FIELD_DEFINITION",
        "directive @specifiedBy on FIELD_DEFINITION",
    ] {
        assert!(
            GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: Int }").directive(
                DirectiveExtension::middleware(definition, |_, info, next| next.run(info))
            ))
            .is_err()
        );
    }
}

// Additional Rust parser contract: GraphQL permits an optional leading location separator.
#[test]
fn repeatability_supports_leading_location_separator() {
    let doc = Document::parse("directive @wrap repeatable on | FIELD_DEFINITION").unwrap();
    assert!(doc.directive_definitions["wrap"].repeatable);
}

// Additional Rust contract: custom metadata names do not inherit unrelated builtin argument behavior.
#[tokio::test]
async fn custom_directive_arguments_do_not_become_native_scopes() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { foo: Int @field(resolver: "Foo") @wrap(scopes: ["callback-only"]) }
    "#,
            )
            .resolver("Foo", |_| async { Ok(json!(42)) })
            .directive(laravel_lighthouse::DirectiveExtension::middleware(
                "directive @wrap(scopes: [String!]) on FIELD_DEFINITION",
                |directive, info, next| {
                    Box::pin(async move {
                        assert_eq!(directive.strings("scopes"), Some(vec!["callback-only".into()]));
                        next.run(info).await
                    })
                },
            )),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ foo }", context()).await,
        json!({"data": {"foo": 42}})
    );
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
