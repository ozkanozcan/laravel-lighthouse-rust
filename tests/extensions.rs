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

// tests/Unit/Schema/Factories/DirectiveFactoryTest.php::testConvertDirectiveFromNodeToExecutable.
#[test]
fn test_convert_directive_from_node_to_executable() {
    let document = laravel_lighthouse::schema::Document::parse(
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
    assert_eq!(
        definition.locations,
        [laravel_lighthouse::schema::DirectiveLocation::Object]
    );
    assert_eq!(definition.args.len(), 1);
    assert_eq!(definition.args[0].name, "baz");
    assert_eq!(definition.args[0].description.as_deref(), Some("baz\ndescription"));
    assert_eq!(definition.args[0].ty.to_string(), "Int");
}

#[cfg(feature = "laravel")]
mod http {
    use super::*;
    use laravel::config::database::ConnectionConfig;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::{DirectiveExtension, LighthouseServiceProvider};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Additional native provider contract, not a PHP method port.
    #[laravel::test]
    async fn configured_directive_executes_and_denies_over_http() {
        let calls = Arc::new(AtomicUsize::new(0));
        let effects = Arc::clone(&calls);
        let provider = LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl("type Query { answer(allowed: Boolean!): Int @answer @permit }")
                .directive(DirectiveExtension::resolver(
                    "directive @answer on FIELD_DEFINITION",
                    move |_, _| {
                        effects.fetch_add(1, Ordering::SeqCst);
                        async { Ok(json!(42)) }
                    },
                ))
                .directive(DirectiveExtension::middleware(
                    "directive @permit on FIELD_DEFINITION",
                    |_, info, next| {
                        Box::pin(async move {
                            if info.args["allowed"] != json!(true) {
                                return Err(laravel_lighthouse::Error::client("denied"));
                            }
                            next.run(info).await
                        })
                    },
                )),
        );
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_DEBUG", "false"),
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "sync"),
                ("BROADCAST_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "memory"),
                ("FEATURE_STORE", "memory"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(|config, _| {
                config.database.default = "directives".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("directives", connection);
            })
            .with_providers(move |providers| {
                providers.add(provider);
            })
            .create();
        let response = app
            .post("/graphql")
            .json(json!({"query":"{ failure: answer(allowed: false) success: answer(allowed: true) }"}))
            .await;
        response.assert_ok();
        let body = response.json();
        assert_eq!(body["data"], json!({"failure":null,"success":42}));
        assert_eq!(body["errors"].as_array().unwrap().len(), 1);
        assert_eq!(body["errors"][0]["message"], "denied");
        assert_eq!(body["errors"][0]["path"], json!(["failure"]));
        assert!(body["errors"][0].get("extensions").is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        app.post("/graphql")
            .json(json!({"query":"{ answer(allowed: true) }"}))
            .await
            .assert_ok()
            .assert_json_path("data.answer", 42);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

// Additional native control: declarations must not lose an earlier same-name contract.
#[test]
fn duplicate_directive_definitions_are_rejected() {
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("directive @tag(value: Int) on OBJECT directive @tag(value: String) on OBJECT type Query { value: Int }")
            .directive(laravel_lighthouse::DirectiveExtension::metadata("directive @marker on OBJECT")),
    )
    .expect_err("duplicate declarations cannot be collapsed into a map");
    assert!(error.to_string().contains("defined more than once"), "{error}");
}

// Additional native final-build control: declarations can reference builtin-generated input types.
#[test]
fn directive_arguments_can_reference_generated_input_types() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { users: [User!]! @all @softDeletes @tag } type User { id: ID! }")
            .directive(laravel_lighthouse::DirectiveExtension::metadata(
                "directive @tag(mode: Trashed) on FIELD_DEFINITION",
            )),
    )
    .expect("directive references must be checked against the final builtin-transformed document");
    assert!(graphql.document().types.contains_key("Trashed"));
    assert_eq!(
        graphql.document().directive_definitions["tag"].args[0].ty.to_string(),
        "Trashed"
    );
}

fn context() -> Context {
    Context::new(Arc::new(NoData))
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
                    assert_eq!((info.parent_type(), info.field_name()), ("Query", "foo"));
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

// Additional parser contract: retain repeated occurrences.
#[test]
fn preserves_directive_occurrences() {
    let document =
        Document::parse("directive @wrap on FIELD_DEFINITION type Query { foo: String @wrap @wrap }").unwrap();
    assert_eq!(document.types["Query"].fields()[0].directives.len(), 2);
}

// Additional Rust safety contract: SDL declaration alone is not executable registration.
#[test]
fn rejects_inert_executable_annotations() {
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        directive @noop on FIELD_DEFINITION
        type Query { foo: String @noop }
    "#,
            )
            .directive(laravel_lighthouse::DirectiveExtension::metadata(
                "directive @marker on OBJECT",
            )),
    )
    .expect_err("an unregistered annotation must not silently do nothing");
    assert!(
        error
            .to_string()
            .contains("No executable directive registered for @noop"),
        "{error}"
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

// Maintainer-requested compatibility: defer repeatability checks until the released parser is reliable.
#[test]
fn accepts_repeated_annotations_without_a_repeatability_check() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String @wrap @wrap }")
            .directive(DirectiveExtension::middleware(
                "directive @wrap on FIELD_DEFINITION",
                |_, info, next| next.run(info),
            )),
    )
    .expect("repeatability is not enforced while parser metadata is unreliable");
    assert_eq!(graphql.document().types["Query"].fields()[0].directives.len(), 2);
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
// Native adaptation: one explicit @field callback override.
#[tokio::test]
async fn test_resolves_explicitly_set_callback_instead_of_builtin() {
    use laravel_lighthouse::schema::extensions::DirectiveExtension;
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int @field }")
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

