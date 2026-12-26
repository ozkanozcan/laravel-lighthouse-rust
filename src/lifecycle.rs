//! Typed schema-build and operation lifecycle hooks.
//!
//! [`crate::Lighthouse::manipulate_ast`] runs once per schema build after built-in manipulation,
//! before final reference/directive/type-hook checks and field planning. Callbacks can repair
//! missing references; the final manipulated document must pass every schema check.
//! SDL syntax must parse before callbacks can run. Directives on builtin-discarded fields/arguments
//! are checked before removal. Private resolver markers require an unchanged builtin-generated definition,
//! recorded outside the callback's mutable AST; source-authored and hook-forged markers are rejected.
//! Surviving placeholders remain repairable. No callback runs against frozen plans.
//!
//! [`crate::Lighthouse::lifecycle`] stores a `Send + Sync` factory, not request state. Each parsed
//! operation creates fresh [`ExecutionHooks`], including each parseable HTTP batch member. All start
//! callbacks run before complexity checks and engine validation/execution. Then all extension
//! callbacks run, their contributions merge (later keys win), all result callbacks run, and all end
//! callbacks observe the manipulated response. Callbacks within each stage follow factory order,
//! then registration order. `None` contributes nothing; `Some` containing null is an explicit value.
//!
//! # Errors and cancellation
//!
//! Parse rejection creates no hooks and emits no execution events. Parsed operations returning
//! validation, complexity or resolver errors still run the response stages and end callbacks.
//! A start/extension/result callback returning `Err` stops the remaining non-final callbacks;
//! all end callbacks from every constructed set are still attempted once. Errors append after
//! existing response errors, followed by end errors in callback order. Successful contributions
//! and prior mutations remain; neither callback effects nor resolver writes are rolled back.
//! End callbacks can see errors appended by earlier end callbacks. Internal errors use the engine's
//! debug setting and never receive an invented query position.
//!
//! This ordinary-error finalization is a Rust adaptation, not PHP `finally` behavior. Panics propagate;
//! dropping/cancelling the execution future drops operation-owned state without awaiting end callbacks.
//! No background finalizer is spawned. Hooks must cooperate with executor scheduling; callers own
//! timeouts, cancellation and external-effect recovery. Factories and synchronous AST hooks must not
//! block. Futures may borrow their event payload, but may not borrow a `FnMut` callback's captures.
//!
//! ```
//! use laravel_lighthouse::{GraphQL, Lighthouse, SchemaError};
//! use laravel_lighthouse::lifecycle::ExecutionHooks;
//! use serde_json::json;
//!
//! let lighthouse = Lighthouse::new()
//!     .schema_sdl(r#"type Query { foo: Int @field(resolver: "Foo") }"#)
//!     .resolver("Foo", |_| async { Ok(json!(42)) })
//!     .lifecycle(|| ExecutionHooks::new().manipulate_result(|event| Box::pin(async move {
//!         event.response.extensions.insert("processed".into(), true.into());
//!         Ok(())
//!     })));
//! let graphql = GraphQL::build(lighthouse)?;
//! # let _ = graphql;
//! # Ok::<(), SchemaError>(())
//! ```

use std::sync::Arc;

use crate::schema::Document;
use crate::{Context, Request, Response, Result, SchemaError};
use futures_util::future::BoxFuture;

/// Mutable schema before or after built-in manipulation, depending on the registration phase.
/// Changes are validated before the schema becomes executable.
#[derive(Debug)]
pub struct ManipulateAST<'a> {
    /// The schema document, not a parsed operation.
    pub document: &'a mut Document,
}

pub(crate) type AstHook = Arc<dyn Fn(ManipulateAST<'_>) -> Result<(), SchemaError> + Send + Sync>;
pub(crate) type LifecycleFactory = Arc<dyn Fn() -> ExecutionHooks + Send + Sync>;

/// The execution result after extension contributions have been merged.
#[derive(Debug)]
pub struct ManipulateResult<'a> {
    /// Mutable data, errors and extensions returned to the caller.
    pub response: &'a mut Response,
    /// This operation's context.
    pub context: &'a Context,
}

/// A parsed request before validation/execution, borrowing operation-local context.
#[derive(Debug, Clone, Copy)]
pub struct StartExecution<'a> {
    /// The finalized schema document.
    pub document: &'a Document,
    /// The request, including operation name and variables.
    pub request: &'a Request,
    /// This operation's context.
    pub context: &'a Context,
}

/// The unmodified execution result from which extension content may be derived.
#[derive(Debug, Clone, Copy)]
pub struct BuildExtensionsResponse<'a> {
    /// The execution result. Contributions are merged after all callbacks return.
    pub response: &'a Response,
    /// This operation's context.
    pub context: &'a Context,
}

/// One extension contribution. `None` from a callback contributes nothing; later duplicate keys win.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtensionResponse {
    /// Response extension key.
    pub key: String,
    /// Arbitrarily shaped extension content (including explicit GraphQL null).
    pub content: serde_json::Value,
}

/// The manipulated result just before returning to the caller.
#[derive(Debug, Clone, Copy)]
pub struct EndExecution<'a> {
    /// Finalized data, errors and extensions; end-hook errors may subsequently be appended.
    pub response: &'a Response,
    /// This operation's context.
    pub context: &'a Context,
}

type StartHook = Box<dyn for<'a> FnMut(StartExecution<'a>) -> BoxFuture<'a, Result<()>> + Send>;
type ExtensionsHook =
    Box<dyn for<'a> FnMut(BuildExtensionsResponse<'a>) -> BoxFuture<'a, Result<Option<ExtensionResponse>>> + Send>;
