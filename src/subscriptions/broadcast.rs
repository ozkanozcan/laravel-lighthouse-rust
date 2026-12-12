//! Delivery is distinct from registration and queue acceptance.
use crate::Result;
use futures_util::future::BoxFuture;
use serde_json::Value;

/// Send an already selected GraphQL response on the exact channel supplied.
/// Implementations own transport deadlines and backpressure. Success means
/// transport acceptance, not browser acknowledgment. Retries can duplicate events.
pub trait SubscriptionBroadcaster: Send + Sync {
    /// The event name is `lighthouse-subscription`; do not alter channel prefixes.
    fn send<'a>(&'a self, channel: &'a str, response: Value) -> BoxFuture<'a, Result<()>>;
}
