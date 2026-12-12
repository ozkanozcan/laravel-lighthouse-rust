//! HTTP registration and later publication of native Lighthouse subscriptions.
//! A registration finishes immediately; transport delivery is a separate operation.
//! Subscriber records and published JSON are private application data: explicitly
//! allowlist payloads before calling `broadcast`, and use a private native store.
//! Setup is staged until field wrappers and lifecycle completion succeed. Only
//! then is the subscriber persisted and its receipt issued; failed/cancelled
//! persistence can leave external effects without a receipt, never a rollback promise.
//! `can` gates registration before persistence; `authorize` gates later channel
//! grants independently. Missing channel authorization denies grants.
//!
//! ```
//! use laravel_lighthouse::{GraphQL,Lighthouse,SubscriptionHandler};
//! let schema=GraphQL::build(Lighthouse::new()
//!     .schema_sdl("type Query { foo: String } type Subscription { changed: String }")
//!     .subscription("changed",SubscriptionHandler::new()
//!         .can(|_|async {Ok(true)})
//!         .authorize(|_,_|async {Ok(false)})))?;
//! // Configure a broadcaster/queue and explicit user-context serializer before publication.
//! # Ok::<(),laravel_lighthouse::SchemaError>(())
//! ```
mod context;
pub(crate) mod limits;
pub(crate) mod schema;
mod storage;
pub use context::{AllowlistedContext, SubscriptionContext};
mod broadcast;
mod queue;
use crate::{Error, ResolveInfo, Result};
use base64::Engine as _;
pub use broadcast::SubscriptionBroadcaster;
pub use queue::{BroadcastOutcome, SubscriptionQueue};
use std::sync::{Arc, Mutex};
pub use storage::{MemorySubscriptionStorage, Subscriber, SubscriptionStorage};

mod handler;
pub use handler::SubscriptionHandler;

pub(crate) struct Registration {
    pub(crate) ttl: std::time::Duration,
    pub(crate) payload: Option<serde_json::Value>,
    pub(crate) document: async_graphql::parser::types::ExecutableDocument,
    pub(crate) operation_name: Option<String>,
    pub(crate) variables: async_graphql::Variables,
    pub(crate) pending: Mutex<Option<Subscriber>>,
    pub(crate) response_key: Mutex<Option<String>>,
}

pub(crate) async fn register(
    info: ResolveInfo,
    handler: &SubscriptionHandler,
    codec: Option<&dyn SubscriptionContext>,
) -> Result<serde_json::Value> {
    let registration = info
        .context
        .subscription
        .as_ref()
        .ok_or_else(|| Error::internal("Missing subscription operation"))?;
    if let Some(payload) = &registration.payload {
        return match &handler.resolve {
            Some(resolve) => resolve(payload.clone(), info).await,
            None => Ok(payload.clone()),
        };
    }
    if let Some(can) = &handler.can
        && !can(info.clone()).await?
    {
        return Err(Error::client("Unauthorized subscription request"));
    }
    // Channel identity is not an authorization credential. Channel authorization is separate.
    let mut random = [0_u8; 24];
    getrandom::fill(&mut random).map_err(|_| Error::internal("Subscription identity entropy unavailable"))?;
    let channel = format!(
        "private-lighthouse.{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
    );
    let saved_context = match codec {
        Some(codec) => codec.capture(&info.context)?,
        None if info.context.user().is_none() => serde_json::Value::Null,
        None => {
            return Err(Error::internal(
                "Authenticated subscriptions require an explicit context serializer",
            ));
        }
    };
    limits::check(&saved_context, 8192)?;
    let subscriber = Subscriber {
        document: registration.document.clone(),
        operation_name: registration.operation_name.clone(),
        variables: registration.variables.clone(),
        channel: channel.clone(),
        field: info.field_name,
        args: info.args,
        context: saved_context,
    };
    limits::subscriber(&subscriber)?;
    // Persistence belongs to successful operation completion, after wrappers and
    // lifecycle callbacks can reject setup. Cancellation before that point writes nothing.
    *registration
        .pending
        .lock()
        .map_err(|_| Error::internal("Subscription operation unavailable"))? = Some(subscriber);
    Ok(serde_json::Value::Null)
}

pub(crate) fn resolver(
    handler: SubscriptionHandler,
    codec: Option<Arc<dyn SubscriptionContext>>,
) -> crate::registry::ResolverFn {
    Arc::new(move |info| {
        let handler = handler.clone();
        let codec = codec.clone();
        Box::pin(async move { register(info, &handler, codec.as_deref()).await })
    })
}
