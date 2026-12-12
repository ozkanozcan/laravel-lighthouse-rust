//! Building the executable schema and running requests.

mod analysis;
mod args;
mod cache;
mod conditions;
pub(crate) mod document_cache;
mod eager;
mod input;
mod loader;
mod nested;
mod plan;
mod resolve;
mod subscriptions;
mod uploads;
mod value;

use std::sync::Arc;

use async_graphql::dataloader::DataLoader;
use async_graphql::dynamic::{
    Enum, EnumItem, Field, FieldFuture, FieldValue, InputObject, InputValue, Interface, InterfaceField, Object, Scalar,
    Schema, Union,
};
use async_graphql::{Request, Response, SDLExportOptions};

use self::loader::BatchLoader;
use self::plan::{FieldPlan, plan_field};
use self::resolve::{Call, Shared, run};
pub use self::value::Record;
use self::value::{Enums, date_scalar, to_field_value, to_json, valid_date_input};
use crate::datasource::Context;
use crate::error::{Error, SchemaError};
use crate::lifecycle::{ManipulateAST, OperationHooks, StartExecution};
use crate::registry::{Lighthouse, SchemaSource};
use crate::schema::{Document, HasDirectives, InputValueDef, Kind, TypeDef, directives, load_schema_file, manipulate};

/// An executable GraphQL schema built from SDL and a [`Lighthouse`] configuration; the counterpart of
/// `Nuwave\Lighthouse\GraphQL`.
#[derive(Clone)]
pub struct GraphQL {
    schema: Schema,
    shared: Arc<Shared>,
    documents: Arc<document_cache::DocumentCaches>,
}

impl std::fmt::Debug for GraphQL {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphQL").finish_non_exhaustive()
    }
}

fn deprecation(def: &impl HasDirectives) -> Option<Option<String>> {
    def.directive("deprecated")
        .map(|directive| directive.string("reason").map(str::to_owned))
}

fn input_value(def: &InputValueDef) -> InputValue {
    let mut value = InputValue::new(def.name.clone(), def.ty.to_dynamic());

    if let Some(description) = &def.description {
        value = value.description(description.clone());
    }
    if let Some(default) = &def.default {
        value = value.default_value(default.clone());
    }
    if let Some(reason) = deprecation(def) {
        value = value.deprecation(reason.as_deref());
    }

    value
}

fn graphql_error(shared: &Shared, error: Error, path: Option<String>) -> async_graphql::Error {
    let error = match error {
        Error::Validation { field, messages } if field.is_empty() => Error::Validation {
            field: path.unwrap_or_default(),
            messages,
        },
        other => other,
    };

    if let Error::Internal(message) = &error {
        tracing::error!(error = %message, "lighthouse: resolver failed");
    }

    error.to_graphql(shared.lighthouse.settings.debug)
}

fn object_field(shared: &Arc<Shared>, plan: FieldPlan) -> Field {
    let field_def = plan.field.clone();
    let plan = Arc::new(plan);
    let resolver_shared = Arc::clone(shared);

    let mut field = Field::new(field_def.name.clone(), field_def.ty.to_dynamic(), move |ctx| {
        let plan = Arc::clone(&plan);
        let shared = Arc::clone(&resolver_shared);

        FieldFuture::new(async move {
            let context = ctx
                .data::<Context>()
                .map_err(|_| async_graphql::Error::new("Internal server error"))?;
            let loader = ctx.data::<DataLoader<BatchLoader>>().ok();
            let root = ctx.parent_value.downcast_ref::<Record>().map(|record| &record.0);
            let call = Call {
                context,
                loader,
                root,
                args: match input::coerce(
                    &shared.document,
                    &shared.lighthouse,
                    &plan.field.args,
                    ctx.args.as_index_map(),
                ) {
                    Ok(args) => args,
                    Err(error) => return Err(graphql_error(&shared, error, None)),
                },
            };

            let path = ctx.path_node.map(|node| node.to_string_vec().join("."));

            let result = match run(&shared, &plan, call).await {
                Ok(json) => to_field_value(&shared, &plan.field.ty, json, Some(&plan.model.name)),
                Err(error) => Err(error),
            };

            match result {
                Ok(value) => Ok(value),
                // A nullable field becomes null with an error that names its path, as in Lighthouse.
                Err(error) if !plan.field.ty.is_non_null() => {
                    let error = graphql_error(&shared, error, path).into_server_error(ctx.item.pos);
                    ctx.add_error(ctx.set_error_path(error));
                    Ok(Some(FieldValue::NULL))
                }
                Err(error) => Err(graphql_error(&shared, error, path)),
            }
        })
    });

    if let Some(description) = &field_def.description {
        field = field.description(description.clone());
    }
    if let Some(reason) = deprecation(&field_def) {
        field = field.deprecation(reason.as_deref());
    }
    for arg in &field_def.args {
        field = field.argument(input_value(arg));
    }

    field
}

