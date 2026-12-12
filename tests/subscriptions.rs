//! Native subscription ports from nuwave/lighthouse v6.72.5,
//! commit 574cdcfe20331cb8bb8c3a82288a3d78f9656561. PHP classes become explicitly
//! registered Rust handlers. External adapters are identified separately below.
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
use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{
    Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Row, SubscriptionHandler,
};
use serde_json::{Value, json};
use std::sync::Arc;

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
fn context() -> Context {
    Context::new(Arc::new(Empty))
}
const SDL: &str = "type Query { foo: String } type Post { title: String! } type Subscription { onPostCreated: Post }";

// Port: tests/Integration/Subscriptions/SubscriptionTest.php::testSendsSubscriptionChannelInResponse.
// Native execution first; the additional HTTP port exercises the same receipt later.
#[tokio::test]
async fn sends_subscription_channel_in_response() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription("onPostCreated", SubscriptionHandler::new()),
    )
    .unwrap();
    let response = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    let channel = response["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .expect("channel receipt");
    assert!(!channel.is_empty());
    assert_eq!(
        response,
        json!({"data":{"onPostCreated":null},"extensions":{"lighthouse_subscriptions":{"channel":channel}}})
    );
}

#[derive(Default)]
struct Delivery(std::sync::Mutex<Vec<(String, Value)>>);
impl laravel_lighthouse::subscriptions::SubscriptionBroadcaster for Delivery {
    fn send<'a>(&'a self, channel: &'a str, response: Value) -> BoxFuture<'a, laravel_lighthouse::Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().push((channel.to_owned(), response));
            Ok(())
        })
    }
}
// Ports: Integration/Subscriptions/SubscriptionTest.php::testBroadcastSubscriptions,
// Unit/Subscriptions/SubscriptionTest.php::testBroadcastSubscriptionFromField,
// Broadcast/BroadcastDBTest.php::testBroadcastsFromPhp. Payload assertion replaces dispatch spy.
#[tokio::test]
async fn broadcasts_selected_payload_programmatically() {
    let delivered = Arc::new(Delivery::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription("onPostCreated", SubscriptionHandler::new())
            .subscription_broadcaster(delivered.clone()),
    )
    .unwrap();
    let receipt = graphql
        .execute_json("subscription { visible: onPostCreated { title } }", context())
        .await;
    let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .unwrap();
    graphql
        .broadcast(
            "onPostCreated",
            json!({"title":"Foobar","unselected":"not delivered"}),
            Some(false),
            context(),
        )
        .await
        .unwrap();
    assert_eq!(
        *delivered.0.lock().unwrap(),
        vec![(channel.to_owned(), json!({"data":{"visible":{"title":"Foobar"}}}))]
    );
}

// Additional Rust characterization of engine d1936e1's event-error correction.
// Same failing Encoded codec as review_regressions.rs: real package registration,
// completion and publication; only the external delivery transport is recorded.
#[tokio::test]
async fn scalar_item_error_survives_publication_and_does_not_taint_next_event() {
    let delivered = Arc::new(Delivery::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("scalar Encoded type Query { foo: String } type Subscription { changed: [Encoded] }")
            .scalar_codec(
                "Encoded",
                laravel_lighthouse::ScalarCodec::new(
                    |_| unreachable!("output-only fixture"),
                    |domain| {
                        domain
                            .as_i64()
                            .map(|n| async_graphql::Value::String(format!("n:{n}")))
                            .ok_or_else(|| laravel_lighthouse::Error::internal("private invalid scalar domain"))
                    },
                ),
            )
            .subscription("changed", SubscriptionHandler::new())
            .subscription_broadcaster(delivered.clone()),
    )
    .unwrap();
    let receipt = graphql
        .execute_json("subscription { visible: changed }", context())
        .await;
    let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .expect("registration receipt");
    assert!(receipt["errors"].is_null(), "{receipt}");
    for payload in [json!([42, "invalid", 7]), json!([9, 3])] {
        assert_eq!(
            graphql
                .broadcast("changed", payload, Some(false), context())
                .await
                .unwrap(),
            laravel_lighthouse::subscriptions::BroadcastOutcome::Delivered { count: 1 }
        );
    }
    let messages = delivered.0.lock().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].0, channel);
    let failed = &messages[0].1;
    assert_eq!(failed["data"], json!({"visible":["n:42",null,"n:7"]}));
    assert_eq!(failed["errors"].as_array().unwrap().len(), 1, "{failed}");
    assert_eq!(failed["errors"][0]["message"], "Internal server error");
    assert_eq!(failed["errors"][0]["path"], json!(["visible", 1]));
    assert!(failed["extensions"]["lighthouse_subscriptions"].is_null());
    assert!(!failed.to_string().contains("private invalid scalar domain"));
    assert_eq!(
        messages[1],
        (channel.to_owned(), json!({"data":{"visible":["n:9","n:3"]}}))
    );
}

