//! Section 6.3 and 6.4: collecting fields, naming them in the response and coercing their arguments.

use serde_json::{Value, json};

use crate::harness::{Case, case, data, request_error, run};

#[tokio::test]
async fn the_response_uses_aliases_in_query_order() {
    run([
        // 6.3.2: the response key is the alias.
        data(
            "aliases separate calls of one field",
            "{ x: args(int: 1) y: args(int: 2) }",
            json!({ "x": { "int": 1 }, "y": { "int": 2 } }),
        )
        .resolves(&["args", "args"]),
        data(
            "alias equal to another field",
            "{ two: one one: two }",
            json!({ "two": 1, "one": 2 }),
        ),
        // 7.2.2: the order of the query, not of the schema.
        data(
            "query order",
            "{ two box { b id a } one }",
            json!({ "two": 2, "box": { "b": 2, "id": "1", "a": 1 }, "one": 1 }),
        ),
        // 6.3.2: a repeated response key stays at its first place.
        data("first occurrence", "{ two one two }", json!({ "two": 2, "one": 1 })).resolves(&["two", "one"]),
    ])
    .await;
}

#[tokio::test]
async fn repeated_objects_merge_their_selections() {
    run([
        // 6.4.3, MergeSelectionSets
        data(
            "objects",
            "{ box { a box { a } } box { box { b } b } }",
            json!({ "box": { "a": 1, "box": { "a": 1, "b": 2 }, "b": 2 } }),
        )
        .resolves(&["box", "box"]),
        data(
            "list items",
            "{ boxes { a } boxes { b } }",
            json!({ "boxes": [{ "a": 1, "b": 2 }, { "a": 3, "b": 4 }] }),
        )
        .resolves(&["boxes"]),
        data(
            "items of nested lists",
            "{ boxGrid { a } boxGrid { b } }",
            json!({ "boxGrid": [[{ "a": 1, "b": 2 }], [], [{ "a": 3, "b": 4 }]] }),
        ),
        // 5.3.2: the two calls differ, so the document is rejected and nothing runs.
        case(
            "different arguments",
            "mutation { save(x: 1) save(x: 2) }",
            Value::Null,
            None,
            request_error(),
        ),
        case(
            "different arguments in a fragment",
            "mutation { save(x: 1) ... on Mutation { save(x: 2) } }",
            Value::Null,
            None,
            request_error(),
        ),
        case(
            "a skipped fragment still conflicts",
            "mutation { save(x: 1) ... on Mutation @skip(if: true) { save(x: 2) } }",
            Value::Null,
            None,
            request_error(),
        ),
    ])
    .await;
}

#[tokio::test]
async fn typename_is_the_concrete_type() {
    // 4.1
    run([data(
        "every kind of parent",
        "{ __typename box { kind: __typename } animal { __typename } pet { __typename } }",
        json!({
            "__typename": "Query",
            "box": { "kind": "Box" },
            "animal": { "__typename": "Dog" },
            "pet": { "__typename": "Cat" },
        }),
    )])
    .await;
}

/// `args` with a literal, and what its resolver receives.
fn literal(name: &'static str, arguments: &str, received: Value) -> Case {
    data(name, &format!("{{ args({arguments}) }}"), json!({ "args": received }))
}