impl GraphQL {
    /// Load, check and build the schema.
    ///
    /// # Errors
    ///
    /// [`SchemaError`] when the schema cannot be read, does not parse, uses an unknown directive or references
    /// something that is not registered (a resolver, scope, gate or search).
    pub fn build(mut lighthouse: Lighthouse) -> Result<Self, SchemaError> {
        let sdl = match &lighthouse.source {
            Some(SchemaSource::Path(path)) => load_schema_file(path)?,
            Some(SchemaSource::Sdl(sdl)) => sdl.clone(),
            None => return Err(SchemaError::definition("No schema was configured.")),
        };

        let mut document = Document::parse(&sdl)?;
        crate::schema::extensions::prepare(&mut document, &mut lighthouse)?;
        if lighthouse.ast_hooks.is_empty() {
            directives::validate(&document)?;
            check_type_hooks(&document, &lighthouse)?;
        }
        if lighthouse.ast_hooks.is_empty() {
            manipulate::manipulate(&mut document, &lighthouse.settings)?;
        } else {
            manipulate::transform(&mut document, &lighthouse.settings)?;
        }
        for hook in &lighthouse.ast_hooks {
            hook(ManipulateAST {
                document: &mut document,
            })?;
        }
        if !lighthouse.ast_hooks.is_empty() {
            crate::schema::extensions::prepare(&mut document, &mut lighthouse)?;
            manipulate::check_references(&document)?;
            directives::validate(&document)?;
            check_type_hooks(&document, &lighthouse)?;
        }

        crate::schema::input_defaults::validate(&document)?;
        crate::subscriptions::schema::prepare(&document, &mut lighthouse)?;

        if (document.types.contains_key("Subscription") || !lighthouse.subscriptions.is_empty())
            && lighthouse.subscription_storage.is_none()
        {
            lighthouse.subscription_storage =
                Some(Arc::new(crate::subscriptions::MemorySubscriptionStorage::default()));
        }

        let mut plans = Vec::new();
        for ty in document.types.values() {
            if matches!(ty.kind, Kind::Object { .. }) {
                for field in ty.fields() {
                    plans.push(plan_field(&document, &lighthouse, ty, field)?);
                }
            }
        }

        let mut relations = std::collections::HashMap::new();
        for ty in document.types.values() {
            if matches!(ty.kind, Kind::Object { .. } | Kind::Interface { .. }) {
                for field in ty.fields() {
                    if let Some(relation) = plan::relation_of_field(&document, &lighthouse, ty, field) {
                        relations.insert((ty.name.clone(), field.name.clone()), relation?);
                    }
                }
            }
        }

        let enums = Enums::from_document(&document);
        let shared = Arc::new(Shared {
            document,
            enums,
            lighthouse,
            relations,
        });

        let document = &shared.document;
        let mutation = document.types.contains_key("Mutation").then_some("Mutation");
        let subscription = document.types.contains_key("Subscription").then_some("Subscription");
        let mut builder = Schema::build("Query", mutation, subscription);
        let mut plans = plans.into_iter().peekable();

        for ty in document.types.values() {
            builder = match &ty.kind {
                Kind::Object { .. } if ty.name == "Subscription" => {
                    let mut subscription = async_graphql::dynamic::Subscription::new(&ty.name);
                    while plans.peek().is_some_and(|plan| plan.parent == ty.name) {
                        if let Some(plan) = plans.next() {
                            subscription = subscription.field(subscriptions::field(&shared, plan));
                        }
                    }
                    builder.register(subscription)
                }
                Kind::Object { implements, .. } => {
                    let mut object = Object::new(ty.name.clone());
                    if let Some(description) = &ty.description {
                        object = object.description(description.clone());
                    }
                    for interface in implements {
                        object = object.implement(interface.clone());
                    }
                    while plans.peek().is_some_and(|plan| plan.parent == ty.name) {
                        if let Some(plan) = plans.next() {
                            object = object.field(object_field(&shared, plan));
                        }
                    }
                    builder.register(object)
                }
                Kind::Interface { implements, fields } => {
                    let mut interface = Interface::new(ty.name.clone());
                    if let Some(description) = &ty.description {
                        interface = interface.description(description.clone());
                    }
                    for parent in implements {
                        interface = interface.implement(parent.clone());
                    }
                    for field in fields {
                        let mut interface_field = InterfaceField::new(field.name.clone(), field.ty.to_dynamic());
                        if let Some(description) = &field.description {
                            interface_field = interface_field.description(description.clone());
                        }
                        for arg in &field.args {
                            interface_field = interface_field.argument(input_value(arg));
                        }
                        interface = interface.field(interface_field);
                    }
                    builder.register(interface)
                }
                Kind::Union { members } => {
                    let mut union = Union::new(ty.name.clone());
                    if let Some(description) = &ty.description {
                        union = union.description(description.clone());
                    }
                    for member in members {
                        union = union.possible_type(member.clone());
                    }
                    builder.register(union)
                }
                Kind::Enum { values } => {
                    let mut enumeration = Enum::new(ty.name.clone());
                    if let Some(description) = &ty.description {
                        enumeration = enumeration.description(description.clone());
                    }
                    for value in values {
                        let mut item = EnumItem::new(value.name.clone());
                        if let Some(description) = &value.description {
                            item = item.description(description.clone());
                        }
                        if let Some(reason) = deprecation(value) {
                            item = item.deprecation(reason.as_deref());
                        }
                        enumeration = enumeration.item(item);
                    }
                    builder.register(enumeration)
                }
                Kind::Input { fields } => {
                    let mut input = InputObject::new(ty.name.clone());
                    if let Some(description) = &ty.description {
                        input = input.description(description.clone());
                    }
                    for field in fields {
                        input = input.field(input_value(field));
                    }
                    builder.register(input)
                }
                Kind::Scalar => builder.register(scalar(&shared, ty)?),
            };
        }

        let config = shared.lighthouse.settings.document_cache.clone();
        let store = shared.lighthouse.document_stores.get(&config.store).cloned();
        if (config.query_enabled || config.validation_enabled) && config.store != "memory" && store.is_none() {
            return Err(SchemaError::definition(format!(
                "No document cache store [{}] is registered.",
                config.store
            )));
        }
        let documents = document_cache::DocumentCaches::new(config, store);
        if documents.validation_enabled() {
            builder = builder.extension(document_cache::CacheExtensionFactory(Arc::clone(&documents)));
        }
        let settings = &shared.lighthouse.settings;
        if let Some(depth) = settings.max_query_depth {
            builder = builder.limit_depth(depth);
        }
        if settings.disable_introspection {
            builder = builder.disable_introspection();
        }

        let schema = builder
            .finish()
            .map_err(|error| SchemaError::definition(format!("The schema is invalid: {error}")))?;

        Ok(Self {
            schema,
            shared,
            documents,
        })
    }

