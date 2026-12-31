//! Converting rows and resolver results into GraphQL values, with Lighthouse's scalar formats.

use std::collections::HashMap;

use crate::engine::dynamic::FieldValue;
use crate::engine::{Name, Value};
use serde_json::Value as Json;

use super::empty::Finder;
use super::resolve::Shared;
use crate::datasource::Row;
use crate::error::{Error, Result};
use crate::schema::{Document, HasDirectives, Kind, Ty};

/// A record that object fields resolve their attributes from.
#[derive(Debug, Clone)]
pub struct Record(pub Row);

/// Only treat an ID as an integer if writing it back would preserve the entire key.
pub(super) fn integer_id(text: &str) -> Option<i64> {
    text.parse::<i64>().ok().filter(|id| id.to_string() == text)
}

/// Enum name and internal value mappings, from `@enum(value: ...)`.
#[derive(Debug, Default)]
pub(crate) struct Enums {
    by_type: HashMap<String, Vec<(String, Json)>>,
}

impl Enums {
    pub(crate) fn from_document(document: &Document) -> Self {
        let mut by_type = HashMap::new();

        for ty in document.types.values() {
            if let Kind::Enum { values } = &ty.kind {
                by_type.insert(
                    ty.name.clone(),
                    values
                        .iter()
                        .map(|value| (value.name.clone(), value.internal_value()))
                        .collect(),
                );
            }
        }

        Self { by_type }
    }

    /// The internal value for an enum name sent by a client.
    pub(crate) fn internal(&self, ty: &str, name: &str) -> Option<Json> {
        self.by_type
            .get(ty)?
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, internal)| internal.clone())
    }

    /// The enum name for an internal value read from a record.
    pub(crate) fn name(&self, ty: &str, internal: &Json) -> Option<String> {
        let values = self.by_type.get(ty)?;

        values
            .iter()
            .find(|(_, candidate)| loosely_equal(candidate, internal))
            .or_else(|| values.iter().find(|(name, _)| internal.as_str() == Some(name.as_str())))
            .map(|(name, _)| name.clone())
    }
}

fn loosely_equal(left: &Json, right: &Json) -> bool {
    match (left, right) {
        (Json::Number(a), Json::Number(b)) => a.as_f64() == b.as_f64(),
        (Json::String(a), Json::Number(b)) | (Json::Number(b), Json::String(a)) => a == &b.to_string(),
        (Json::Bool(a), Json::Number(b)) | (Json::Number(b), Json::Bool(a)) => b.as_i64() == Some(i64::from(*a)),
        _ => left == right,
    }
}

/// A JSON value as a GraphQL value.
pub(crate) fn to_value(json: Json) -> Value {
    Value::from_json(json).unwrap_or(Value::Null)
}

/// A GraphQL value as a JSON value.
pub(crate) fn to_json(value: Value) -> Json {
    value.into_json().unwrap_or(Json::Null)
}

/// Format a date-time string like Lighthouse's `DateTime` scalar (`Y-m-d H:i:s`).
fn format_datetime(value: &str, scalar: &str) -> Option<String> {
    let timestamp: Option<jiff::Timestamp> = value.parse().ok();
    let civil: Option<jiff::civil::DateTime> = value.parse().ok();

    match scalar {
        "Date" => civil
            .map(|datetime| datetime.date().to_string())
            .or_else(|| timestamp.map(|ts| ts.to_zoned_datetime(jiff::tz::TimeZone::UTC).date().to_string()))
            .or_else(|| value.parse::<jiff::civil::Date>().ok().map(|date| date.to_string())),
        "DateTimeTz" => timestamp
            .map(|ts| ts.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string())
            .or_else(|| civil.map(|datetime| datetime.strftime("%Y-%m-%dT%H:%M:%S+00:00").to_string())),
        "DateTimeUtc" => timestamp
            .map(|ts| ts.strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string())
            .or_else(|| civil.map(|datetime| datetime.strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string())),
        _ => timestamp
            .map(|ts| ts.strftime("%Y-%m-%d %H:%M:%S").to_string())
            .or_else(|| civil.map(|datetime| datetime.strftime("%Y-%m-%d %H:%M:%S").to_string()))
            .or_else(|| {
                value
                    .parse::<jiff::civil::Date>()
                    .ok()
                    .map(|date| format!("{date} 00:00:00"))
            }),
    }
}