#[tokio::test]
async fn literals_are_coerced_to_the_argument_type() {
    run([
        literal("int", "int: -3", json!({ "int": -3 })),               // 3.5.1
        literal("float", "float: 1.5e1", json!({ "float": 15.0 })),    // 3.5.2
        literal("int for a float", "float: 2", json!({ "float": 2 })), // 3.5.2
        // 2.9.4
        literal(
            "string escapes",
            r#"string: "a\n\u00e9 ""#,
            json!({ "string": "a\né " }),
        ),
        // 2.9.4
        literal(
            "block string",
            r#"string: """a "b" \n""""#,
            json!({ "string": r#"a "b" \n"# }),
        ),
        literal("boolean", "boolean: false", json!({ "boolean": false })), // 3.5.4
        // 3.5.5: the service chooses what its resolvers get, so this looks at the id that comes back.
        data(
            "id from a string or an int",
            r#"{ text: echoId(id: "a1") int: echoId(id: 4) }"#,
            json!({ "text": "a1", "int": "4" }),
        ),
        literal("enum", "color: RED", json!({ "color": "RED" })), // 3.9
        literal("list", "ints: [1, null, 2]", json!({ "ints": [1, null, 2] })), // 3.11
        literal("one value for a list", "ints: 1", json!({ "ints": [1] })), // 3.11
        literal("one value for a nested list", "matrix: 1", json!({ "matrix": [[1]] })), // 3.11
        literal("null for a list", "ints: null", json!({ "ints": null })), // 3.11: not [null]
    ])
    .await;
}

#[tokio::test]
async fn literals_of_another_type_are_rejected() {
    // 5.6.1. Section 3 lists what each type accepts.
    let rejected = |name, arguments: &str| {
        case(
            name,
            &format!("{{ args({arguments}) }}"),
            Value::Null,
            None,
            request_error(),
        )
    };
    run([
        rejected("string for an int", r#"int: "1""#), // 3.5.1
        rejected("float for an int", "int: 1.5"),     // 3.5.1
        rejected("int beyond 32 bits", "int: 2147483648").known_failure("Int accepts 64-bit values"), // 3.5.1
        rejected("string for a float", r#"float: "1.5""#), // 3.5.2
        rejected("int for a string", "string: 1"),    // 3.5.3
        rejected("int for a boolean", "boolean: 1"),  // 3.5.4
        rejected("float for an id", "id: 1.5"),       // 3.5.5
        rejected("string for an enum", r#"color: "RED""#), // 3.9
        rejected("unknown enum value", "color: PINK"), // 3.9
        rejected("wrong list item", r#"ints: [1, "2"]"#), // 3.11
        rejected("null in a list of non-null", "strictInts: [1, null]"), // 3.12
        rejected("custom scalar", "even: 3"),         // 3.5
    ])
    .await;
}

#[tokio::test]
async fn input_objects_are_coerced_field_by_field() {
    // 3.10
    let rejected = |name, point: &str| {
        case(
            name,
            &format!("{{ args(point: {point}) }}"),
            Value::Null,
            None,
            request_error(),
        )
    };
    run([
        data("absent optional object", "{ args }", json!({ "args": {} })),
        literal("null object", "point: null", json!({ "point": null })),
        literal(
            "default of an absent field",
            "point: {x: 1}",
            json!({ "point": { "x": 1, "y": 5 } }),
        ),
        literal(
            "an object default keeps its supplied nested value",
            "line: {}",
            json!({ "line": { "start": { "inner": { "x": 2, "y": 5 }, "x": 1, "y": 7 } } }),
        ),
        literal(
            "null is not absent",
            "point: {x: 1, y: null}",
            json!({ "point": { "x": 1, "y": null } }),
        ),
        literal(
            "nested objects, lists and enums",
            r#"point: {x: 1, y: 2, inner: {x: 3, y: 4, color: BLUE, tags: "t"}}"#,
            json!({ "point": { "inner": { "color": "BLUE", "tags": ["t"], "x": 3, "y": 4 }, "x": 1, "y": 2 } }),
        ),
        literal(
            "defaults in a list of input objects",
            "points: [{x: 1}, {x: 2, y: null}, {x: 3, y: 9, inner: {x: 4}}]",
            json!({ "points": [
                { "x": 1, "y": 5 },
                { "x": 2, "y": null },
                { "inner": { "x": 4, "y": 5 }, "x": 3, "y": 9 }
            ] }),
        ),
        rejected("missing required field", "{y: 1}"),
        rejected("null for a required field", "{x: null}"),
        rejected("unknown field", "{x: 1, z: 1}"),
        rejected("wrong type inside", r#"{x: 1, inner: {x: "1"}}"#),
        rejected("not an object", "1"),
    ])
    .await;
}

#[tokio::test]
async fn argument_defaults_apply_only_to_absent_arguments() {
    // 6.4.1, CoerceArgumentValues
    run([
        data("absent", "{ defaulted }", json!({ "defaulted": { "n": 7 } })),
        data("null", "{ defaulted(n: null) }", json!({ "defaulted": { "n": null } })),
        data("given", "{ defaulted(n: 1) }", json!({ "defaulted": { "n": 1 } })),
        data(
            "non-null with a default",
            "{ strictDefaulted }",
            json!({ "strictDefaulted": { "n": 7 } }),
        ),
        data("absent without a default", "{ args }", json!({ "args": {} })),
        case("missing required", "{ required }", Value::Null, None, request_error()), // 5.4.2.1
        // 5.6.1
        case(
            "null for required",
            "{ required(n: null) }",
            Value::Null,
            None,
            request_error(),
        ),
    ])
    .await;
}