    /// Explicitly prepare a source-text request, then pass it to `execute`
    /// (with variables/operation name added as needed). Normal execution already
    /// uses the parsed cache automatically when enabled. This helper never
    /// replaces an existing Request's authoritative parsed document.
    /// Syntax errors are returned and not cached. Panics in injected code propagate.
    /// Concurrent cold misses may duplicate parse/validation work; no single-flight
    /// guarantee is made. Cancellation drops pending storage futures, not external
    /// writes that a store already completed. This API is not APQ or HTTP middleware.
    ///
    /// ```
    /// use laravel_lighthouse::{Context, DocumentCacheConfig, GraphQL, Lighthouse};
    /// use serde_json::json;
    /// async fn execute(context: Context) {
    ///     let graphql = GraphQL::build(Lighthouse::new()
    ///         .schema_sdl(r#"type Query { foo: Int! @field(resolver: "Foo") }"#)
    ///         .document_cache(DocumentCacheConfig {
    ///             query_enabled: true, validation_enabled: true, ..Default::default()
    ///         })
    ///         .resolver("Foo", |_| async { Ok(json!(42)) })).unwrap();
    ///     let request = graphql.cached_request("{ foo }").await.unwrap();
    ///     let response = graphql.execute(request, context).await;
    ///     assert!(response.errors.is_empty());
    /// }
    /// ```
    pub async fn cached_request(&self, source: &str) -> Result<Request, async_graphql::ServerError> {
        self.documents.request(source).await
    }

