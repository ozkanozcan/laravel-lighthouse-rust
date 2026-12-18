//! Standalone upstream contract reproducer, not a Lighthouse passing-test claim.
//! See README.md here for the isolated invocation and expected released-parser failure.

#[test]
fn parser_preserves_absent_repeatable_keyword() {
    use async_graphql::parser::{parse_schema, types::TypeSystemDefinition};
    let parsed = parse_schema("directive @tag on OBJECT").unwrap();
    let TypeSystemDefinition::Directive(definition) = &parsed.definitions[0] else {
        panic!("fixture must contain a directive definition");
    };
    assert!(
        !definition.node.is_repeatable,
        "a directive without the repeatable keyword must have is_repeatable == false"
    );
}
