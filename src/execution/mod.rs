//! Building the executable schema and running requests.

mod analysis;
mod args;
mod cache;
mod collection;
mod conditions;
mod eager;
mod empty;
#[cfg(feature = "laravel")]
pub(crate) mod enhancement;
mod expansion;
mod input;
mod loader;
mod merging;
mod nested;
mod nulls;
mod omitted;
mod plan;
mod prepared;
mod resolve;
mod uploads;
mod value;
mod variable_positions;

use std::sync::Arc;

use crate::engine::dataloader::DataLoader;
use crate::engine::dynamic::{
    Enum, EnumItem, Field, FieldFuture, FieldValue, InputObject, InputValue, Interface, InterfaceField, Object, Scalar,
    Schema, Union,
};
use crate::engine::{QueryPathNode, SDLExportOptions};

use self::empty::{Completion, Finder};
use self::loader::BatchLoader;
use self::plan::{FieldPlan, Resolver, plan_field};
pub use self::prepared::PreparedRequest;
use self::resolve::{Call, Shared, run};
pub use self::value::Record;
use self::value::{Enums, date_scalar, to_field_value, to_json, valid_date_input};
use crate::datasource::{Context, Row};
use crate::error::{Error, SchemaError};
use crate::registry::{Lighthouse, ResolverField, SchemaSource};
use crate::request::{Request, Response, ResponseError};
use crate::schema::{Document, HasDirectives, InputValueDef, Kind, TypeDef, directives, load_schema_file, manipulate};

/// An executable GraphQL schema built from SDL and a [`Lighthouse`] configuration; the counterpart of
/// `Nuwave\Lighthouse\GraphQL`.
#[derive(Clone)]
pub struct GraphQL {
    schema: Schema,
    shared: Arc<Shared>,
    tracks_missing_variables: bool,
}

/// Only the selected operation needs an execution plan. Other operations can still have conflicts.
#[derive(Default)]
struct Preparation {
    collect: bool,
    scoped_variables: bool,
    check_only: Vec<Option<crate::engine::Name>>,
    errors: Vec<crate::engine::ServerError>,
    /// Reported only for a valid document. Variables are coerced after validation.
    variable_errors: Vec<crate::engine::ServerError>,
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
        value = value.default_value(crate::engine::value(default.clone()));
    }
    if let Some(reason) = deprecation(def) {
        value = value.deprecation(reason.as_deref());
    }

    value
}

fn row_from_parent<'a>(parent: &'a FieldValue<'_>) -> Option<&'a Row> {
    parent.downcast_ref::<Record>().map(|record| &record.0)
}

fn row_from_args(args: &crate::engine::dynamic::ObjectAccessor<'_>) -> Row {
    args.as_index_map()
        .iter()
        .map(|(name, value)| (name.to_string(), to_json(value.clone())))
        .collect()
}