// Additional Rust supplied-AST control: delivery restores a stored document with
// empty source text; disabling caches must not disable its complexity limit.
#[tokio::test]
async fn delivery_limits_follow_retained_document_without_source() {
    use laravel_lighthouse::subscriptions::MemorySubscriptionStorage;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let store = Arc::new(MemorySubscriptionStorage::new(4));
    let delivered = Arc::new(Delivery::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let build = |limit| {
        let effects = Arc::clone(&calls);
        let mut lighthouse = Lighthouse::new()
            .schema_sdl(r#"type Query { foo: String } type Post { title: String @field(resolver: "Title") } type Subscription { changed: Post }"#)
            .document_cache(laravel_lighthouse::DocumentCacheConfig {
                query_enabled: false, validation_enabled: false, ..Default::default()
            })
            .subscription("changed", SubscriptionHandler::new())
            .subscription_storage(store.clone())
            .subscription_broadcaster(delivered.clone())
            .resolver("Title", move |_| {
                effects.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!("Foobar")) }
            });
        lighthouse.settings_mut().max_query_complexity = Some(limit);
        GraphQL::build(lighthouse).unwrap()
    };
    let registration = build(2)
        .execute_json("subscription { visible: changed { title } }", context())
        .await;
    let channel = registration["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .expect("registration receipt");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    build(1)
        .broadcast("changed", json!({}), Some(false), context())
        .await
        .unwrap();
    let messages = delivered.0.lock().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, channel);
    assert_eq!(
        messages[0].1["errors"][0]["message"],
        "Max query complexity should be 1 but got 2."
    );
    assert!(messages[0].1["data"].is_null());
    assert!(messages[0].1["extensions"]["lighthouse_subscriptions"].is_null());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "limit rejects before delivery resolver"
    );
}

// Additional security control for PHP SubscriptionResolverProvider::can BEFORE storage.
#[tokio::test]
async fn denied_registration_persists_nothing() {
    use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
    let store = Arc::new(MemorySubscriptionStorage::new(4));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription_storage(store.clone())
            .subscription("onPostCreated", SubscriptionHandler::new().can(|_| async { Ok(false) })),
    )
    .unwrap();
    let response = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    assert_eq!(response["errors"][0]["message"], "Unauthorized subscription request");
    assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
    assert!(store.topic("onPostCreated").await.unwrap().is_empty());
}

// Port: Integration/Subscriptions/SubscriptionTest.php::testWithGuard.
// Additional native isolation: two users, publisher logged out, explicit attribute allowlist.
#[tokio::test]
async fn restores_each_subscriber_context_after_publisher_logout() {
    use laravel_lighthouse::{
        AuthUser,
        subscriptions::{AllowlistedContext, MemorySubscriptionStorage, SubscriptionStorage},
    };
    let store = Arc::new(MemorySubscriptionStorage::new(4));
    let delivered = Arc::new(Delivery::default());
    let graphql=GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: String } type Post { body: String @guard owner: Int @field(resolver: \"Owner\") } type Subscription { onPostCreated: Post }")
        .resolver("Owner",|info|async move{Ok(info.context.user().unwrap().attributes()["id"].clone())})
        .subscription("onPostCreated",SubscriptionHandler::new())
        .subscription_storage(store.clone()).subscription_broadcaster(delivered.clone())
        .subscription_context(Arc::new(AllowlistedContext::new(["id"])))).unwrap();
    let mut registered = Vec::new();
    for id in [1, 2] {
        let user = AuthUser::new(
            json!({"id":id,"not_allowlisted":"private attribute"})
                .as_object()
                .unwrap()
                .clone(),
            id,
        );
        let receipt = graphql
            .execute_json(
                "subscription { onPostCreated { body owner } }",
                context().with_user(Some(user)),
            )
            .await;
        assert!(receipt["errors"].is_null(), "{receipt}");
        registered.push((
            id,
            receipt["extensions"]["lighthouse_subscriptions"]["channel"]
                .as_str()
                .unwrap()
                .to_owned(),
        ));
    }
    assert_eq!(store.topic("onPostCreated").await.unwrap().len(), 2);
    for (id, channel) in &registered {
        assert_eq!(
            store.get(channel).await.unwrap().unwrap().context,
            json!({"user":{"id":id}})
        );
    }
    graphql
        .broadcast("onPostCreated", json!({"body":"bar"}), Some(false), context())
        .await
        .unwrap();
    let messages = delivered.0.lock().unwrap();
    assert_eq!(messages.len(), 2);
    for (id, channel) in registered {
        let message = messages.iter().find(|(target, _)| target == &channel).unwrap();
        assert_eq!(message.1, json!({"data":{"onPostCreated":{"body":"bar","owner":id}}}));
    }
}

// Additional native filter control, from SubscriptionBroadcaster::broadcast ordering.
#[tokio::test]
async fn rejected_filter_never_delivers() {
    let delivered = Arc::new(Delivery::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String } type Subscription { changed(id: Int!): String }")
            .subscription(
                "changed",
                SubscriptionHandler::new()
                    .filter(|subscriber, payload| async move { Ok(subscriber.args["id"] == payload["id"]) }),
            )
            .subscription_broadcaster(delivered.clone()),
    )
    .unwrap();
    graphql.execute_json("subscription { changed(id: 1) }", context()).await;
    graphql
        .broadcast("changed", json!({"id":2}), Some(false), context())
        .await
        .unwrap();
    assert!(delivered.0.lock().unwrap().is_empty());
}

