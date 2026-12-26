//! Directive admission, constant validation and native ownership contracts.
use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{
    Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row, SchemaError,
};
use serde_json::Value as Json;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn visibility_does_not_discard_invalid_custom_directive_constants() {
    let mut outcomes = Vec::new();
    for visibility in ["@hide(env: [\"production\"])", "@show(env: [\"local\"])"] {
        for on_argument in [false, true] {
            let hidden = if on_argument {
                format!("hidden(value: Int @tag(amount: \"bad\")): Int {visibility}")
            } else {
                format!("hidden: Int {visibility} @tag(amount: \"bad\")")
            };
            let mut lighthouse = Lighthouse::new()
                .schema_sdl(format!("type Query {{ ok: Int {hidden} }}"))
                .directive(laravel_lighthouse::DirectiveExtension::metadata(
                    "directive @tag(amount: Int!) on FIELD_DEFINITION | ARGUMENT_DEFINITION",
                ));
            lighthouse.settings_mut().environment = "production".to_owned();
            let result = GraphQL::build(lighthouse);

            outcomes.push(match result {
                Err(SchemaError::Definition(message)) => {
                    message.contains("@tag")
                        && message.contains(if on_argument {
                            "[Query.hidden(value:)]"
                        } else {
                            "[Query.hidden]"
                        })
                        && message.contains("invalid value for `amount` (expected Int!)")
                }
                _ => false,
            });
        }
    }
    assert_eq!(
        outcomes,
        [true, true, true, true],
        "hide/show must not erase invalid custom literals on fields or their arguments"
    );
}

#[test]
fn visibility_retains_interface_metadata_constant_checks() {
    for visibility in ["@hide(env: [\"production\"])", "@show(env: [\"local\"])"] {
        for on_argument in [false, true] {
            let hidden = if on_argument {
                format!("hidden(value: Int @tag(amount: \"bad\")): Int {visibility}")
            } else {
                format!("hidden: Int {visibility} @tag(amount: \"bad\")")
            };
            let mut lighthouse = Lighthouse::new()
                .schema_sdl(format!(
                    "interface Item {{ kept: Int {hidden} }} type Query {{ ok: Int }}"
                ))
                .directive(laravel_lighthouse::DirectiveExtension::metadata(
                    "directive @tag(amount: Int!) on FIELD_DEFINITION | ARGUMENT_DEFINITION",
                ));
            lighthouse.settings_mut().environment = "production".to_owned();
            let error =
                GraphQL::build(lighthouse).expect_err("interface visibility must not erase metadata constant checks");
            assert!(matches!(error, SchemaError::Definition(_)));
            assert!(error.to_string().contains("invalid value for `amount`"), "{error}");
            assert!(
                error.to_string().contains(if on_argument {
                    "[Item.hidden(value:)]"
                } else {
                    "[Item.hidden]"
                }),
                "{error}"
            );
        }
    }
}

#[test]
fn hidden_custom_directive_constants_use_final_generated_types() {
    for visibility in ["@hide(env: [\"production\"])", "@show(env: [\"local\"])"] {
        for on_argument in [false, true] {
            for supplied in [false, true] {
                let annotation = if supplied { "@tag(mode: WITH)" } else { "@tag" };
                let hidden = if on_argument {
                    format!("hidden(value: Int {annotation}): Int {visibility}")
                } else {
                    format!("hidden: Int {visibility} {annotation}")
                };
                let mut lighthouse = Lighthouse::new()
                    .schema_sdl(format!(
                        "type Query {{ users: [User!]! @all @softDeletes {hidden} }} type User {{ id: ID! }}"
                    ))
                    .directive(laravel_lighthouse::DirectiveExtension::metadata(
                        "directive @tag(mode: Trashed = WITH) on FIELD_DEFINITION | ARGUMENT_DEFINITION",
                    ));
                lighthouse.settings_mut().environment = "production".to_owned();
                let graphql = GraphQL::build(lighthouse)
                    .expect("retained hidden literals and defaults must use final builtin-generated types");
                assert!(graphql.document().types.contains_key("Trashed"));
                assert!(
                    !graphql.document().types["Query"]
                        .fields()
                        .iter()
                        .any(|field| field.name == "hidden")
                );
                assert!(!graphql.sdl().contains("hidden"));
            }
        }
    }
}

