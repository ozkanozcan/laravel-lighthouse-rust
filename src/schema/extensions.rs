//! Native executable directives and once-only field continuations.
//!
//! ```
//! use laravel_lighthouse::{DirectiveExtension, GraphQL, Lighthouse};
//! use serde_json::json;
//!
//! let graphql = GraphQL::build(Lighthouse::new()
//!     .schema_sdl("type Query { answer: Int @answer }")
//!     .directive(DirectiveExtension::resolver(
//!         "directive @answer on FIELD_DEFINITION", |_, _| async { Ok(json!(42)) },
//!     ))
//!     .field_middleware(|info, next| Box::pin(async move { next.run(info).await })))?;
//! # Ok::<(), laravel_lighthouse::SchemaError>(())
//! ```
//!
//! Native guards/throttling/input processing/pre-authorization precede callbacks.
//! Globals enter in registration order, then field wrappers in SDL order, unwinding in reverse.
//! Builtins, attributes and field-result cache hits remain downstream; native transactions retain ownership.
//! Definition metadata remains in `Document`, not the exported client SDL.

use super::{Directive, DirectiveDefinition, Document};
use crate::registry::ResolverFn;
use crate::{Lighthouse, ResolveInfo, Result, SchemaError};
use futures_util::future::BoxFuture;
use serde_json::Value as Json;
use std::future::Future;
use std::sync::Arc;

/// The remainder of field resolution. Ownership prevents calling it twice.
///
/// Arguments have already passed native processing and authorization and must remain unchanged.
/// Trusted callbacks may forward a different root or context and own any additional checks.
/// Errors/cancellation do not roll back completed input processing or callback/external effects.
///
/// ```compile_fail,E0382
/// use laravel_lighthouse::{Next, ResolveInfo};
/// fn cannot_continue_twice(info: ResolveInfo, next: Next<'_>) {
///     let first = next.run(info.clone());
///     let second = next.run(info);
///     drop((first, second));
/// }
/// ```
pub struct Next<'a> {
    run: Box<dyn FnOnce(ResolveInfo) -> BoxFuture<'a, Result<Json>> + Send + 'a>,
}

impl<'a> Next<'a> {
    pub(crate) fn new<F>(run: F) -> Self
    where
        F: FnOnce(ResolveInfo) -> BoxFuture<'a, Result<Json>> + Send + 'a,
    {
        Self { run: Box::new(run) }
    }

    /// Continue once, preserving the original processed arguments.
    ///
    /// If terminal `info.args` differs, resolution returns a client-safe error before native
    /// cache/resolver/query/transaction work. Root and context remain trusted forwardable inputs.
    /// This check does not undo input-stage or middleware effects already performed.
    pub fn run(self, info: ResolveInfo) -> BoxFuture<'a, Result<Json>> {
        (self.run)(info)
    }
}

pub(crate) type Middleware = Arc<dyn for<'a> Fn(ResolveInfo, Next<'a>) -> BoxFuture<'a, Result<Json>> + Send + Sync>;

/// A named executable directive with its SDL definition and native callback.
/// Schema construction reports invalid definitions or incompatible registrations.
#[derive(Clone)]
pub struct DirectiveExtension {
    pub(crate) definition: String,
    pub(crate) behavior: Behavior,
    pub(crate) override_builtin: bool,
}

pub(crate) type DirectiveMiddleware =
    Arc<dyn for<'a> Fn(Arc<Directive>, ResolveInfo, Next<'a>) -> BoxFuture<'a, Result<Json>> + Send + Sync>;

pub(crate) type DirectiveResolver =
    Arc<dyn Fn(Arc<Directive>, ResolveInfo) -> BoxFuture<'static, Result<Json>> + Send + Sync>;

/// Inputs to a custom argument builder for one native model query.
#[non_exhaustive]
pub struct ArgumentBuilderInfo<'a> {
    /// Annotation with directive defaults applied.
    pub directive: &'a Directive,
    /// Parent GraphQL type.
    pub parent: &'a str,
    /// Field being resolved.
    pub field: &'a str,
    /// Argument name as declared in the schema.
    pub argument: &'a str,
    /// Prepared argument value, before renaming or spreading.
    pub value: &'a Json,
    /// Final resolver arguments.
    pub args: &'a crate::Row,
    /// Request context for this query.
    pub context: &'a crate::Context,
}

pub(crate) type ArgumentBuilder = Arc<
    dyn for<'a> Fn(ArgumentBuilderInfo<'a>, &'a mut crate::query::QuerySpec) -> BoxFuture<'a, Result<()>> + Send + Sync,
>;

#[derive(Clone)]
pub(crate) enum Behavior {
    ArgumentBuilder(ArgumentBuilder),
    Metadata,
    Middleware(DirectiveMiddleware),
    Resolver(DirectiveResolver),
}