// Ports: Broadcast/BroadcastDBTest.php::testBroadcastsFromSchema and
// Unit/Subscriptions/SubscriptionTest.php::testBroadcastProgrammaticallyRegisteredSubscription.
// Explicit callback names replace PHP class/container discovery. No DB mutation emulation.
#[tokio::test]
async fn schema_broadcast_uses_explicit_native_subscription_handler() {
    let delivered = Arc::new(Delivery::default());
    let graphql=GraphQL::build(Lighthouse::new().schema_sdl(r#"
        type Query { foo: String }
        type Post { title: String! }
        type Subscription { onPostCreated: Post @subscription(class: "Created") }
        type Mutation { createPost: Post @field(resolver: "Create") @broadcast(subscription: "onPostCreated", shouldQueue: false) }
    "#).subscription("Created",SubscriptionHandler::new())
        .resolver("Create",|_|async{Ok(json!({"title":"Foobar","unselected":"omit"}))})
        .subscription_broadcaster(delivered.clone())).unwrap();
    let receipt = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    assert!(receipt["errors"].is_null(), "{receipt}");
    let mutation = graphql
        .execute_json("mutation { createPost { title } }", context())
        .await;
    assert_eq!(mutation, json!({"data":{"createPost":{"title":"Foobar"}}}));
    let messages = delivered.0.lock().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].1, json!({"data":{"onPostCreated":{"title":"Foobar"}}}));
}

// Additional native callback contract: defaults/variables/selected operation survive storage.
#[tokio::test]
async fn handler_resolves_with_stored_variables_and_operation() {
    let delivered = Arc::new(Delivery::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                "type Query { foo: String } type Subscription { changed(id: Int!, suffix: String = \"!\"): String }",
            )
            .subscription(
                "Changed",
                SubscriptionHandler::new().resolve(|payload, info| async move {
                    Ok(json!(format!(
                        "{}:{}{}",
                        payload.as_str().unwrap(),
                        info.args["id"],
                        info.args["suffix"].as_str().unwrap()
                    )))
                }),
            )
            .subscription_broadcaster(delivered.clone()),
    )
    .unwrap();
    let receipt = graphql
        .execute_json(
            laravel_lighthouse::Request::new(
                "subscription First { changed(id: 9) } subscription Second($id: Int!) { visible: changed(id: $id) }",
            )
            .operation_name("Second")
            .variables(laravel_lighthouse::Variables::from_json(json!({"id":7}))),
            context(),
        )
        .await;
    assert_eq!(receipt["data"], json!({"visible":null}));
    graphql
        .broadcast("changed", json!("payload"), Some(false), context())
        .await
        .unwrap();
    assert_eq!(
        delivered.0.lock().unwrap()[0].1,
        json!({"data":{"visible":"payload:7!"}})
    );
}

// Additional Rust stage/error controls. No original PHP dispatch/mock assertion is relabeled as delivery proof.
#[tokio::test]
async fn queue_defaults_overrides_and_failures_preserve_completion_stage() {
    use laravel_lighthouse::subscriptions::{BroadcastOutcome, SubscriptionQueue};
    #[derive(Default)]
    struct Queue(std::sync::Mutex<Vec<(String, Value)>>);
    impl SubscriptionQueue for Queue {
        fn enqueue(&self, field: String, payload: Value) -> BoxFuture<'_, laravel_lighthouse::Result<String>> {
            Box::pin(async move {
                if payload == json!("reject") {
                    return Err(laravel_lighthouse::Error::client("enqueue rejected"));
                }
                self.0.lock().unwrap().push((field, payload));
                Ok("job-1".into())
            })
        }
    }
    let queue = Arc::new(Queue::default());
    let delivered = Arc::new(Delivery::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
            .subscription("changed", SubscriptionHandler::new())
            .subscription_queue(queue.clone())
            .queue_subscriptions(true)
            .subscription_broadcaster(delivered.clone()),
    )
    .unwrap();
    graphql.execute_json("subscription { changed }", context()).await;
    assert_eq!(
        graphql
            .broadcast("changed", json!("default"), None, context())
            .await
            .unwrap(),
        BroadcastOutcome::Queued { job_id: "job-1".into() }
    );
    assert!(delivered.0.lock().unwrap().is_empty());
    assert_eq!(
        graphql
            .broadcast("changed", json!("sync"), Some(false), context())
            .await
            .unwrap(),
        BroadcastOutcome::Delivered { count: 1 }
    );
    assert_eq!(queue.0.lock().unwrap().len(), 1);
    assert!(
        graphql
            .broadcast("changed", json!("reject"), Some(true), context())
            .await
            .is_err()
    );
    assert_eq!(delivered.0.lock().unwrap().len(), 1);
    // Original Unit/Subscriptions/SubscriptionTest.php invalid-field and missing-root exception contracts.
    assert!(
        graphql
            .broadcast("unknownField", json!(null), Some(false), context())
            .await
            .is_err()
    );
    let no_root = GraphQL::build(Lighthouse::new().schema_sdl("type Query { foo: String }")).unwrap();
    assert!(
        no_root
            .broadcast("missingRoot", json!(null), None, context())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn channel_authorization_never_uses_registration_or_publisher_authentication() {
    use laravel_lighthouse::{
        AuthUser,
        subscriptions::{AllowlistedContext, MemorySubscriptionStorage, SubscriptionStorage},
    };
    let store = Arc::new(MemorySubscriptionStorage::new(4));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription_storage(store.clone())
            .subscription_context(Arc::new(AllowlistedContext::new(["id"])))
            .subscription(
                "onPostCreated",
                SubscriptionHandler::new().authorize(move |subscriber, current| {
                    observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move {
                        Ok(current
                            .user()
                            .is_some_and(|user| user.attributes()["id"] == subscriber.context["user"]["id"]))
                    }
                }),
            ),
    )
    .unwrap();
    let actor = |id| context().with_user(Some(AuthUser::new(json!({"id":id}).as_object().unwrap().clone(), id)));
    let receipt = graphql
        .execute_json("subscription { onPostCreated { title } }", actor(1))
        .await;
    let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(graphql.authorize_subscription(channel, actor(1)).await.unwrap());
    assert!(!graphql.authorize_subscription(channel, actor(2)).await.unwrap());
    assert!(store.get(channel).await.unwrap().is_none());
    assert!(!graphql.authorize_subscription(channel, actor(1)).await.unwrap());
}