#[test]
fn rejects_executable_resolver_on_interface_fields() {
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = Arc::clone(&calls);
    let result = GraphQL::build(Lighthouse::new()
        .schema_sdl("interface Item { value: Int @deny } type Thing implements Item { value: Int } type Query { thing: Thing @field(resolver: \"Thing\") }")
        .resolver("Thing", |_| async { panic!("schema validation must not execute object resolvers") })
        .directive(laravel_lighthouse::DirectiveExtension::resolver(
            "directive @deny on FIELD_DEFINITION",
            move |_, _| { effects.fetch_add(1, Ordering::SeqCst); async { Err(laravel_lighthouse::Error::client("denied")) } },
        )));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let error = result.expect_err("interface resolver annotation must not be admitted without execution");
    assert!(matches!(error, SchemaError::Definition(_)));
    assert!(error.to_string().contains("interface field [Item.value]"), "{error}");
}

#[test]
fn rejects_executable_middleware_on_interface_fields() {
    let calls = Arc::new(AtomicUsize::new(0));
    let effects = Arc::clone(&calls);
    let result = GraphQL::build(Lighthouse::new()
        .schema_sdl("interface Item { value: Int @deny } type Thing implements Item { value: Int } type Query { thing: Thing @field(resolver: \"Thing\") }")
        .resolver("Thing", |_| async { panic!("schema validation must not execute object resolvers") })
        .directive(laravel_lighthouse::DirectiveExtension::middleware(
            "directive @deny on FIELD_DEFINITION",
            move |_, _, _| { effects.fetch_add(1, Ordering::SeqCst); Box::pin(async { Err(laravel_lighthouse::Error::client("denied")) }) },
        )));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let error = result.expect_err("interface middleware annotation must not be admitted without execution");
    assert!(matches!(error, SchemaError::Definition(_)));
    assert!(error.to_string().contains("interface field [Item.value]"), "{error}");
}

#[test]
fn interface_field_metadata_remains_supported() {
    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl("interface Item { value: Int @label } type Thing implements Item { value: Int } type Query { thing: Thing @field(resolver: \"Thing\") }")
        .resolver("Thing", |_| async { Ok(json!({"value":42})) })
        .directive(laravel_lighthouse::DirectiveExtension::metadata("directive @label on FIELD_DEFINITION")))
        .expect("explicit metadata on an interface field is intentional, not an executable callback");
    assert_eq!(graphql.document().types["Item"].fields()[0].directives[0].name, "label");
    assert!(!graphql.sdl().contains("@label"));
}

#[test]
fn directive_argument_annotations_reject_unknown_directives() {
    let definition = "directive @answer(value: Int @unknown) on FIELD_DEFINITION";
    let mut outcomes = Vec::new();
    for in_source in [false, true] {
        let source = format!(
            "{} type Query {{ foo: Int @answer }}",
            if in_source { definition } else { "" }
        );
        let result = GraphQL::build(Lighthouse::new().schema_sdl(source).directive(
            laravel_lighthouse::DirectiveExtension::resolver(definition, |_, _| async {
                panic!("invalid declaration annotations must be rejected before callbacks")
            }),
        ));
        outcomes.push(match result {
            Err(SchemaError::Definition(message)) => {
                message.contains("No directive found for `unknown`") && message.contains("@answer(value:)")
            }
            _ => false,
        });
    }
    assert_eq!(
        outcomes,
        [true, true],
        "registration and source SDL must validate declaration-argument annotations"
    );
}

