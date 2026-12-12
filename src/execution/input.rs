//! Typed argument materialization and scalar conversion before the native pipeline.
use serde_json::Value as Json;

use crate::datasource::Row;
use crate::error::{Error, Result};
use crate::registry::Lighthouse;
use crate::schema::{Document, InputValueDef, Kind, Ty};

/// Convert already engine-coerced arguments without erasing scalar value kinds.
pub(super) fn coerce(
    document: &Document,
    lighthouse: &Lighthouse,
    defs: &[InputValueDef],
    values: &indexmap::IndexMap<async_graphql::Name, async_graphql::Value>,
) -> Result<Row> {
    let mut row: Row = values
        .iter()
        .map(|(name, value)| {
            let value = match defs.iter().find(|def| def.name == name.as_str()) {
                Some(def) => coerce_value(document, lighthouse, &def.ty, value)?,
                None => super::value::to_json(value.clone()),
            };
            Ok((name.to_string(), value))
        })
        .collect::<Result<_>>()?;
    for def in defs {
        if !row.contains_key(&def.name)
            && let Some(default) = &def.default
        {
            validate_default(document, lighthouse, &def.ty, default)?;
            row.insert(def.name.clone(), coerce_value(document, lighthouse, &def.ty, default)?);
        }
    }
    Ok(row)
}

fn coerce_value(document: &Document, lighthouse: &Lighthouse, ty: &Ty, value: &async_graphql::Value) -> Result<Json> {
    use async_graphql::Value;
    if value == &Value::Null {
        return Ok(Json::Null);
    }
    match ty.nullable() {
        Ty::List(item) => match value {
            Value::List(items) => items
                .iter()
                .map(|value| coerce_value(document, lighthouse, item, value))
                .collect::<Result<Vec<_>>>()
                .map(Json::Array),
            value => Ok(Json::Array(vec![coerce_value(document, lighthouse, item, value)?])),
        },
        Ty::Named(name) => {
            if let Some(codec) = lighthouse.codec_for(document, name) {
                return (codec.parse)(value);
            }
            if let Some(Kind::Input { fields }) = document.get(name).map(|def| &def.kind)
                && let Value::Object(values) = value
            {
                return coerce(document, lighthouse, fields, values).map(Json::Object);
            }
            Ok(super::value::to_json(value.clone()))
        }
        Ty::NonNull(_) => Err(Error::internal("unexpected nested non-null input type")),
    }
}

// The engine already checked supplied values, but it does not materialize nested
// omitted defaults. Validate only their present scalar leaves here; coerce fills
// deeper omissions and invokes each fallible codec exactly once afterwards.
fn validate_default(document: &Document, lighthouse: &Lighthouse, ty: &Ty, value: &async_graphql::Value) -> Result<()> {
    use async_graphql::Value;
    let mut pending = vec![(ty, value)];
    while let Some((ty, value)) = pending.pop() {
        if value == &Value::Null {
            continue;
        }
        match ty.nullable() {
            Ty::List(item) => match value {
                Value::List(items) => pending.extend(items.iter().map(|value| (item.as_ref(), value))),
                value => pending.push((item, value)),
            },
            Ty::Named(name) => {
                if lighthouse.codec_for(document, name).is_some() {
                    continue;
                }
                let Some(def) = document.get(name) else { continue };
                match (&def.kind, value) {
                    (Kind::Input { fields }, Value::Object(values)) => {
                        pending.extend(
                            fields
                                .iter()
                                .filter_map(|field| values.get(field.name.as_str()).map(|value| (&field.ty, value))),
                        );
                    }
                    (Kind::Scalar, value) => {
                        let valid = if let Some(kind) = super::value::date_scalar(document, name) {
                            super::value::valid_date_input(kind, value)
                        } else {
                            lighthouse
                                .scalar_predicate(def)
                                .is_none_or(|predicate| predicate(&super::value::to_json(value.clone())))
                        };
                        if !valid {
                            return Err(Error::client(format!("Invalid default value for scalar [{name}].")));
                        }
                    }
                    _ => {}
                }
            }
            Ty::NonNull(_) => return Err(Error::internal("unexpected nested non-null input type")),
        }
    }
    Ok(())
}
