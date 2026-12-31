//! Section 3.5, 3.9 and 6.4.3: coercing what a resolver returns to the type of its field.

use serde_json::{Value, json};

use crate::harness::{case, data, run};

#[tokio::test]
async fn results_are_coerced_to_the_field_type() {
    run([
        data("largest int", "{ largest }", json!({ "largest": 2_147_483_647 })), // 3.5.1
        data("smallest int", "{ smallest }", json!({ "smallest": -2_147_483_648 })), // 3.5.1
        data(
            "existing int conversions",
            "{ numericText boolTrueAsInt boolFalseAsInt }",
            json!({ "numericText": 42, "boolTrueAsInt": 1, "boolFalseAsInt": 0 }),
        ),
        data(
            "whole decimal text for an int",
            "{ decimalText negativeDecimalText largestDecimalText decimalTexts }",
            json!({
                "decimalText": 12,
                "negativeDecimalText": -3,
                "largestDecimalText": 2_147_483_647,
                "decimalTexts": [12, 4]
            }),
        ),
        data("whole float for an int", "{ wholeNumber }", json!({ "wholeNumber": 2 })), // 3.5.1
        data("int for a float", "{ intAsFloat }", json!({ "intAsFloat": 3 })),          // 3.5.2
        // 3.5.5: always a string.
        data(
            "ids",
            "{ numberAsId textAsId }",
            json!({ "numberAsId": "7", "textAsId": "a-1" }),
        ),
        data("enum", "{ color }", json!({ "color": "GREEN" })), // 3.9
        data("custom scalar", "{ shout }", json!({ "shout": "HI" })), // 3.5
    ])
    .await;
}

#[tokio::test]
async fn results_that_do_not_fit_are_field_errors() {
    let failing = |name, field: &str, selection: &str| {
        case(
            name,
            &format!("{{ {field} {selection} one }}"),
            Value::Null,
            None,
            json!({ "data": { field: null, "one": 1 }, "errors": [{ "path": [field] }] }),
        )
    };
    run([
        failing("fraction for an int", "fraction", ""), // 3.5.1
        failing("text for an int", "word", ""),
        failing("numeric text above int range", "numericTextTooLarge", ""),
        failing("fractional decimal text", "fractionText", ""),
        failing("decimal text above int range", "decimalTextTooLarge", ""),
        failing("decimal text below int range", "decimalTextTooSmall", ""),
        failing("infinite text for an int", "infiniteText", ""),
        failing("empty text for an int", "emptyText", ""),
        failing("int beyond 32 bits", "tooLarge", ""),
        failing("unsigned int beyond 32 bits", "unsignedTooLarge", ""),
        failing("int below 32-bit range", "tooSmall", ""),
        case(
            "fractions in nullable list items",
            "{ result: badInts one }",
            Value::Null,
            None,
            json!({
                "data": { "result": [1, null, null, 4], "one": 1 },
                "errors": [{ "path": ["result", 1] }, { "path": ["result", 2] }]
            }),
        ),
        case(
            "fractions in non-null list items",
            "{ result: badStrictInts one }",
            Value::Null,
            None,
            json!({ "data": { "result": null, "one": 1 }, "errors": [{ "path": ["result", 1] }] }),
        ),
        case(
            "fractions in nullable nested lists",
            "{ result: badIntRows one }",
            Value::Null,
            None,
            json!({
                "data": { "result": [null, null, [9, 10]], "one": 1 },
                "errors": [{ "path": ["result", 0, 1] }, { "path": ["result", 1, 2] }]
            }),
        ),
        case(
            "fractions in non-null nested lists",
            "{ result: badRequiredIntRows one }",
            Value::Null,
            None,
            json!({
                "data": { "result": null, "one": 1 },
                "errors": [{ "path": ["result", 0, 1] }]
            }),
        ),
        case(
            "fraction in a non-null int field",
            "{ requiredFraction }",
            Value::Null,
            None,
            json!({ "data": null, "errors": [{ "path": ["requiredFraction"] }] }),
        ),
        // 3.5.2
        failing("not a number", "notANumber", ""),
        failing("object for a string", "objectAsString", ""), // 3.5.3
        failing("unknown enum value", "unknownColor", ""),    // 3.9
        failing("custom scalar", "brokenShout", ""),          // 3.5
        // 6.4.3
        failing("no list for a list", "leafAsList", ""),
        failing("a list for a leaf", "listAsLeaf", ""),
        failing("a leaf for an object", "leafAsObject", "{ id }"),
        // 6.4.4: only the item that does not fit becomes null.
        case(
            "one item of a list",
            "{ colors }",
            Value::Null,
            None,
            json!({ "data": { "colors": ["RED", null, "BLUE"] }, "errors": [{ "path": ["colors", 1] }] }),
        ),
    ])
    .await;
}
