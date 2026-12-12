//! The seam between the GraphQL engine and the application: queries, writes, validation, hashing and rate limits.

use std::any::Any;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Map, Value as Json};

use crate::error::{Error, Result};
use crate::query::{Aggregate, QuerySpec};
use crate::rules::FieldRules;

/// A database row, or any record a resolver returns: column or attribute names mapped to values.
pub type Row = Map<String, Json>;

/// A write that [`DataSource::mutate`] performs. All writes of one mutation field run in one transaction.
#[derive(Debug, Clone, PartialEq)]
pub enum Mutation {
    /// Insert a row and return it as stored.
    Create {
        /// The table.
        table: String,
        /// The key column.
        key: String,
        /// The column values.
        values: Row,
    },
    /// Update the row whose key is `id` and return it as stored, or `None` when it does not exist.
    Update {
        /// The table.
        table: String,
        /// The key column.
        key: String,
        /// The key value.
        id: Json,
        /// The column values to change.
        values: Row,
    },
    /// Update the row that the identifying columns match, or insert a new one, and return it.
    Upsert {
        /// The table.
        table: String,
        /// The key column.
        key: String,
        /// The columns that find an existing row; the key column when empty.
        identifying: Vec<String>,
        /// The column values.
        values: Row,
    },
    /// Delete the rows that match and return them as they were. On a table with a `deleted_at` column this is a
    /// soft delete unless `force` is set.
    Delete {
        /// The rows to delete.
        query: QuerySpec,
        /// Remove the rows even from a soft-deleting table (`@forceDelete`).
        force: bool,
    },
    /// Clear `deleted_at` on the soft-deleted rows that match and return them (`@restore`).
    Restore {
        /// The rows to restore.
        query: QuerySpec,
    },
    /// Insert a row without reading it back, such as a pivot row.
    Insert {
        /// The table.
        table: String,
        /// The column values.
        values: Row,
    },
    /// Set columns on every row that matches, such as a foreign key when connecting relations.
    UpdateWhere {
        /// The rows to change.
        query: QuerySpec,
        /// The column values.
        values: Row,
    },
}

/// The result of one [`Mutation`].
#[derive(Debug, Clone, PartialEq)]
pub enum MutationOutput {
    /// The written row, or `None` when an update found nothing.
    One(Option<Row>),
    /// The deleted or restored rows.
    Many(Vec<Row>),
    /// The number of rows an insert or bulk update touched.
    Affected(u64),
}

/// Runs queries and writes for the GraphQL engine. The `laravel` feature implements it on the framework's query
/// builder; implement it yourself to serve a schema from another store.
pub trait DataSource: Send + Sync + 'static {
    /// Every row the query matches.
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>>;

    /// An aggregate over the rows the query matches, per value of `group_by` when given.
    ///
    /// Without `group_by` the result has one entry whose key is `null`.
    fn aggregate(
        &self,
        query: QuerySpec,
        function: Aggregate,
        column: String,
        group_by: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>>;

    /// Perform writes atomically, in order.
    fn mutate(&self, mutations: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>>;

    /// Run `work` atomically: every query it sends through this data source commits or rolls back together. The
    /// default runs it as is.
    fn transaction<'a>(&'a self, work: BoxFuture<'a, Result<Json>>) -> BoxFuture<'a, Result<Json>> {
        work
    }

    /// Learn about the tables a schema uses (timestamps, soft deletes) before any request needs them. The default
    /// does nothing.
    fn prepare(&self, tables: Vec<String>) -> BoxFuture<'_, Result<()>> {
        let _ = tables;
        Box::pin(async { Ok(()) })
    }

    /// Read a value from the cache for `@cache`. The default caches nothing.
    fn cache_get(&self, key: String) -> BoxFuture<'_, Result<Option<Json>>> {
        let _ = key;
        Box::pin(async { Ok(None) })
    }

    /// Store a value in the cache for `@cache`; `ttl` of `None` keeps it for a long time. The default does nothing.
    fn cache_put(&self, key: String, value: Json, ttl: Option<Duration>) -> BoxFuture<'_, Result<()>> {
        let _ = (key, value, ttl);
        Box::pin(async { Ok(()) })
    }

    /// Increment a cache counter, creating it, and return the new value; `@clearCache` bumps versions this way. The
    /// default returns 0.
    fn cache_increment(&self, key: String) -> BoxFuture<'_, Result<i64>> {
        let _ = key;
        Box::pin(async { Ok(0) })
    }

    /// Store an uploaded file (from a GraphQL multipart request) on a disk for `@upload` and return its path. The
    /// default fails.
    fn store_upload(
        &self,
        upload: Arc<dyn Any + Send + Sync>,
        disk: Option<String>,
        path: String,
        public: bool,
    ) -> BoxFuture<'_, Result<String>> {
        let _ = (upload, disk, path, public);
        Box::pin(async { Err(Error::internal("@upload needs a data source that stores files")) })
    }

    /// Validate input against `@rules`. The default accepts everything.
    fn validate(&self, rules: Vec<FieldRules>, input: Row) -> BoxFuture<'_, Result<()>> {
        let _ = (rules, input);
        Box::pin(async { Ok(()) })
    }

    /// Hash a value for `@hash`. The default fails, because there is no safe framework-independent default.
    fn hash(&self, value: String) -> BoxFuture<'_, Result<String>> {
        let _ = value;
        Box::pin(async { Err(Error::internal("@hash needs a data source that can hash values")) })
    }

    /// Record an attempt for `@throttle` and report whether it is within the limit. The default allows everything.
    fn throttle(&self, key: String, max_attempts: u32, decay: Duration) -> BoxFuture<'_, Result<bool>> {
        let _ = (key, max_attempts, decay);
        Box::pin(async { Ok(true) })
    }
}

