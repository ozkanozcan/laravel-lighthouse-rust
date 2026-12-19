//! Registration, definition and typed dispatch of custom where operators.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use serde_json::Value as Json;

use super::document::EnumValueDef;
use super::{Document, Kind, TypeDef};
use crate::query::Condition;
use crate::{Lighthouse, Result, SchemaError};

pub(crate) type WhereOperatorFn = Arc<dyn Fn(&str, Option<&Json>) -> Result<Condition> + Send + Sync>;

fn is_native_operator(name: &str) -> bool {
    static NAMES: LazyLock<HashSet<String>> = LazyLock::new(|| {
        let mut names = HashSet::new();
        if let Kind::Enum { values } = super::manipulate::sql_operator().kind {
            for value in values {
                if let Some(internal) = value.internal_value().as_str() {
                    names.insert(internal.to_owned());
                }
                names.insert(value.name);
            }
        }
        names
    });
    crate::query::Operator::parse(name).is_some()
        || name.starts_with(crate::query::JSON_LENGTH_PREFIX)
        || NAMES.contains(name)
}

// Preparation validates and sorts the one collection used by final checks and request dispatch.
fn callback<'a>(lighthouse: &'a Lighthouse, name: &str) -> Option<&'a WhereOperatorFn> {
    lighthouse
        .where_operators
        .binary_search_by(|(candidate, _)| candidate.as_str().cmp(name))
        .ok()
        .map(|index| &lighthouse.where_operators[index].1)
}

pub(crate) fn apply(
    lighthouse: &Lighthouse,
    name: &str,
    column: &str,
    value: Option<&Json>,
) -> Option<Result<Condition>> {
    callback(lighthouse, name).map(|apply| apply(column, value))
}

pub(crate) fn prepare(document: &mut Document, lighthouse: &mut Lighthouse) -> Result<(), SchemaError> {
    let mut names = HashSet::new();
    for (name, _) in &lighthouse.where_operators {
        if name.starts_with("__") || matches!(name.as_str(), "true" | "false" | "null") {
            return Err(SchemaError::Definition(format!(
                "The where operator name [{name}] is reserved."
            )));
        }
        let valid = Document::parse(&format!("enum WhereOperatorName {{ {name} }}")).is_ok_and(|document| {
            matches!(document.types.get("WhereOperatorName").map(|ty| &ty.kind),
                Some(Kind::Enum { values }) if values.len() == 1 && values[0].name == *name)
        });
        if !valid {
            return Err(SchemaError::Definition(format!(
                "The where operator [{name}] must be a valid GraphQL enum name."
            )));
        }
        if is_native_operator(name) {
            return Err(SchemaError::Definition(format!(
                "The where operator [{name}] conflicts with a native operator."
            )));
        }
        if !names.insert(name.as_str()) {
            return Err(SchemaError::Definition(format!(
                "The where operator [{name}] is registered more than once."
            )));
        }
    }
    drop(names);
    lighthouse
        .where_operators
        .sort_unstable_by(|left, right| left.0.cmp(&right.0));
    if let Some(TypeDef {
        kind: Kind::Enum { values },
        ..
    }) = document.types.get_mut("SQLOperator")
    {
        for (name, _) in &lighthouse.where_operators {
            if !values.iter().any(|value| &value.name == name) {
                values.push(EnumValueDef {
                    name: name.clone(),
                    description: None,
                    directives: Vec::new(),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn validate(document: &Document, lighthouse: &Lighthouse) -> Result<(), SchemaError> {
    if lighthouse.where_operators.is_empty() {
        return Ok(());
    }
    let Some(operator) = document.types.get("SQLOperator") else {
        return Ok(());
    };
    let Kind::Enum { values } = &operator.kind else {
        return Err(SchemaError::Definition(
            "Registered where operators require SQLOperator to be an enum.".to_owned(),
        ));
    };
    for (name, _) in &lighthouse.where_operators {
        let mut matching = values.iter().filter(|value| &value.name == name);
        let Some(value) = matching.next() else {
            return Err(SchemaError::Definition(format!(
                "The registered where operator [{name}] is missing from final SQLOperator."
            )));
        };
        if matching.next().is_some() {
            return Err(SchemaError::Definition(format!(
                "The registered where operator [{name}] appears more than once in final SQLOperator."
            )));
        }
        if value.internal_value().as_str() != Some(name.as_str()) {
            return Err(SchemaError::Definition(format!(
                "The registered where operator [{name}] must map to itself in final SQLOperator."
            )));
        }
    }
    for value in values {
        let internal = value.internal_value();
        if let Some(name) = internal.as_str()
            && callback(lighthouse, name).is_some()
            && is_native_operator(&value.name)
        {
            return Err(SchemaError::Definition(format!(
                "The final SQLOperator alias [{}] for [{name}] shadows a native operator.",
                value.name
            )));
        }
    }
    Ok(())
}
