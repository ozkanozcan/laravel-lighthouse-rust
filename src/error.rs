use std::path::PathBuf;

use indexmap::IndexMap;

/// An invalid schema, found when it is loaded and built. Lighthouse calls these `DefinitionException`s.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    /// A schema file or an `#import`ed file could not be read.
    #[error("Could not read the schema file [{}]: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The SDL does not parse.
    #[error("Syntax error in the GraphQL schema: {0}")]
    Syntax(String),
    /// The SDL parses but is not a valid Lighthouse schema.
    #[error("{0}")]
    Definition(String),
}

impl SchemaError {
    pub(crate) fn definition(message: impl Into<String>) -> Self {
        Self::Definition(message.into())
    }
}

/// Validation messages keyed by the argument path, such as `input.email`.
pub type ValidationMessages = IndexMap<String, Vec<String>>;

/// An error that a data source, a resolver or a directive returns while a query runs.
///
/// Each variant renders like the matching Lighthouse error:
///
/// | Variant | `message` | `extensions` |
/// | --- | --- | --- |
/// | `Authentication` | `Unauthenticated.` | `guards` |
/// | `Authorization` | `This action is unauthorized.` or the denial message | |
/// | `Validation` | `Validation failed for the field [path].` | `validation` |
/// | `RateLimit` | `Rate limit for Type.field exceeded. Try again later.` | |
/// | `Client` | the message | |
/// | `Internal` | `Internal server error` | `debugMessage` when debug is on |
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    /// No user is signed in where one is required.
    #[error("Unauthenticated.")]
    Authentication {
        /// The guards that were tried.
        guards: Vec<String>,
    },
    /// The signed-in user may not perform the action.
    #[error("{}", .0.as_deref().unwrap_or("This action is unauthorized."))]
    Authorization(Option<String>),
    /// The arguments fail their `@rules`.
    #[error("Validation failed for the field [{field}].")]
    Validation {
        /// The field path, such as `createUser`.
        field: String,
        /// The messages, keyed by argument path.
        messages: ValidationMessages,
    },
    /// A `@throttle` limit was reached.
    #[error("Rate limit for {0} exceeded. Try again later.")]
    RateLimit(String),
    /// A message that is safe to show to clients.
    #[error("{0}")]
    Client(String),
    /// Anything else. Clients see `Internal server error` unless debug is on.
    #[error("{0}")]
    Internal(String),
}

impl Error {
    /// A client-safe error with this message.
    pub fn client(message: impl Into<String>) -> Self {
        Self::Client(message.into())
    }

    /// An internal error; its message is hidden from clients unless debug is on.
    pub fn internal(message: impl std::fmt::Display) -> Self {
        Self::Internal(message.to_string())
    }

    /// Validation messages without a field path yet; the executor fills in the field.
    #[must_use]
    pub fn validation(messages: ValidationMessages) -> Self {
        Self::Validation {
            field: String::new(),
            messages,
        }
    }

    /// The GraphQL error a client receives.
    #[must_use]
    pub(crate) fn to_graphql(&self, debug: bool) -> crate::engine::Error {
        use crate::engine::{ErrorExtensions, Value};

        match self {
            Self::Authentication { guards } => crate::engine::Error::new(self.to_string()).extend_with(|_, ext| {
                ext.set("guards", Value::List(guards.iter().cloned().map(Value::from).collect()));
            }),
            Self::Validation { messages, .. } => {
                let mut map = IndexMap::new();
                for (key, list) in messages {
                    map.insert(
                        crate::engine::Name::new(key),
                        Value::List(list.iter().cloned().map(Value::from).collect()),
                    );
                }
                crate::engine::Error::new(self.to_string()).extend_with(|_, ext| {
                    ext.set("validation", Value::Object(map));
                })
            }
            Self::Internal(message) if debug => {
                crate::engine::Error::new("Internal server error").extend_with(|_, ext| {
                    ext.set("debugMessage", message.clone());
                })
            }
            Self::Internal(_) => crate::engine::Error::new("Internal server error"),
            _ => crate::engine::Error::new(self.to_string()),
        }
    }
}

/// A result with this crate's runtime [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;
