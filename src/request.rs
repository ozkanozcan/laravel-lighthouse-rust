//! The request a caller sends to [`GraphQL::execute`](crate::GraphQL::execute) and the response it returns.
//!
//! The types are re-exported at the crate root.

use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};

use serde::ser::{SerializeStruct, Serializer};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// The variables of a request, a JSON object.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Variables(#[serde(deserialize_with = "object_or_null")] Map<String, Value>);

impl Variables {
    /// The variables in a JSON object. Any other value gives no variables.
    #[must_use]
    pub fn from_json(json: Value) -> Self {
        match json {
            Value::Object(variables) => Self(variables),
            _ => Self::default(),
        }
    }
}

impl From<Variables> for Map<String, Value> {
    fn from(variables: Variables) -> Self {
        variables.0
    }
}

impl From<Map<String, Value>> for Variables {
    fn from(variables: Map<String, Value>) -> Self {
        Self(variables)
    }
}

impl Deref for Variables {
    type Target = Map<String, Value>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Variables {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

// Clients may send `null` for a member they leave empty.
fn object_or_null<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Map<String, Value>, D::Error> {
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

/// A GraphQL request.
///
/// Serializes to and deserializes from the GraphQL-over-HTTP body with `query`, `operationName`, `variables` and
/// `extensions`. Missing members take their defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Request {
    /// The query document.
    pub query: String,
    /// The operation to run when the document holds more than one.
    pub operation_name: Option<String>,
    /// The variable values.
    pub variables: Variables,
    /// The protocol extensions sent with the request.
    #[serde(deserialize_with = "object_or_null")]
    pub extensions: Map<String, Value>,
}

impl Request {
    /// A request for a query document.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    /// Set the variables.
    #[must_use]
    pub fn variables(mut self, variables: Variables) -> Self {
        self.variables = variables;
        self
    }

    /// Set the operation to run.
    #[must_use]
    pub fn operation_name(mut self, name: impl Into<String>) -> Self {
        self.operation_name = Some(name.into());
        self
    }
}

impl From<&str> for Request {
    fn from(query: &str) -> Self {
        Self::new(query)
    }
}

impl From<&String> for Request {
    fn from(query: &String) -> Self {
        Self::new(query)
    }
}

impl From<String> for Request {
    fn from(query: String) -> Self {
        Self::new(query)
    }
}

/// The result of a request.
///
/// Serializes to the GraphQL response body: `data` is always present, `extensions` and `errors` only when they are
/// not empty. Extension keys are written in sorted order. Missing members take their defaults when deserializing.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Response {
    /// The result, with fields in the order they were selected.
    pub data: Value,
    /// The response extensions.
    pub extensions: Map<String, Value>,
    /// The errors, in the order they were raised.
    pub errors: Vec<ResponseError>,
}

impl Response {
    /// A response without data.
    #[must_use]
    pub fn from_errors(errors: Vec<ResponseError>) -> Self {
        Self {
            errors,
            ..Self::default()
        }
    }

    pub(crate) fn into_json(mut self) -> serde_json::Result<Value> {
        // Serialize a null placeholder to keep the field order without copying the data tree.
        let data = self.data.take();
        let mut body = serde_json::to_value(self)?;
        *body.get_mut("data").expect("a response always serializes data") = data;
        Ok(body)
    }

    /// Whether there are no errors.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Whether there is an error.
    #[must_use]
    pub fn is_err(&self) -> bool {
        !self.is_ok()
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = 1 + usize::from(!self.extensions.is_empty()) + usize::from(!self.errors.is_empty());
        let mut response = serializer.serialize_struct("Response", len)?;
        response.serialize_field("data", &self.data)?;
        if !self.extensions.is_empty() {
            response.serialize_field("extensions", &sorted(&self.extensions))?;
        }
        if !self.errors.is_empty() {
            response.serialize_field("errors", &self.errors)?;
        }
        response.end()
    }
}

fn sorted(map: &Map<String, Value>) -> BTreeMap<&String, &Value> {
    map.iter().collect()
}

/// One error of a response.
///
/// Serializes as the GraphQL error object: `locations`, `path` and `extensions` are left out when empty.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ResponseError {
    /// What went wrong.
    pub message: String,
    /// Where in the query document.
    #[serde(default)]
    pub locations: Vec<Location>,
    /// The response field that failed.
    #[serde(default)]
    pub path: Vec<PathSegment>,
    /// Additional data, such as validation messages.
    pub extensions: Option<Map<String, Value>>,
}

