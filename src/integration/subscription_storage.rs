//! Bounded versioned subscriber ledger in an actual native Laravel cache store.
use crate::{
    Error, Result,
    subscriptions::{Subscriber, SubscriptionStorage},
};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Serialize, Deserialize)]
struct Retained {
    expires: u64,
    subscriber: Subscriber,
}
/// Native cache adapter. All operations require an application context. Use a
/// private store and schema-version-specific namespace; never share PHP records.
/// Native memory cache is process-local, not distributed durability evidence.
/// Built-in discard and all failover configurations are rejected: ledger values
/// must remain in one retaining backend with coherent lock/delete ownership.
/// Custom drivers must honor the native Store retention/locking contract.
/// A bounded ledger keeps topic membership and channels in the same cache write.
/// Work is O(capacity), with at most 256 records of 64 KiB each. An operation has
/// a five-second deadline under a thirty-second native cancellation-safe lock.
/// Completed writes can survive errors/cancellation, including lock-release errors.
pub struct CacheSubscriptionStorage {
    store: String,
    namespace: String,
    capacity: usize,
}
impl CacheSubscriptionStorage {
    /// At most `capacity.min(256)` live subscribers per namespace. Store names are
    /// native cache names. Namespace must be 1..64 ASCII alphanumeric/`-_` bytes.
    /// Zero capacity rejects registrations; outages fail closed. No store is flushed.
    pub fn new(store: impl Into<String>, namespace: impl Into<String>, capacity: usize) -> Self {
        Self {
            store: store.into(),
            namespace: namespace.into(),
            capacity: capacity.min(256),
        }
    }
    async fn transaction<T: Send, F>(&self, change: F) -> Result<T>
    where
        F: FnOnce(&mut Vec<Retained>, u64) -> ::laravel::Result<T> + Send,
    {
        if self.namespace.is_empty()
            || self.namespace.len() > 64
            || !self
                .namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Error::internal("Invalid subscription cache namespace"));
        }
        // Failover values can move independently of locks and reappear after
        // deletion. A subscriber ledger requires one retaining store, not a cache
        // whose successful writes may be discarded or split between backends.
        let config = ::laravel::config();
        if matches!(
            config.cache.stores.get(&self.store),
            Some(::laravel::config::cache::StoreConfig::Discard | ::laravel::config::cache::StoreConfig::Failover(_))
        ) {
            return Err(Error::internal(
                "Subscription cache requires a retaining non-failover store",
            ));
        }
        // Driver names, URLs and error chains can contain credentials. Only
        // stable safe categories cross the package logging/debug boundary.
        let store = ::laravel::cache::store(&self.store)
            .map_err(|_| Error::internal("Subscription cache resolution failed"))?;
        let key = format!("lighthouse:subscriptions:v1:{}", self.namespace);
        let lock = store.lock(&format!("{key}:lock"), Duration::from_secs(30));
        let work = lock.get(|| async {
            let now = u64::try_from(::laravel::now().timestamp().as_second())
                .map_err(|_| ::laravel::Error::msg("Invalid subscription clock"))?;
            let mut records: Vec<Retained> = store.get(&key).await?.unwrap_or_default();
            if records.len() > self.capacity {
                return Err(::laravel::Error::msg("Subscription cache capacity mismatch"));
            }
            records.retain(|record| record.expires > now);
            let output = change(&mut records, now)?;
            if let Some(expires) = records.iter().map(|record| record.expires).max() {
                store.put(&key, &records, Duration::from_secs(expires - now)).await?;
            } else {
                store.forget(&key).await?;
            }
            Ok(output)
        });
        match tokio::time::timeout(Duration::from_secs(5), work).await {
            Ok(Ok(Some(value))) => Ok(value),
            Ok(Ok(None)) => Err(Error::internal("Subscription cache busy")),
            Ok(Err(_)) => Err(Error::internal("Subscription cache transaction failed")),
            Err(_) => Err(Error::internal("Subscription cache deadline exceeded")),
        }
    }
}
impl SubscriptionStorage for CacheSubscriptionStorage {
    fn insert(&self, subscriber: Subscriber, ttl: Duration) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            crate::subscriptions::limits::subscriber(&subscriber)?;
            if ttl.as_secs() == 0 || ttl.as_secs() > 86400 {
                return Err(Error::client("Invalid subscriber retention bounds"));
            }
            self.transaction(move |records, now| {
                if records.len() >= self.capacity
                    || records
                        .iter()
                        .any(|record| record.subscriber.channel == subscriber.channel)
                {
                    return Err(::laravel::Error::msg("Subscription capacity exhausted"));
                }
                records.push(Retained {
                    expires: now
                        .checked_add(ttl.as_secs())
                        .ok_or_else(|| ::laravel::Error::msg("Invalid subscription expiry"))?,
                    subscriber,
                });
                Ok(())
            })
            .await
        })
    }
    fn get<'a>(&'a self, channel: &'a str) -> BoxFuture<'a, Result<Option<Subscriber>>> {
        Box::pin(async move {
            self.transaction(|records, _| {
                Ok(records
                    .iter()
                    .find(|record| record.subscriber.channel == channel)
                    .map(|record| record.subscriber.clone()))
            })
            .await
        })
    }
    fn topic<'a>(&'a self, field: &'a str) -> BoxFuture<'a, Result<Vec<Subscriber>>> {
        Box::pin(async move {
            self.transaction(|records, _| {
                Ok(records
                    .iter()
                    .filter(|record| record.subscriber.field == field)
                    .map(|record| record.subscriber.clone())
                    .collect())
            })
            .await
        })
    }
    fn delete<'a>(&'a self, channel: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.transaction(|records, _| {
                records.retain(|record| record.subscriber.channel != channel);
                Ok(())
            })
            .await
        })
    }
}