// Additional deterministic core retention control. Topic cleanup must share expiry/deletion.
#[tokio::test]
async fn memory_storage_expiry_removes_channel_and_topic_membership() {
    use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
    use std::time::Duration;
    let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let clock = now.clone();
    let store = Arc::new(MemorySubscriptionStorage::with_clock(1, move || {
        Duration::from_secs(clock.load(std::sync::atomic::Ordering::SeqCst))
    }));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription_storage(store.clone())
            .subscription_ttl(Duration::from_secs(5))
            .subscription(
                "onPostCreated",
                SubscriptionHandler::new().authorize(|_, _| async { Ok(true) }),
            ),
    )
    .unwrap();
    let receipt = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .unwrap();
    assert_eq!(store.topic("onPostCreated").await.unwrap().len(), 1);
    assert!(graphql.authorize_subscription(channel, context()).await.unwrap());
    now.store(5, std::sync::atomic::Ordering::SeqCst);
    assert!(store.get(channel).await.unwrap().is_none());
    assert!(store.topic("onPostCreated").await.unwrap().is_empty());
    assert!(!graphql.authorize_subscription(channel, context()).await.unwrap());
    let second = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    assert!(second["errors"].is_null());
}

// Additional native privacy control: channel enumeration must not expose process/counter IDs.
#[tokio::test]
async fn channels_use_opaque_os_random_identities() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription("onPostCreated", SubscriptionHandler::new()),
    )
    .unwrap();
    let mut channels = std::collections::HashSet::new();
    for _ in 0..4 {
        let receipt = graphql
            .execute_json("subscription { onPostCreated { title } }", context())
            .await;
        let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap();
        let identity = channel.strip_prefix("private-lighthouse.").unwrap();
        assert_eq!(identity.len(), 32);
        assert!(
            identity
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert!(channels.insert(channel.to_owned()));
    }
}

// Additional direct adapter admission control: public storage APIs enforce record bounds too.
#[tokio::test]
async fn storage_rejects_oversized_records_before_retention() {
    use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
    let source = Arc::new(MemorySubscriptionStorage::new(2));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription_storage(source.clone())
            .subscription("onPostCreated", SubscriptionHandler::new()),
    )
    .unwrap();
    let receipt = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
        .as_str()
        .unwrap();
    let mut oversized = source.get(channel).await.unwrap().unwrap();
    oversized.channel = "private-oversized".into();
    oversized.context = json!("x".repeat(65537));
    assert!(
        source
            .insert(oversized, std::time::Duration::from_secs(5))
            .await
            .is_err()
    );
    assert_eq!(source.topic("onPostCreated").await.unwrap().len(), 1);
}

// Additional bounded-work control; paused Tokio clock, no sleeps or detached task.
#[tokio::test(start_paused = true)]
async fn pending_registration_callback_has_an_operation_deadline() {
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(SDL).subscription(
        "onPostCreated",
        SubscriptionHandler::new().can(|_| std::future::pending::<laravel_lighthouse::Result<bool>>()),
    ))
    .unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(31),
        graphql.execute_json("subscription { onPostCreated { title } }", context()),
    )
    .await
    .expect("subscription callback must stop within its own budget");
    assert_eq!(response["errors"][0]["message"], "Internal server error");
    assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
}

// Review regression: middleware may reject after the actual resolver returns.
#[tokio::test]
async fn rejected_post_next_middleware_never_commits_registration() {
    use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
    let store = Arc::new(MemorySubscriptionStorage::new(2));
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription_storage(store.clone())
            .subscription("onPostCreated", SubscriptionHandler::new())
            .field_middleware(|info, next| {
                Box::pin(async move {
                    next.run(info).await?;
                    Err(laravel_lighthouse::Error::client("post-next denied"))
                })
            }),
    )
    .unwrap();
    let response = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    assert_eq!(response["errors"][0]["message"], "post-next denied");
    assert!(
        response["extensions"]["lighthouse_subscriptions"].is_null(),
        "rejected setup issued a receipt: {response}"
    );
    assert!(
        store.topic("onPostCreated").await.unwrap().is_empty(),
        "rejected setup persisted a subscriber"
    );
}

#[test]
fn subscription_setup_rejects_resolved_object_authorization() {
    for directive in [
        "@canResolved(ability: \"view\")",
        "@can(ability: \"view\", resolved: true)",
    ] {
        let result = GraphQL::build(Lighthouse::new()
            .schema_sdl(format!("type Query {{ foo: String }} type Post {{ title: String! }} type Subscription {{ onPostCreated: Post {directive} }}"))
            .subscription("onPostCreated", SubscriptionHandler::new())
            .gate("view", |_| async { Ok(false) }));
        assert!(
            result.is_err(),
            "null setup cannot evaluate resolved-object authorization: {directive}"
        );
    }
}