impl ResponseError {
    /// An error with a message only.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            locations: Vec::new(),
            path: Vec::new(),
            extensions: None,
        }
    }
}

impl Serialize for ResponseError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let extensions = self.extensions.as_ref().filter(|extensions| !extensions.is_empty());
        let len = 1
            + usize::from(!self.locations.is_empty())
            + usize::from(!self.path.is_empty())
            + usize::from(extensions.is_some());
        let mut error = serializer.serialize_struct("ResponseError", len)?;
        error.serialize_field("message", &self.message)?;
        if !self.locations.is_empty() {
            error.serialize_field("locations", &self.locations)?;
        }
        if !self.path.is_empty() {
            error.serialize_field("path", &self.path)?;
        }
        if let Some(extensions) = extensions {
            error.serialize_field("extensions", &sorted(extensions))?;
        }
        error.end()
    }
}

/// A position in a query document, counted from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// The line.
    pub line: usize,
    /// The column.
    pub column: usize,
}

/// One step of an error path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathSegment {
    /// A field, by its response key.
    Field(String),
    /// An item of a list.
    Index(usize),
}

#[cfg(test)]
mod tests {
    use serde_json::{Value as Json, json};

    use super::{Request, Response, ResponseError, Variables};
    use crate::engine;

    fn value(json: Json) -> engine::Value {
        engine::value(crate::schema::Value::from_json(json))
    }

    fn error() -> engine::ServerError {
        let mut error = engine::ServerError::new("failed", Some(engine::Pos { line: 2, column: 7 }));
        error.path = vec![
            engine::PathSegment::Field("users".into()),
            engine::PathSegment::Index(1),
            engine::PathSegment::Field("name".into()),
        ];
        error.extensions = engine::ErrorExtensions::extend_with(engine::Error::new("failed"), |_, extensions| {
            extensions.set("validation", value(json!({"z": ["last"], "a": ["first"]})));
            extensions.set("category", "request");
        })
        .extensions;
        error
    }

    #[track_caller]
    fn assert_same_json(response: engine::Response, expected: &str) {
        assert_eq!(serde_json::to_string(&response).unwrap(), expected);
        let converted = engine::response(response);
        assert_eq!(serde_json::to_string(&converted).unwrap(), expected);
        assert_eq!(converted.into_json().unwrap().to_string(), expected);
    }

    #[test]
    fn data_only() {
        let mut response = engine::Response::default();
        response.data = value(json!({"z": 1, "a": [null, true, 1.5, "text", u64::MAX, -3], "m": {"y": 1, "b": 2}}));
        response.data = match response.data {
            engine::Value::Object(mut fields) => {
                fields.insert(
                    engine::Name::new("order"),
                    engine::Value::Enum(engine::Name::new("ASC")),
                );
                engine::Value::Object(fields)
            }
            other => other,
        };
        assert_same_json(
            response,
            r#"{"data":{"z":1,"a":[null,true,1.5,"text",18446744073709551615,-3],"m":{"y":1,"b":2},"order":"ASC"}}"#,
        );
    }

    #[test]
    fn errors_only() {
        assert_same_json(
            engine::Response::from_errors(vec![engine::ServerError::new("first", None)]),
            r#"{"data":null,"errors":[{"message":"first"}]}"#,
        );
        let mut empty_extensions = engine::ServerError::new("second", None);
        empty_extensions.extensions = Some(Default::default());
        assert_same_json(
            engine::Response::from_errors(vec![empty_extensions]),
            r#"{"data":null,"errors":[{"message":"second"}]}"#,
        );
    }