    /// Snapshot actual document work counters shared by this schema's clones.
    #[must_use]
    pub fn document_cache_stats(&self) -> document_cache::DocumentCacheStats {
        self.documents.stats()
    }

    /// Run a request with a per-request [`Context`]. Parsed source caching is
    /// automatic when enabled; an already-supplied parsed document is authoritative
    /// and bypasses query-cache I/O. Validation, limits and authorization stay live.
    pub async fn execute(&self, request: impl Into<Request>, context: Context) -> Response {
        self.execute_operation(request.into(), context, None).await
    }

    async fn execute_operation(
        &self,
        mut request: Request,
        context: Context,
        payload: Option<serde_json::Value>,
    ) -> Response {
        if let Err(error) = self.documents.prepare(&mut request).await {
            return Response::from_errors(vec![error]);
        }
        if !self.shared.lighthouse.lifecycle.is_empty()
            && let Err(error) = request.parsed_query()
        {
            return Response::from_errors(vec![error]);
        }
        let mut hooks = OperationHooks::new(&self.shared.lighthouse.lifecycle);
        let started = hooks
            .start(StartExecution {
                document: &self.shared.document,
                request: &request,
                context: &context,
            })
            .await;
        if started.is_err() {
            return hooks
                .finish(
                    Response::default(),
                    &context,
                    self.shared.lighthouse.settings.debug,
                    started,
                )
                .await;
        }

        let complexity_document = self.shared.lighthouse.settings.max_query_complexity.and_then(|max| {
            let document = request.parsed_query().cloned();
            match document {
                Ok(document) => Some((max, document)),
                // Without lifecycle hooks the engine still owns reporting parse failures below.
                // With hooks, the parsed-query gate above already returned any parse error.
                Err(_) => None,
            }
        });
        if let Some((max, document)) = complexity_document {
            let complexity = analysis::complexity(
                &self.shared,
                &document,
                request.operation_name.as_deref(),
                &request.variables,
            );
            if complexity > max {
                let response = Response::from_errors(vec![async_graphql::ServerError::new(
                    format!("Max query complexity should be {max} but got {complexity}."),
                    None,
                )]);
                return hooks
                    .finish(response, &context, self.shared.lighthouse.settings.debug, Ok(()))
                    .await;
            }
        }

        let mut context = context;
        // A caller may reuse resolver context while executing a different schema.
        // Registration state belongs only to this execution, never its caller.
        context.subscription = None;
        context.publisher = Some(self.clone());
        if self.shared.document.types.contains_key("Subscription") {
            let operation_name = request.operation_name.clone();
            let document = match request.parsed_query() {
                Ok(document) => document.clone(),
                Err(error) => return Response::from_errors(vec![error]),
            };
            context.subscription = Some(Arc::new(crate::subscriptions::Registration {
                ttl: self
                    .shared
                    .lighthouse
                    .subscription_ttl
                    .unwrap_or(std::time::Duration::from_secs(300)),
                payload,
                document,
                operation_name,
                variables: request.variables.clone(),
                pending: std::sync::Mutex::new(None),
                response_key: std::sync::Mutex::new(None),
            }));
        }
        let loader = loader_for(&context);
        let mut response = if context.subscription.is_some() {
            use futures_util::StreamExt;
            self.schema
                .execute_stream(request.data(context.clone()).data(loader))
                .next()
                .await
                .unwrap_or_default()
        } else {
            self.schema.execute(request.data(context.clone()).data(loader)).await
        };
        if let Some(registration) = &context.subscription
            && registration.pending.lock().expect("operation pending lock").is_some()
            && response.errors.is_empty()
            && let Some(key) = registration
                .response_key
                .lock()
                .expect("operation response key lock")
                .clone()
        {
            response.data = async_graphql::Value::Object(
                [(async_graphql::Name::new(key), async_graphql::Value::Null)]
                    .into_iter()
                    .collect(),
            );
        }
        let mut response = hooks
            .finish(response, &context, self.shared.lighthouse.settings.debug, Ok(()))
            .await;
        if let Err(error) = self.commit_registration(&context, &mut response).await {
            let error = graphql_error(&self.shared, error, None);
            let mut reported = async_graphql::ServerError::new(error.message, None);
            reported.extensions = error.extensions;
            response.errors.push(reported);
        }
        response
    }