#[test]
fn duplicate_directive_registrations_are_build_errors() {
    use laravel_lighthouse::{DirectiveExtension, SchemaError};
    for (name, extension) in [
        (
            "tag",
            DirectiveExtension::resolver("directive @tag on FIELD_DEFINITION", |_, _| async { Ok(json!(42)) }),
        ),
        (
            "tag",
            DirectiveExtension::middleware("directive @tag on FIELD_DEFINITION", |_, info, next| next.run(info)),
        ),
        (
            "tag",
            DirectiveExtension::metadata("directive @tag on FIELD_DEFINITION"),
        ),
        (
            "field",
            DirectiveExtension::resolver("directive @field on FIELD_DEFINITION", |_, _| async { Ok(json!(42)) })
                .override_builtin(),
        ),
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { foo: Int }")
                .directive(extension.clone())
                .directive(extension),
        )
        .expect_err("same-name registrations must never overwrite a callback");
        assert!(matches!(error, SchemaError::Definition(_)));
        assert_eq!(
            error.to_string(),
            format!("The directive @{name} is registered more than once.")
        );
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

// Additional Rust safety characterization: metadata cannot hide unsupported engine behavior.
#[test]
fn rejects_unsupported_and_executable_location_metadata() {
    use laravel_lighthouse::DirectiveExtension;
    let error = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("directive @broadcast on FIELD_DEFINITION type Query { foo: Int @broadcast }")
            .directive(DirectiveExtension::metadata("directive @marker on OBJECT")),
    )
    .unwrap_err();
    assert!(error.to_string().contains("not supported"), "{error}");
    for definition in [
        "directive @tag on FIELD",
        "directive @tag on QUERY",
        "directive @tag on SCHEMA",
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { foo: Int }")
                .directive(DirectiveExtension::metadata(definition)),
        )
        .expect_err("metadata requires retained type-system locations");
        assert!(matches!(error, laravel_lighthouse::SchemaError::Definition(_)));
        assert_eq!(
            error.to_string(),
            "Metadata @tag supports only retained type-system locations."
        );
    }
    for definition in [
        "directive @oneOf on FIELD_DEFINITION",
        "directive @specifiedBy on FIELD_DEFINITION",
    ] {
        let error = GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: Int }").directive(
            DirectiveExtension::middleware(definition, |_, info, next| next.run(info)),
        ))
        .expect_err("builtin names require explicit override");
        assert!(matches!(error, laravel_lighthouse::SchemaError::Definition(_)));
        let name = if definition.contains("@oneOf") {
            "oneOf"
        } else {
            "specifiedBy"
        };
        assert_eq!(
            error.to_string(),
            format!("@{name} requires an explicit builtin override.")
        );
    }
}

