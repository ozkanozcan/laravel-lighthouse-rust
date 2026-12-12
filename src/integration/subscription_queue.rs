//! Native serialized Job dispatch with no implicit publisher-context persistence.
use crate::{Error, Result, subscriptions::SubscriptionQueue};
use futures_util::future::BoxFuture;
use std::sync::{Arc, OnceLock, Weak};

/// Native queue adapter with explicit application custody. Attach once after
/// building the application and retain that `Arc` for the service lifetime.
/// The weak reference avoids a container/application ownership cycle.
/// Dispatch runs in a fresh native scope, not a caller transaction/request scope.
/// No crash-atomic outbox or exactly-once delivery is promised. The native
/// driver owns durability: a sync connection executes during dispatch, and a
/// discard connection is not delivery. Use a durable connection and a worker.
///
/// ```no_run
/// use std::sync::Arc;
/// use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider, SubscriptionHandler};
/// use laravel_lighthouse::integration::NativeSubscriptionQueue;
/// let queue=Arc::new(NativeSubscriptionQueue::new());
/// let registered=queue.clone();
/// let app=Arc::new(laravel::Application::configure()
///     .with_providers(move |providers| { providers.add(LighthouseServiceProvider::new(
///         Lighthouse::new().schema_sdl("type Query { foo: String } type Subscription { changed: String }")
///             .subscription("changed",SubscriptionHandler::new()).subscription_queue(registered))); })
///     .create());
/// queue.attach(&app)?;
/// // Retain app; provision the selected queue's native tables and run its worker.
/// # Ok::<(),laravel_lighthouse::Error>(())
/// ```
#[derive(Default)]
pub struct NativeSubscriptionQueue {
    app: OnceLock<Weak<::laravel::Application>>,
}
impl NativeSubscriptionQueue {
    /// Create an unattached adapter. Dispatch fails until attached.
    pub fn new() -> Self {
        Self::default()
    }
    /// Attach to the caller-owned application exactly once. Never captures auth.
    pub fn attach(&self, app: &Arc<::laravel::Application>) -> Result<()> {
        self.app
            .set(Arc::downgrade(app))
            .map_err(|_| Error::internal("Subscription queue already attached"))
    }
}

#[derive(::laravel::queue::Queueable)]
struct BroadcastSubscriptionJob {
    version: u8,
    field: String,
    payload: serde_json::Value,
}

#[::laravel::queue::job(name="lighthouse.broadcast.v1",queue="lighthouse-subscriptions",tries=1,timeout=60.seconds())]
impl BroadcastSubscriptionJob {
    async fn handle(self, server: ::laravel::container::Inject<super::LighthouseServer>) -> ::laravel::Result<()> {
        if self.version != 1 {
            return Err(::laravel::Error::msg(
                "Unsupported Lighthouse broadcast payload version",
            ));
        }
        let context = server.subscription_job_context().await?;
        server
            .schema()
            .broadcast(&self.field, self.payload, Some(false), context)
            .await
            .map_err(|_| ::laravel::Error::msg("Lighthouse subscription delivery failed"))?;
        Ok(())
    }
}

impl SubscriptionQueue for NativeSubscriptionQueue {
    fn enqueue(&self, field: String, payload: serde_json::Value) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            crate::subscriptions::limits::check(&payload, 65536)?;
            if field.is_empty() || field.len() > 128 {
                return Err(Error::client("Invalid subscription field identity"));
            }
            let app =
                self.app.get().and_then(Weak::upgrade).ok_or_else(|| {
                    Error::internal("Subscription queue application is not attached or has been dropped")
                })?;
            // Neither native logged nor hidden publisher context crosses this boundary.
            crate::subscriptions::limits::deadline(app.scope(async || {
                ::laravel::queue::dispatch(BroadcastSubscriptionJob {
                    version: 1,
                    field,
                    payload,
                })
                .await
                .map(|id| id.to_string())
                // Queue URLs and driver diagnostics can contain credentials.
                .map_err(|_| Error::internal("Native subscription enqueue failed"))
            }))
            .await
        })
    }
}
