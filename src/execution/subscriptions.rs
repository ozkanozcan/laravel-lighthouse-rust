//! One finite native subscription stream per HTTP registration or delivery.
impl super::GraphQL {
    pub(super) async fn commit_registration(
        &self,
        context: &crate::Context,
        response: &mut async_graphql::Response,
    ) -> crate::Result<()> {
        let Some(operation) = &context.subscription else {
            return Ok(());
        };
        let pending = operation
            .pending
            .lock()
            .map_err(|_| crate::Error::internal("Subscription operation unavailable"))?
            .take();
        let Some(subscriber) = pending else { return Ok(()) };
        response.extensions.remove("lighthouse_subscriptions");
        if !response.errors.is_empty() {
            return Ok(());
        }
        let key = operation
            .response_key
            .lock()
            .map_err(|_| crate::Error::internal("Subscription operation unavailable"))?
            .clone();
        let valid = key.as_ref().is_some_and(|key| match &response.data {
            async_graphql::Value::Object(data) => data.get(key.as_str()) == Some(&async_graphql::Value::Null),
            _ => false,
        });
        if !valid {
            return Err(crate::Error::internal("Subscription setup result was replaced"));
        }
        let storage = self
            .shared
            .lighthouse
            .subscription_storage
            .as_ref()
            .ok_or_else(|| crate::Error::internal("No subscription storage"))?;
        let channel = subscriber.channel.clone();
        // A completed write can survive adapter failure/cancellation. No rollback
        // is claimed, and no success receipt is exposed until insert returns Ok.
        crate::subscriptions::limits::deadline(storage.insert(subscriber, operation.ttl)).await?;
        response.extensions.insert(
            "lighthouse_subscriptions".into(),
            async_graphql::value!({"channel":channel}),
        );
        Ok(())
    }

    /// Authorize a live channel independently of registration. Only a leading
    /// `presence-` compatibility prefix is removed. A denied known channel is deleted.
    /// Storage/callback failures propagate; HTTP adapters must fail closed.
    pub async fn authorize_subscription(&self, channel: &str, context: crate::Context) -> crate::Result<bool> {
        crate::subscriptions::limits::deadline(self.authorize_subscription_inner(channel, context)).await
    }
    async fn authorize_subscription_inner(&self, channel: &str, context: crate::Context) -> crate::Result<bool> {
        let channel = channel.strip_prefix("presence-").unwrap_or(channel);
        let Some(storage) = &self.shared.lighthouse.subscription_storage else {
            return Ok(false);
        };
        let Some(subscriber) = storage.get(channel).await? else {
            return Ok(false);
        };
        let allowed = match self
            .shared
            .lighthouse
            .subscriptions
            .get(&subscriber.field)
            .and_then(|handler| handler.authorize.as_ref())
        {
            Some(authorize) => authorize(subscriber, context).await?,
            None => false,
        };
        if !allowed {
            storage.delete(channel).await?;
        }
        Ok(allowed)
    }
    pub(super) async fn publish_subscription(
        &self,
        field: &str,
        payload: serde_json::Value,
        should_queue: Option<bool>,
        context: crate::Context,
    ) -> crate::Result<crate::subscriptions::BroadcastOutcome> {
        if !self.shared.lighthouse.subscriptions.contains_key(field) {
            return Err(crate::Error::client("No such registered subscription field"));
        }
        crate::subscriptions::limits::check(&payload, 65536)?;
        if should_queue.unwrap_or(self.shared.lighthouse.queue_subscriptions) {
            let queue = self
                .shared
                .lighthouse
                .subscription_queue
                .as_ref()
                .ok_or_else(|| crate::Error::internal("No subscription queue configured"))?;
            let job_id = queue.enqueue(field.to_owned(), payload).await?;
            return Ok(crate::subscriptions::BroadcastOutcome::Queued { job_id });
        }
        let storage = self
            .shared
            .lighthouse
            .subscription_storage
            .as_ref()
            .ok_or_else(|| crate::Error::internal("No subscription storage"))?;
        let broadcaster = self
            .shared
            .lighthouse
            .subscription_broadcaster
            .as_ref()
            .ok_or_else(|| crate::Error::internal("No subscription broadcaster"))?;
        let handler = &self.shared.lighthouse.subscriptions[field];
        let mut count = 0;
        let subscribers = storage.topic(field).await?;
        if !subscribers.is_empty()
            && !self
                .shared
                .document
                .get("Subscription")
                .is_some_and(|root| root.field(field).is_some())
        {
            return Err(crate::Error::internal(
                "Stored subscriber operations require a Subscription schema field",
            ));
        }
        if subscribers.len() > 256 {
            return Err(crate::Error::internal("Subscription storage exceeded fanout limit"));
        }
        for (index, subscriber) in subscribers.into_iter().enumerate() {
            if index % 16 == 0 {
                tokio::task::yield_now().await;
            }
            crate::subscriptions::limits::subscriber(&subscriber)?;
            if let Some(filter) = &handler.filter
                && !filter(subscriber.clone(), payload.clone()).await?
            {
                continue;
            }
            let restored = match &self.shared.lighthouse.subscription_context {
                Some(codec) => codec.restore(&subscriber.context, &context).await?,
                None if subscriber.context.is_null() => crate::Context::new(Arc::clone(context.source())),
                None => return Err(crate::Error::internal("No subscriber context restorer")),
            };
            let mut request = async_graphql::Request::new("").variables(subscriber.variables);
            request.operation_name = subscriber.operation_name;
            request.set_parsed_query(subscriber.document);

            let response = self.execute_operation(request, restored, Some(payload.clone())).await;
            broadcaster
                .send(
                    &subscriber.channel,
                    serde_json::to_value(response).map_err(crate::Error::internal)?,
                )
                .await?;
            count += 1;
        }
        Ok(crate::subscriptions::BroadcastOutcome::Delivered { count })
    }
}
use super::{
    graphql_error, input, input_value,
    plan::FieldPlan,
    resolve::{Call, Shared, run},
    value::to_field_value,
};
use crate::Context;
use async_graphql::dynamic::{FieldValue, SubscriptionField, SubscriptionFieldFuture};
use std::sync::Arc;

