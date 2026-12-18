//! Registration-scoped schema compatibility and parser metadata contracts.
use laravel_lighthouse::{DirectiveExtension, GraphQL, Lighthouse};

#[test]
fn unregistered_declarations_keep_legacy_build_behavior() {
    for sdl in [
        "directive @foo on FIELD_DEFINITION type Query { a: String @foo }",
        "directive @foo(x: Missing) on FIELD_DEFINITION type Query { a: String @foo }",
        "directive @foo(x: Int) on FIELD_DEFINITION | FIELD_DEFINITION type Query { a: String @foo }",
        "directive @foo(x: Int = \"bad\") on FIELD_DEFINITION type Query { a: String @foo }",
        "directive @broadcast on FIELD_DEFINITION type Query { a: String @broadcast }",
        "directive @eq on OBJECT type Query @eq { a: String }",
    ] {
        for global in [false, true] {
            for hook in [false, true] {
                let mut lighthouse = Lighthouse::new().schema_sdl(sdl);
                if global {
                    lighthouse = lighthouse.field_middleware(|info, next| next.run(info));
                }
                if hook {
                    lighthouse = lighthouse.manipulate_ast(|_| Ok(()));
                }
                GraphQL::build(lighthouse).unwrap_or_else(|error| {
                    panic!(
                        "unregistered SDL must retain legacy behavior (global={global}, hook={hook}): {sdl}: {error}"
                    )
                });
            }
        }
    }
}

#[test]
fn repeated_annotations_do_not_depend_on_unreliable_repeatability_metadata() {
    for keyword in ["", "repeatable"] {
        GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query @tag @tag { value: Int }")
                .directive(DirectiveExtension::metadata(format!(
                    "directive @tag {keyword} on OBJECT"
                ))),
        )
        .expect("repeatability enforcement is deferred until the released parser preserves the keyword");
    }
}

#[test]
fn registered_declarations_keep_strict_validation() {
    for (declaration, expected) in [
        (
            "directive @foo on FIELD_DEFINITION",
            "No executable directive registered for @foo on [Query.a].",
        ),
        (
            "directive @foo(x: Missing) on FIELD_DEFINITION",
            "The type [Missing] of [@foo(x:)] is not defined or is not an input type.",
        ),
        (
            "directive @foo(x: Int) on FIELD_DEFINITION | FIELD_DEFINITION",
            "A location of @foo is defined more than once.",
        ),
        (
            "directive @foo(x: Int = \"bad\") on FIELD_DEFINITION",
            "The directive @foo has an invalid default for `x`.",
        ),
    ] {
        for hook in [false, true] {
            let mut lighthouse = Lighthouse::new()
                .schema_sdl(format!(
                    "{declaration} type Query {{ a: String {} }}",
                    if declaration.contains("Missing") || declaration.contains("= ") {
                        ""
                    } else {
                        "@foo"
                    }
                ))
                .directive(DirectiveExtension::metadata("directive @marker on OBJECT"));
            if hook {
                lighthouse = lighthouse.manipulate_ast(|_| Ok(()));
            }
            let error = GraphQL::build(lighthouse).expect_err("registration enables strict declarations");
            assert!(matches!(error, laravel_lighthouse::SchemaError::Definition(_)));
            assert_eq!(error.to_string(), expected);
        }
    }
}

#[test]
fn stricter_schema_parsing_requires_a_directive_registration() {
    let mut outcomes = Vec::new();
    for sdl in [
        r#"schema @link(url: "https://specs.apollo.dev/link/v1.0") { query: Query } type Query { value: Int }"#,
        "directive @tag(value: Int) on OBJECT directive @tag(value: String) on OBJECT type Query { value: Int }",
    ] {
        let plain = GraphQL::build(Lighthouse::new().schema_sdl(sdl));
        let global = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(sdl)
                .field_middleware(|info, next| next.run(info)),
        );

        outcomes.push((plain.is_ok(), global.is_ok()));
        let error = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(sdl)
                .directive(DirectiveExtension::metadata("directive @marker on OBJECT")),
        )
        .expect_err("a registration must retain strict admission");
        assert!(matches!(error, laravel_lighthouse::SchemaError::Definition(_)));
        assert_eq!(
            error.to_string(),
            if sdl.starts_with("schema") {
                "Schema-definition annotations are not supported; they cannot be discarded as inert metadata."
            } else {
                "The directive @tag is defined more than once."
            }
        );
    }
    assert_eq!(
        outcomes,
        [(true, true), (true, true)],
        "main-compatible SDL must build unless a DirectiveExtension enables stricter parsing"
    );
}

#[test]
fn matching_definitions_may_list_locations_in_any_order() {
    let result = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("directive @tag on ARGUMENT_DEFINITION | FIELD_DEFINITION\ntype Query { ok: Int @tag }")
            .directive(DirectiveExtension::metadata(
                "directive @tag on FIELD_DEFINITION | ARGUMENT_DEFINITION",
            )),
    );
    assert!(result.is_ok(), "{:?}", result.err());
}

#[test]
fn definitions_with_different_locations_still_conflict() {
    let result = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("directive @tag on ARGUMENT_DEFINITION | FIELD_DEFINITION\ntype Query { ok: Int @tag }")
            .directive(DirectiveExtension::metadata(
                "directive @tag on FIELD_DEFINITION | OBJECT",
            )),
    );
    assert!(
        matches!(&result, Err(laravel_lighthouse::SchemaError::Definition(message)) if message == "Conflicting definitions for @tag."),
        "{:?}",
        result.err()
    );
}
