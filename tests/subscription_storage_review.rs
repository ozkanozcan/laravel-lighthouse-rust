//! Additional native adapter security regressions, not original PHP ports.
//! Custom native Store/factory injects failures only at the external storage boundary.
#![cfg(feature = "laravel")]
use laravel::cache::{MemoryStore, Store};
use laravel::config::{cache::StoreConfig, database::ConnectionConfig};
use laravel::testing::prelude::*;
use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider, SubscriptionHandler};
use std::{sync::Arc, time::Duration};
mod subscription_test_support;
use serde_json::json;
use subscription_test_support::PackageLogs;

const SENTINEL: &str = "P3_SYNTHETIC_CACHE_CREDENTIAL_SENTINEL";
#[derive(Clone, Copy)]
enum Failure {
    Resolution,
    Factory,
    Read,
    Lock,
}
struct FailingStore {
    failure: Failure,
    memory: MemoryStore,
}
impl Store for FailingStore {
    async fn get(&self, _: &str) -> laravel::Result<Option<String>> {
        Err(laravel::Error::msg(SENTINEL))
    }
    async fn put(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<()> {
        self.memory.put(key, value, ttl).await
    }
    async fn add(&self, key: &str, value: String, ttl: Duration) -> laravel::Result<bool> {
        self.memory.add(key, value, ttl).await
    }
    async fn increment(&self, key: &str, by: i64) -> laravel::Result<Option<i64>> {
        self.memory.increment(key, by).await
    }
    async fn forget(&self, key: &str) -> laravel::Result<bool> {
        self.memory.forget(key).await
    }
    async fn flush(&self) -> laravel::Result<()> {
        self.memory.flush().await
    }
    async fn acquire_lock(&self, key: &str, owner: &str, ttl: Duration) -> laravel::Result<bool> {
        if matches!(self.failure, Failure::Lock) {
            Err(laravel::Error::msg(SENTINEL))
        } else {
            self.memory.acquire_lock(key, owner, ttl).await
        }
    }
    async fn release_lock(&self, key: &str, owner: &str) -> laravel::Result<bool> {
        self.memory.release_lock(key, owner).await
    }
}

fn application() -> laravel::foundation::ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_DEBUG", "true"),
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("BROADCAST_CONNECTION", "discard"),
            ("OTEL_SDK_DISABLED", "true"),
        ])
        .with_config(|config, _| {
            config.database.default = "p3_cache_review".into();
            config
                .database
                .add_connection("p3_cache_review", ConnectionConfig::new("sqlite::memory:"));
        })
}
#[tokio::test]
async fn provider_rejects_discard_and_failover_subscription_storage() {
    for store in ["discard", "review-failover"] {
        let app = application()
            .with_envs([("CACHE_STORE", store)])
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("review-failover", StoreConfig::failover(["memory", "discard"]));
            })
            .with_providers(|providers| {
                providers.add(LighthouseServiceProvider::new(
                    Lighthouse::new()
                        .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
                        .subscription("changed", SubscriptionHandler::new()),
                ));
            })
            .create();
        let response = app
            .post("/graphql")
            .json(json!({"query":"subscription { changed }"}))
            .await
            .json();
        assert!(
            response["errors"].is_array(),
            "nonretaining store accepted setup: {store}"
        );
        assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
    }
}

#[tokio::test]
async fn native_cache_errors_are_sanitized_in_debug_and_package_logs() {
    use tracing::instrument::WithSubscriber;
    for failure in [Failure::Resolution, Failure::Factory, Failure::Read, Failure::Lock] {
        let logs = PackageLogs::default();
        let app = application()
            .with_config(|config, _| {
                config
                    .cache
                    .add_store("review-errors", StoreConfig::custom("review-errors"));
            })
            .with_services(move |services| {
                services.cache().extend("review-errors", move |_, _| async move {
                    if matches!(failure, Failure::Factory) {
                        Err(laravel::Error::msg(SENTINEL))
                    } else {
                        Ok(FailingStore {
                            failure,
                            memory: MemoryStore::default(),
                        })
                    }
                });
            })
            .with_providers(move |providers| {
                providers.add(LighthouseServiceProvider::new(
                    Lighthouse::new()
                        .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
                        .subscription("changed", SubscriptionHandler::new())
                        .subscription_storage(Arc::new(
                            laravel_lighthouse::integration::CacheSubscriptionStorage::new(
                                if matches!(failure, Failure::Resolution) {
                                    SENTINEL
                                } else {
                                    "review-errors"
                                },
                                "review-errors",
                                2,
                            ),
                        )),
                ));
            })
            .create();
        let response = async {
            app.post("/graphql")
                .json(json!({"query":"subscription { changed }"}))
                .await
                .json()
        }
        .with_subscriber(logs.clone())
        .await;
        assert_eq!(response["errors"][0]["message"], "Internal server error");
        assert!(
            response["errors"][0]["extensions"]["debugMessage"].is_string(),
            "debug must actually be enabled"
        );
        assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
        assert!(
            !response.to_string().contains(SENTINEL),
            "native cache error leaked in GraphQL debug response"
        );
        let messages = logs.0.lock().unwrap();
        assert!(!messages.is_empty(), "package error logger was not observed");
        assert!(
            !messages.contains(SENTINEL),
            "native cache error leaked in package logger"
        );
    }
}