/// The signed-in user: its serialized attributes for `@auth` and `@inject`, and the typed value for gates.
#[derive(Clone)]
pub struct AuthUser {
    attributes: Row,
    value: Arc<dyn Any + Send + Sync>,
}

impl AuthUser {
    /// Wrap a user.
    pub fn new<U: Any + Send + Sync>(attributes: Row, user: U) -> Self {
        Self {
            attributes,
            value: Arc::new(user),
        }
    }

    /// Wrap a serializable user, using its serialized form as the attributes.
    ///
    /// # Errors
    ///
    /// When the user does not serialize to a JSON object.
    pub fn from_serialize<U: serde::Serialize + Any + Send + Sync>(user: U) -> Result<Self> {
        match serde_json::to_value(&user).map_err(Error::internal)? {
            Json::Object(attributes) => Ok(Self::new(attributes, user)),
            _ => Err(Error::internal("the authenticated user must serialize to an object")),
        }
    }

    /// The serialized attributes.
    #[must_use]
    pub fn attributes(&self) -> &Row {
        &self.attributes
    }

    /// The typed user, when it is a `U`.
    #[must_use]
    pub fn downcast<U: Any + Send + Sync>(&self) -> Option<Arc<U>> {
        Arc::clone(&self.value).downcast::<U>().ok()
    }
}

impl fmt::Debug for AuthUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthUser").finish_non_exhaustive()
    }
}

/// Runs a background task, such as a batch of relation loads, in the application's context.
pub type Spawner = Arc<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>;

/// Per-request state that resolvers see.
#[derive(Clone)]
pub struct Context {
    pub(crate) source: Arc<dyn DataSource>,
    pub(crate) user: Option<AuthUser>,
    pub(crate) ip: Option<String>,
    pub(crate) spawner: Option<Spawner>,
    pub(crate) uploads: Vec<Arc<dyn Any + Send + Sync>>,
    pub(crate) subscription: Option<Arc<crate::subscriptions::Registration>>,
    pub(crate) publisher: Option<crate::GraphQL>,
}

impl Context {
    /// A context for a request.
    pub fn new(source: Arc<dyn DataSource>) -> Self {
        Self {
            source,
            user: None,
            ip: None,
            spawner: None,
            uploads: Vec::new(),
            subscription: None,
            publisher: None,
        }
    }

    /// Attach the files of a GraphQL multipart request. Variables refer to them with
    /// `{"__lighthouse_upload": index}`, which the `Upload` scalar accepts and `@upload` stores.
    #[must_use]
    pub fn with_uploads(mut self, uploads: Vec<Arc<dyn Any + Send + Sync>>) -> Self {
        self.uploads = uploads;
        self
    }

    /// An uploaded file by its index in the multipart request.
    #[must_use]
    pub fn upload(&self, index: usize) -> Option<&Arc<dyn Any + Send + Sync>> {
        self.uploads.get(index)
    }

    /// Set how batch loads run in the background; the default is `tokio::spawn`. Frameworks that keep state in
    /// task-local context pass their own spawner.
    #[must_use]
    pub fn with_spawner(mut self, spawner: Spawner) -> Self {
        self.spawner = Some(spawner);
        self
    }

    /// Set the signed-in user.
    #[must_use]
    pub fn with_user(mut self, user: Option<AuthUser>) -> Self {
        self.user = user;
        self
    }

    /// Set the client IP address, which `@throttle` keys on.
    #[must_use]
    pub fn with_ip(mut self, ip: impl Into<String>) -> Self {
        self.ip = Some(ip.into());
        self
    }

    /// The data source.
    #[must_use]
    pub fn source(&self) -> &Arc<dyn DataSource> {
        &self.source
    }

    /// The signed-in user.
    #[must_use]
    pub fn user(&self) -> Option<&AuthUser> {
        self.user.as_ref()
    }

    /// The client IP address.
    #[must_use]
    pub fn ip(&self) -> Option<&str> {
        self.ip.as_deref()
    }
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("user", &self.user.is_some())
            .field("ip", &self.ip)
            .finish_non_exhaustive()
    }
}
