//! Section 6.1 and 6.2: choosing the operation and running its root selection set.

use serde_json::{Value, json};

use crate::harness::{case, data, request_error, run};

#[tokio::test]
async fn the_operation_is_chosen_by_name() {
    const TWO: &str = "query First { one } query Second { two }";
    let none = Value::Null;
    run([
        // 6.1: without a name, the only operation runs, whether or not it has a name itself.
        data("anonymous", "{ one }", json!({ "one": 1 })),
        data(
            "named, not requested by name",
            "query Only { one }",
            json!({ "one": 1 }),
        ),
        // 6.1: with a name, the operation of that name runs and the others do not.
        case(
            "by name",
            TWO,
            none.clone(),
            Some("Second"),
            json!({ "data": { "two": 2 } }),
        )
        .resolves(&["two"]),
        // 6.1: a name that is not in the document.
        case("unknown name", TWO, none.clone(), Some("Third"), request_error()),
        case(
            "name for an anonymous operation",
            "{ one }",
            none.clone(),
            Some("Third"),
            request_error(),
        ),
        // 6.1: several operations and no name.
        case("ambiguous", TWO, none, None, request_error()),
    ])
    .await;
}

#[tokio::test]
async fn the_operation_type_chooses_the_root_type() {
    run([
        // 6.2.1 and 6.2.2
        data("query", "query { __typename }", json!({ "__typename": "Query" })),
        data(
            "mutation",
            "mutation { __typename }",
            json!({ "__typename": "Mutation" }),
        ),
        // 6.2.3: the schema has no subscription root type.
        case(
            "subscription",
            "subscription { one }",
            Value::Null,
            None,
            request_error(),
        ),
        // 6.1.2: variables belong to the chosen operation, so the other one's required variable is not missed.
        case(
            "variables of another operation",
            "query First($n: Int!) { required(n: $n) } query Second($n: Int = 2) { args(int: $n) }",
            Value::Null,
            Some("Second"),
            json!({ "data": { "args": { "int": 2 } } }),
        ),
    ])
    .await;
}

#[tokio::test]
async fn variable_values_only_reach_fragments_of_the_chosen_operation() {
    let document = "query Read($v: String!) { ...Text }
        mutation Write($v: Int!) { slowSave ...Save }
        fragment Text on Query { args(string: $v) }
        fragment Save on Mutation { ...Inner }
        fragment Inner on Mutation { save(x: $v) }";
    run([
        case(
            "a string does not reach the other operation's integer argument",
            document,
            json!({ "v": "selected" }),
            Some("Read"),
            json!({ "data": { "args": { "string": "selected" } } }),
        ),
        case(
            "an integer reaches a nested fragment of the selected mutation",
            document,
            json!({ "v": 3 }),
            Some("Write"),
            json!({ "data": { "slowSave": 1, "save": 2 } }),
        ),
        case(
            "an invalid value in a nested fragment stops the earlier mutation field",
            document,
            json!({ "v": "wrong" }),
            Some("Write"),
            request_error(),
        ),
        case(
            "an unselected fragment still needs valid fields",
            "query A($v: Int!) { args(int: $v) } query B($v: Int!) { ...F } fragment F on Query { missing args(int: $v) }",
            json!({ "v": 3 }),
            Some("A"),
            request_error(),
        ),
    ])
    .await;
}

#[tokio::test]
async fn literals_next_to_unselected_variables_are_still_checked_before_writes() {
    let write = "mutation Write($v: Int!) { save(x: $v) } query Read($v: Int!)";
    let invalid = |name, selection| {
        case(
            name,
            &format!("{write} {selection}"),
            json!({ "v": 3 }),
            Some("Write"),
            request_error(),
        )
    };
    run([
        case(
            "valid mixed input",
            &format!("{write} {{ ...F }} fragment F on Query {{ args(ints: [$v, 3], point: {{x: $v}}) }}"),
            json!({ "v": 3 }),
            Some("Write"),
            json!({ "data": { "save": 1 } }),
        ),
        invalid("inline list", r#"{ args(ints: [$v, "bad"]) }"#),
        invalid(
            "list instead of an integer",
            "{ ...F } fragment F on Query { args(int: [$v]) }",
        ),
        invalid("object instead of an integer", "{ args(int: { x: $v }) }"),
        invalid(
            "fragment list",
            r#"{ ...F } fragment F on Query { args(ints: [$v, "bad"]) }"#,
        ),
        invalid(
            "non-null item",
            "{ ...F } fragment F on Query { args(strictInts: [$v, null]) }",
        ),
        invalid(
            "input object",
            r#"{ ...F } fragment F on Query { args(point: { x: $v, y: "bad" }) }"#,
        ),
        invalid("missing required input", "{ args(point: { y: $v }) }"),
        invalid("unknown enum value", "{ args(point: { x: $v, color: PINK }) }"),
        case(
            "a scalar validator sees the whole literal",
            "mutation Write($v: Int!) { save(x: $v) } query Read($v: Even!) { ...F }
             fragment F on Query { args(even: [$v]) }",
            json!({ "v": 2 }),
            Some("Write"),
            request_error(),
        ),
    ])
    .await;
}

#[tokio::test]
async fn mutation_root_fields_run_one_after_another() {
    run([
        // 6.2.2: the first field yields while it runs, and the second still waits for it.
        data(
            "in document order",
            "mutation { b: slowSave a: save }",
            json!({ "b": 1, "a": 2 }),
        )
        .runs(&["start slowSave", "end slowSave", "start save", "end save"]),
        // 6.3.1: a field includes its sub-selection.
        data(
            "sub-selections finish first",
            "mutation { touch { slow } save }",
            json!({ "touch": { "slow": 10 }, "save": 3 }),
        )
        .runs(&[
            "start touch",
            "end touch",
            "start slow",
            "end slow",
            "start save",
            "end save",
        ]),
        // 6.3.1: a repeated field runs at its first position, with the selections of both.
        data(
            "a repeated field keeps its first place",
            "mutation { touch { a } save touch { slow } }",
            json!({ "touch": { "a": 1, "slow": 10 }, "save": 3 }),
        )
        .runs(&[
            "start touch",
            "end touch",
            "start slow",
            "end slow",
            "start save",
            "end save",
        ]),
        // 6.4.4: a field error does not stop the fields after it.
        case(
            "after a failure",
            "mutation { fail save }",
            Value::Null,
            None,
            json!({ "data": { "fail": null, "save": 2 }, "errors": [{ "path": ["fail"] }] }),
        )
        .runs(&["start fail", "end fail", "start save", "end save"]),
    ])
    .await;
}

#[tokio::test]
async fn query_fields_may_finish_in_any_order() {
    // 6.3.1 lets an engine run them in parallel. Either way the response follows the query.
    run([data(
        "slow before fast",
        "{ slow one box { slow a } }",
        json!({ "slow": 10, "one": 1, "box": { "slow": 10, "a": 1 } }),
    )
    .resolves(&["slow", "one", "box", "slow"])])
    .await;
}