    #[test]
    fn data_and_errors() {
        let mut response = engine::Response::from_errors(vec![error(), engine::ServerError::new("next", None)]);
        response.data = value(json!({"users": null}));
        assert_same_json(
            response,
            concat!(
                r#"{"data":{"users":null},"errors":[{"message":"failed","locations":[{"line":2,"column":7}],"#,
                r#""path":["users",1,"name"],"#,
                r#""extensions":{"category":"request","validation":{"z":["last"],"a":["first"]}}},"#,
                r#"{"message":"next"}]}"#,
            ),
        );
    }

    #[test]
    fn response_extensions() {
        let mut response = engine::Response::from_errors(vec![engine::ServerError::new("failed", None)]);
        response
            .extensions
            .insert("z".into(), value(json!({"y": 1, "b": null})));
        response.extensions.insert("a".into(), value(json!(null)));
        assert_same_json(
            response,
            r#"{"data":null,"extensions":{"a":null,"z":{"y":1,"b":null}},"errors":[{"message":"failed"}]}"#,
        );
    }

    #[test]
    fn request_body() {
        let body = json!({
            "query": "{ a }",
            "operationName": "A",
            "variables": {"id": 1},
            "extensions": {"client": "web"},
        });
        let request: Request = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), body);
        assert_eq!(request.query, "{ a }");
        assert_eq!(request.operation_name.as_deref(), Some("A"));
        assert_eq!(request.variables, Variables::from_json(json!({"id": 1})));
        assert_eq!(request.extensions["client"], "web");

        for body in [
            json!({}),
            json!({"variables": null, "extensions": null, "operationName": null}),
        ] {
            let request: Request = serde_json::from_value(body).unwrap();
            assert_eq!(request.query, "");
            assert_eq!(request.operation_name, None);
            assert!(request.variables.is_empty() && request.extensions.is_empty());
        }
        assert!(serde_json::from_value::<Request>(json!({"variables": 1})).is_err());
        assert_eq!(Variables::from_json(json!([1])), Variables::default());
    }

    #[test]
    fn converts_every_member_to_the_engine() {
        let mut request = Request::new("{ a }")
            .operation_name("A")
            .variables(Variables::from_json(json!({"input": {"z": 1, "a": [2.5]}})));
        request.extensions.insert("client".into(), "web".into());
        let converted = engine::request(request);
        assert_eq!(converted.query, "{ a }");
        assert_eq!(converted.operation_name.as_deref(), Some("A"));
        assert_eq!(
            serde_json::to_string(&converted.variables).unwrap(),
            r#"{"input":{"z":1,"a":[2.5]}}"#
        );
        assert_eq!(converted.extensions.get("client"), Some(&value(json!("web"))));
    }

    #[test]
    fn request_from_borrowed_string_serializes_defaults() {
        let query = String::from("{ a }");
        let request: Request = (&query).into();

        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({"query": query, "operationName": null, "variables": {}, "extensions": {}}),
        );
    }

    #[test]
    fn response_accepts_errors_without_data_and_requires_a_message() {
        let response: Response = serde_json::from_value(json!({"errors": [{"message": "failed"}]})).unwrap();

        assert_eq!(response, Response::from_errors(vec![ResponseError::new("failed")]));
        assert!(serde_json::from_value::<Response>(json!({"errors": [{}]})).is_err());
    }

    #[test]
    fn response_round_trips_partial_data_and_error_details() {
        let body = json!({
            "data": {"users": null},
            "extensions": {"trace": {"id": "abc"}},
            "errors": [{
                "message": "field failed",
                "locations": [{"line": 2, "column": 7}],
                "path": ["users", 1, "name"],
                "extensions": {"category": "request"},
            }],
        });
        let response: Response = serde_json::from_value(body.clone()).unwrap();

        assert_eq!(serde_json::to_value(response).unwrap(), body);
    }
}
