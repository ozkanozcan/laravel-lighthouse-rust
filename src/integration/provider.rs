use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use ::laravel::auth::{Authenticatable, RequestGuard};
use ::laravel::config::{Config, Env};
use ::laravel::container::{Container, Registrar};
use ::laravel::db::{self, col};
use ::laravel::foundation::ServiceProvider;
use ::laravel::http::{Method, Request};
use ::laravel::model::Model;
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::Value as Json;

use super::config::LighthouseConfig;
use super::server::{LighthouseServer, UserResolver, graphql};
use super::source::{LaravelSource, ModelWrites, TableInfo};
use crate::datasource::AuthUser;
use crate::error::Error;
use crate::execution::GraphQL;
use crate::registry::{GateCheck, Lighthouse, SchemaSource};

/// Registers the `lighthouse` config section, the [`LighthouseServer`] singleton, the GraphQL route,
/// `lighthouse:print-schema` and `lighthouse:validate-schema`.
///
/// ```ignore
/// use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};
///
/// Application::configure().with_providers(|providers| {
///     providers.add(
///         LighthouseServiceProvider::new(Lighthouse::new().resolver("Greeting", greeting))
///             .auth::<User>()
///             .model::<Post>(),
///     );
/// })
/// ```
#[derive(Clone, Default)]
pub struct LighthouseServiceProvider {
    lighthouse: Lighthouse,
    user: Option<UserResolver>,
    tables: HashMap<String, TableInfo>,
}

impl std::fmt::Debug for LighthouseServiceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LighthouseServiceProvider")
            .field("lighthouse", &self.lighthouse)
            .field("auth", &self.user.is_some())
            .finish_non_exhaustive()
    }
}

fn to_auth_user<U: Serialize + Send + Sync + 'static>(user: Option<U>) -> ::laravel::Result<Option<AuthUser>> {
    user.map(AuthUser::from_serialize)
        .transpose()
        .map_err(|error| ::laravel::Error::msg(error.to_string()))
}

/// The session user, or a guest on a route without a session (the default `none` route group), the way
/// Lighthouse's `AttemptAuthentication` middleware never rejects a request itself.
fn resolve_user<U>(request: &mut Request) -> BoxFuture<'_, ::laravel::Result<Option<AuthUser>>>
where
    U: Authenticatable + Serialize,
{
    Box::pin(async move {
        match request.user::<U>().await {
            Ok(user) => to_auth_user(user),
            Err(_) if request.extension::<::laravel::session::Session>().is_none() => Ok(None),
            Err(error) => Err(error),
        }
    })
}

/// The user a request guard (such as API tokens) finds, without rejecting guests.
fn resolve_guard<G>(request: &mut Request) -> BoxFuture<'_, ::laravel::Result<Option<AuthUser>>>
where
    G: RequestGuard,
    G::User: Serialize,
{
    Box::pin(async move {
        if let Ok(Some(user)) = request.user::<G::User>().await {
            return to_auth_user(Some(user));
        }

        let guard = ::laravel::resolve::<G>().await?;
        to_auth_user(guard.user(request).await?)
    })
}

fn to_laravel(error: impl std::fmt::Display) -> ::laravel::Error {
    ::laravel::Error::msg(format!("lighthouse: {error}"))
}

impl LighthouseServiceProvider {
    /// A provider for this configuration. Without [`Lighthouse::schema_path`] or [`Lighthouse::schema_sdl`], the
    /// schema is read from `LIGHTHOUSE_SCHEMA_PATH`.
    #[must_use]
    pub fn new(lighthouse: Lighthouse) -> Self {
        Self {
            lighthouse,
            user: None,
            tables: HashMap::new(),
        }
    }

    /// Read the signed-in user as a `U` for `@auth`, `@guard`, `@can` and `@inject(context: "user...")`. The user's
    /// serialized form is what `@auth` returns; gates get the typed user through [`GateCheck::user`].
    #[must_use]
    pub fn auth<U: Authenticatable + Serialize>(mut self) -> Self {
        self.user = Some(resolve_user::<U>);
        self
    }