#[test]
fn directive_argument_annotations_enforce_semantic_contracts() {
    for (annotations, mark, rejection) in [
        (
            "@mark(amount: 1)",
            "directive @mark(amount: Int!) on OBJECT",
            Some("can not be used"),
        ),
        (
            "@mark",
            "directive @mark(amount: Int!) on ARGUMENT_DEFINITION",
            Some("requires the argument `amount`"),
        ),
        (
            "@mark(amount: \"bad\")",
            "directive @mark(amount: Int!) on ARGUMENT_DEFINITION",
            Some("invalid value"),
        ),
        (
            "@mark(amount: 1) @mark(amount: 2)",
            "directive @mark(amount: Int!) on ARGUMENT_DEFINITION",
            None,
        ),
        (
            "@mark(amount: 1, amount: 2)",
            "directive @mark(amount: Int!) on ARGUMENT_DEFINITION",
            Some("Duplicate argument [amount]"),
        ),
        (
            "@mark(amount: 1)",
            "directive @mark(amount: Int!) on ARGUMENT_DEFINITION",
            None,
        ),
        (
            "@mark @mark(amount: 2)",
            "directive @mark(amount: Int! = 1) repeatable on ARGUMENT_DEFINITION",
            None,
        ),
    ] {
        for in_source in [false, true] {
            let definition = format!("directive @answer(value: Int {annotations}) on FIELD_DEFINITION");
            let source = format!(
                "{} type Query {{ foo: Int @answer }}",
                if in_source { definition.as_str() } else { "" }
            );
            let result = GraphQL::build(
                Lighthouse::new()
                    .schema_sdl(source)
                    .directive(laravel_lighthouse::DirectiveExtension::metadata(mark))
                    .directive(laravel_lighthouse::DirectiveExtension::resolver(
                        definition,
                        |_, _| async { panic!("declaration checks must not invoke callbacks") },
                    )),
            );
            if let Some(message) = rejection {
                let error = result.expect_err("invalid directive-argument annotations must fail build");
                assert!(matches!(error, SchemaError::Definition(_)));
                assert!(
                    error.to_string().contains(message),
                    "{in_source}: {annotations}: {error}"
                );
            } else {
                let graphql = result.expect("valid explicit ARGUMENT_DEFINITION metadata must be retained");
                let retained = &graphql.document().directive_definitions["answer"].args[0].directives;
                assert_eq!(retained.len(), annotations.matches("@mark").count());
                assert_eq!(retained[0].name, "mark");
            }
        }
    }
}

#[test]
fn generated_enum_directive_defaults_validate_after_builtin_transforms() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { users: [User!]! @all @softDeletes @tag } type User { id: ID! }")
            .directive(laravel_lighthouse::DirectiveExtension::metadata(
                "directive @tag(mode: Trashed = WITH) on FIELD_DEFINITION",
            )),
    )
    .expect("valid defaults must be checked after builtin-generated enum types exist");
    assert!(graphql.document().types.contains_key("Trashed"));
    assert!(
        matches!(graphql.document().directive_definitions["tag"].args[0].default.as_ref(),
        Some(laravel_lighthouse::schema::Value::Enum(name)) if name.as_str() == "WITH")
    );
}

#[test]
fn generated_enum_directive_values_validate_after_builtin_transforms() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { users: [User!]! @all @softDeletes @tag(mode: WITH) } type User { id: ID! }")
            .directive(laravel_lighthouse::DirectiveExtension::metadata(
                "directive @tag(mode: Trashed) on FIELD_DEFINITION",
            )),
    )
    .expect("supplied constants must be checked after builtin-generated enum types exist");
    assert!(graphql.document().types.contains_key("Trashed"));
    let tag = graphql.document().types["Query"].fields()[0]
        .directives
        .iter()
        .find(|directive| directive.name == "tag")
        .unwrap();
    assert!(matches!(&tag.args["mode"], laravel_lighthouse::schema::Value::Enum(name) if name.as_str() == "WITH"));
}

#[test]
fn final_directive_constants_reject_invalid_enum_and_non_input_references() {
    for (argument, annotation, message) in [
        ("Trashed = INVALID", "@tag", "invalid default"),
        ("Trashed", "@tag(mode: INVALID)", "invalid value"),
        ("Query", "@tag(mode: WITH)", "not an input type"),
        ("Query = WITH", "@tag", "not an input type"),
        ("Missing", "@tag(mode: WITH)", "not an input type"),
        ("Missing = WITH", "@tag", "not an input type"),
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    "type Query {{ users: [User!]! @all @softDeletes {annotation} }} type User {{ id: ID! }}"
                ))
                .directive(laravel_lighthouse::DirectiveExtension::metadata(format!(
                    "directive @tag(mode: {argument}) on FIELD_DEFINITION"
                ))),
        )
        .expect_err("final validation must reject invalid generated-enum constants and input references");
        assert!(matches!(error, SchemaError::Definition(_)));
        assert!(error.to_string().contains(message), "{argument}: {annotation}: {error}");
    }
}

#[test]
fn private_builtin_annotations_remain_unavailable_in_source_sdl() {
    let error = GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: Int @lighthouseNodeField }"))
        .expect_err("final constant checks must not launder private generated annotations from source SDL");
    assert_eq!(
        error.to_string(),
        "The reserved directive @lighthouseNodeField on [Query.foo] requires an unchanged builtin-generated field."
    );
}