impl DirectiveExtension {
    /// Modify a native model read query for a supplied argument, including explicit null.
    ///
    /// Runs after registered builder methods, once per query construction (including
    /// query-based authorization). Returning an error aborts that query.
    pub fn argument_builder<F>(definition: impl Into<String>, builder: F) -> Self
    where
        F: for<'a> Fn(ArgumentBuilderInfo<'a>, &'a mut crate::query::QuerySpec) -> BoxFuture<'a, Result<()>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            definition: definition.into(),
            behavior: Behavior::ArgumentBuilder(Arc::new(builder)),
            override_builtin: false,
        }
    }

    /// Explicitly admit declarative-only type-system annotations, without a runtime callback.
    pub fn metadata(definition: impl Into<String>) -> Self {
        Self {
            definition: definition.into(),
            behavior: Behavior::Metadata,
            override_builtin: false,
        }
    }

    /// Explicitly replace only the builtin `@field` resolver. Other replacements fail at build.
    #[must_use]
    pub fn override_builtin(mut self) -> Self {
        self.override_builtin = true;
        self
    }

    /// Wrap annotated fields after native input processing and pre-authorization.
    ///
    /// The callback receives the annotation with defaults applied. It is shared across invocations:
    /// keep the `Arc` inside the returned future, or clone single arguments out of it.
    pub fn middleware<F>(definition: impl Into<String>, middleware: F) -> Self
    where
        F: for<'a> Fn(Arc<Directive>, ResolveInfo, Next<'a>) -> BoxFuture<'a, Result<Json>> + Send + Sync + 'static,
    {
        Self {
            definition: definition.into(),
            behavior: Behavior::Middleware(Arc::new(middleware)),
            override_builtin: false,
        }
    }

    pub(crate) fn bind(&self, directive: &Arc<Directive>) -> Option<Middleware> {
        match &self.behavior {
            Behavior::Middleware(middleware) => {
                let middleware = Arc::clone(middleware);
                let directive = Arc::clone(directive);
                Some(Arc::new(move |info, next| {
                    middleware(Arc::clone(&directive), info, next)
                }))
            }
            Behavior::Resolver(_) | Behavior::Metadata | Behavior::ArgumentBuilder(_) => None,
        }
    }
    /// Resolve annotated fields. A field may have only one resolver directive.
    ///
    /// The callback receives the annotation with defaults applied, shared across invocations.
    pub fn resolver<F, Fut>(definition: impl Into<String>, resolver: F) -> Self
    where
        F: Fn(Arc<Directive>, ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Json>> + Send + 'static,
    {
        Self {
            definition: definition.into(),
            override_builtin: false,
            behavior: Behavior::Resolver(Arc::new(move |directive, info| Box::pin(resolver(directive, info)))),
        }
    }

    pub(crate) fn bind_resolver(&self, directive: &Arc<Directive>) -> Option<ResolverFn> {
        match &self.behavior {
            Behavior::Resolver(resolver) => {
                let resolver = Arc::clone(resolver);
                let directive = Arc::clone(directive);
                Some(Arc::new(move |info| resolver(Arc::clone(&directive), info)))
            }
            Behavior::Middleware(_) | Behavior::Metadata | Behavior::ArgumentBuilder(_) => None,
        }
    }
}

pub(crate) fn hydrate(document: &Document, mut directive: Directive) -> Directive {
    if let Some(definition) = document.directive_definitions.get(&directive.name) {
        for arg in &definition.args {
            if !directive.args.contains_key(&arg.name)
                && let Some(default) = &arg.default
            {
                directive.args.insert(arg.name.clone(), default.clone());
            }
        }
    }
    directive
}

pub(crate) fn prepare(document: &mut Document, lighthouse: &mut Lighthouse) -> std::result::Result<(), SchemaError> {
    for extension in &lighthouse.directives {
        let parsed = Document::parse_for_extensions(&extension.definition)?;
        if !parsed.types.is_empty() || parsed.declared_directives.len() != 1 {
            return Err(SchemaError::definition(
                "An executable registration requires exactly one directive definition.",
            ));
        }
        let (name, definition) = parsed
            .directive_definitions
            .into_iter()
            .next()
            .expect("one definition checked");
        if super::directives::spec_of(&name).is_some()
            || super::directives::NOT_SUPPORTED.contains(&name.as_str())
            || matches!(name.as_str(), "specifiedBy" | "oneOf")
        {
            if !extension.override_builtin {
                return Err(SchemaError::definition(format!(
                    "@{name} requires an explicit builtin override."
                )));
            }
            if name != "field" || !matches!(extension.behavior, Behavior::Resolver(_)) {
                return Err(SchemaError::definition(
                    "Only the @field resolver supports builtin replacement.",
                ));
            }
        }
        if document.registered_directives.contains(&name) {
            return Err(SchemaError::definition(format!(
                "The directive @{name} is registered more than once."
            )));
        }
        validate_locations(&name, &definition, &extension.behavior)?;
        if let Some(existing) = document.directive_definitions.get(&name) {
            if !same_contract(existing, &definition) {
                return Err(SchemaError::definition(format!("Conflicting definitions for @{name}.")));
            }
        } else {
            document.directive_definitions.insert(name.clone(), definition);
        }
        if !document.declared_directives.contains(&name) {
            document.declared_directives.push(name.clone());
        }
        document.registered_directives.insert(name.clone());
        lighthouse.directive_map.insert(name, extension.clone());
    }
    validate(document, lighthouse)
}