/// Whether a value is acceptable input for one of the date scalars.
pub(crate) fn valid_date_input(scalar: &str, value: &Value) -> bool {
    let Value::String(text) = value else {
        return false;
    };

    match scalar {
        "Date" => text.parse::<jiff::civil::Date>().is_ok(),
        "DateTimeTz" | "DateTimeUtc" => text.parse::<jiff::Timestamp>().is_ok(),
        _ => {
            text.parse::<jiff::civil::DateTime>().is_ok()
                || text.replacen(' ', "T", 1).parse::<jiff::civil::DateTime>().is_ok()
        }
    }
}

/// The date scalar behavior a scalar name has, through its name or `@scalar(class: ...)`.
pub(crate) fn date_scalar(document: &Document, name: &str) -> Option<&'static str> {
    let class = document
        .get(name)
        .and_then(|ty| ty.directive("scalar"))
        .and_then(|directive| directive.string("class"))
        .map(|class| class.rsplit(['\\', '/', ':']).next().unwrap_or(class).to_owned())
        .unwrap_or_else(|| name.to_owned());

    match class.as_str() {
        "DateTime" => Some("DateTime"),
        "Date" => Some("Date"),
        "DateTimeTz" => Some("DateTimeTz"),
        "DateTimeUtc" => Some("DateTimeUtc"),
        _ => None,
    }
}

/// A whole number within the range of `Int`.
fn whole_int(number: f64) -> Option<i64> {
    (number.fract() == 0.0 && number >= f64::from(i32::MIN) && number <= f64::from(i32::MAX)).then_some(number as i64)
}

fn coerce_scalar(document: &Document, scalar: &str, json: Json) -> Value {
    match (scalar, json) {
        ("Boolean", Json::Number(number)) => Value::Boolean(number.as_f64().is_some_and(|n| n != 0.0)),
        ("Boolean", Json::String(text)) => Value::Boolean(matches!(text.as_str(), "1" | "true" | "t")),
        ("ID", Json::Number(number)) => Value::String(number.to_string()),
        ("String", Json::Number(number)) => Value::String(number.to_string()),
        ("String", Json::Bool(flag)) => Value::String(if flag { "1" } else { "" }.to_owned()),
        ("Int", Json::Bool(flag)) => Value::from(i64::from(flag)),
        // A DECIMAL column arrives as text such as "12.00".
        ("Int", Json::String(text)) => text
            .trim()
            .parse()
            .ok()
            .and_then(whole_int)
            .map_or(Value::String(text), Value::from),
        ("Int", Json::Number(number)) if number.as_i64().is_none() => number
            .as_f64()
            .and_then(whole_int)
            .map_or_else(|| to_value(Json::Number(number.clone())), Value::from),
        // Keep nonfinite text until completion can attach its leaf path.
        ("Float", Json::String(text)) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map_or(Value::String(text), Value::from),
        (other, Json::String(text)) => match date_scalar(document, other) {
            Some(kind) => Value::String(format_datetime(&text, kind).unwrap_or(text)),
            None => Value::String(text),
        },
        (_, json) => to_value(json),
    }
}

/// The object type of a record of an interface or union: its `__typename`, the type resolver named by
/// `@interface(resolveType: ...)` or `@union(resolveType: ...)`, or the member type of the model it was read from.
fn resolve_type(
    shared: &Shared,
    abstract_type: &crate::schema::TypeDef,
    row: &Row,
    model: Option<&str>,
) -> Option<String> {
    if let Some(name) = row.get("__typename").and_then(Json::as_str) {
        return Some(name.to_owned());
    }

    let resolver = abstract_type
        .directive("interface")
        .or_else(|| abstract_type.directive("union"))
        .and_then(|directive| directive.string("resolveType"))
        .and_then(|name| shared.lighthouse.type_resolvers.get(name));
    if let Some(resolve) = resolver {
        return resolve(row);
    }

    let model = model?;
    let members: Vec<String> = match &abstract_type.kind {
        Kind::Union { members } => members.clone(),
        _ => shared
            .document
            .types
            .values()
            .filter(
                |ty| matches!(&ty.kind, Kind::Object { implements, .. } if implements.contains(&abstract_type.name)),
            )
            .map(|ty| ty.name.clone())
            .collect(),
    };

    members.into_iter().find(|member| {
        member == model || super::plan::model_for_type(&shared.document, &shared.lighthouse, member).name == model
    })
}

