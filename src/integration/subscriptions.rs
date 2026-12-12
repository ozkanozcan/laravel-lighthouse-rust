//! Native Laravel cache, HTTP authorization and delivery boundaries.
use crate::subscriptions::SubscriptionBroadcaster;
use crate::{Error, Result};
use futures_util::future::BoxFuture;
use serde_json::Value;

/// Publish through the configured native Laravel broadcaster. The event contains
/// `{data: GraphQLResponse}` and preserves the exact retained channel name.
/// Use only inside an application context. Transport errors propagate; retries
/// may duplicate already accepted events. Log/discard drivers are not delivery.
pub struct EchoBroadcaster;

#[::laravel::input]
#[validate(anyone)]
struct AuthorizationRequest {
    channel_name: String,
}

/// Legacy Lighthouse Echo authorization envelope. Native Reverb clients use the
/// separately registered signed native channel endpoint, not this legacy grant.
pub(crate) async fn authorize(
    server: ::laravel::container::Inject<super::LighthouseServer>,
    request: ::laravel::http::Request,
) -> ::laravel::Result<::laravel::http::Response> {
    use ::laravel::http::{Json, Response};
    let denied = || Response::new(Json(serde_json::json!({"message":"Forbidden"}))).with_status(403);
    let Ok(input) = request.validate::<AuthorizationRequest>().await else {
        return Ok(denied());
    };
    let context = server.context(&request).await?;
    match server
        .schema()
        .authorize_subscription(&input.channel_name, context)
        .await
    {
        Ok(true) => Ok(Response::new(Json(
            serde_json::json!({"channel_data":{"user_id":input.channel_name,"user_info":{}}}),
        ))),
        Ok(false) => Ok(denied()),
        // Authorization/storage failure must not issue a grant. No diagnostics or
        // subscriber values are exposed to an unauthenticated caller.
        Err(_) => Ok(denied()),
    }
}
pub(crate) async fn authorize_native(
    server: ::laravel::container::Inject<super::LighthouseServer>,
    ::laravel::routing::Params(id): ::laravel::routing::Params<String>,
    request: ::laravel::http::Request,
) -> ::laravel::Result<bool> {
    let context = server.context(&request).await?;
    match server
        .schema()
        .authorize_subscription(&format!("private-lighthouse.{id}"), context)
        .await
    {
        Ok(allowed) => Ok(allowed),
        // Native channel grants fail closed, including adapter failures.
        Err(_) => Ok(false),
    }
}

impl SubscriptionBroadcaster for EchoBroadcaster {
    fn send<'a>(&'a self, channel: &'a str, response: Value) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            crate::subscriptions::limits::deadline(async move {
                ::laravel::broadcast::public(channel)
                    .send_now("lighthouse-subscription", serde_json::json!({"data": response}))
                    .await
                    // Signed transport URLs and provider bodies stay out of GraphQL/job logs.
                    .map_err(|_| Error::internal("Native subscription broadcast failed"))
            })
            .await
        })
    }
}
