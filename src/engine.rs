//! The GraphQL engine boundary.
//!
//! This is the only module that names `async_graphql`. Everything else in the crate imports the engine's types
//! from here, so the list below is the full surface a second engine would have to provide.
//!
//! What each group is used for:
//! - request and response: [`Request`], [`Response`], [`Variables`], [`ServerError`], [`Error`] and the path types.
//!   The public API has its own [`crate::Request`] and [`crate::Response`], converted here;
//! - values: [`Value`] for constants (schema defaults, directive arguments, results) and [`QueryValue`] for
//!   literals in a query, which may still hold variables. The schema document has its own
//!   [`crate::schema::Value`] and [`crate::schema::DirectiveLocation`], converted here;
//! - [`parser`]: SDL and query parsing, and the syntax tree types read from it;
//! - [`dynamic`]: building the executable schema at runtime;
//! - [`dataloader`]: batching relation loads within one request;
//! - [`extensions`]: the hook used for null propagation.

#[cfg(test)]
pub(crate) use async_graphql::Pos;
pub(crate) use async_graphql::async_trait::async_trait;
pub(crate) use async_graphql::{
    Context, Error, ErrorExtensions, Name, PathSegment, Positioned, QueryPathNode, QueryPathSegment, SDLExportOptions,
    ServerError, ServerResult, Value,
};
pub(crate) use async_graphql::{Request, Response, Variables};
/// A value as written in a query, before variables are substituted.
pub(crate) use async_graphql_value::Value as QueryValue;

use crate::{request, schema};

// Functions, not `From` impls: a trait impl would put the engine's types back into the public API.

/// A schema value as the engine's constant.
pub(crate) fn value(value: schema::Value) -> Value {
    match value {
        schema::Value::Null => Value::Null,
        schema::Value::Number(number) => Value::Number(number),
        schema::Value::String(text) => Value::String(text),
        schema::Value::Boolean(flag) => Value::Boolean(flag),
        schema::Value::Enum(name) => Value::Enum(Name::new(name)),
        schema::Value::List(items) => Value::List(items.into_iter().map(self::value).collect()),
        schema::Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, field)| (Name::new(name), self::value(field)))
                .collect(),
        ),
    }
}

/// A parsed constant as a schema value. SDL has no binary literal, so binary data becomes `null`.
pub(crate) fn schema_value(value: Value) -> schema::Value {
    match value {
        Value::Null | Value::Binary(_) => schema::Value::Null,
        Value::Number(number) => schema::Value::Number(number),
        Value::String(text) => schema::Value::String(text),
        Value::Boolean(flag) => schema::Value::Boolean(flag),
        Value::Enum(name) => schema::Value::Enum(name.to_string()),
        Value::List(items) => schema::Value::List(items.into_iter().map(schema_value).collect()),
        Value::Object(fields) => schema::Value::Object(
            fields
                .into_iter()
                .map(|(name, field)| (name.to_string(), schema_value(field)))
                .collect(),
        ),
    }
}

/// A parsed directive location as a schema one.
pub(crate) fn directive_location(location: parser::types::DirectiveLocation) -> schema::DirectiveLocation {
    use parser::types::DirectiveLocation as Parsed;
    use schema::DirectiveLocation as Location;

    match location {
        Parsed::Query => Location::Query,
        Parsed::Mutation => Location::Mutation,
        Parsed::Subscription => Location::Subscription,
        Parsed::Field => Location::Field,
        Parsed::FragmentDefinition => Location::FragmentDefinition,
        Parsed::FragmentSpread => Location::FragmentSpread,
        Parsed::InlineFragment => Location::InlineFragment,
        Parsed::Schema => Location::Schema,
        Parsed::Scalar => Location::Scalar,
        Parsed::Object => Location::Object,
        Parsed::FieldDefinition => Location::FieldDefinition,
        Parsed::ArgumentDefinition => Location::ArgumentDefinition,
        Parsed::Interface => Location::Interface,
        Parsed::Union => Location::Union,
        Parsed::Enum => Location::Enum,
        Parsed::EnumValue => Location::EnumValue,
        Parsed::InputObject => Location::InputObject,
        Parsed::InputFieldDefinition => Location::InputFieldDefinition,
        Parsed::VariableDefinition => Location::VariableDefinition,
    }
}