// async-graphql resolves omitted nullable variables to null, suppressing argument defaults.
// Returns the fields inside @spread arguments whose defaults still have to be merged.
fn omit_undefined<'a>(
    ctx: &crate::engine::Context<'_>,
    args: &mut Row,
    plan: &'a FieldPlan,
    shared: &'a Shared,
) -> omitted::SpreadFields<'a> {
    use std::collections::HashSet;

    use crate::engine::Name;
    use crate::engine::QueryValue as Value;
    use serde_json::Value as Json;

    fn supplied(literal: Option<&Value>, value: &mut Json, missing: &HashSet<Name>) -> bool {
        match (literal, value) {
            (Some(Value::Variable(name)), Json::Null) => return !missing.contains(name),
            (Some(Value::Object(fields)), Json::Object(row)) => {
                row.retain(|name, value| supplied(fields.get(name.as_str()), value, missing));
            }
            (Some(Value::List(items)), Json::Array(values)) => {
                // Only omit fields within list items. Never remove an item.
                for (item, value) in items.iter().zip(values) {
                    supplied(Some(item), value, missing);
                }
            }
            _ => {}
        }
        true
    }

    // Only a direct argument on a model read may opt into deleted rows by default.
    // A nested @spread or a write must not acquire that override.
    fn restore_scope_default(def: &InputValueDef, direct_model_read: bool) -> bool {
        args::is_comparison_or_spread(def)
            || (direct_model_read && def.has_directive("trashed") && !def.has_directive("withoutGlobalScopes"))
    }

    fn restore_filter(
        document: &Document,
        def: &InputValueDef,
        literal: &Value,
        row: &mut Row,
        missing: &HashSet<Name>,
        direct_model_read: bool,
    ) {
        let can_restore = !args::overrides_scopes(def) || restore_scope_default(def, direct_model_read);
        // supplied() also removes missing fields inside objects and lists. A default
        // on the argument alone must not change the contents of a supplied input.
        let tracked = if direct_model_read && can_restore && matches!(literal, Value::Variable(_)) {
            args::tracks_omission(def)
        } else {
            args::tracks_nested_omission(def)
        };
        if !tracked {
            return;
        }
        let Some(value) = row.get_mut(&def.name) else { return };
        let spread = def.has_directive("spread");
        if spread
            && let Value::Object(input) = literal
            && let Json::Object(values) = value
            && let Some(fields) = args::input_fields(document, &def.ty)
        {
            for field in fields {
                if let Some(raw) = input.get(field.name.as_str()) {
                    if let Value::Variable(name) = raw
                        && missing.contains(name)
                    {
                        // Apply the field default with the other spread defaults.
                        values.remove(&field.name);
                    } else {
                        restore_filter(document, field, raw, values, missing, false);
                    }
                }
            }
        } else if (!spread || direct_model_read) && !supplied(Some(literal), value, missing) {
            if let Some(default) = &def.default
                && can_restore
            {
                *value = default.to_json();
            } else {
                row.remove(&def.name);
            }
        }
    }

    fn keep_sent<'v>(
        document: &Document,
        defs: &[InputValueDef],
        row: &mut Row,
        literal: &dyn Fn(&str) -> Option<&'v Value>,
        missing: &HashSet<Name>,
    ) {
        row.retain(|name, value| {
            let Some(raw) = literal(name) else { return false };
            let def = defs.iter().find(|def| &def.name == name);
            match (raw, value) {
                // An omitted key stays null, so that no later argument takes its place.
                (Value::Variable(name), value) if missing.contains(name) => {
                    value.is_null() && def.is_some_and(args::is_plain_value)
                }
                (Value::Object(input), Json::Object(row)) if def.is_some_and(|def| def.has_directive("spread")) => {
                    let fields = def.and_then(|def| args::input_fields(document, &def.ty));
                    let literal = |name: &str| input.get(name);
                    keep_sent(document, fields.unwrap_or_default(), row, &literal, missing);
                    true
                }
                (raw, value) => supplied(Some(raw), value, missing),
            }
        });
    }

    let document = &shared.document;
    let missing = ctx.data_opt::<analysis::MissingVariables>();
    // Only the raw field still identifies which nulls came from omitted variables.
    let argument = |name: &str| ctx.item.node.get_argument(name).map(|arg| &arg.node);

    if plan.is_delete_or_restore() && !plan.has_where_key {
        // Keep only what the client sent. The resolver adds every default back separately.
        let none = HashSet::new();
        let missing = missing.map_or(&none, |missing| &missing.0);
        keep_sent(document, &plan.field.args, args, &argument, missing);
        return omitted::SpreadFields::new();
    }
    if matches!(plan.resolver, Resolver::ForceDelete) {
        // Restore omitted arguments through filter coercion. Even an object
        // default supplied by the engine must pass the nested-write guard.
        for def in &plan.field.args {
            if !args::force_delete_default(document, def) {
                continue;
            }
            let absent = match (argument(&def.name), missing, args.get_mut(&def.name)) {
                (None, _, _) => true,
                (raw, Some(missing), Some(value)) => !supplied(raw, value, &missing.0),
                _ => false,
            };
            if absent {
                args.remove(&def.name);
            }
        }
    }

    if plan.resolver.passes_args() {
        let none = HashSet::new();
        let missing = missing.map_or(&none, |missing| &missing.0);
        return omitted::apply(shared, plan, args, &argument, missing);
    }

    let Some(missing) = missing else {
        return omitted::SpreadFields::new();
    };

    let model_read = !plan.is_mutation();
    if plan.has_where_key {
        // Key filters apply defaults recursively in coerce_filters.
        args.retain(|name, value| supplied(argument(name), value, &missing.0));
        // It skips scope-overriding arguments, so restore eligible field defaults here.
        for def in &plan.field.args {
            if args::overrides_scopes(def)
                && restore_scope_default(def, model_read)
                && argument(&def.name).is_some()
                && !args.contains_key(&def.name)
                && let Some(default) = &def.default
            {
                args.insert(def.name.clone(), default.to_json());
            }
        }
        return omitted::SpreadFields::new();
    }

    for def in &plan.field.args {
        let Some(raw) = argument(&def.name) else { continue };
        if plan.tracks_missing_variables || def.has_directive("spread") {
            restore_filter(document, def, raw, args, &missing.0, model_read);
        }
    }
    omitted::SpreadFields::new()
}

