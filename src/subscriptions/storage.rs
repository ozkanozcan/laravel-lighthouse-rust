//! Bounded subscriber retention, independent of broadcaster delivery.
use crate::{Error, Result};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Versioned subscriber request. Context contains only explicitly exported data.
/// Serialized records must stay private: they can contain selected query inputs.
#[derive(Clone, Serialize, Deserialize)]
pub struct Subscriber {
    /// Original executable AST, not reconstructed query text.
    pub document: async_graphql::parser::types::ExecutableDocument,
    /// Selected operation.
    pub operation_name: Option<String>,
    /// Original GraphQL variables.
    pub variables: async_graphql::Variables,
    /// Delivery channel, unchanged at the broadcaster boundary.
    pub channel: String,
    /// Subscription field.
    pub field: String,
    /// Coerced subscription arguments.
    pub args: crate::Row,
    /// Explicit context export; never an automatically serialized user object.
    pub context: serde_json::Value,
}

/// Storage must enforce capacity, TTL and bounded topic enumeration. Futures must
/// have finite I/O deadlines. Cancellation may leave a completed write intact.
/// Failed writes must not be reported as a successful registration.
pub trait SubscriptionStorage: Send + Sync {
    /// Persist a record, or fail without replacing another channel.
    fn insert(&self, subscriber: Subscriber, ttl: Duration) -> BoxFuture<'_, Result<()>>;
    /// Look up a live channel; expired and deleted channels return None.
    fn get<'a>(&'a self, channel: &'a str) -> BoxFuture<'a, Result<Option<Subscriber>>>;
    /// Enumerate a bounded set of live records belonging to this exact field.
    fn topic<'a>(&'a self, field: &'a str) -> BoxFuture<'a, Result<Vec<Subscriber>>>;
    /// Remove a channel and its topic membership. Missing channels are harmless.
    fn delete<'a>(&'a self, channel: &'a str) -> BoxFuture<'a, Result<()>>;
}

/// Process-local memory storage with a hard record limit and monotonic expiry.
/// No eviction of live subscribers: capacity exhaustion is an explicit error.
pub struct MemorySubscriptionStorage {
    capacity: usize,
    records: Mutex<BTreeMap<String, (Duration, Subscriber)>>,
    clock: Box<dyn Fn() -> Duration + Send + Sync>,
}
impl Default for MemorySubscriptionStorage {
    fn default() -> Self {
        Self::new(256)
    }
}
impl MemorySubscriptionStorage {
    /// Inject a monotonic clock for deterministic expiry tests.
    pub fn with_clock(capacity: usize, clock: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self {
            capacity: capacity.min(256),
            records: Mutex::new(BTreeMap::new()),
            clock: Box::new(clock),
        }
    }
    /// Set maximum retained live records. Zero rejects every insertion.
    pub fn new(capacity: usize) -> Self {
        let start = Instant::now();
        Self::with_clock(capacity, move || start.elapsed())
    }
}
impl SubscriptionStorage for MemorySubscriptionStorage {
    fn insert(&self, subscriber: Subscriber, ttl: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            super::limits::subscriber(&subscriber)?;
            if ttl.as_secs() == 0 || ttl.as_secs() > 86400 {
                return Err(Error::client("Invalid subscription TTL"));
            }
            let now = (self.clock)();
            let expires = now
                .checked_add(ttl)
                .ok_or_else(|| Error::internal("Invalid subscription TTL"))?;
            let mut records = self
                .records
                .lock()
                .map_err(|_| Error::internal("Subscription storage unavailable"))?;
            records.retain(|_, (expires, _)| *expires > now);
            if ttl.is_zero() || records.len() >= self.capacity || records.contains_key(&subscriber.channel) {
                return Err(Error::client("Subscription capacity exhausted"));
            }
            records.insert(subscriber.channel.clone(), (expires, subscriber));
            Ok(())
        })
    }
    fn get<'a>(&'a self, channel: &'a str) -> BoxFuture<'a, Result<Option<Subscriber>>> {
        Box::pin(async move {
            let now = (self.clock)();
            let mut records = self
                .records
                .lock()
                .map_err(|_| Error::internal("Subscription storage unavailable"))?;
            records.retain(|_, (expires, _)| *expires > now);
            Ok(records.get(channel).map(|(_, record)| record.clone()))
        })
    }
    fn topic<'a>(&'a self, field: &'a str) -> BoxFuture<'a, Result<Vec<Subscriber>>> {
        Box::pin(async move {
            let now = (self.clock)();
            let mut records = self
                .records
                .lock()
                .map_err(|_| Error::internal("Subscription storage unavailable"))?;
            records.retain(|_, (expires, _)| *expires > now);
            Ok(records
                .values()
                .filter(|(_, record)| record.field == field)
                .map(|(_, record)| record.clone())
                .collect())
        })
    }
    fn delete<'a>(&'a self, channel: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.records
                .lock()
                .map_err(|_| Error::internal("Subscription storage unavailable"))?
                .remove(channel);
            Ok(())
        })
    }
}
