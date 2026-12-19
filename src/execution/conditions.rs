//! `@whereConditions` and `@whereHasConditions`: client-built condition trees with `AND`, `OR` and `HAS`.

use serde_json::Value as Json;

use super::plan::Relation;
use super::resolve::{Shared, apply_global_scopes};
use crate::error::{Error, Result};
use crate::query::{Condition, HasCondition, HasPivot, Operator, QuerySpec};

/// The condition for a `@whereConditions` value, or a `@whereHasConditions` value on `relation`.
pub(crate) fn where_conditions(
    shared: &Shared,
    model_type: &str,
    value: &Json,
    relation: Option<&str>,
) -> Result<Condition> {
    match relation {
        None => build(shared, model_type, value),
        Some(relation) => has(shared, model_type, relation, Some(value), Operator::Ge, 1),
    }
}

fn operator_of(value: Option<&Json>, default: Operator) -> Result<Operator> {
    match value.and_then(Json::as_str) {
        None => Ok(default),
        Some(text) => {
            Operator::parse(text).ok_or_else(|| Error::client(format!("The operator {text} is not supported.")))
        }
    }
}

/// One level of a condition tree: its own comparison, then `AND`, `OR` and `HAS`, all combined with `and`.
fn build(shared: &Shared, model_type: &str, value: &Json) -> Result<Condition> {
    let Json::Object(input) = value else {
        return Ok(Condition::All(Vec::new()));
    };

    let mut parts = Vec::new();

    if let Some(column) = input.get("column").and_then(Json::as_str) {
        let operator = input.get("operator").and_then(Json::as_str).unwrap_or("=");
        let given = input.get("value");
        let missing = || {
            Error::client(format!(
                "Did not receive a value to match the WhereConditions for column {column}."
            ))
        };
        let column = column.to_owned();

        parts.push(match operator {
            "Null" => Condition::Null { column, negate: false },
            "NotNull" => Condition::Null { column, negate: true },
            "JsonContainsKey" => Condition::JsonHasKey { column },
            "JsonDoesntContainKey" => Condition::Not(Box::new(Condition::JsonHasKey { column })),
            "In" | "NotIn" => Condition::In {
                column,
                values: given.and_then(Json::as_array).cloned().ok_or_else(missing)?,
                negate: operator == "NotIn",
            },
            "Between" | "NotBetween" => {
                let bounds = given
                    .and_then(Json::as_array)
                    .filter(|bounds| bounds.len() == 2)
                    .ok_or_else(missing)?;
                Condition::Between {
                    column,
                    low: bounds[0].clone(),
                    high: bounds[1].clone(),
                    negate: operator == "NotBetween",
                }
            }
            "JsonContains" | "JsonDoesntContain" => {
                let contains = Condition::JsonContains {
                    column,
                    value: given.cloned().ok_or_else(missing)?,
                };
                if operator == "JsonContains" {
                    contains
                } else {
                    Condition::Not(Box::new(contains))
                }
            }
            length if length.starts_with(crate::query::JSON_LENGTH_PREFIX) => {
                let operator = match &length[crate::query::JSON_LENGTH_PREFIX.len()..] {
                    "Eq" => Operator::Eq,
                    "Neq" => Operator::Ne,
                    "Lt" => Operator::Lt,
                    "Gt" => Operator::Gt,
                    "Lte" => Operator::Le,
                    _ => Operator::Ge,
                };
                Condition::JsonLength {
                    column,
                    operator,
                    value: given.cloned().ok_or_else(missing)?,
                }
            }
            other => {
                if let Some(condition) = crate::schema::operators::apply(&shared.lighthouse, other, &column, given) {
                    condition?
                } else {
                    Condition::Compare {
                        column,
                        operator: Operator::parse(other)
                            .ok_or_else(|| Error::client(format!("The operator {other} is not supported.")))?,
                        value: given.cloned().ok_or_else(missing)?,
                        part: None,
                    }
                }
            }
        });
    }

    if let Some(Json::Array(items)) = input.get("AND") {
        parts.push(Condition::All(
            items
                .iter()
                .map(|item| build(shared, model_type, item))
                .collect::<Result<_>>()?,
        ));
    }

    if let Some(Json::Array(items)) = input.get("OR") {
        parts.push(Condition::Any(
            items
                .iter()
                .map(|item| build(shared, model_type, item))
                .collect::<Result<_>>()?,
        ));
    }

    if let Some(Json::Object(relation_input)) = input.get("HAS") {
        let relation = relation_input
            .get("relation")
            .and_then(Json::as_str)
            .ok_or_else(|| Error::client("HAS needs a relation."))?;
        let operator = operator_of(relation_input.get("operator"), Operator::Ge)?;
        let amount = relation_input.get("amount").and_then(Json::as_i64).unwrap_or(1);
        parts.push(has(
            shared,
            model_type,
            relation,
            relation_input.get("condition"),
            operator,
            amount,
        )?);
    }

    Ok(Condition::All(parts))
}

/// A `has` condition on the relation field `relation` of `model_type`.
pub(crate) fn has(
    shared: &Shared,
    model_type: &str,
    relation: &str,
    condition: Option<&Json>,
    operator: Operator,
    amount: i64,
) -> Result<Condition> {
    let found: &Relation = shared
        .relation(model_type, relation)
        .ok_or_else(|| Error::client(format!("The relation {relation} does not exist on {model_type}.")))?;

    let mut related = QuerySpec::table(found.related.table.clone());
    apply_global_scopes(&shared.lighthouse, &found.related, &mut related, None, &[]);
    if let Some(condition) = condition.filter(|condition| !condition.is_null()) {
        related.filter(build(shared, &found.related_type, condition)?);
    }
    if let Some((column, value)) = &found.morph {
        related.filter(Condition::eq(column.clone(), value.clone()));
    }

    let (foreign, pivot) = match &found.pivot {
        None => (found.foreign.clone(), None),
        Some(pivot) => {
            let mut query = QuerySpec::table(pivot.table.clone());
            if let Some((column, value)) = &pivot.morph {
                query.filter(Condition::eq(column.clone(), value.clone()));
            }
            (
                pivot.foreign_pivot_key.clone(),
                Some(HasPivot {
                    query,
                    foreign_pivot_key: pivot.foreign_pivot_key.clone(),
                    related_pivot_key: pivot.related_pivot_key.clone(),
                    related_key: found.foreign.clone(),
                }),
            )
        }
    };

    Ok(Condition::Has(Box::new(HasCondition {
        column: found.parent_key.clone(),
        related,
        foreign,
        pivot,
        operator,
        amount,
    })))
}