type ResultHook = Box<dyn for<'a> FnMut(ManipulateResult<'a>) -> BoxFuture<'a, Result<()>> + Send>;
type EndHook = Box<dyn for<'a> FnMut(EndExecution<'a>) -> BoxFuture<'a, Result<()>> + Send>;

/// Callbacks owned by one operation. Construct a fresh set with [`crate::Lighthouse::lifecycle`].
///
/// Only the factory is shared. Each callback requires `Send`, not `Sync`, and receives exclusive
/// invocation in stage order. See the [module contract](self) for errors, partial effects and cancellation.
///
/// # Why callbacks return boxed futures
///
/// The returned [`BoxFuture`] must be `Send` and may borrow the event for its lifetime. Although
/// `AsyncFnMut` accepts async closures on stable Rust, `AsyncFnMut + Send` only makes the callback
/// `Send`, not its returned future. Bounding that borrowed future requires the still-unstable
/// [`AsyncFnMut::CallRefFuture`](https://doc.rust-lang.org/std/ops/trait.AsyncFnMut.html#associatedtype.CallRefFuture).
/// These methods therefore retain explicit `Box::pin(async move { ... })` on the supported stable
/// toolchains. Unlike [`crate::Lighthouse::resolver`], a single lifetime-independent `Fut: Send`
/// would not preserve event borrowing. Clone captured handles before the async block when needed;
/// the returned future cannot borrow the callback's captures.
#[derive(Default)]
pub struct ExecutionHooks {
    start: Vec<StartHook>,
    extensions: Vec<ExtensionsHook>,
    result: Vec<ResultHook>,
    end: Vec<EndHook>,
}

impl std::fmt::Debug for ExecutionHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionHooks").finish_non_exhaustive()
    }
}

impl ExecutionHooks {
    /// An empty set of callbacks.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Observe the request before execution. Returned futures may borrow the payload.
    #[must_use]
    pub fn start_execution<F>(mut self, hook: F) -> Self
    where
        F: for<'a> FnMut(StartExecution<'a>) -> BoxFuture<'a, Result<()>> + Send + 'static,
    {
        self.start.push(Box::new(hook));
        self
    }

    /// Contribute an optional extension after execution, in registration order.
    #[must_use]
    pub fn build_extensions_response<F>(mut self, hook: F) -> Self
    where
        F: for<'a> FnMut(BuildExtensionsResponse<'a>) -> BoxFuture<'a, Result<Option<ExtensionResponse>>>
            + Send
            + 'static,
    {
        self.extensions.push(Box::new(hook));
        self
    }

    /// Observe the manipulated response. Returned futures may borrow the payload.
    #[must_use]
    pub fn end_execution<F>(mut self, hook: F) -> Self
    where
        F: for<'a> FnMut(EndExecution<'a>) -> BoxFuture<'a, Result<()>> + Send + 'static,
    {
        self.end.push(Box::new(hook));
        self
    }

    /// Mutate the response in registration order. Returned futures may borrow the payload.
    #[must_use]
    pub fn manipulate_result<F>(mut self, hook: F) -> Self
    where
        F: for<'a> FnMut(ManipulateResult<'a>) -> BoxFuture<'a, Result<()>> + Send + 'static,
    {
        self.result.push(Box::new(hook));
        self
    }
}

pub(crate) struct OperationHooks {
    hooks: Vec<ExecutionHooks>,
}

impl OperationHooks {
    pub(crate) fn new(factories: &[LifecycleFactory]) -> Self {
        Self {
            hooks: factories.iter().map(|factory| factory()).collect(),
        }
    }

    pub(crate) async fn start(&mut self, event: StartExecution<'_>) -> Result<()> {
        for hooks in &mut self.hooks {
            for hook in &mut hooks.start {
                hook(event).await?;
            }
        }
        Ok(())
    }

    async fn response_hooks(&mut self, response: &mut Response, context: &Context) -> Result<()> {
        let mut contributions = Vec::new();
        let mut outcome = Ok(());
        'extensions: for hooks in &mut self.hooks {
            for hook in &mut hooks.extensions {
                match hook(BuildExtensionsResponse { response, context }).await {
                    Ok(Some(contribution)) => contributions.push(contribution),
                    Ok(None) => {}
                    Err(error) => {
                        outcome = Err(error);
                        break 'extensions;
                    }
                }
            }
        }
        for contribution in contributions {
            response.extensions.insert(contribution.key, contribution.content);
        }
        outcome?;
        for hooks in &mut self.hooks {
            for hook in &mut hooks.result {
                hook(ManipulateResult { response, context }).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn finish(
        mut self,
        mut response: Response,
        context: &Context,
        debug: bool,
        started: Result<()>,
    ) -> Response {
        let outcome = match started {
            Ok(()) => self.response_hooks(&mut response, context).await,
            Err(error) => Err(error),
        };
        if let Err(error) = outcome {
            append_error(&mut response, error, debug);
        }
        for hooks in &mut self.hooks {
            for hook in &mut hooks.end {
                if let Err(error) = hook(EndExecution {
                    response: &response,
                    context,
                })
                .await
                {
                    append_error(&mut response, error, debug);
                }
            }
        }
        response
    }
}

fn append_error(response: &mut Response, error: crate::Error, debug: bool) {
    if let crate::Error::Internal(message) = &error {
        tracing::error!(error = %message, "lighthouse: lifecycle hook failed");
    }
    response
        .errors
        .push(crate::engine::unlocated_error(error.to_graphql(debug)));
}