// Additional Rust contract: Next forwards trusted root/context with unchanged arguments and the
// read-only field identity.
#[tokio::test]
async fn next_forwards_modified_resolve_info() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(text: String!): [String!] @field(resolver: "Foo") }"#)
            .field_middleware(|mut info, next| {
                Box::pin(async move {
                    info.root = Some(json!({"value": "changed"}).as_object().unwrap().clone());
                    info.context = info.context.with_ip("127.0.0.2");
                    next.run(info).await
                })
            })
            .resolver("Foo", |info| async move {
                Ok(json!([
                    info.parent_type(),
                    info.field_name(),
                    info.args["text"],
                    info.root.unwrap()["value"],
                    info.context.ip()
                ]))
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json(r#"{ foo(text: "original") }"#, context()).await,
        json!({"data": {"foo": ["Query", "foo", "original", "changed", "127.0.0.2"]}})
    );
}

// Additional Rust contract: forwarding another field's ResolveInfo does not redirect resolution.
#[tokio::test]
async fn forwarded_info_from_another_field_keeps_the_planned_identity() {
    let stashed = Arc::new(std::sync::Mutex::new(None::<laravel_lighthouse::ResolveInfo>));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { a: String @field(resolver: "Echo") b: String @field(resolver: "Echo") }"#)
            .resolver("Echo", |info| async move { Ok(json!(info.field_name())) })
            .field_middleware(move |info, next| {
                let forwarded = stashed.lock().unwrap().get_or_insert(info).clone();
                next.run(forwarded)
            }),
    )
    .unwrap();
    assert_eq!(
        graphql.execute_json("{ a b }", context()).await,
        json!({"data": {"a": "a", "b": "b"}})
    );
}

// Additional Rust contract: global configuration order, SDL (not registration) order,
// reverse unwind and trusted root forwarding are observable with unchanged processed arguments.
#[tokio::test]
async fn middleware_order_and_forwarded_inputs() {
    use laravel_lighthouse::{
        ResolveInfo,
        schema::extensions::{DirectiveExtension, Next},
    };
    fn wrap<'a>(label: &'static str, mut info: ResolveInfo, next: Next<'a>) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            assert_eq!(info.args["text"], "start");
            let previous = info
                .root
                .as_ref()
                .and_then(|root| root.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("start");
            info.root = Some(
                json!({"text": format!("{previous}/{label}")})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            let result = next.run(info).await?;
            Ok(json!(format!("{label}({})", result.as_str().unwrap())))
        })
    }
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(r#"type Query { foo(text: String!): String @field(resolver: "Foo") @wrapSecond @wrapFirst }"#)
            .resolver("Foo", |info| async move {
                assert_eq!(info.args["text"], "start");
                Ok(info.root.unwrap()["text"].clone())
            })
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
                        info.parent_type() == "Query" && info.field_name() == "foo" && info.args.is_empty()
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

// Additional Rust parser regression: keyword text does not alter retained descriptions or arguments.
#[test]
fn parser_retains_keyword_text_in_comments_and_strings() {
    let doc = Document::parse("\"unicode λ\" directive @a(text: String = \"repeatable on\") # repeatable\r\non OBJECT\r\ndirective @b(text: String = \"\\\"on\") repeatable # retained\r\non OBJECT\r\n\"\"\"repeatable on\"\"\" directive @c on OBJECT").unwrap();
    assert_eq!(doc.directive_definitions["a"].description.as_deref(), Some("unicode λ"));
    assert_eq!(
        doc.directive_definitions["a"].args[0].default,
        Some(laravel_lighthouse::schema::Value::String("repeatable on".into()))
    );
    assert_eq!(
        doc.directive_definitions["b"].args[0].default,
        Some(laravel_lighthouse::schema::Value::String("\"on".into()))
    );
    assert_eq!(
        doc.directive_definitions["c"].description.as_deref(),
        Some("repeatable on")
    );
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
                    let name = info.field_name().to_owned();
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

// Additional Rust parser contract: GraphQL permits an optional leading location separator.
#[test]
fn repeatability_supports_leading_location_separator() {
    let doc = Document::parse("directive @wrap repeatable on | FIELD_DEFINITION").unwrap();
    assert_eq!(
        doc.directive_definitions["wrap"].locations,
        [laravel_lighthouse::schema::DirectiveLocation::FieldDefinition]
    );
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