// Characterization after deferred commit: downstream lifecycle cannot bless rejected setup.
#[tokio::test]
async fn lifecycle_completion_must_succeed_before_registration_commit() {
    use laravel_lighthouse::{
        lifecycle::ExecutionHooks,
        subscriptions::{MemorySubscriptionStorage, SubscriptionStorage},
    };
    for stage in 0..3 {
        let store = Arc::new(MemorySubscriptionStorage::new(2));
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(SDL)
                .subscription_storage(store.clone())
                .subscription("onPostCreated", SubscriptionHandler::new())
                .lifecycle(move || {
                    ExecutionHooks::new()
                        .manipulate_result(move |event| {
                            Box::pin(async move {
                                if stage == 0 {
                                    return Err(laravel_lighthouse::Error::client("result rejected"));
                                }
                                if stage == 1 {
                                    event.response.data = async_graphql::value!({"replaced":true});
                                }
                                Ok(())
                            })
                        })
                        .end_execution(move |_| {
                            Box::pin(async move {
                                if stage == 2 {
                                    Err(laravel_lighthouse::Error::client("end rejected"))
                                } else {
                                    Ok(())
                                }
                            })
                        })
                }),
        )
        .unwrap();
        let response = graphql
            .execute_json("subscription { onPostCreated { title } }", context())
            .await;
        assert!(
            response["errors"].is_array(),
            "replaced/rejected setup succeeded: {response}"
        );
        assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
        assert!(store.topic("onPostCreated").await.unwrap().is_empty());
    }
}

// Additional native middleware safety: an uncalled continuation is not a registration.
#[tokio::test]
async fn short_circuiting_middleware_cannot_fabricate_a_registration() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription("onPostCreated", SubscriptionHandler::new())
            .field_middleware(|_, _| Box::pin(async { Ok(Value::Null) })),
    )
    .unwrap();
    let response = graphql
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    assert_eq!(response["errors"][0]["message"], "Internal server error");
    assert!(response["extensions"]["lighthouse_subscriptions"].is_null());
}

#[test]
fn subscription_root_is_not_a_model_table() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
            .subscription("changed", SubscriptionHandler::new()),
    )
    .unwrap();
    assert!(
        graphql.tables().is_empty(),
        "subscription root must not trigger model-table introspection"
    );
}

#[tokio::test]
async fn nested_schema_execution_does_not_inherit_registration_receipts() {
    let inner = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int @field(resolver: \"Foo\") }")
            .resolver("Foo", |_| async { Ok(json!(42)) }),
    )
    .unwrap();
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observations = observed.clone();
    let outer = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(SDL)
            .subscription("onPostCreated", SubscriptionHandler::new())
            .field_middleware(move |info, next| {
                let inner = inner.clone();
                let observed = observations.clone();
                Box::pin(async move {
                    let saved = info.context.clone();
                    let result = next.run(info).await?;
                    let nested = inner.execute_json("{ foo }", saved).await;
                    observed.lock().unwrap().push(nested);
                    Ok(result)
                })
            }),
    )
    .unwrap();
    let receipt = outer
        .execute_json("subscription { onPostCreated { title } }", context())
        .await;
    assert!(receipt["errors"].is_null());
    assert_eq!(*observed.lock().unwrap(), vec![json!({"data":{"foo":42}})]);
}

// Port: Unit/Subscriptions/SubscriptionTest.php::testBroadcastProgrammaticallyRegisteredSubscription.
// The pinned PHP TestCase has only its placeholder Query, no Subscription root.
#[tokio::test]
async fn programmatic_name_dispatches_without_an_sdl_subscription_root() {
    use laravel_lighthouse::subscriptions::{BroadcastOutcome, SubscriptionQueue};
    #[derive(Default)]
    struct Queue(std::sync::Mutex<Vec<(String, Value)>>);
    impl SubscriptionQueue for Queue {
        fn enqueue(&self, field: String, payload: Value) -> BoxFuture<'_, laravel_lighthouse::Result<String>> {
            Box::pin(async move {
                self.0.lock().unwrap().push((field, payload));
                Ok("registered-job".into())
            })
        }
    }
    let queue = Arc::new(Queue::default());
    let delivered = Arc::new(Delivery::default());
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl("type Query { foo: Int }")
            .subscription("onPostCreated", SubscriptionHandler::new())
            .subscription_queue(queue.clone())
            .subscription_broadcaster(delivered.clone()),
    )
    .unwrap();
    assert_eq!(
        graphql
            .broadcast("onPostCreated", json!(1), Some(true), context())
            .await
            .unwrap(),
        BroadcastOutcome::Queued {
            job_id: "registered-job".into()
        }
    );
    assert_eq!(*queue.0.lock().unwrap(), vec![("onPostCreated".to_owned(), json!(1))]);
    assert_eq!(
        graphql
            .broadcast("onPostCreated", json!(1), Some(false), context())
            .await
            .unwrap(),
        BroadcastOutcome::Delivered { count: 0 }
    );
    assert!(
        delivered.0.lock().unwrap().is_empty(),
        "no SDL subscriber operations exist"
    );
    assert!(
        graphql
            .broadcast("unknown", json!(1), Some(false), context())
            .await
            .is_err()
    );
}