    /// Read the user through a request guard, such as an API token guard, for `@auth`, `@guard`, `@can` and
    /// `@inject`. Guests are not rejected; `@guard` does that per field.
    #[must_use]
    pub fn auth_via<G>(mut self) -> Self
    where
        G: RequestGuard,
        G::User: Serialize,
    {
        self.user = Some(resolve_guard::<G>);
        self
    }

    /// Register the model and opt its table into Laravel model writes for create, update,
    /// upsert and delete. The input deserializes the prepared column values and fills the
    /// model. Use a strict input type that accepts only the intended writable columns.
    ///
    /// All GraphQL types sharing the table use this registration. Requires the default
    /// connection and a model without soft deletes. Pivot and bulk relationship changes
    /// use the query builder.
    #[must_use]
    pub fn model_with_hooks<M, I>(mut self) -> Self
    where
        M: Model,
        I: serde::de::DeserializeOwned + ::laravel::model::Fill<M> + 'static,
    {
        self = self.model::<M>();
        self.tables.entry(M::META.table.to_owned()).or_default().writes = Some(ModelWrites::new::<M, I>());
        self
    }

    /// Map the GraphQL type named like the model struct to the model's table, key and timestamp columns.
    #[must_use]
    pub fn model<M: Model>(self) -> Self {
        let mut provider = self.model_as::<M>(M::META.name);
        if let Some(binding) = provider.lighthouse.model_bindings.last_mut() {
            binding.canonical = true;
        }
        provider
    }

    /// Map a GraphQL type (or a `@model(class: ...)` name) to the model's table, key and timestamp columns.
    #[must_use]
    pub fn model_as<M: Model>(mut self, type_name: &str) -> Self {
        self.lighthouse = self
            .lighthouse
            .model_table(type_name, M::META.table, M::META.key.name());
        self.tables.insert(
            M::META.table.to_owned(),
            TableInfo {
                writes: self.tables.get(M::META.table).and_then(|info| info.writes),
                created_at: M::META.created_at.map(|stamp| stamp.name.to_owned()),
                updated_at: M::META.updated_at.map(|stamp| stamp.name.to_owned()),
                deleted_at: M::META
                    .columns
                    .iter()
                    .find(|column| column.name == "deleted_at")
                    .map(|column| column.name.to_owned()),
            },
        );
        self.lighthouse.model_bindings.push(crate::registry::ModelBinding {
            type_id: std::any::TypeId::of::<M>(),
            name: type_name.to_owned(),
            table: M::META.table.to_owned(),
            key: M::META.key.name().to_owned(),
            columns: M::META.columns.iter().map(|column| column.name.to_owned()).collect(),
            deleted_at: self.tables.get(M::META.table).and_then(|info| info.deleted_at.clone()),
            canonical: false,
        });
        self.lighthouse = self.lighthouse.clone().morph_map(type_name, M::META.morph);
        self
    }

    /// Register a policy ability on a model, checked with the typed user and the typed model instance that `@can`
    /// finds (with `find`, `root`, `query` or `resolved`), or `None` when the check has no instance.
    ///
    /// ```ignore
    /// provider.policy::<User, Post>("update", |user, post| match (user, post) {
    ///     (Some(user), Some(post)) => user.id == post.user_id,
    ///     _ => false,
    /// })
    /// ```
    #[must_use]
    pub fn policy<U, M>(mut self, ability: &str, check: fn(Option<&U>, Option<&M>) -> bool) -> Self
    where
        U: Send + Sync + 'static,
        M: Model,
    {
        self.lighthouse = self
            .lighthouse
            .policy(M::META.name, ability, move |gate: GateCheck| async move {
                let user = gate.user::<U>();
                let model = match &gate.subject {
                    Some(row) => {
                        let key = M::META.key.name();
                        match row.get(key) {
                            Some(id) => load_model::<M>(key, id).await?,
                            None => None,
                        }
                    }
                    None => None,
                };

                Ok(check(user.as_deref(), model.as_ref()))
            });
        self
    }

