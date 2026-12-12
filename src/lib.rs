//! An SDL-first GraphQL server for [Laravel Rust](https://laravel.com/rust), the counterpart of
//! [nuwave/lighthouse](https://github.com/nuwave/lighthouse).
//!
//! Write your schema in `graphql/schema.graphql`, annotate fields with directives such as `@all`, `@paginate`,
//! `@create` or `@belongsTo`, and the crate builds an executable [async-graphql](https://docs.rs/async-graphql)
//! schema that resolves them against your database.
//!
//! The crate has two layers:
//!
//! - The **core** ([`Lighthouse`], [`GraphQL`], [`DataSource`], the schema loader and the directive engine) does not
//!   depend on the framework and compiles with `--no-default-features`. Implement [`DataSource`] to serve a schema
//!   from any store.
//! - The **`laravel` feature** (on by default) adds `integration`: the `lighthouse` config section, the
//!   `LighthouseServiceProvider`, the `/graphql` route, a data source on the framework's query builder,
//!   authentication, policies, validation through the framework's rules, `@throttle` through its rate limiter,
//!   `lighthouse:print-schema`, `lighthouse:validate-schema` and the `MakesGraphQLRequests` test helper.

mod datasource;
mod error;
mod execution;
pub mod lifecycle;
pub mod naming;
pub mod query;
mod registry;
pub mod rules;
pub mod schema;
pub mod subscriptions;
pub use subscriptions::SubscriptionHandler;

#[cfg(feature = "laravel")]
pub mod integration;

pub use datasource::{AuthUser, Context, DataSource, Mutation, MutationOutput, Row, Spawner};
pub use error::{Error, Result, SchemaError, ValidationMessages};
pub use execution::document_cache::{
    DocumentCacheConfig, DocumentCacheEntry, DocumentCacheStats, DocumentCacheStorage, MemoryDocumentCache,
};
pub use execution::{GraphQL, Record};
pub use registry::{GateCheck, Lighthouse, ModelInfo, ResolveInfo, ScalarCodec, SchemaSource, Settings};
pub use schema::extensions::{DirectiveExtension, Next};

/// Re-exported so applications can build requests without depending on `async-graphql` themselves.
pub use async_graphql::{Request, Response, Variables};

#[cfg(feature = "laravel")]
pub use integration::{
    AssertsGraphQL, LighthouseConfig, LighthouseServer, LighthouseServiceProvider, MakesGraphQLRequests, graphql,
};

/// The key of the placeholder object that stands for an uploaded file in GraphQL variables.
#[cfg(feature = "laravel")]
pub(crate) const fn execution_upload_key() -> &'static str {
    "__lighthouse_upload"
}