    /// Publish a payload to the live subscribers of a registered field.
    /// Successful transport acceptance is not browser acknowledgment. Partial delivery
    /// may remain on error or cancellation; retries may duplicate accepted responses.
    pub async fn broadcast(
        &self,
        field: &str,
        payload: serde_json::Value,
        should_queue: Option<bool>,
        context: Context,
    ) -> crate::Result<crate::subscriptions::BroadcastOutcome> {
        crate::subscriptions::limits::deadline(self.publish_subscription(field, payload, should_queue, context)).await
    }

    /// The `Cache-Control` header value for a request, from the `@cacheControl` directives of the fields it selects:
    /// `max-age=N, public` or `no-cache, private` and so on, as Lighthouse sends it.
    #[must_use]
    pub fn cache_control(&self, query: &str, operation_name: Option<&str>) -> Option<String> {
        self.documents.record_parse();
        let document = async_graphql::parser::parse_query(query).ok()?;
        Some(analysis::cache_control(&self.shared, &document, operation_name))
    }

    #[cfg(feature = "laravel")]
    pub(crate) async fn cache_control_for_request(&self, request: &mut Request) -> Option<String> {
        if !self.uses_cache_control() || self.documents.prepare(request).await.is_err() {
            return None;
        }
        if !request.has_parsed_query() {
            self.documents.record_parse();
        }
        let operation = request.operation_name.clone();
        let document = request.parsed_query().ok()?;
        Some(analysis::cache_control(&self.shared, document, operation.as_deref()))
    }

    /// Whether any field of the schema uses `@cacheControl`.
    #[must_use]
    pub fn uses_cache_control(&self) -> bool {
        self.shared.document.types.values().any(|ty| {
            ty.has_directive("cacheControl") || ty.fields().iter().any(|field| field.has_directive("cacheControl"))
        })
    }

    /// The tables the schema reads and writes: model tables, pivot tables and intermediate tables.
    #[must_use]
    pub fn tables(&self) -> Vec<String> {
        let mut tables: Vec<String> = Vec::new();
        let lighthouse = &self.shared.lighthouse;
        for ty in self.shared.document.types.values() {
            if matches!(ty.kind, Kind::Object { .. })
                && !matches!(ty.name.as_str(), "Query" | "Mutation" | "Subscription")
            {
                tables.push(plan::model_for_type(&self.shared.document, lighthouse, &ty.name).table);
            }
        }
        for relation in self.shared.relations.values() {
            tables.push(relation.related.table.clone());
            if let Some(pivot) = &relation.pivot {
                tables.push(pivot.table.clone());
            }
        }
        tables.sort();
        tables.dedup();
        tables
    }

    /// Run a request and return the JSON response body.
    pub async fn execute_json(&self, request: impl Into<Request>, context: Context) -> serde_json::Value {
        let response = self.execute(request, context).await;
        serde_json::to_value(&response)
            .unwrap_or_else(|_| serde_json::json!({ "errors": [{ "message": "Internal server error" }] }))
    }

    /// The client schema as SDL, with the generated types and without server directives.
    #[must_use]
    pub fn sdl(&self) -> String {
        self.schema.sdl()
    }

