//! Native adapter proofs and one explicitly attributed PHP channel-name port. Real native HTTP client,
//! no broadcast/client fake. Ephemeral loopback receiver is not a Reverb server.
/*
Copyright (c) 2018 Christopher Moore

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
#![cfg(feature = "laravel")]
use futures_util::future::BoxFuture;
use laravel::config::{broadcasting::Reverb, database::ConnectionConfig};
use laravel::testing::prelude::*;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{
    Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Row, SubscriptionHandler,
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
struct Empty;
impl DataSource for Empty {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
        Box::pin(async { Ok(vec![]) })
    }
}
mod subscription_test_support;
use subscription_test_support::PackageLogs;

struct Receiver {
    port: u16,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<std::io::Result<Option<Value>>>>,
}
impl Receiver {
    fn start() -> Self {
        Self::with_response(200, "{}")
    }
    fn with_response(status: u16, body: &str) -> Self {
        let reply = format!(
            "HTTP/1.1 {status} test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes();
        // Task-owned, exclusive ephemeral loopback HTTP resource. No shared broker/cache.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        eprintln!(
            "P3 owned loopback HTTP listener 127.0.0.1:{port}; cleanup=Receiver::finish/Drop; no shared resources"
        );
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !stopped.load(Ordering::SeqCst) && Instant::now() < deadline {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                stream.set_write_timeout(Some(Duration::from_secs(3)))?;
                let mut bytes = Vec::new();
                let mut buffer = [0; 2048];
                loop {
                    let count = stream.read(&mut buffer)?;
                    if count == 0 {
                        return Err(std::io::Error::other("Incomplete request"));
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.len() > 65536 {
                        return Err(std::io::Error::other("Oversized request"));
                    }
                    if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&bytes[..end]);
                        let length = header
                            .lines()
                            .find_map(|line| {
                                line.split_once(':')
                                    .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            let body = serde_json::from_slice(&bytes[end + 4..end + 4 + length])
                                .map_err(std::io::Error::other)?;
                            stream.write_all(&reply)?;
                            return Ok(Some(body));
                        }
                    }
                }
            }
            Ok(None)
        });
        Self {
            port,
            stop,
            worker: Some(worker),
        }
    }
    fn finish(mut self) -> Option<Value> {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.worker.take().unwrap().join().unwrap();
        eprintln!("P3 joined loopback receiver 127.0.0.1:{}; listener closed", self.port);
        result.unwrap()
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            match worker.join() {
                Ok(Ok(_)) => {}
                // Fallback runs during an already failing test. Preserve the
                // primary panic and expose secondary cleanup failure in its log.
                other => eprintln!("P3 receiver fallback cleanup failed at port {}: {other:?}", self.port),
            }
        }
    }
}

// Adapted oracle: nuwave/lighthouse 574cdcfe20331cb8bb8c3a82288a3d78f9656561,
// tests/Unit/Subscriptions/Broadcasters/EchoBroadcasterTest.php::testBroadcastChannelNameIsNotModified.
// Literal private-test-123 assertion; actual native transport replaces the PHP dispatch mock.
#[tokio::test]
async fn broadcast_channel_name_is_not_modified() {
    use laravel_lighthouse::subscriptions::SubscriptionBroadcaster;
    let receiver = Receiver::start();
    let endpoint = format!("http://127.0.0.1:{}", receiver.port);
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("BROADCAST_CONNECTION", "discard"),
            ("OTEL_SDK_DISABLED", "true"),
        ])
        .with_config(move |config, _| {
            config.database.default = "p3_literal_channel".into();
            config
                .database
                .add_connection("p3_literal_channel", ConnectionConfig::new("sqlite::memory:"));
            config.broadcasting.default = "p3_receiver".into();
            config.broadcasting.add_connection(
                "p3_receiver",
                Reverb::new("p3", "test-key", "test-signing-material").endpoint(endpoint),
            );
        })
        .create();
    let sent = app
        .scope(async || {
            laravel_lighthouse::integration::EchoBroadcaster
                .send("private-test-123", json!({"data":{"changed":"foo"}}))
                .await
        })
        .await;
    let received = receiver.finish();
    sent.unwrap();
    assert_eq!(received.unwrap()["channels"], json!(["private-test-123"]));
}

#[tokio::test]
async fn provider_queue_worker_delivers_through_native_cache_and_http() {
    use laravel::testing::MakesConsoleRequests;
    use laravel_lighthouse::{LighthouseServiceProvider, integration::NativeSubscriptionQueue};
    let receiver = Receiver::start();
    let endpoint = format!("http://127.0.0.1:{}", receiver.port);
    let queue = Arc::new(NativeSubscriptionQueue::new());
    let registered_queue = queue.clone();
    let app = Arc::new(
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "database"),
                ("BROADCAST_CONNECTION", "discard"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(move |config, _| {
                config.database.default = "p3_worker".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("p3_worker", connection);
                config.broadcasting.default = "p3_receiver".into();
                config.broadcasting.add_connection(
                    "p3_receiver",
                    Reverb::new("p3", "test-key", "test-signing-material").endpoint(endpoint),
                );
            })
            .with_providers(move |providers| {
                providers.add(LighthouseServiceProvider::new(
                    Lighthouse::new()
                        .schema_sdl(r#"type Query { foo: String } type Subscription { changed: String } type Mutation { publish: String @field(resolver: "Publish") @broadcast(subscription: "changed", shouldQueue: true) }"#)
                        .resolver("Publish",|_|async {Ok(json!("worker HTTP"))})
                        .subscription("changed", SubscriptionHandler::new())
                        .subscription_queue(registered_queue),
                ));
            })
            .create(),
    );
    queue.attach(&app).unwrap();
    app.scope(async || {
        laravel::db::default_connection().unwrap().query("CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, reserved_at TIMESTAMP(6), available_at TIMESTAMP(6) NOT NULL, created_at TIMESTAMP(6) NOT NULL)").statement().await.unwrap();
        laravel::db::default_connection().unwrap().query("CREATE TABLE failed_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, job_id VARCHAR(36) NOT NULL UNIQUE, connection VARCHAR(255) NOT NULL, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, error TEXT NOT NULL, failed_at TIMESTAMP(6) NOT NULL)").statement().await.unwrap();
    }).await;
    let receipt = app
        .post("/graphql")
        .json(json!({"query":"subscription { changed }"}))
        .await
        .json();
    let outcome = app.post("/graphql").json(json!({"query":"mutation { publish }"})).await;
    let worker = tokio::time::timeout(
        Duration::from_secs(15),
        app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
    )
    .await;
    let received = receiver.finish();
    outcome.assert_ok();
    assert_eq!(outcome.json(), json!({"data":{"publish":"worker HTTP"}}));
    worker.unwrap().assert_successful();
    let body = received.expect("native queue worker must reach native HTTP transport");
    assert_eq!(
        body["channels"],
        json!([receipt["extensions"]["lighthouse_subscriptions"]["channel"]])
    );
    assert_eq!(body["name"], "lighthouse-subscription");
    assert_eq!(
        serde_json::from_str::<Value>(body["data"].as_str().unwrap()).unwrap(),
        json!({"data":{"data":{"changed":"worker HTTP"}}})
    );
}

// Explicit live-adapter qualification, run by .github/ci/reverb-interop.py.
// Default tests do not silently substitute a synthetic receiver for this server.
#[tokio::test]
#[ignore = "requires the isolated native Reverb process managed by the interop runner"]
async fn real_native_reverb_delivers_queued_subscription() {
    use futures_util::{SinkExt, StreamExt};
    use laravel::testing::MakesConsoleRequests;
    use laravel_lighthouse::{LighthouseServiceProvider, integration::NativeSubscriptionQueue};
    use tokio_tungstenite::tungstenite::Message;
    let endpoint = std::env::var("LIGHTHOUSE_REVERB_TEST_ENDPOINT").expect("run the isolated interop runner");
    assert!(endpoint.starts_with("http://127.0.0.1:"));
    let queue = Arc::new(NativeSubscriptionQueue::new());
    let registered_queue = queue.clone();
    let allowed = Arc::new(AtomicBool::new(true));
    let decision = allowed.clone();
    let broadcaster = endpoint.clone();
    let app = Arc::new(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("CACHE_STORE","memory"),("SESSION_DRIVER","memory"),("QUEUE_CONNECTION","database"),("BROADCAST_CONNECTION","discard"),("OTEL_SDK_DISABLED","true")])
        .with_config(move |config, _| {
            config.database.default = "live_reverb".into();
            let mut connection = ConnectionConfig::new("sqlite::memory:"); connection.max_connections = 1;
            config.database.add_connection("live_reverb", connection);
            config.broadcasting.default = "live_reverb".into();
            config.broadcasting.add_connection("live_reverb", Reverb::new("p3", "test-key", "test-signing-material").endpoint(broadcaster));
        })
        .with_providers(move |providers| { providers.add(LighthouseServiceProvider::new(Lighthouse::new()
            .schema_sdl(r#"type Query { foo: String } type Subscription { changed: String } type Mutation { publish: String @field(resolver: "Publish") @broadcast(subscription: "changed", shouldQueue: true) }"#)
            .resolver("Publish", |_| async { Ok(json!("worker HTTP")) })
            .subscription("changed", SubscriptionHandler::new().authorize(move |_, _| { let allowed = decision.load(Ordering::SeqCst); async move { Ok(allowed) } }))
            .subscription_queue(registered_queue))); }).create());
    queue.attach(&app).unwrap();
    app.scope(async || {
        laravel::db::default_connection().unwrap().query("CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, reserved_at TIMESTAMP(6), available_at TIMESTAMP(6) NOT NULL, created_at TIMESTAMP(6) NOT NULL)").statement().await.unwrap();
        laravel::db::default_connection().unwrap().query("CREATE TABLE failed_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, job_id VARCHAR(36) NOT NULL UNIQUE, connection VARCHAR(255) NOT NULL, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, error TEXT NOT NULL, failed_at TIMESTAMP(6) NOT NULL)").statement().await.unwrap();
    }).await;
    let receipt = app
        .post("/graphql")
        .json(json!({"query":"subscription { changed }"}))
        .await;
    receipt.assert_ok();
    let receipt = receipt.json();
    let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .unwrap();
    let websocket = endpoint.replacen("http://", "ws://", 1);
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(format!(
            "{websocket}/app/test-key?protocol=7&client=rust-interop&version=1"
        )),
    )
    .await
    .unwrap()
    .unwrap();
    let established = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let established: Value = serde_json::from_str(established.to_text().unwrap()).unwrap();
    assert_eq!(established["event"], "pusher:connection_established");
    let data = if let Some(text) = established["data"].as_str() {
        serde_json::from_str::<Value>(text).unwrap()
    } else {
        established["data"].clone()
    };
    let grant = app
        .post("/graphql/subscriptions/native-auth")
        .json(json!({"channel_name":channel,"socket_id":data["socket_id"]}))
        .await;
    grant.assert_ok();
    let grant = grant.json();
    socket
        .send(Message::Text(
            json!({"event":"pusher:subscribe","data":{"channel":channel,"auth":grant["auth"]}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let joined = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let joined: Value = serde_json::from_str(joined.to_text().unwrap()).unwrap();
    assert_eq!(joined["event"], "pusher_internal:subscription_succeeded");
    assert_eq!(joined["channel"], channel);
    app.post("/graphql")
        .json(json!({"query":"mutation { publish }"}))
        .await
        .assert_ok();
    tokio::time::timeout(
        Duration::from_secs(15),
        app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
    )
    .await
    .unwrap()
    .assert_successful();
    let event = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let event: Value = serde_json::from_str(event.to_text().unwrap()).unwrap();
    assert_eq!(event["event"], "lighthouse-subscription");
    assert_eq!(event["channel"], channel);
    let payload = if let Some(text) = event["data"].as_str() {
        serde_json::from_str::<Value>(text).unwrap()
    } else {
        event["data"].clone()
    };
    assert_eq!(payload, json!({"data":{"data":{"changed":"worker HTTP"}}}));
    socket
        .send(Message::Text(
            json!({"event":"pusher:unsubscribe","data":{"channel":channel}})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    socket
        .send(Message::Text(
            json!({"event":"pusher:ping","data":{}}).to_string().into(),
        ))
        .await
        .unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let pong: Value = serde_json::from_str(pong.to_text().unwrap()).unwrap();
    assert_eq!(pong["event"], "pusher:pong");
    app.post("/graphql")
        .json(json!({"query":"mutation { publish }"}))
        .await
        .assert_ok();
    tokio::time::timeout(
        Duration::from_secs(15),
        app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
    )
    .await
    .unwrap()
    .assert_successful();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), socket.next())
            .await
            .is_err(),
        "unsubscribed socket received a broadcast"
    );
    allowed.store(false, Ordering::SeqCst);
    app.post("/graphql/subscriptions/native-auth")
        .json(json!({"channel_name":channel,"socket_id":data["socket_id"]}))
        .await
        .assert_status(403);
    socket.close(None).await.unwrap();
}

// Real HTTP refusal, not a broadcaster fake. Synthetic response credentials
// must not cross the package's debug/log/failed-job boundary.
#[tokio::test]
async fn native_http_refusal_is_sanitized_for_sync_and_worker_delivery() {
    use laravel::testing::MakesConsoleRequests;
    use laravel_lighthouse::{
        LighthouseServer, LighthouseServiceProvider, integration::NativeSubscriptionQueue,
        subscriptions::SubscriptionStorage,
    };
    use tracing::instrument::WithSubscriber;
    #[derive(laravel::db::FromRow)]
    struct Failed {
        error: String,
    }
    #[derive(laravel::db::FromRow)]
    struct Count {
        total: i64,
    }
    const SENTINEL: &str = "P3_SYNTHETIC_HTTP_CREDENTIAL_SENTINEL";
    for queued in [false, true] {
        let receiver = Receiver::with_response(403, SENTINEL);
        let endpoint = format!("http://127.0.0.1:{}", receiver.port);
        let queue = Arc::new(NativeSubscriptionQueue::new());
        let registered = queue.clone();
        let logs = PackageLogs::default();
        let store = Arc::new(laravel_lighthouse::integration::CacheSubscriptionStorage::new(
            "memory",
            "http-refusal",
            4,
        ));
        let configured_store = store.clone();
        let app=Arc::new(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([("APP_DEBUG","true"),("CACHE_STORE","memory"),("SESSION_DRIVER","memory"),
                ("QUEUE_CONNECTION","database"),("BROADCAST_CONNECTION","discard"),("OTEL_SDK_DISABLED","true")])
            .with_config(move |config,_| {
                config.database.default="http_refusal".into();
                let mut database=ConnectionConfig::new("sqlite::memory:");database.max_connections=1;
                config.database.add_connection("http_refusal",database);
                config.broadcasting.default="refusal".into();
                config.broadcasting.add_connection("refusal",Reverb::new("p3","test-key","test-signing-material").endpoint(endpoint));
            })
            .with_providers(move |providers| { providers.add(LighthouseServiceProvider::new(Lighthouse::new()
                .schema_sdl(format!("type Query {{ foo: String }} type Subscription {{ changed: String }} type Mutation {{ publish: String @field(resolver: \"Publish\") @broadcast(subscription: \"changed\", shouldQueue: {queued}) }}"))
                .resolver("Publish",|_|async {Ok(json!("refused payload"))})
                .subscription("changed",SubscriptionHandler::new())
                .subscription_storage(configured_store).subscription_queue(registered))); }).create());
        queue.attach(&app).unwrap();
        app.scope(async || {
            for sql in [
                "CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, reserved_at TIMESTAMP(6), available_at TIMESTAMP(6) NOT NULL, created_at TIMESTAMP(6) NOT NULL)",
                "CREATE TABLE failed_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, job_id VARCHAR(36) NOT NULL UNIQUE, connection VARCHAR(255) NOT NULL, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, error TEXT NOT NULL, failed_at TIMESTAMP(6) NOT NULL)"
            ] {laravel::db::default_connection().unwrap().query(sql).statement().await.unwrap();}
        }).await;
        let receipt = app
            .post("/graphql")
            .json(json!({"query":"subscription { changed }"}))
            .await
            .json();
        assert!(receipt["errors"].is_null());
        let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap()
            .to_owned();
        let response = async {
            app.post("/graphql")
                .json(json!({"query":"mutation { publish }"}))
                .await
                .json()
        }
        .with_subscriber(logs.clone())
        .await;
        if queued {
            assert_eq!(response, json!({"data":{"publish":"refused payload"}}));
            let worker = async {
                tokio::time::timeout(
                    Duration::from_secs(15),
                    app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
                )
                .await
                .unwrap()
            }
            .with_subscriber(logs.clone())
            .await;
            worker.assert_successful();
        } else {
            assert_eq!(response["errors"][0]["message"], "Internal server error");
            assert_eq!(
                response["errors"][0]["extensions"]["debugMessage"],
                "Native subscription broadcast failed"
            );
            assert!(!logs.0.lock().unwrap().is_empty());
        }
        let request = receiver.finish().expect("actual HTTP rejection reached transport");
        assert_eq!(request["channels"], json!([channel]));
        assert!(!response.to_string().contains(SENTINEL));
        assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
        assert!(!logs.0.lock().unwrap().contains(SENTINEL));
        app.scope(async || {
            let connection = laravel::db::default_connection().unwrap();
            let failures = connection
                .query("SELECT error FROM failed_jobs")
                .select_as::<Failed>()
                .await
                .unwrap();
            assert_eq!(failures.len(), usize::from(queued));
            for failure in failures {
                assert!(!failure.error.contains(SENTINEL));
                assert!(failure.error.contains("Lighthouse subscription delivery failed"));
            }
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
            let subscribers = store.topic("changed").await.unwrap();
            assert_eq!(subscribers.len(), 1, "delivery failure must not duplicate registration");
            assert_eq!(subscribers[0].channel, channel);
            // Resolve through the public provider too: the failed worker did not
            // construct another registration response or bypass its registered schema.
            let server = app.resolve::<LighthouseServer>().await;
            assert!(server.schema().tables().is_empty());
        })
        .await;
    }
}

#[tokio::test]
async fn native_echo_broadcaster_reaches_real_http_boundary() {
    let receiver = Receiver::start();
    let endpoint = format!("http://127.0.0.1:{}", receiver.port);
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("CACHE_STORE", "memory"),
            ("SESSION_DRIVER", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("BROADCAST_CONNECTION", "discard"),
            ("OTEL_SDK_DISABLED", "true"),
        ])
        .with_config(move |config, _| {
            config.database.default = "subscriptions_native".into();
            config
                .database
                .add_connection("subscriptions_native", ConnectionConfig::new("sqlite::memory:"));
            config.broadcasting.default = "p3_receiver".into();
            // Synthetic test-only protocol credentials; never read application credentials.
            config.broadcasting.add_connection(
                "p3_receiver",
                Reverb::new("p3", "test-key", "test-signing-material").endpoint(endpoint),
            );
        })
        .create();
    let result = app
        .scope(async || {
            let graphql = GraphQL::build(
                Lighthouse::new()
                    .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
                    .subscription("changed", SubscriptionHandler::new())
                    .subscription_broadcaster(Arc::new(laravel_lighthouse::integration::EchoBroadcaster)),
            )
            .unwrap();
            let context = Context::new(Arc::new(Empty));
            let receipt = graphql.execute_json("subscription { changed }", context.clone()).await;
            let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
                .as_str()
                .unwrap()
                .to_owned();
            (
                graphql
                    .broadcast("changed", json!("selected"), Some(false), context)
                    .await,
                channel,
            )
        })
        .await;
    let body = receiver.finish(); // Join/close resource before any assertion can unwind.
    result.0.unwrap();
    let body = body.expect("native HTTP request reached receiver");
    assert_eq!(body["channels"], json!([result.1]));
    assert_eq!(body["name"], "lighthouse-subscription");
    assert_eq!(
        serde_json::from_str::<Value>(body["data"].as_str().unwrap()).unwrap(),
        json!({"data":{"data":{"changed":"selected"}}})
    );
}