pub(super) fn field(shared: &Arc<Shared>, plan: FieldPlan) -> SubscriptionField {
    let definition = plan.field.clone();
    let plan = Arc::new(plan);
    let shared = Arc::clone(shared);
    let mut field = SubscriptionField::new(definition.name.clone(), definition.ty.to_dynamic(), move |ctx| {
        let shared = Arc::clone(&shared);
        let plan = Arc::clone(&plan);
        SubscriptionFieldFuture::new(async move {
            let context = ctx
                .data::<Context>()
                .map_err(|_| async_graphql::Error::new("Internal server error"))?;
            let args = input::coerce(
                &shared.document,
                &shared.lighthouse,
                &plan.field.args,
                ctx.args.as_index_map(),
            )
            .map_err(|error| graphql_error(&shared, error, None))?;
            let result = crate::subscriptions::limits::deadline(run(
                &shared,
                &plan,
                Call {
                    context,
                    loader: None,
                    root: None,
                    args,
                },
            ))
            .await
            .and_then(|json| to_field_value(&shared, &plan.field.ty, json, Some(&plan.model.name)))
            .map(|value| value.unwrap_or(FieldValue::NULL))
            .map_err(|error| graphql_error(&shared, error, None));
            match result {
                Ok(value)
                    if context
                        .subscription
                        .as_ref()
                        .is_some_and(|operation| operation.payload.is_some()) =>
                {
                    Ok(futures_util::stream::iter(vec![Ok(value)]))
                }
                Ok(_) => {
                    if let Some(registration) = &context.subscription {
                        if registration
                            .pending
                            .lock()
                            .map_err(|_| async_graphql::Error::new("Subscription operation unavailable"))?
                            .is_none()
                        {
                            return Err(graphql_error(
                                &shared,
                                crate::Error::internal("Subscription middleware did not perform registration"),
                                None,
                            ));
                        }
                        *registration
                            .response_key
                            .lock()
                            .map_err(|_| async_graphql::Error::new("Subscription operation unavailable"))? =
                            Some(ctx.item.node.response_key().node.to_string());
                    }
                    Ok(futures_util::stream::iter(Vec::<
                        async_graphql::Result<FieldValue<'static>>,
                    >::new()))
                }
                Err(error) => Err(error),
            }
        })
    });
    for arg in &definition.args {
        field = field.argument(input_value(arg));
    }
    if let Some(description) = &definition.description {
        field = field.description(description);
    }
    field
}