/// A caller's request as the engine's.
pub(crate) fn request(source: request::Request) -> Request {
    let mut request = Request::new(source.query).variables(Variables::from_value(json_value(
        serde_json::Value::Object(source.variables.into()),
    )));
    request.operation_name = source.operation_name;
    for (name, content) in source.extensions {
        request.extensions.insert(name, json_value(content));
    }
    request
}

fn json_value(json: serde_json::Value) -> Value {
    value(schema::Value::from_json(json))
}

// A constant has only string keys and finite numbers, so it always has a JSON form.
fn into_json(value: Value) -> serde_json::Value {
    value.into_json().unwrap_or_default()
}

/// The engine's result as the caller's response.
pub(crate) fn response(response: Response) -> request::Response {
    request::Response {
        data: into_json(response.data),
        extensions: response
            .extensions
            .into_iter()
            .map(|(name, content)| (name, into_json(content)))
            .collect(),
        errors: response.errors.into_iter().map(response_error).collect(),
    }
}

/// An engine error with its position and path.
pub(crate) fn response_error(error: ServerError) -> request::ResponseError {
    let mut converted = request::ResponseError::new(error.message);
    converted.locations = error
        .locations
        .into_iter()
        .map(|position| request::Location {
            line: position.line,
            column: position.column,
        })
        .collect();
    converted.path = error
        .path
        .into_iter()
        .map(|segment| match segment {
            PathSegment::Field(name) => request::PathSegment::Field(name),
            PathSegment::Index(index) => request::PathSegment::Index(index),
        })
        .collect();
    converted.extensions = error_extensions(error.extensions);
    converted
}

/// An error raised outside the engine's execution, which has no position or path.
pub(crate) fn unlocated_error(error: Error) -> request::ResponseError {
    let mut converted = request::ResponseError::new(error.message);
    converted.extensions = error_extensions(error.extensions);
    converted
}

// The engine only exposes the whole set of extensions through serialization.
fn error_extensions(
    extensions: Option<async_graphql::ErrorExtensionValues>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    match serde_json::to_value(extensions?) {
        Ok(serde_json::Value::Object(map)) if !map.is_empty() => Some(map),
        _ => None,
    }
}

pub(crate) mod parser {
    pub(crate) use async_graphql::parser::{parse_query, parse_schema};

    pub(crate) mod types {
        pub(crate) use async_graphql::parser::types::{
            BaseType, ConstDirective, DirectiveLocation, DocumentOperations, ExecutableDocument, Field,
            FieldDefinition, FragmentDefinition, InputValueDefinition, OperationDefinition, OperationType, Selection,
            SelectionSet, ServiceDocument, Type, TypeKind, TypeSystemDefinition,
        };
    }
}

pub(crate) mod dynamic {
    pub(crate) use async_graphql::dynamic::{
        Enum, EnumItem, Field, FieldFuture, FieldValue, InputObject, InputValue, Interface, InterfaceField, Object,
        ObjectAccessor, Scalar, Schema, TypeRef, Union,
    };
}

pub(crate) mod dataloader {
    pub(crate) use async_graphql::dataloader::{DataLoader, Loader};
}

pub(crate) mod extensions {
    pub(crate) use async_graphql::extensions::{
        Extension, ExtensionContext, ExtensionFactory, NextExecute, NextResolve, ResolveInfo,
    };
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    fn sources(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }

    #[test]
    fn only_this_module_names_the_engine() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        let needle = ["async", "graphql"].join("_");
        let offenders: Vec<_> = files
            .iter()
            .filter(|path| !path.ends_with("engine.rs"))
            .filter(|path| std::fs::read_to_string(path).unwrap().contains(&needle))
            .collect();
        assert!(
            offenders.is_empty(),
            "import the engine through `crate::engine`: {offenders:?}"
        );
    }
}