#[cfg(feature = "laravel")]
mod http {
    use super::*;
    use laravel::config::database::ConnectionConfig;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::LighthouseServiceProvider;
    fn application(lighthouse: Lighthouse) -> laravel::foundation::ApplicationBuilder {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "sync"),
                ("BROADCAST_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "memory"),
                ("FEATURE_STORE", "memory"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(|config, _| {
                config.database.default = "subscriptions".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("subscriptions", connection);
            })
            .with_providers(move |providers| {
                providers.add(LighthouseServiceProvider::new(lighthouse));
            })
    }
    // Ports: EchoBroadcaster/AuthorizeRequestsTest.php::testEchoClientAuthorizesSuccessfully,
    // testEchoClientAuthorizesPresenceChannelForBackwardCompatibility,
    // testEchoClientAuthorizationFailsOtherThanPresenceChannel, testEchoClientAuthorizeFails,
    // testEchoClientAuthorizeFailsAfterDelete. Rust callback replaces PHP class authorization.
    #[laravel::test]
    async fn channel_authorization_is_separate_and_deleted_channels_are_denied() {
        use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
        let store = Arc::new(MemorySubscriptionStorage::new(4));
        let app = application(
            Lighthouse::new()
                .schema_sdl(SDL)
                .subscription_storage(store.clone())
                .subscription(
                    "onPostCreated",
                    SubscriptionHandler::new().authorize(|_, _| async { Ok(true) }),
                ),
        )
        .create();
        let receipt = app
            .post("/graphql")
            .json(json!({"query":"subscription { onPostCreated { title } }"}))
            .await
            .json();
        let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap();
        for accepted in [channel.to_owned(), format!("presence-{channel}")] {
            let response = app
                .post("/graphql/subscriptions/auth")
                .json(json!({"channel_name":accepted,"socket_id":"1.2"}))
                .await;
            response.assert_ok();
            assert!(response.json()["channel_data"]["user_id"].is_string());
            assert_eq!(response.json()["channel_data"]["user_info"], json!({}));
        }
        for denied in [
            format!("anything-before-{channel}"),
            format!("{channel}plain-wrong"),
            "unknown".into(),
        ] {
            app.post("/graphql/subscriptions/auth")
                .json(json!({"channel_name":denied}))
                .await
                .assert_status(403);
        }
        store.delete(channel).await.unwrap();
        app.post("/graphql/subscriptions/auth")
            .json(json!({"channel_name":channel}))
            .await
            .assert_status(403);
    }

    // Ports: Integration/Subscriptions/SubscriptionTest.php::testGraphQLSubscriptionAuthorized
    // and testGraphQLSubscriptionNotAuthorized. Explicit native callbacks replace PHP user-name fixtures.
    #[laravel::test]
    async fn denied_channel_grant_does_not_mean_denied_registration() {
        use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
        let store = Arc::new(MemorySubscriptionStorage::new(2));
        let app = application(
            Lighthouse::new()
                .schema_sdl(SDL)
                .subscription_storage(store.clone())
                .subscription(
                    "onPostCreated",
                    SubscriptionHandler::new().authorize(|_, _| async { Ok(false) }),
                ),
        )
        .create();
        let receipt = app
            .post("/graphql")
            .json(json!({"query":"subscription { onPostCreated { title } }"}))
            .await
            .json();
        let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap();
        assert!(store.get(channel).await.unwrap().is_some());
        app.post("/graphql/subscriptions/auth")
            .json(json!({"channel_name":channel}))
            .await
            .assert_status(403);
        assert!(store.get(channel).await.unwrap().is_none());
    }

    // Additional native Reverb grant: real framework Channels signer, no auth/broadcast fake.
    #[laravel::test]
    async fn native_private_channels_require_a_signed_authorized_grant() {
        use laravel_lighthouse::subscriptions::{MemorySubscriptionStorage, SubscriptionStorage};
        use std::sync::atomic::{AtomicBool, Ordering};
        let store = Arc::new(MemorySubscriptionStorage::new(4));
        let allowed = Arc::new(AtomicBool::new(true));
        let decision = allowed.clone();
        let app = application(
            Lighthouse::new()
                .schema_sdl(SDL)
                .subscription_storage(store.clone())
                .subscription(
                    "onPostCreated",
                    SubscriptionHandler::new().authorize(move |_, _| {
                        let allowed = decision.load(Ordering::SeqCst);
                        async move { Ok(allowed) }
                    }),
                ),
        )
        .with_config(|config, _| {
            config.broadcasting.default = "p3_auth".into();
            config.broadcasting.add_connection(
                "p3_auth",
                laravel::config::broadcasting::Reverb::new("p3", "test-key", "test-signing-material")
                    .endpoint("http://127.0.0.1:1"),
            );
        })
        .create();
        let receipt = app
            .post("/graphql")
            .json(json!({"query":"subscription { onPostCreated { title } }"}))
            .await
            .json();
        let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap();
        assert!(channel.starts_with("private-lighthouse."));
        // Independent RFC 2104/SHA-256 vectors from Python stdlib hmac with
        // synthetic signing material; never call the framework signer as oracle.
        for known in ["private-lighthouse.binding-a", "private-lighthouse.binding-b"] {
            let mut subscriber = store.get(channel).await.unwrap().unwrap();
            subscriber.channel = known.into();
            store
                .insert(subscriber, std::time::Duration::from_secs(30))
                .await
                .unwrap();
        }
        for (known, socket, expected) in [
            (
                "private-lighthouse.binding-a",
                "1.2",
                "test-key:13b3db92ad6ae5ab97a5e4ba9989efccacd8d163cb85c3f6f7e83f086f7029cf",
            ),
            (
                "private-lighthouse.binding-a",
                "3.4",
                "test-key:df82ea047cc351c58bc35bd6bfc424e931dfffb8205022ebfc14a055307789d9",
            ),
            (
                "private-lighthouse.binding-b",
                "1.2",
                "test-key:48882b354f558ac4e5fc51a47379f23050b70087b73a17d81a5ab21861fb07a5",
            ),
            (
                "private-lighthouse.binding-b",
                "3.4",
                "test-key:9a64736146827dec9340aa31870a2214b4edc45a915f11d582c018969cc85e1e",
            ),
        ] {
            let response = app
                .post("/graphql/subscriptions/native-auth")
                .json(json!({"channel_name":known,"socket_id":socket}))
                .await;
            response.assert_ok();
            assert_eq!(response.json(), json!({"auth":expected}));
        }
        for socket in ["", "malformed", "1.2:forged"] {
            app.post("/graphql/subscriptions/native-auth")
                .json(json!({"channel_name":"private-lighthouse.binding-a","socket_id":socket}))
                .await
                .assert_status(400);
        }
        app.post("/graphql/subscriptions/native-auth")
            .json(json!({"channel_name":"private-lighthouse.unknown","socket_id":"1.2"}))
            .await
            .assert_status(403);
        allowed.store(false, Ordering::SeqCst);
        app.post("/graphql/subscriptions/native-auth")
            .json(json!({"channel_name":"private-lighthouse.binding-a","socket_id":"1.2"}))
            .await
            .assert_status(403);
        assert!(store.get("private-lighthouse.binding-a").await.unwrap().is_none());
    }

    // Ports: Unit/Subscriptions/Storage/CacheStorageManagerTest.php::testStoreAndRetrieveByChannel,
    // testStoreAndRetrieveByTopics, testDeleteSubscribersInCache. Additional capacity/expiry controls.
    // Real native cache Repository and lock, using an app-isolated memory store, not a store fake.
    #[laravel::test]
    async fn native_cache_round_trips_topics_deletion_and_expiry() {
        use laravel_lighthouse::integration::CacheSubscriptionStorage;
        use laravel_lighthouse::{LighthouseServer, subscriptions::SubscriptionStorage};
        let store = Arc::new(CacheSubscriptionStorage::new("memory", "p3-cache-port", 2));
        let app = application(
            Lighthouse::new()
                .schema_sdl(SDL)
                .subscription_storage(store.clone())
                .subscription("onPostCreated", SubscriptionHandler::new()),
        )
        .create();
        let receipt = app
            .post("/graphql")
            .json(json!({"query":"subscription { onPostCreated { title } }"}))
            .await
            .json();
        let channel = receipt["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .expect("persisted registration");
        app.scope(async || {
            let other = CacheSubscriptionStorage::new("memory", "p3-cache-port", 2);
            let subscriber = other.get(channel).await.unwrap().expect("native cache round trip");
            let expected_document =
                async_graphql::parser::parse_query("subscription { onPostCreated { title } }").unwrap();
            assert_eq!(
                serde_json::to_value(&subscriber.document).unwrap(),
                serde_json::to_value(expected_document).unwrap()
            );
            assert_eq!(subscriber.channel, channel);
            assert_eq!(other.topic("onPostCreated").await.unwrap().len(), 1);
            assert!(other.topic("different").await.unwrap().is_empty());
            let mut second = subscriber.clone();
            second.channel = "private-test-123".into();
            other
                .insert(second.clone(), std::time::Duration::from_secs(5))
                .await
                .unwrap();
            let mut excess = second;
            excess.channel = "private-excess".into();
            assert!(other.insert(excess, std::time::Duration::from_secs(5)).await.is_err());
            other.delete(channel).await.unwrap();
            assert!(other.get(channel).await.unwrap().is_none());
            assert_eq!(other.topic("onPostCreated").await.unwrap().len(), 1);
        })
        .await;
        app.travel(std::time::Duration::from_secs(6));
        app.scope(async || {
            assert!(store.topic("onPostCreated").await.unwrap().is_empty());
            assert!(store.get("private-test-123").await.unwrap().is_none());
        })
        .await;
        let server = app.resolve::<LighthouseServer>().await;
        app.scope(async || {
            assert!(
                !server
                    .schema()
                    .authorize_subscription(channel, context())
                    .await
                    .unwrap()
            );
        })
        .await;
    }

    // Ports: CacheStorageManagerTest.php::testStoreAndRetrieveByTopics and
    // testDeleteSubscribersInCache, retaining the original 2-foo/1-bar cardinalities.
    #[laravel::test]
    async fn native_cache_separates_two_topics_and_deletes_all_members() {
        use laravel_lighthouse::{integration::CacheSubscriptionStorage, subscriptions::SubscriptionStorage};
        let store = Arc::new(CacheSubscriptionStorage::new("memory", "p3-two-topics", 3));
        let app = application(
            Lighthouse::new()
                .schema_sdl("type Query { value: String } type Subscription { foo: String bar: String }")
                .subscription("foo", SubscriptionHandler::new())
                .subscription("bar", SubscriptionHandler::new())
                .subscription_storage(store.clone()),
        )
        .create();
        for query in ["subscription { foo }", "subscription { foo }", "subscription { bar }"] {
            let response = app.post("/graphql").json(json!({"query":query})).await.json();
            assert!(response["errors"].is_null(), "{response}");
        }
        app.scope(async || {
            let mut records = store.topic("foo").await.unwrap();
            assert_eq!(records.len(), 2);
            let bar = store.topic("bar").await.unwrap();
            assert_eq!(bar.len(), 1);
            records.extend(bar);
            for record in records {
                store.delete(&record.channel).await.unwrap();
                assert!(store.get(&record.channel).await.unwrap().is_none());
            }
            assert!(store.topic("foo").await.unwrap().is_empty());
            assert!(store.topic("bar").await.unwrap().is_empty());
        })
        .await;
    }

    // Additional native queue proof, not a PHP dispatch-spy port. Actual database
    // queue + serialized Queueable payload + framework queue:work; recording transport only.
    #[laravel::test]
    async fn queued_publication_restores_context_in_the_native_worker() {
        use laravel::testing::MakesConsoleRequests;
        use laravel_lighthouse::{AuthUser, LighthouseServer, subscriptions::AllowlistedContext};
        let delivered = Arc::new(Delivery::default());
        let queue = Arc::new(laravel_lighthouse::integration::NativeSubscriptionQueue::new());
        let app = application(
            Lighthouse::new()
                .schema_sdl(
                    "type Query { foo: String } type Post { body: String @guard } type Subscription { changed: Post }",
                )
                .subscription("changed", SubscriptionHandler::new())
                .subscription_broadcaster(delivered.clone())
                .subscription_queue(queue.clone())
                .subscription_context(Arc::new(AllowlistedContext::new(["id"]))),
        )
        .with_env("QUEUE_CONNECTION", "database")
        .create();
        let app = Arc::new(app);
        queue.attach(&app).unwrap();
        app.scope(async || {
            // These tables exist only in this application's private sqlite::memory: connection.
            laravel::db::default_connection().unwrap().query("CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, reserved_at TIMESTAMP(6), available_at TIMESTAMP(6) NOT NULL, created_at TIMESTAMP(6) NOT NULL)").statement().await.unwrap();
            laravel::db::default_connection().unwrap().query("CREATE TABLE failed_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, job_id VARCHAR(36) NOT NULL UNIQUE, connection VARCHAR(255) NOT NULL, queue VARCHAR(255) NOT NULL, payload TEXT NOT NULL, error TEXT NOT NULL, failed_at TIMESTAMP(6) NOT NULL)").statement().await.unwrap();
            let server=app.resolve::<LighthouseServer>().await;
            let user=AuthUser::new(json!({"id":7}).as_object().unwrap().clone(),7);
            let receipt=server.schema().execute_json("subscription { changed { body } }",context().with_user(Some(user))).await;
            assert!(receipt["errors"].is_null(),"{receipt}");
            server.schema().broadcast("changed",json!({"body":"worker payload"}),Some(true),context()).await.unwrap();
        }).await;
        assert!(delivered.0.lock().unwrap().is_empty(), "enqueue is not delivery");
        let worker = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            app.command("queue:work --queue=lighthouse-subscriptions --stop-when-empty --max-jobs=1"),
        )
        .await
        .expect("bounded worker");
        worker.assert_successful();
        let messages = delivered.0.lock().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].1, json!({"data":{"changed":{"body":"worker payload"}}}));
    }

    // Ports: Integration/Subscriptions/SubscriptionTest.php::testSendsSubscriptionChannelInResponse,
    // testSendsSubscriptionChannelInBatchedResponse, testWithFieldAlias. Extra malformed-member isolation.
    #[laravel::test]
    async fn receipts_and_aliases_are_independent_over_http() {
        let app = application(
            Lighthouse::new()
                .schema_sdl(SDL)
                .subscription("onPostCreated", SubscriptionHandler::new()),
        )
        .create();
        let single = app
            .post("/graphql")
            .json(json!({"query":"subscription { onPostCreated { title } }"}))
            .await;
        single.assert_ok();
        assert_eq!(single.json()["data"], json!({"onPostCreated":null}));
        assert!(single.json()["errors"].is_null());
        let response = app
            .post("/graphql")
            .json(json!([
                {"query":"subscription One { first: onPostCreated { title } }"},
                {"query":"subscription Two { second: onPostCreated { title } }"},
                {"query":false}
            ]))
            .await;
        response.assert_ok();
        let body = response.json();
        assert_eq!(body[0]["data"], json!({"first":null}));
        assert_eq!(body[1]["data"], json!({"second":null}));
        let a = body[0]["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap();
        let b = body[1]["extensions"]["lighthouse_subscriptions"]["channel"]
            .as_str()
            .unwrap();
        assert_ne!(a, b);
        assert!(body[0]["errors"].is_null());
        assert!(body[1]["errors"].is_null());
        assert!(body[2]["errors"].is_array());
    }
}