    /// The client schema as SDL with fields, arguments and enum values sorted.
    #[must_use]
    pub fn sdl_sorted(&self) -> String {
        self.schema.sdl_with_options(
            SDLExportOptions::new()
                .sorted_fields()
                .sorted_arguments()
                .sorted_enum_items(),
        )
    }

    /// The schema document after manipulation.
    #[must_use]
    pub fn document(&self) -> &Document {
        &self.shared.document
    }

    /// The configuration the schema was built from.
    #[must_use]
    pub fn lighthouse(&self) -> &Lighthouse {
        &self.shared.lighthouse
    }
}

/// Check the hooks that type directives name: type resolvers and input validators.
fn check_type_hooks(document: &Document, lighthouse: &Lighthouse) -> Result<(), SchemaError> {
    for ty in document.types.values() {
        if let Some(name) = ty
            .directive("interface")
            .or_else(|| ty.directive("union"))
            .and_then(|directive| directive.string("resolveType"))
            && !lighthouse.type_resolvers.contains_key(name)
        {
            return Err(SchemaError::definition(format!(
                "No type resolver [{name}] is registered for [{}].",
                ty.name
            )));
        }

        if let Some(directive) = ty
            .directive("validator")
            .filter(|_| matches!(ty.kind, Kind::Input { .. }))
        {
            let name = directive
                .string("class")
                .map_or_else(|| format!("{}Validator", ty.name), str::to_owned);
            if !lighthouse.validators.contains_key(&name) {
                return Err(SchemaError::definition(format!(
                    "No validator [{name}] is registered for [{}].",
                    ty.name
                )));
            }
        }
    }

    Ok(())
}

/// A batch loader that spawns through the context's spawner.
pub(crate) fn loader_for(context: &Context) -> DataLoader<BatchLoader> {
    let source = BatchLoader {
        source: Arc::clone(context.source()),
    };

    match context.spawner.clone() {
        Some(spawner) => DataLoader::new(source, move |future| spawner(future)),
        None => DataLoader::new(source, tokio::spawn),
    }
}

fn scalar(shared: &Arc<Shared>, ty: &TypeDef) -> Result<Scalar, SchemaError> {
    let mut scalar = Scalar::new(ty.name.clone());
    if let Some(description) = &ty.description {
        scalar = scalar.description(description.clone());
    }

    if shared.lighthouse.scalar_aliases.contains_key(&ty.name)
        && shared.lighthouse.codec_for(&shared.document, &ty.name).is_none()
    {
        return Err(SchemaError::definition(format!(
            "No codec is registered for scalar alias [{}].",
            ty.name
        )));
    }
    if shared.lighthouse.codec_for(&shared.document, &ty.name).is_some() {
        // Conversion is fallible and may have effects: run it only at the actual
        // argument/output seam, not during repeated engine predicate checks.
        return Ok(scalar.input_validator(|_| true).output_validator(|_| true));
    }

    if let Some(kind) = date_scalar(&shared.document, &ty.name) {
        return Ok(scalar.validator(move |value| valid_date_input(kind, value)));
    }

    let class_name = ty
        .directive("scalar")
        .and_then(|directive| directive.string("class"))
        .map(|class| class.rsplit(['\\', '/', ':']).next().unwrap_or(class).to_owned());
    if ty.name == "Upload" || class_name.as_deref() == Some("Upload") {
        return Ok(scalar.validator(
            |value| matches!(value, async_graphql::Value::Object(map) if map.contains_key(uploads::UPLOAD_KEY)),
        ));
    }
    if ty.name == "Mixed" && !shared.lighthouse.scalars.contains_key("Mixed") {
        return Ok(scalar);
    }

    if let Some(class) = ty.directive("scalar").and_then(|directive| directive.string("class")) {
        let validate =
            shared.lighthouse.scalar_predicate(ty).cloned().ok_or_else(|| {
                SchemaError::definition(format!("No scalar [{class}] is registered for [{}].", ty.name))
            })?;
        return Ok(scalar.validator(move |value| validate(&to_json(value.clone()))));
    }

    if let Some(validate) = shared.lighthouse.scalar_predicate(ty).cloned() {
        return Ok(scalar.validator(move |value| validate(&to_json(value.clone()))));
    }

    Ok(scalar)
}
