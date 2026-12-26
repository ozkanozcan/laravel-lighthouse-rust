//! Parsing the arguments whose scalar has a codec.
//!
//! This runs on the finished arguments: every omission and default is already settled. It only replaces the
//! non-null codec leaves that are present.

use std::collections::HashSet;

use serde_json::Value as Json;

use super::args::{input_fields, wraps_singletons};
use super::resolve::Shared;
use crate::datasource::Row;
use crate::error::Result;
use crate::registry::Lighthouse;
use crate::schema::{Document, InputValueDef, Ty, Value};

/// Whether a scalar with a codec can be reached from these arguments.
pub(super) fn needed(document: &Document, lighthouse: &Lighthouse, defs: &[InputValueDef]) -> bool {
    if lighthouse.scalar_codecs.is_empty() {
        return false;
    }
    let mut pending: Vec<_> = defs.iter().collect();
    let mut visited = HashSet::new();
    while let Some(def) = pending.pop() {
        let name = def.ty.base();
        if lighthouse.codec_for(document, name).is_some() {
            return true;
        }
        if visited.insert(name) {
            pending.extend(input_fields(document, &def.ty).into_iter().flatten());
        }
    }
    false
}

/// Replace every codec leaf in `args` with its parsed value. `sent` holds the same arguments as the client wrote
/// them: JSON has no enum values, so only `sent` still tells `RED` from `"RED"`.
pub(super) fn parse(shared: &Shared, defs: &[InputValueDef], args: &mut Row, sent: &Value) -> Result<()> {
    parse_row(shared, defs, args, Some(sent), true)
}

fn parse_row(shared: &Shared, defs: &[InputValueDef], row: &mut Row, sent: Option<&Value>, wrap: bool) -> Result<()> {
    for def in defs {
        let Some(value) = row.get_mut(&def.name) else { continue };
        let sent = match sent {
            Some(Value::Object(fields)) => fields.get(&def.name),
            _ => None,
        };
        // A value the client did not send comes from the schema default.
        let sent = sent.filter(|sent| **sent != Value::Null).or(def.default.as_ref());
        parse_value(shared, &def.ty, value, sent, wrap && wraps_singletons(def))?;
    }
    Ok(())
}

fn parse_value(shared: &Shared, ty: &Ty, value: &mut Json, sent: Option<&Value>, wrap: bool) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let codec = shared.lighthouse.codec_for(&shared.document, ty.base());
    if let Some(item) = ty.item() {
        // A parsed value may itself be an array, so a single value becomes a list before it is parsed.
        if wrap && codec.is_some() && !value.is_array() {
            *value = Json::Array(vec![value.take()]);
        }
        let Json::Array(items) = value else {
            return parse_value(shared, item, value, sent, wrap);
        };
        for (index, value) in items.iter_mut().enumerate() {
            let sent = match sent {
                Some(Value::List(items)) => items.get(index),
                single => single,
            };
            parse_value(shared, item, value, sent, wrap)?;
        }
    } else if let Some(codec) = codec {
        *value = (codec.parse)(&wire_value(value, sent))?;
    } else if let Json::Object(row) = value
        && let Some(fields) = input_fields(&shared.document, ty)
    {
        parse_row(shared, fields, row, sent, wrap)?;
    }
    Ok(())
}

/// `value` as a GraphQL value, with the enum values of `sent`.
fn wire_value(value: &Json, sent: Option<&Value>) -> Value {
    match (value, sent) {
        (Json::String(name), Some(Value::Enum(_))) => Value::Enum(name.clone()),
        (Json::Array(items), Some(Value::List(sent))) => Value::List(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| wire_value(item, sent.get(index)))
                .collect(),
        ),
        (Json::Object(fields), Some(Value::Object(sent))) => Value::Object(
            fields
                .iter()
                .map(|(name, field)| (name.clone(), wire_value(field, sent.get(name))))
                .collect(),
        ),
        _ => Value::from_json(value.clone()),
    }
}
