//! Constant values as written in a schema.

use std::fmt::{self, Write};

use indexmap::IndexMap;
use serde_json::{Number, Value as Json};

/// A constant GraphQL value as written in a schema: a default value or a directive argument.
///
/// [`Display`](fmt::Display) prints the GraphQL literal.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `null`.
    Null,
    /// An integer or a float.
    Number(Number),
    /// A string.
    String(String),
    /// A boolean.
    Boolean(bool),
    /// An enum value name, kept apart from a string.
    Enum(String),
    /// A list.
    List(Vec<Value>),
    /// An input object, in the order written.
    Object(IndexMap<String, Value>),
}

impl Value {
    /// The value a JSON document stands for. JSON strings stay strings.
    #[must_use]
    pub fn from_json(json: Json) -> Self {
        match json {
            Json::Null => Self::Null,
            Json::Bool(flag) => Self::Boolean(flag),
            Json::Number(number) => Self::Number(number),
            Json::String(text) => Self::String(text),
            Json::Array(items) => Self::List(items.into_iter().map(Self::from_json).collect()),
            Json::Object(fields) => Self::Object(
                fields
                    .into_iter()
                    .map(|(name, value)| (name, Self::from_json(value)))
                    .collect(),
            ),
        }
    }

    /// The value as JSON. An enum value becomes a string.
    #[must_use]
    pub fn into_json(self) -> Json {
        match self {
            Self::Null => Json::Null,
            Self::Boolean(flag) => Json::Bool(flag),
            Self::Number(number) => Json::Number(number),
            Self::String(text) | Self::Enum(text) => Json::String(text),
            Self::List(items) => Json::Array(items.into_iter().map(Self::into_json).collect()),
            Self::Object(fields) => Json::Object(
                fields
                    .into_iter()
                    .map(|(name, value)| (name, value.into_json()))
                    .collect(),
            ),
        }
    }

    /// Like [`into_json`](Self::into_json), keeping the value.
    #[must_use]
    pub fn to_json(&self) -> Json {
        self.clone().into_json()
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Self {
        Self::Number(value.into())
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Number(value.into())
    }
}

impl From<u32> for Value {
    fn from(value: u32) -> Self {
        Self::Number(value.into())
    }
}

impl From<u64> for Value {
    fn from(value: u64) -> Self {
        Self::Number(value.into())
    }
}

/// A float that is not finite becomes `null`.
impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Number::from_f64(value).map_or(Self::Null, Self::Number)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<Vec<Value>> for Value {
    fn from(value: Vec<Value>) -> Self {
        Self::List(value)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Number(number) => write!(f, "{number}"),
            Self::String(text) => write_quoted(text, f),
            Self::Boolean(flag) => write!(f, "{flag}"),
            Self::Enum(name) => f.write_str(name),
            Self::List(items) => {
                f.write_char('[')?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    fmt::Display::fmt(item, f)?;
                }
                f.write_char(']')
            }
            Self::Object(fields) => {
                f.write_char('{')?;
                for (index, (name, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{name}: {value}")?;
                }
                f.write_char('}')
            }
        }
    }
}

// Control characters use the four hex digits GraphQL string literals require.
fn write_quoted(text: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_char('"')?;
    for c in text.chars() {
        match c {
            '\r' => f.write_str("\\r"),
            '\n' => f.write_str("\\n"),
            '\t' => f.write_str("\\t"),
            '"' => f.write_str("\\\""),
            '\\' => f.write_str("\\\\"),
            c if c.is_control() => write!(f, "\\u{:04x}", u32::from(c)),
            c => f.write_char(c),
        }?;
    }
    f.write_char('"')
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use serde_json::json;

    use super::Value;

    fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
        Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value))
                .collect::<IndexMap<_, _>>(),
        )
    }

    fn every_variant() -> Value {
        Value::List(vec![
            Value::Null,
            Value::from(-3),
            Value::from(u32::MAX),
            Value::from(u64::MAX),
            Value::from(1.5),
            Value::from("WITH"),
            Value::from(true),
            Value::Enum("WITH".into()),
            object([("list", Value::List(vec![object([])]))]),
        ])
    }

    #[test]
    fn json_round_trip() {
        let json = json!([null, -3, 1.5, "text", false, {"nested": [1, {"a": "b"}]}]);
        assert_eq!(Value::from_json(json.clone()).to_json(), json);
        assert_eq!(Value::from_json(json.clone()).into_json(), json);
        assert_eq!(Value::from(f64::NAN), Value::Null);
        assert_eq!(Value::from(None::<i64>), Value::Null);
    }

    #[test]
    fn enums_are_not_strings() {
        let name = Value::Enum("WITH".into());
        assert_ne!(name, Value::from("WITH"));
        assert_eq!(name.to_json(), json!("WITH"));
        assert_eq!(Value::from_json(json!("WITH")), Value::from("WITH"));
    }

    #[test]
    fn prints_graphql_literals() {
        let value = object([
            ("text", Value::from("a\"b\\c\nd\re\tf")),
            (
                "inner",
                object([(
                    "list",
                    Value::List(vec![Value::Enum("ASC".into()), Value::Null, Value::from(2.0)]),
                )]),
            ),
            ("flag", Value::from(false)),
        ]);
        let expected = r#"{text: "a\"b\\c\nd\re\tf", inner: {list: [ASC, null, 2.0]}, flag: false}"#;
        assert_eq!(value.to_string(), expected);
        assert_eq!(crate::engine::value(value).to_string(), expected);
        // The engine prints the code point in decimal here, which is not a valid escape.
        assert_eq!(Value::from("\u{1f}").to_string(), r#""\u001f""#);
    }

    #[test]
    fn engine_round_trip_is_lossless() {
        let value = every_variant();
        let back = crate::engine::schema_value(crate::engine::value(value.clone()));
        assert_eq!(back, value);
    }
}
