//! Explicit subscriber context export; never serialize a request/session wholesale.
use crate::{AuthUser, Context, Error, Result, Row};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

/// Capture allowlisted data and restore a new operation context for each subscriber.
/// Implementations needing typed framework users must reload them here. The base
/// provides services only: never inherit publisher authentication or request uploads.
/// Persisted data must be version compatible and private; callbacks own I/O deadlines.
pub trait SubscriptionContext: Send + Sync {
    /// Export only fields the application explicitly permits retaining.
    fn capture(&self, context: &Context) -> Result<Value>;
    /// Restore subscriber authentication, never process-singleton authentication.
    fn restore<'a>(&'a self, data: &'a Value, base: &'a Context) -> BoxFuture<'a, Result<Context>>;
}
/// Retain only the selected user attributes. No IP, session, uploads or typed
/// user object is persisted. Restored users expose attributes, not the original
/// Rust user type. Use a custom context contract for typed-user rehydration.
pub struct AllowlistedContext {
    fields: Vec<String>,
}
impl AllowlistedContext {
    /// Explicit attributes allowed in private subscriber storage. An empty list
    /// retains authenticated presence only. This is not field-level authorization.
    pub fn new(fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            fields: fields.into_iter().map(Into::into).collect(),
        }
    }
}
impl SubscriptionContext for AllowlistedContext {
    fn capture(&self, context: &Context) -> Result<Value> {
        let user = context.user().map(|user| {
            self.fields
                .iter()
                .filter_map(|key| user.attributes().get(key).map(|value| (key.clone(), value.clone())))
                .collect::<Row>()
        });
        Ok(json!({"user":user}))
    }
    fn restore<'a>(&'a self, data: &'a Value, base: &'a Context) -> BoxFuture<'a, Result<Context>> {
        Box::pin(async move {
            let user = match data.get("user") {
                Some(Value::Null) => None,
                Some(Value::Object(attributes)) => {
                    if attributes.keys().any(|key| !self.fields.contains(key)) {
                        return Err(Error::internal("Invalid subscriber context"));
                    }
                    Some(AuthUser::new(attributes.clone(), attributes.clone()))
                }
                _ => return Err(Error::internal("Invalid subscriber context")),
            };
            let mut context = Context::new(base.source().clone()).with_user(user);
            context.spawner = base.spawner.clone();
            Ok(context)
        })
    }
}