fn validate_locations(
    name: &str,
    definition: &DirectiveDefinition,
    behavior: &Behavior,
) -> std::result::Result<(), SchemaError> {
    use super::DirectiveLocation as L;
    if matches!(behavior, Behavior::Metadata)
        && definition.locations.iter().any(|location| {
            !matches!(
                location,
                L::Scalar
                    | L::Object
                    | L::FieldDefinition
                    | L::ArgumentDefinition
                    | L::Interface
                    | L::Union
                    | L::Enum
                    | L::EnumValue
                    | L::InputObject
                    | L::InputFieldDefinition
            )
        })
    {
        return Err(SchemaError::definition(format!(
            "Metadata @{name} supports only retained type-system locations."
        )));
    }
    if matches!(behavior, Behavior::ArgumentBuilder(_)) {
        if definition.locations.as_slice() != [L::ArgumentDefinition] {
            return Err(SchemaError::definition(format!(
                "Argument builder @{name} requires ARGUMENT_DEFINITION."
            )));
        }
        return Ok(());
    }
    if !matches!(behavior, Behavior::Metadata)
        && definition
            .locations
            .iter()
            .any(|location| *location != L::FieldDefinition)
    {
        return Err(SchemaError::definition(format!(
            "Executable @{name} supports only FIELD_DEFINITION."
        )));
    }
    Ok(())
}

pub(crate) fn validate(document: &Document, lighthouse: &Lighthouse) -> std::result::Result<(), SchemaError> {
    for (name, extension) in &lighthouse.directive_map {
        let definition = super::directives::registered_definition(document, name)?;
        validate_locations(name, definition, &extension.behavior)?;
    }
    for ty in document
        .types
        .values()
        .filter(|ty| matches!(ty.kind, super::Kind::Interface { .. }))
    {
        for field in ty.fields() {
            for directive in field.args.iter().flat_map(|arg| &arg.directives) {
                if lighthouse
                    .directive_map
                    .get(&directive.name)
                    .is_some_and(|ext| matches!(ext.behavior, Behavior::ArgumentBuilder(_)))
                {
                    return Err(SchemaError::definition(format!(
                        "Argument builder @{} is not supported on interface field [{}.{}].",
                        directive.name, ty.name, field.name
                    )));
                }
            }
            for directive in &field.directives {
                if lighthouse.directive_map.get(&directive.name).is_some_and(|extension| {
                    matches!(extension.behavior, Behavior::Resolver(_) | Behavior::Middleware(_))
                }) {
                    return Err(SchemaError::definition(format!(
                        "Executable @{} is not supported on interface field [{}.{}].",
                        directive.name, ty.name, field.name
                    )));
                }
            }
        }
    }
    Ok(())
}

// Directive locations form a set in GraphQL (duplicates are rejected separately), so their order does not
// make two contracts differ.
fn same_contract(left: &DirectiveDefinition, right: &DirectiveDefinition) -> bool {
    // Exhaustive, so a new field cannot be left out of the comparison.
    let DirectiveDefinition {
        name,
        description,
        args,
        locations,
        repeatable,
    } = left;
    *name == right.name
        && *description == right.description
        && args.len() == right.args.len()
        && args
            .iter()
            .zip(&right.args)
            .all(|(left, right)| same_argument(left, right))
        && *repeatable == right.repeatable
        && locations.len() == right.locations.len()
        && locations.iter().all(|location| right.locations.contains(location))
}

// Contracts treat an enum name and a string of the same spelling as one value.
fn same_argument(left: &super::InputValueDef, right: &super::InputValueDef) -> bool {
    fn normalize(value: &mut super::Value) {
        match value {
            super::Value::Enum(name) => *value = super::Value::String(std::mem::take(name)),
            super::Value::List(items) => items.iter_mut().for_each(normalize),
            super::Value::Object(fields) => fields.values_mut().for_each(normalize),
            _ => {}
        }
    }
    fn normalized(argument: &super::InputValueDef) -> super::InputValueDef {
        let mut argument = argument.clone();
        argument.default.iter_mut().for_each(normalize);
        for directive in &mut argument.directives {
            directive.args.values_mut().for_each(normalize);
        }
        argument
    }

    normalized(left) == normalized(right)
}
