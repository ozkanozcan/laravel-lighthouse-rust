use ::laravel::config::Section;

use crate::registry::Settings;

/// The `lighthouse` configuration section (`config/lighthouse.php` in PHP), read from the environment.
///
/// Override single fields in `src/app.rs` with `config.section_mut::<LighthouseConfig>().route_uri = "/api".into()`.
#[derive(Debug, Clone, Section)]
pub struct LighthouseConfig {
    /// The URI the GraphQL endpoint is served at, for `GET` and `POST`.
    #[env("LIGHTHOUSE_ROUTE_URI", default = "/graphql")]
    pub route_uri: String,
    /// Register the route. Turn it off to mount [`graphql`](crate::graphql) yourself with your own middleware.
    #[env("LIGHTHOUSE_ROUTE_ENABLED", default = true)]
    pub route_enabled: bool,
    /// The middleware group of the route: `none` (no session and no CSRF check, the default), `api` (adds the
    /// `/api` prefix) or `web` (session authentication; the CSRF check applies to `POST`).
    #[env("LIGHTHOUSE_ROUTE_GROUP", default = "none")]
    pub route_group: String,
    /// The schema file, relative to the application's base path. `#import` lines are resolved relative to it.
    #[env("LIGHTHOUSE_SCHEMA_PATH", default = "graphql/schema.graphql")]
    pub schema_path: String,
    /// Reject introspection queries.
    #[env("LIGHTHOUSE_SECURITY_DISABLE_INTROSPECTION", default = false)]
    pub disable_introspection: bool,
    /// The maximum query complexity; unset or `0` means unlimited.
    #[env("LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY", default = 0)]
    pub max_query_complexity: usize,
    /// The maximum query depth; unset or `0` means unlimited.
    #[env("LIGHTHOUSE_SECURITY_MAX_QUERY_DEPTH", default = 0)]
    pub max_query_depth: usize,
    /// The page size when a client does not send `first`; `0` means clients must send it.
    #[env("LIGHTHOUSE_PAGINATION_DEFAULT_COUNT", default = 0)]
    pub pagination_default_count: u64,
    /// The largest page clients may request; `0` means unlimited.
    #[env("LIGHTHOUSE_PAGINATION_MAX_COUNT", default = 0)]
    pub pagination_max_count: u64,
    /// Show internal error messages in `extensions.debugMessage`. Defaults to `APP_DEBUG`.
    #[env("LIGHTHOUSE_DEBUG")]
    pub debug: Option<bool>,
    /// Run each mutation field in a database transaction.
    #[env("LIGHTHOUSE_TRANSACTIONAL_MUTATIONS", default = true)]
    pub transactional_mutations: bool,
    /// Trim every string argument.
    #[env("LIGHTHOUSE_TRIM_STRINGS", default = true)]
    pub trim_strings: bool,
    /// Turn empty string arguments into `null`.
    #[env("LIGHTHOUSE_CONVERT_EMPTY_STRINGS_TO_NULL", default = true)]
    pub convert_empty_strings_to_null: bool,
    /// Batch relation queries (the N+1 dataloader).
    #[env("LIGHTHOUSE_BATCHLOAD_RELATIONS", default = true)]
    pub batchload_relations: bool,
    /// Automatically cache parsed requests, including native HTTP GET/POST/batches.
    /// Uses bounded process-local memory unless a named typed store is registered.
    #[env("LIGHTHOUSE_QUERY_CACHE_ENABLED", default = true)]
    pub query_cache_enabled: bool,
    /// Reuse safe structural engine validation while rerunning request-dependent checks.
    #[env("LIGHTHOUSE_VALIDATION_CACHE_ENABLED", default = false)]
    pub validation_cache_enabled: bool,
    /// A registered process-local store, or the bounded built-in `memory` store.
    #[env("LIGHTHOUSE_DOCUMENT_CACHE_STORE", default = "memory")]
    pub document_cache_store: String,
    /// Maximum memory-store entries, shared by both document entry kinds.
    #[env("LIGHTHOUSE_DOCUMENT_CACHE_CAPACITY", default = 256)]
    pub document_cache_capacity: usize,
    /// Source-byte admission bound; larger documents execute uncached.
    #[env("LIGHTHOUSE_DOCUMENT_CACHE_MAX_BYTES", default = 65536)]
    pub document_cache_max_bytes: usize,
    /// Maximum retention in seconds; zero disables retention.
    #[env("LIGHTHOUSE_DOCUMENT_CACHE_TTL_SECONDS", default = 300)]
    pub document_cache_ttl_seconds: u64,
    /// Application invalidation namespace. Rebuild the compiled schema after changes.
    #[env("LIGHTHOUSE_DOCUMENT_CACHE_NAMESPACE", default = "")]
    pub document_cache_namespace: String,
    /// Native subscriber cache store. Empty selects the framework default store.
    #[env("LIGHTHOUSE_SUBSCRIPTION_STORE", default = "")]
    pub subscription_store: String,
    /// Private versioned subscriber ledger namespace; change on incompatible schema updates.
    #[env("LIGHTHOUSE_SUBSCRIPTION_NAMESPACE", default = "default")]
    pub subscription_namespace: String,
    /// Maximum live subscriptions per namespace (hard ceiling 256).
    #[env("LIGHTHOUSE_SUBSCRIPTION_CAPACITY", default = 256)]
    pub subscription_capacity: usize,
    /// Subscriber retention seconds, 1..86400.
    #[env("LIGHTHOUSE_SUBSCRIPTION_TTL_SECONDS", default = 300)]
    pub subscription_ttl_seconds: u64,
    /// Override the builder default queue policy. Explicit shouldQueue always wins.
    #[env("LIGHTHOUSE_SUBSCRIPTION_QUEUE_BROADCASTS")]
    pub subscription_queue_broadcasts: Option<bool>,
    /// Build and check the schema when the application boots, so an invalid schema stops the deploy.
    #[env("LIGHTHOUSE_VALIDATE_ON_BOOT", default = false)]
    pub validate_on_boot: bool,
}

impl LighthouseConfig {
    /// The engine settings for this section.
    #[must_use]
    pub fn settings(&self, app_debug: bool, environment: &str) -> Settings {
        let positive = |value: usize| (value > 0).then_some(value);
        let positive_u64 = |value: u64| (value > 0).then_some(value);

        Settings {
            disable_introspection: self.disable_introspection,
            max_query_complexity: positive(self.max_query_complexity),
            max_query_depth: positive(self.max_query_depth),
            pagination_default_count: positive_u64(self.pagination_default_count),
            pagination_max_count: positive_u64(self.pagination_max_count),
            debug: self.debug.unwrap_or(app_debug),
            trim_strings: self.trim_strings,
            convert_empty_strings_to_null: self.convert_empty_strings_to_null,
            batchload_relations: self.batchload_relations,
            environment: environment.to_owned(),
            document_cache: crate::DocumentCacheConfig {
                query_enabled: self.query_cache_enabled,
                validation_enabled: self.validation_cache_enabled,
                capacity: self.document_cache_capacity,
                max_document_bytes: self.document_cache_max_bytes,
                ttl_seconds: self.document_cache_ttl_seconds,
                store: self.document_cache_store.clone(),
                namespace: self.document_cache_namespace.clone(),
            },
        }
    }

    /// The full path clients call, including the `/api` prefix when the route is in the `api` group.
    #[must_use]
    pub fn endpoint(&self) -> String {
        if self.route_group == "api" {
            format!("/api{}", self.route_uri)
        } else {
            self.route_uri.clone()
        }
    }
}
