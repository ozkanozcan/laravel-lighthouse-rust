//! Resolve explicit handler names once, without autoloading or PHP conventions.
use crate::{
    Lighthouse, SchemaError,
    schema::{Document, HasDirectives},
};
pub(crate) fn prepare(document: &Document, lighthouse: &mut Lighthouse) -> Result<(), SchemaError> {
    if let Some(ttl) = lighthouse.subscription_ttl
        && (ttl.as_secs() == 0 || ttl.as_secs() > 86400)
    {
        return Err(SchemaError::definition("Subscription TTL must be 1..86400 seconds"));
    }
    if let Some(root) = document.get("Subscription") {
        let registrations = lighthouse.subscriptions.clone();
        for field in root.fields() {
            if field.has_directive("canResolved")
                || field
                    .directives_named("can")
                    .any(|directive| directive.bool("resolved") == Some(true))
            {
                return Err(SchemaError::definition(
                    "Subscription setup returns null; resolved-object authorization is unsupported on its root. Use registration can() and guarded payload fields.",
                ));
            }
            let explicit = field.directive("subscription");
            let name = if let Some(directive) = explicit {
                directive
                    .string("class")
                    .ok_or_else(|| SchemaError::definition("@subscription class must be a string"))?
                    .to_owned()
            } else if registrations.contains_key(&field.name) {
                field.name.clone()
            } else {
                crate::naming::studly(&field.name)
            };
            let handler = registrations.get(&name).ok_or_else(|| {
                SchemaError::definition(format!("Subscriptions require a registered native handler [{name}]"))
            })?;
            lighthouse.subscriptions.insert(field.name.clone(), handler.clone());
        }
    }
    for ty in document.types.values() {
        for field in ty.fields() {
            if field.has_directive("subscription") && ty.name != "Subscription" {
                return Err(SchemaError::definition("@subscription requires the Subscription root"));
            }
            for directive in field.directives_named("broadcast") {
                if ty.name != "Mutation" {
                    return Err(SchemaError::definition("@broadcast requires a Mutation field"));
                }
                let name = directive
                    .string("subscription")
                    .ok_or_else(|| SchemaError::definition("@broadcast subscription must be a string"))?;
                if !document
                    .get("Subscription")
                    .is_some_and(|root| root.field(name).is_some())
                {
                    return Err(SchemaError::definition(
                        "@broadcast references an unknown subscription field",
                    ));
                }
                if let Some(value) = directive.args.get("shouldQueue")
                    && !matches!(value, async_graphql::Value::Null | async_graphql::Value::Boolean(_))
                {
                    return Err(SchemaError::definition(
                        "@broadcast shouldQueue must be Boolean or null",
                    ));
                }
            }
        }
    }
    Ok(())
}
