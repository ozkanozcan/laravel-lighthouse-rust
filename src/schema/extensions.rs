//! Native executable directives and once-only field continuations.
//!
//! ```
//! use laravel_lighthouse::{DirectiveExtension, GraphQL, Lighthouse};
//! use serde_json::json;
//!
//! let graphql = GraphQL::build(Lighthouse::new()
//!     .schema_sdl("type Query { answer: Int @answer }")
//!     .directive(DirectiveExtension::resolver(
//!         "directive @answer on FIELD_DEFINITION",
//!         |_, _| async { Ok(json!(42)) },
//!     ))
//!     .field_middleware(|info, next| Box::pin(async move { next.run(info).await })))?;
//! # Ok::<(), laravel_lighthouse::SchemaError>(())
//! ```
//!
//! Native guard/throttle and pre-resolution authorization stages precede extensions.
//! Arguments have passed engine coercion and native validation/transforms, spread, rename and drop.
//! Globals enter in registration order, then field extensions in SDL order; awaited results unwind in reverse.
//! Cache hits, built-in resolvers and attribute reads do not bypass wrappers.
//! Server annotations remain in [`Document`]; the exported client SDL intentionally omits them.
//! Registration definitions must match SDL metadata exactly, including descriptions and argument order.
//! Later same-name callbacks replace earlier ones only when definitions agree.

use super::Directive;
use super::Document;
use crate::registry::ResolverFn;
use crate::{Lighthouse, ResolveInfo, Result, SchemaError};
use futures_util::future::BoxFuture;
use serde_json::Value as Json;
use std::future::Future;
use std::sync::Arc;

/// The remainder of field resolution. Ownership prevents calling it twice.
///
/// `run` forwards the supplied processed inputs without repeating coercion or transforms.
/// Dropping it short-circuits resolution; dropping its future cancels owned work, not external effects.
/// Native input processing, extracted builder/nested operations and earlier authorization are not repeated.
/// Callbacks are trusted code: changing inputs after authorization requires the caller's own checks.
/// Errors propagate through normal GraphQL handling; neither errors nor cancellation roll back effects.
/// Panics propagate without attempting asynchronous finalization.
///
/// ```compile_fail,E0382
/// use laravel_lighthouse::{Next, ResolveInfo};
/// fn cannot_continue_twice(info: ResolveInfo, next: Next<'_>) {
///     let first = next.run(info.clone());
///     let second = next.run(info); // Next was consumed by the first call.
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

    /// Continue once with the original or modified resolver inputs.
    pub fn run(self, info: ResolveInfo) -> BoxFuture<'a, Result<Json>> {
        (self.run)(info)
    }
}

pub(crate) fn prepare(document: &mut Document, lighthouse: &mut Lighthouse) -> std::result::Result<(), SchemaError> {
    for extension in &lighthouse.directives {
        let parsed = Document::parse(&extension.definition)?;
        if !parsed.types.is_empty() || parsed.directive_definitions.len() != 1 {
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
        use async_graphql::parser::types::DirectiveLocation as L;
        if matches!(extension.behavior, Behavior::Metadata) {
            if definition.locations.iter().any(|location| {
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
            }) {
                return Err(SchemaError::definition(format!(
                    "Metadata @{name} supports only retained type-system locations."
                )));
            }
        } else if definition
            .locations
            .iter()
            .any(|location| *location != L::FieldDefinition)
        {
            return Err(SchemaError::definition(format!(
                "Executable @{name} supports only FIELD_DEFINITION."
            )));
        }
        if !document.declared_directives.contains(&name) {
            document.declared_directives.push(name.clone());
        }
        if let Some(existing) = document.directive_definitions.get(&name) {
            if existing != &definition {
                return Err(SchemaError::definition(format!("Conflicting definitions for @{name}.")));
            }
        } else {
            document.directive_definitions.insert(name.clone(), definition);
        }
        document.registered_directives.insert(name.clone());
        lighthouse.directive_map.insert(name, extension.clone());
    }
    Ok(())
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

pub(crate) type Middleware = Arc<dyn for<'a> Fn(ResolveInfo, Next<'a>) -> BoxFuture<'a, Result<Json>> + Send + Sync>;

pub(crate) type DirectiveMiddleware =
    Arc<dyn for<'a> Fn(Directive, ResolveInfo, Next<'a>) -> BoxFuture<'a, Result<Json>> + Send + Sync>;

/// A named executable directive with its SDL definition and native callback.
/// Schema construction reports invalid definitions or incompatible registrations.
#[derive(Clone)]
pub struct DirectiveExtension {
    pub(crate) definition: String,
    pub(crate) behavior: Behavior,
    pub(crate) override_builtin: bool,
}

#[derive(Clone)]
pub(crate) enum Behavior {
    Metadata,
    Middleware(DirectiveMiddleware),
    Resolver(Arc<dyn Fn(Directive, ResolveInfo) -> BoxFuture<'static, Result<Json>> + Send + Sync>),
}

impl DirectiveExtension {
    /// Explicitly admit a declarative-only type-system annotation, with no runtime callback.
    /// Executable query locations and reserved/built-in names are rejected during schema construction.
    pub fn metadata(definition: impl Into<String>) -> Self {
        Self {
            definition: definition.into(),
            behavior: Behavior::Metadata,
            override_builtin: false,
        }
    }

    /// Explicitly replace the built-in `@field` resolver with this resolver registration.
    /// Other built-in replacements are rejected at build: their planning/transformation contracts differ.
    #[must_use]
    pub fn override_builtin(mut self) -> Self {
        self.override_builtin = true;
        self
    }

    pub(crate) fn bind(&self, directive: Directive) -> Option<Middleware> {
        match &self.behavior {
            Behavior::Middleware(middleware) => {
                let middleware = Arc::clone(middleware);
                Some(Arc::new(move |info, next| middleware(directive.clone(), info, next)))
            }
            Behavior::Resolver(_) | Behavior::Metadata => None,
        }
    }

    pub(crate) fn bind_resolver(&self, directive: Directive) -> Option<ResolverFn> {
        match &self.behavior {
            Behavior::Resolver(resolver) => {
                let resolver = Arc::clone(resolver);
                Some(Arc::new(move |info| resolver(directive.clone(), info)))
            }
            Behavior::Middleware(_) | Behavior::Metadata => None,
        }
    }

    /// Resolve annotated fields. A field may have only one resolver directive.
    pub fn resolver<F, Fut>(definition: impl Into<String>, resolver: F) -> Self
    where
        F: Fn(Directive, ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Json>> + Send + 'static,
    {
        Self {
            definition: definition.into(),
            behavior: Behavior::Resolver(Arc::new(move |directive, info| Box::pin(resolver(directive, info)))),
            override_builtin: false,
        }
    }
    /// Wrap fields annotated with this directive. Callbacks are shared; request state belongs in `info`.
    /// Arguments have completed native coercion, validation and transformation before invocation.
    pub fn middleware<F>(definition: impl Into<String>, middleware: F) -> Self
    where
        F: for<'a> Fn(Directive, ResolveInfo, Next<'a>) -> BoxFuture<'a, Result<Json>> + Send + Sync + 'static,
    {
        Self {
            definition: definition.into(),
            behavior: Behavior::Middleware(Arc::new(middleware)),
            override_builtin: false,
        }
    }
}
