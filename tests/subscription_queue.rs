//! Additional native queue/storage-boundary controls, not literal PHP ports.
//! App-isolated in-memory SQLite, actual database driver and queue:work. Transport
//! failure is injected at the external delivery boundary; no broker durability claim.
#![cfg(feature = "laravel")]
use futures_util::future::BoxFuture;
use laravel::config::database::ConnectionConfig;
use laravel::testing::MakesConsoleRequests;
use laravel::testing::prelude::*;
use laravel_lighthouse::{
    Lighthouse, LighthouseServer, LighthouseServiceProvider, SubscriptionHandler,
    integration::NativeSubscriptionQueue,
    subscriptions::{BroadcastOutcome, SubscriptionBroadcaster},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::{Value, json};
struct Empty;
impl laravel_lighthouse::DataSource for Empty {
    fn select(
        &self,
        _: laravel_lighthouse::query::QuerySpec,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<laravel_lighthouse::Row>>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn aggregate(
        &self,
        _: laravel_lighthouse::query::QuerySpec,
        _: laravel_lighthouse::query::Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn mutate(
        &self,
        _: Vec<laravel_lighthouse::Mutation>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<laravel_lighthouse::MutationOutput>>> {
        Box::pin(async { Ok(vec![]) })
    }
}
#[derive(Default)]
struct Transport {
    attempts: AtomicUsize,
    messages: Mutex<Vec<Value>>,
}
impl SubscriptionBroadcaster for Transport {
    fn send<'a>(&'a self, _: &'a str, response: Value) -> BoxFuture<'a, laravel_lighthouse::Result<()>> {
        Box::pin(async move {
            let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
            self.messages.lock().unwrap().push(response);
            // External acceptance can precede an ambiguous transport error.
            if attempt == 0 {
                Err(laravel_lighthouse::Error::client("delivery refused"))
            } else {
                Ok(())
            }
        })
    }
}
#[derive(laravel::db::FromRow)]
struct Stored {
    payload: String,
}
#[derive(laravel::db::FromRow)]
struct Count {
    total: i64,
}

#[tokio::test]
async fn native_worker_failure_is_not_enqueue_success_or_publisher_context() {
    let queue = Arc::new(NativeSubscriptionQueue::new());
    let transport = Arc::new(Transport::default());
    let configured_queue = queue.clone();
    let configured_transport = transport.clone();
    let app = Arc::new(
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "database"),
                ("BROADCAST_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "memory"),
                ("FEATURE_STORE", "memory"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(|config, _| {
                config.database.default = "p3_queue_failure".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("p3_queue_failure", connection);
            })
            .with_providers(move |providers| {
                providers.add(LighthouseServiceProvider::new(
                    Lighthouse::new()
                        .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
                        .subscription("changed", SubscriptionHandler::new())
                        .subscription_queue(configured_queue)
                        .subscription_broadcaster(configured_transport),
                ));
            })
            .create(),
    );
    queue.attach(&app).unwrap();
    assert!(queue.attach(&app).is_err());
    app.scope(async || {
        for statement in [
            "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, reserved_at TIMESTAMP(6), available_at TIMESTAMP(6) NOT NULL, created_at TIMESTAMP(6) NOT NULL)",
            "CREATE TABLE failed_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, job_id VARCHAR(36) NOT NULL UNIQUE, connection VARCHAR(255) NOT NULL, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, error TEXT NOT NULL, failed_at TIMESTAMP(6) NOT NULL)"
        ] {laravel::db::default_connection().unwrap().query(statement).statement().await.unwrap();}
    }).await;
    let receipt = app
        .post("/graphql")
        .json(json!({"query":"subscription { changed }"}))
        .await
        .json();
    assert!(receipt["errors"].is_null());
    app.scope(async || {
        // Non-secret markers. Neither logged nor hidden publisher metadata may be serialized.
        laravel::context::add("p3_excluded_logged", "not subscriber state");
        laravel::context::add_hidden("p3_excluded_hidden", "not subscriber state");
        let server = app.resolve::<LighthouseServer>().await;
        let outcome = server
            .schema()
            .broadcast(
                "changed",
                json!("stable payload"),
                Some(true),
                laravel_lighthouse::Context::new(Arc::new(Empty)),
            )
            .await
            .unwrap();
        assert!(matches!(outcome, BroadcastOutcome::Queued { .. }));
        let stored = laravel::db::default_connection()
            .unwrap()
            .query("SELECT payload FROM jobs")
            .select_one_as::<Stored>()
            .await
            .unwrap()
            .unwrap();
        let encoded: Value = serde_json::from_str(&stored.payload).unwrap();
        assert_eq!(encoded["job"], "lighthouse.broadcast.v1");
        assert_eq!(
            encoded["data"],
            json!({"version":1,"field":"changed","payload":"stable payload"})
        );
        assert!(!stored.payload.contains("p3_excluded_logged"));
        assert!(!stored.payload.contains("p3_excluded_hidden"));
        assert_eq!(
            laravel::context::get::<String>("p3_excluded_logged").as_deref(),
            Some("not subscriber state")
        );
    })
    .await;
    assert_eq!(transport.attempts.load(Ordering::SeqCst), 0);
    let worker = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
    )
    .await
    .expect("bounded native worker");
    worker.assert_successful();
    assert_eq!(transport.attempts.load(Ordering::SeqCst), 1);
    app.scope(async || {
        let connection = laravel::db::default_connection().unwrap();
        assert_eq!(
            connection
                .query("SELECT COUNT(*) AS total FROM failed_jobs")
                .select_one_as::<Count>()
                .await
                .unwrap()
                .unwrap()
                .total,
            1
        );
        assert_eq!(
            connection
                .query("SELECT COUNT(*) AS total FROM jobs")
                .select_one_as::<Count>()
                .await
                .unwrap()
                .unwrap()
                .total,
            0
        );
    })
    .await;
    app.command("queue:retry all").await.assert_successful();
    let retry = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
    )
    .await
    .expect("bounded retry worker");
    retry.assert_successful();
    assert_eq!(transport.attempts.load(Ordering::SeqCst), 2);
    let messages = transport.messages.lock().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0], json!({"data":{"changed":"stable payload"}}));
    assert_eq!(
        messages[0], messages[1],
        "stored v1 retry retains payload; ambiguous failure can duplicate delivery"
    );
}