#[test]
fn schema_annotations_are_not_silently_discarded() {
    for schema in [
        "schema @answer { query: Query }",
        "schema @unknown { query: Query }",
        "extend schema @unknown",
    ] {
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!("{schema} type Query {{ foo: Int @field(resolver: \"Foo\") }}"))
                .resolver("Foo", |_| async { Ok(json!(1)) })
                .directive(laravel_lighthouse::DirectiveExtension::resolver(
                    "directive @answer on FIELD_DEFINITION",
                    |_, _| async { panic!("invalid schema annotation must never execute") },
                )),
        );
        let error = result.expect_err("schema annotation must not be discarded");
        assert!(matches!(error, SchemaError::Definition(_)));
        assert_eq!(
            error.to_string(),
            "Schema-definition annotations are not supported; they cannot be discarded as inert metadata."
        );
    }
    GraphQL::build(
        Lighthouse::new()
            .schema_sdl("schema { query: Query } type Query { foo: Int @field(resolver: \"Foo\") }")
            .resolver("Foo", |_| async { Ok(json!(1)) }),
    )
    .expect("unannotated schema remains supported");
}

#[test]
fn duplicate_directive_use_arguments_are_rejected_before_map_conversion() {
    for sdl in [
        "type Query { foo: Int @answer(amount: 1, amount: 2) }",
        "input Item { value: Int @mark(amount: 1, amount: 2) } type Query { foo(input: Item): Int @answer(amount: 1) }",
    ] {
        let callbacks = Arc::new(AtomicUsize::new(0));
        let effects = callbacks.clone();
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(sdl)
                .directive(laravel_lighthouse::DirectiveExtension::resolver(
                    "directive @answer(amount: Int) on FIELD_DEFINITION",
                    move |_, _| {
                        effects.fetch_add(1, Ordering::SeqCst);
                        async { Ok(json!(1)) }
                    },
                ))
                .directive(laravel_lighthouse::DirectiveExtension::metadata(
                    "directive @mark(amount: Int) on INPUT_FIELD_DEFINITION",
                )),
        );
        let error = result.expect_err("duplicate use argument must not be lost");
        assert!(matches!(error, SchemaError::Definition(_)));
        let name = if sdl.starts_with("input") { "mark" } else { "answer" };
        assert_eq!(error.to_string(), format!("Duplicate argument [amount] on @{name}."));
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn custom_directive_model_does_not_change_native_query_ownership() {
    struct Users;
    impl DataSource for Users {
        fn select(&self, query: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
            Box::pin(async move {
                assert_eq!(
                    query.table, "native_users",
                    "custom model argument contaminated native planning"
                );
                assert_eq!(query.limit, Some(11), "native User model scope must run");
                Ok(vec![serde_json::from_value(json!({"id":1})).unwrap()])
            })
        }
        fn aggregate(
            &self,
            _: QuerySpec,
            _: Aggregate,
            _: String,
            _: Option<String>,
        ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
            panic!("no aggregate")
        }
        fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
            panic!("no mutation")
        }
    }
    let wrappers = Arc::new(AtomicUsize::new(0));
    let seen = wrappers.clone();
    let graphql = GraphQL::build(Lighthouse::new()
        .schema_sdl(r#"type User { id: ID! } type Query { users: [User!]! @wrap(model: "Other", scopes: ["callback-only"], builder: "callback-only") @all }"#)
        .model_table("User", "native_users", "id")
        .model_table("Other", "other_rows", "id")
        .global_scope("User", "native", |query| query.limit = Some(11))
        .global_scope("Other", "wrong", |_| panic!("custom metadata selected Other model"))
        .directive(laravel_lighthouse::DirectiveExtension::middleware(
            "directive @wrap(model: String, scopes: [String!], builder: String) on FIELD_DEFINITION",
            move |directive, info, next| {
                assert_eq!(directive.string("model"), Some("Other"));
                assert_eq!(directive.strings("scopes"), Some(vec!["callback-only".into()]));
                assert_eq!(directive.string("builder"), Some("callback-only"));
                seen.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move { next.run(info).await })
            }))).unwrap();
    assert_eq!(
        graphql
            .execute_json("{ users { id } }", Context::new(Arc::new(Users)))
            .await,
        json!({"data":{"users":[{"id":"1"}]}})
    );
    assert_eq!(wrappers.load(Ordering::SeqCst), 1);
}