    /// Register a gate on the typed user: `@can(ability: ...)` without a model instance check.
    #[must_use]
    pub fn gate<U, F, Fut>(mut self, ability: &str, check: F) -> Self
    where
        U: Send + Sync + 'static,
        F: Fn(Option<Arc<U>>, GateCheck) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::Result<bool>> + Send + 'static,
    {
        let check = Arc::new(check);
        self.lighthouse = self.lighthouse.gate(ability, move |gate: GateCheck| {
            let check = Arc::clone(&check);
            async move { check(gate.user::<U>(), gate).await }
        });
        self
    }

    /// Register `@search` for a model through the framework's search: pass the model's search function, such as
    /// `Post::search`.
    #[cfg(feature = "search")]
    #[must_use]
    pub fn searchable<M>(mut self, search: fn(String) -> ::laravel::search::Query<M>) -> Self
    where
        M: ::laravel::search::Searchable,
    {
        self.lighthouse = self.lighthouse.search(M::META.name, move |terms| async move {
            let keys = search(terms).keys().await.map_err(Error::internal)?;
            keys.into_iter()
                .map(|key| serde_json::to_value(key).map_err(Error::internal))
                .collect()
        });
        self
    }

    /// Change the engine configuration.
    #[must_use]
    pub fn configure(mut self, configure: impl FnOnce(Lighthouse) -> Lighthouse) -> Self {
        self.lighthouse = configure(self.lighthouse);
        self
    }

    fn build(&self, config: &Config) -> ::laravel::Result<LighthouseServer> {
        let section = config.section::<LighthouseConfig>();
        let app = &config.app;
        let mut lighthouse = self
            .lighthouse
            .clone()
            .settings(section.settings(app.debug, app.env.as_str()));

        if lighthouse.source.is_none() {
            lighthouse.source = Some(SchemaSource::Path(app.base_path.join(&section.schema_path)));
        }

        for binding in &mut lighthouse.model_bindings {
            binding.canonical &= self
                .tables
                .get(&binding.table)
                .is_some_and(|info| info.deleted_at == binding.deleted_at);
        }
        let graphql = GraphQL::build(lighthouse).map_err(to_laravel)?;
        for (table, info) in &self.tables {
            if info
                .writes
                .is_some_and(|writes| !writes.default_connection || info.deleted_at.is_some())
            {
                return Err(::laravel::Error::msg(format!(
                    "Model hooks on {table} require the default connection and a model without soft deletes"
                )));
            }
        }
        let source = LaravelSource::new(self.tables.clone(), section.transactional_mutations);

        Ok(LighthouseServer::new(graphql, source, self.user))
    }
}

async fn load_model<M: Model>(key: &str, id: &Json) -> crate::Result<Option<M>> {
    let query = db::table(M::META.table);
    let query = match id {
        Json::Number(number) if number.as_i64().is_some() => {
            query.filter(col(key).eq(number.as_i64().unwrap_or_default()))
        }
        Json::String(text) => query.filter(col(key).eq(text.as_str())),
        other => query.filter(col(key).eq(other.to_string())),
    };

    query.first::<M>().await.map_err(Error::internal)
}

impl ServiceProvider for LighthouseServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let provider = Arc::new(self.clone());
        app.singleton(move |app| {
            let provider = Arc::clone(&provider);
            async move { provider.build(app.config()) }
        });

        let section = app.config().section::<LighthouseConfig>().clone();
        if section.route_enabled {
            let uri = section.route_uri.clone();
            let routes = move |route: &mut ::laravel::routing::Router| {
                route.on(&[Method::GET, Method::POST], &uri, graphql);
            };

            match section.route_group.as_str() {
                "web" => {
                    app.routing().web(routes);
                }
                "api" => {
                    app.routing().api(routes);
                }
                _ => {
                    app.routing().routes(routes);
                }
            }
        }

        app.discover(env!("CARGO_CRATE_NAME"));
    }

    async fn boot(&self, app: &Container) -> ::laravel::Result<()> {
        if app.config().section::<LighthouseConfig>().validate_on_boot {
            app.resolve::<LighthouseServer>().await?;
        }

        Ok(())
    }
}
