//! Explicit native callbacks, never PHP class discovery.
use crate::{ResolveInfo, Result};
use futures_util::future::BoxFuture;
use std::{future::Future, sync::Arc};
type Resolve =
    Arc<dyn Fn(serde_json::Value, ResolveInfo) -> BoxFuture<'static, Result<serde_json::Value>> + Send + Sync>;
type Authorize = Arc<dyn Fn(super::Subscriber, crate::Context) -> BoxFuture<'static, Result<bool>> + Send + Sync>;
type Filter = Arc<dyn Fn(super::Subscriber, serde_json::Value) -> BoxFuture<'static, Result<bool>> + Send + Sync>;
type Can = Arc<dyn Fn(ResolveInfo) -> BoxFuture<'static, Result<bool>> + Send + Sync>;
/// Shared native subscription callbacks. Callbacks must be nonblocking and bound
/// their own I/O. Panics propagate. Completed external effects survive cancellation.
#[derive(Clone, Default)]
pub struct SubscriptionHandler {
    pub(crate) can: Option<Can>,
    pub(crate) filter: Option<Filter>,
    pub(crate) authorize: Option<Authorize>,
    pub(crate) resolve: Option<Resolve>,
}
impl SubscriptionHandler {
    /// Registration is allowed by default; channel authorization is a separate contract.
    pub fn new() -> Self {
        Self::default()
    }
    /// Resolve the published payload using the stored subscriber's arguments/context.
    #[must_use]
    pub fn resolve<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(serde_json::Value, ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<serde_json::Value>> + Send + 'static,
    {
        self.resolve = Some(Arc::new(move |payload, info| Box::pin(callback(payload, info))));
        self
    }
    /// Authorize a separate channel grant against the current requesting context.
    /// Missing authorization denies grants; this callback does not authorize registration.
    #[must_use]
    pub fn authorize<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(super::Subscriber, crate::Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        self.authorize = Some(Arc::new(move |subscriber, context| {
            Box::pin(callback(subscriber, context))
        }));
        self
    }
    /// Filter a publication before selected-field resolution and delivery.
    #[must_use]
    pub fn filter<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(super::Subscriber, serde_json::Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        self.filter = Some(Arc::new(move |subscriber, payload| {
            Box::pin(callback(subscriber, payload))
        }));
        self
    }
    /// Authorize registration before serialization/storage. False persists nothing.
    #[must_use]
    pub fn can<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        self.can = Some(Arc::new(move |info| Box::pin(callback(info))));
        self
    }
}
