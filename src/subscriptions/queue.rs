//! Queue acceptance is not delivery.
use crate::Result;
use futures_util::future::BoxFuture;
use serde_json::Value;
/// Queue a bounded payload under a stable job identity. Adapters must suppress
/// unallowlisted publisher metadata and own external I/O deadlines. The worker
/// selects subscribers and restores their contexts, never publisher credentials.
pub trait SubscriptionQueue: Send + Sync {
    /// Successful enqueue returns an opaque job identity, not a delivery receipt.
    fn enqueue(&self, field: String, payload: Value) -> BoxFuture<'_, Result<String>>;
}
/// Completion stage of a publication. Neither variant acknowledges browser receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BroadcastOutcome {
    /// Synchronous transport acceptances. Earlier acceptances can remain on failure.
    Delivered {
        /// Number of transport acceptances.
        count: usize,
    },
    /// Native queue accepted a job. A worker may still fail later.
    Queued {
        /// Stable queue identity.
        job_id: String,
    },
}