/// Convert a resolver result into a field value, recording completion paths for empty objects and null list items.
pub(crate) fn to_field_value(
    shared: &Shared,
    ty: &Ty,
    json: Json,
    model: Option<&str>,
    finder: Option<&Finder<'_>>,
) -> Result<Option<FieldValue<'static>>> {
    let document = &shared.document;
    let enums = &shared.enums;

    if json.is_null() {
        return Ok(None);
    }

    match ty.nullable() {
        Ty::List(item) => {
            let Json::Array(items) = json else {
                return Err(Error::internal(format!("expected a list for a field of type {ty}")));
            };

            // Nullable built-ins need no per-item path or type lookup.
            if let Ty::Named(name) = item.as_ref()
                && crate::schema::document::BUILTIN_SCALARS.contains(&name.as_str())
            {
                return Ok(Some(FieldValue::list(
                    items
                        .into_iter()
                        .map(|value| FieldValue::value(coerce_scalar(document, name, value))),
                )));
            }

            let enum_item = matches!(item.nullable(), Ty::Named(name)
                if document.get(name).is_some_and(|def| matches!(def.kind, Kind::Enum { .. })));
            let mut values = Vec::with_capacity(items.len());
            for (index, item_json) in items.into_iter().enumerate() {
                let item_finder = finder.map(|finder| finder.item(index));
                let value = match (
                    to_field_value(shared, item, item_json, model, item_finder.as_ref()),
                    &item_finder,
                ) {
                    (Err(error), Some(finder)) if enum_item => {
                        // Completion owns the item's error boundary, not the enclosing list resolver.
                        finder.error(error);
                        Some(FieldValue::NULL)
                    }
                    (result, _) => result?,
                };
                values.push(value.unwrap_or_else(|| {
                    if let Some(finder) = finder {
                        finder.null_item(index);
                    }
                    FieldValue::NULL
                }));
            }

            Ok(Some(FieldValue::list(values)))
        }
        Ty::Named(name) => {
            if shared.lighthouse.codec_for(document, name).is_some() {
                return Ok(Some(FieldValue::value(to_value(json))));
            }
            if let Some(def) = document.get(name) {
                match &def.kind {
                    Kind::Object { .. } => {
                        return match json {
                            Json::Object(row) => {
                                if let Some(finder) = finder {
                                    finder.object(name);
                                }
                                Ok(Some(FieldValue::owned_any(Record(row))))
                            }
                            other => Err(Error::internal(format!("expected an object for {name}, got {other}"))),
                        };
                    }
                    Kind::Interface { .. } | Kind::Union { .. } => {
                        return match json {
                            Json::Object(row) => {
                                let type_name = resolve_type(shared, def, &row, model).ok_or_else(|| {
                                    Error::internal(format!(
                                        "the object type of a {name} record is unknown: give it a __typename or register a type resolver"
                                    ))
                                })?;
                                if let Some(finder) = finder {
                                    finder.object(&type_name);
                                }
                                Ok(Some(FieldValue::owned_any(Record(row)).with_type(type_name)))
                            }
                            other => Err(Error::internal(format!("expected an object for {name}, got {other}"))),
                        };
                    }
                    Kind::Enum { .. } => {
                        let enum_name = enums
                            .name(name, &json)
                            .ok_or_else(|| Error::internal(format!("the value {json} is not in the enum {name}")))?;
                        return Ok(Some(FieldValue::value(Value::Enum(Name::new(enum_name)))));
                    }
                    _ => {}
                }
            }

            Ok(Some(FieldValue::value(coerce_scalar(document, name, json))))
        }
        Ty::NonNull(_) => Err(Error::internal("unexpected nested non-null type")),
    }
}

#[cfg(test)]
mod tests {
    use super::format_datetime;

    #[test]
    fn formats_dates_like_lighthouse() {
        assert_eq!(
            format_datetime("2026-12-02T10:11:12Z", "DateTime").unwrap(),
            "2026-12-02 10:11:12"
        );
        assert_eq!(
            format_datetime("2026-12-02 10:11:12", "DateTime").unwrap(),
            "2026-12-02 10:11:12"
        );
        assert_eq!(format_datetime("2026-12-02T10:11:12.5Z", "Date").unwrap(), "2026-12-02");
        assert_eq!(
            format_datetime("2026-12-02", "DateTime").unwrap(),
            "2026-12-02 00:00:00"
        );
    }
}
