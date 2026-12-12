//! Check implicit default expansion before requests can materialize recursive inputs.
use std::collections::HashSet;

use async_graphql::Value;

use super::{Document, Ty};
use crate::SchemaError;

enum Step<'a> {
    Value(&'a Ty, &'a Value),
    Enter((&'a str, &'a str)),
    Leave((&'a str, &'a str)),
}

pub(crate) fn validate(document: &Document) -> Result<(), SchemaError> {
    for ty in document.types.values() {
        for field in ty.input_fields() {
            let Some(default) = &field.default else { continue };
            let mut active = HashSet::from([(ty.name.as_str(), field.name.as_str())]);
            let mut pending = vec![Step::Value(&field.ty, default)];
            // Explicit finite values may repeat a type. Only re-entering the same
            // omitted field default while expanding it proves an infinite cycle.
            while let Some(step) = pending.pop() {
                let (ty, value) = match step {
                    Step::Leave(id) => {
                        active.remove(&id);
                        continue;
                    }
                    Step::Enter(id) => {
                        if !active.insert(id) {
                            return Err(SchemaError::definition(format!(
                                "Input default expansion cycle at [{}.{}].",
                                id.0, id.1
                            )));
                        }
                        continue;
                    }
                    Step::Value(ty, value) => (ty, value),
                };
                if value == &Value::Null {
                    continue;
                }
                match ty.nullable() {
                    Ty::List(item) => match value {
                        Value::List(values) => pending.extend(values.iter().map(|value| Step::Value(item, value))),
                        value => pending.push(Step::Value(item, value)),
                    },
                    Ty::Named(name) => {
                        let Some(input) = document.get(name) else { continue };
                        let Value::Object(values) = value else { continue };
                        for field in input.input_fields() {
                            if let Some(value) = values.get(field.name.as_str()) {
                                pending.push(Step::Value(&field.ty, value));
                            } else if let Some(default) = &field.default {
                                // LIFO entry/exit markers keep sibling default paths independent.
                                pending.push(Step::Leave((name, &field.name)));
                                pending.push(Step::Value(&field.ty, default));
                                pending.push(Step::Enter((name, &field.name)));
                            }
                        }
                    }
                    Ty::NonNull(_) => unreachable!("nullable removes the outer non-null wrapper"),
                }
            }
        }
    }
    Ok(())
}