/// The arguments the client did not send: left out of the query, or given an omitted variable. Their values are
/// defaults, which matter only when @spread merges them with other arguments.
fn unsent_args<'a>(ctx: &crate::engine::Context<'_>, plan: &'a FieldPlan) -> Vec<&'a InputValueDef> {
    if !plan.field.args.iter().any(|def| def.has_directive("spread")) {
        return Vec::new();
    }
    let missing = ctx.data_opt::<analysis::MissingVariables>();
    plan.field
        .args
        .iter()
        .filter(|def| match ctx.item.node.get_argument(&def.name).map(|arg| &arg.node) {
            None => true,
            Some(crate::engine::QueryValue::Variable(name)) => missing.is_some_and(|missing| missing.0.contains(name)),
            Some(_) => false,
        })
        .collect()
}

fn graphql_error(shared: &Shared, error: Error, path: Option<QueryPathNode<'_>>) -> crate::engine::Error {
    let error = match error {
        Error::Validation { field, messages } if field.is_empty() => Error::Validation {
            field: path.map(|node| node.to_string()).unwrap_or_default(),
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
    let needs_finder = shared.document.is_composite(field_def.ty.base()) || field_def.ty.is_list();
    let simple_leaf = plan.simple && !needs_finder;
    let has_codec_args = input::needed(&shared.document, &shared.lighthouse, &field_def.args);
    let needs_selection = !plan.middleware.is_empty()
        || matches!(
            plan.resolver,
            Resolver::Custom(_) | Resolver::CustomPaginate(..) | Resolver::Node
        );
    let plan = Arc::new(plan);
    let resolver_shared = Arc::clone(shared);

    let mut field = Field::new(field_def.name.clone(), field_def.ty.to_dynamic(), move |ctx| {
        // A stored leaf needs no async work. Return it before boxing the full resolver.
        if simple_leaf
            && let Resolver::Attribute(attribute) = &plan.resolver
            && ctx.data_opt::<Context>().is_some()
        {
            let json = resolve::attribute_value(row_from_parent(ctx.parent_value), attribute);
            return match to_field_value(&resolver_shared, &plan.field.ty, json, Some(&plan.model.name), None) {
                Ok(value) => FieldFuture::Value(value),
                Err(error) => {
                    let error = graphql_error(&resolver_shared, error, ctx.path_node);
                    FieldFuture::Future(Box::pin(std::future::ready(Err(error))))
                }
            };
        }

        let plan = Arc::clone(&plan);
        let shared = Arc::clone(&resolver_shared);

        FieldFuture::new(async move {
            let context = ctx
                .data::<Context>()
                .map_err(|_| crate::engine::Error::new("Internal server error"))?;
            let result = {
                let loader = ctx.data::<DataLoader<BatchLoader>>().ok();
                let root = row_from_parent(ctx.parent_value);
                let mut args = row_from_args(&ctx.args);
                let unsent_fields = if plan.tracks_missing_variables || plan.coerce_spread {
                    omit_undefined(ctx.ctx, &mut args, &plan, &shared)
                } else {
                    omitted::SpreadFields::new()
                };
                let sent = has_codec_args.then(|| {
                    crate::engine::schema_value(crate::engine::Value::Object(ctx.args.as_index_map().clone()))
                });
                let field = needs_selection.then(|| ResolverField {
                    selection: collection::selection(&shared.document, &plan.parent, ctx.ctx),
                    path: ctx
                        .path_node
                        .as_ref()
                        .filter(|_| context.resolver_paths)
                        .map(crate::engine::resolver_path),
                });
                let call = Call {
                    context,
                    field: field.as_ref(),
                    loader,
                    root,
                    args,
                    sent,
                    unsent: unsent_args(ctx.ctx, &plan),
                    unsent_fields,
                };
                run(&shared, &plan, call).await
            };
            let result = result.and_then(|json| {
                let finder = needs_finder.then(|| Finder::new(&shared.document, ctx.ctx)).flatten();
                to_field_value(&shared, &plan.field.ty, json, Some(&plan.model.name), finder.as_ref())
            });

            // `NullPropagation` adds the path and decides which position becomes null.
            result.map_err(|error| graphql_error(&shared, error, ctx.path_node))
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

        let mut document = if lighthouse.directives.is_empty() {
            Document::parse(&sdl)?
        } else {
            Document::parse_for_extensions(&sdl)?
        };
        if !lighthouse.before_transform_hooks.is_empty() {
            directives::validate_reserved_source(&document)?;
            for hook in &lighthouse.before_transform_hooks {
                hook(crate::lifecycle::ManipulateAST {
                    document: &mut document,
                })?;
            }
        }
        crate::schema::extensions::prepare(&mut document, &mut lighthouse)?;
        if lighthouse.ast_hooks.is_empty() {
            directives::validate_admission(&document)?;
            check_type_hooks(&document, &lighthouse)?;
        } else {
            directives::validate_reserved_source(&document)?;
        }
        let generated = manipulate::transform(&mut document, &lighthouse.settings)?;
        crate::schema::operators::prepare(&mut document, &mut lighthouse)?;
        for hook in &lighthouse.ast_hooks {
            hook(crate::lifecycle::ManipulateAST {
                document: &mut document,
            })?;
            // Hooks may replace the entire document; registration identity belongs to the configured registry.
            document.registered_directives = lighthouse.directive_map.keys().cloned().collect();
        }
        manipulate::check_references(&document)?;
        if !lighthouse.ast_hooks.is_empty() {
            directives::validate_manipulated(&document, &generated)?;
        }
        crate::schema::extensions::validate(&document, &lighthouse)?;
        directives::validate_constants(&document)?;
        directives::validate_discarded_constants(&document, &generated.discarded_fields)?;
        check_type_hooks(&document, &lighthouse)?;
        crate::schema::operators::validate(&document, &lighthouse)?;
        lighthouse.validate_scalar_aliases(&document)?;

        if document.types.contains_key("Subscription") {
            return Err(SchemaError::definition(
                "Subscriptions are not supported by laravel-lighthouse yet.",
            ));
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

        #[cfg(feature = "laravel")]
        let enhancement = {
            for plan in &mut plans {
                plan.enhancement = enhancement::supported(&document, &lighthouse, plan);
                // A custom query can apply @eq through ResolveInfo::enhance_builder.
                plan.tracks_missing_variables |=
                    plan.enhancement && plan.field.args.iter().any(args::tracks_nested_omission);
            }
            Arc::new(enhancement::State::new(&document, &lighthouse))
        };
        let enums = Enums::from_document(&document);
        let shared = Arc::new(Shared {
            #[cfg(feature = "laravel")]
            enhancement,
            document,
            enums,
            lighthouse,
            relations,
        });

        let document = &shared.document;
        let mutation = document.types.contains_key("Mutation").then_some("Mutation");
        let mut builder = Schema::build("Query", mutation, None)
            .limit_recursive_depth(expansion::MAX_RECURSIVE_DEPTH)
            .extension(collection::RootOrderFactory)
            .extension(nulls::NullPropagationFactory(Arc::clone(&shared)));
        let tracks_missing_variables = plans.iter().any(|plan| {
            // `unsent_args` needs the omitted variables of every field with a spread argument.
            let spread = plan.field.args.iter().any(|def| def.has_directive("spread"));
            plan.tracks_missing_variables || plan.coerce_spread || spread
        });
        let mut plans = plans.into_iter().peekable();

        for ty in document.types.values() {
            builder = match &ty.kind {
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
            tracks_missing_variables,
        })
    }

    /// Check a request without running execution hooks or resolving fields.
    ///
    /// [`Self::execute`] already validates its input. Use this method when you need the result separately,
    /// for example to report errors before rewriting the document. Custom scalar validators and complexity
    /// functions can run. Authorization and `@rules` run only during execution.
    ///
    /// # Errors
    ///
    /// Returns the request errors with their original source locations when available. Checks include
    /// field conflicts across fragments and the configured depth and complexity limits.
    pub async fn validate_request(&self, request: impl Into<Request>) -> Result<(), Vec<ResponseError>> {
        self.prepare_request(crate::engine::request(request.into()))
            .await
            .map(drop)
    }

    /// Run a request with a per-request [`Context`].
    pub async fn execute(&self, request: impl Into<Request>, context: Context) -> Response {
        let request = request.into();
        let lifecycle = &self.shared.lighthouse.lifecycle;
        if lifecycle.is_empty() {
            let operation = crate::engine::request(request);
            return crate::engine::response(self.execute_operation(operation, context).await);
        }

        let operation = crate::engine::request(request.clone());
        self.execute_with_hooks(request, operation, context).await
    }

    async fn execute_with_hooks(
        &self,
        request: Request,
        mut operation: crate::engine::Request,
        context: Context,
    ) -> Response {
        let lifecycle = &self.shared.lighthouse.lifecycle;
        if !prepared::is_prepared(&operation)
            && let Err(error) = operation.parsed_query()
        {
            return Response::from_errors(vec![crate::engine::response_error(error)]);
        }
        let mut hooks = crate::lifecycle::OperationHooks::new(lifecycle);
        let started = hooks
            .start(crate::lifecycle::StartExecution {
                document: &self.shared.document,
                request: &request,
                context: &context,
            })
            .await;
        let response = if started.is_ok() {
            crate::engine::response(self.execute_operation(operation, context.clone()).await)
        } else {
            Response::default()
        };
        hooks
            .finish(response, &context, self.shared.lighthouse.settings.debug, started)
            .await
    }

    async fn execute_operation(
        &self,
        mut request: crate::engine::Request,
        context: Context,
    ) -> crate::engine::Response {
        if !prepared::is_prepared(&request) {
            let preparation = match self.preflight(&mut request) {
                Ok(preparation) => preparation,
                Err(errors) => return crate::engine::Response::from_errors(errors),
            };
            if preparation.collect
                || preparation.scoped_variables
                || !preparation.check_only.is_empty()
                || !preparation.errors.is_empty()
                || !preparation.variable_errors.is_empty()
            {
                request = match Box::pin(self.prepare_operation(request, preparation)).await {
                    Ok(prepared) => prepared,
                    Err(errors) => return crate::engine::Response::from_errors(errors),
                };
            }
        }
        self.run_request(request, context).await
    }

    /// Check the original document before any fields are combined or skipped.
    fn preflight(&self, request: &mut crate::engine::Request) -> Result<Preparation, Vec<crate::engine::ServerError>> {
        let name = request.operation_name.clone();
        let mut variables = std::mem::take(&mut request.variables);
        let document = request.parsed_query().map_err(|error| vec![error])?;
        expansion::check(document).map_err(|error| vec![*error])?;
        let Some(operation) = analysis::operation(document, name.as_deref()) else {
            // Let the engine report unknown or ambiguous operation names.
            request.variables = variables;
            return Ok(Preparation::default());
        };
        if let Some(max) = self.shared.lighthouse.settings.max_query_complexity {
            let complexity = analysis::complexity(&self.shared, operation, &document.fragments, &variables);
            if complexity > max {
                return Err(vec![crate::engine::ServerError::new(
                    format!("Max query complexity should be {max} but got {complexity}."),
                    None,
                )]);
            }
        }
        // Include Boolean defaults in the values, but keep declaration errors ahead of value errors.
        let missing = analysis::prepare_variables(operation, &mut variables, self.tracks_missing_variables);
        let (invalid, scoped_variables) = variable_positions::check(
            self.schema.registry(),
            document,
            name.as_deref(),
            missing.is_ok().then_some(&variables),
        );
        let mut preparation = Preparation {
            scoped_variables,
            ..Preparation::default()
        };
        for (key, definition) in document.operations.iter() {
            if !collection::needed(&self.shared.document, &definition.node, &document.fragments) {
                continue;
            }
            let selected = name.is_none() || name.as_deref() == key.map(|key| key.as_str());
            if selected && invalid.is_empty() {
                preparation.collect = true;
            } else {
                preparation.check_only.push(key.cloned());
            }
        }
        if !invalid.is_empty() {
            // Still run the engine's document rules, without substituting values into invalid positions.
            preparation.errors = variable_positions::locate(invalid, &request.query);
            return Ok(preparation);
        }
        let missing = match missing {
            Ok(missing) => missing,
            Err(errors) => {
                // The engine must not see the values. It would report a null in its own words.
                preparation.variable_errors = errors;
                return Ok(preparation);
            }
        };
        request.variables = variables;
        if let Some(missing) = missing {
            request.data.insert(missing);
        }
        Ok(preparation)
    }

    async fn run_request(&self, mut request: crate::engine::Request, context: Context) -> crate::engine::Response {
        // A core caller may poll the request without a Tokio runtime. In that case even asking
        // a source to decline a batch would spawn a task before it can return Ok(None).
        if (context.can_spawn)() && (context.spawner.is_some() || tokio::runtime::Handle::try_current().is_ok()) {
            request = request.data(loader_for(&context));
        }
        let request = request
            .data(context)
            .data(Completion::default())
            .data(collection::Selections::default());
        self.schema.execute(request).await
    }

    /// The `Cache-Control` header value for a request, from the `@cacheControl` directives of the fields it selects:
    /// `max-age=N, public` or `no-cache, private` and so on, as Lighthouse sends it.
    /// Returns `None` if parsing fails or the document exceeds the recursion or fragment expansion limit.
    #[must_use]
    pub fn cache_control(&self, query: &str, operation_name: Option<&str>) -> Option<String> {
        let document = crate::engine::parser::parse_query(query).ok()?;
        expansion::check(&document).ok()?;
        // An empty name selects the only operation, as it does when the request runs.
        let operation_name = operation_name.filter(|name| !name.is_empty());
        Some(analysis::cache_control(&self.shared, &document, operation_name))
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
            if matches!(ty.kind, Kind::Object { .. }) && !matches!(ty.name.as_str(), "Query" | "Mutation") {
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
        self.execute(request, context)
            .await
            .into_json()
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
    let source = BatchLoader::new(context);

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

    if shared.lighthouse.codec_for(&shared.document, &ty.name).is_some() {
        // The codec checks each direction itself. A validator here would see input and output alike.
        return Ok(scalar);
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
            |value| matches!(value, crate::engine::Value::Object(map) if map.contains_key(uploads::UPLOAD_KEY)),
        ));
    }
    if ty.name == "Mixed" && !shared.lighthouse.scalars.contains_key("Mixed") {
        return Ok(scalar);
    }

    if let Some(class) = ty.directive("scalar").and_then(|directive| directive.string("class")) {
        let validate = shared
            .lighthouse
            .scalars
            .get(class)
            .or_else(|| {
                shared
                    .lighthouse
                    .scalars
                    .get(class.rsplit(['\\', '/', ':']).next().unwrap_or(class))
            })
            .cloned()
            .ok_or_else(|| SchemaError::definition(format!("No scalar [{class}] is registered for [{}].", ty.name)))?;
        return Ok(scalar.validator(move |value| validate(&to_json(value.clone()))));
    }

    if let Some(validate) = shared.lighthouse.scalars.get(&ty.name).cloned() {
        return Ok(scalar.validator(move |value| validate(&to_json(value.clone()))));
    }

    Ok(scalar)
}
