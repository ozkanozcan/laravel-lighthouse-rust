//! Batch loading for relation fields, so a list of N parents costs one query per relation instead of N.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use async_graphql::dataloader::Loader;
use serde_json::Value as Json;

use super::plan::{Pivot, Relation};
use crate::datasource::{DataSource, Row};
use crate::error::Error;
use crate::query::{Aggregate, Condition, QuerySpec};

/// A key value, normalized so that `1` and `"1"` match.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum KeyValue {
    Int(i64),
    Text(String),
}

impl KeyValue {
    pub(crate) fn from_json(value: &Json) -> Option<Self> {
        match value {
            Json::Number(number) => Some(
                number
                    .as_i64()
                    .map_or_else(|| Self::Text(number.to_string()), Self::Int),
            ),
            Json::String(text) => Some(match text.parse::<i64>() {
                Ok(int) if int.to_string() == *text => Self::Int(int),
                _ => Self::Text(text.clone()),
            }),
            Json::Bool(flag) => Some(Self::Int(i64::from(*flag))),
            _ => None,
        }
    }

    pub(crate) fn to_json(&self) -> Json {
        match self {
            Self::Int(int) => Json::from(*int),
            Self::Text(text) => Json::String(text.clone()),
        }
    }
}

/// One relation query shape: the relation plus the constraints from the field's arguments.
#[derive(Debug)]
pub(crate) struct Batch {
    pub(crate) id: String,
    pub(crate) relation: Relation,
    /// Conditions and ordering on the related table, without the parent key condition.
    pub(crate) query: QuerySpec,
    /// A `@limit` per parent.
    pub(crate) limit: Option<u64>,
}

/// A request for the related rows of one parent.
#[derive(Debug, Clone)]
pub(crate) struct RelationKey {
    pub(crate) batch: Arc<Batch>,
    pub(crate) value: KeyValue,
}

impl PartialEq for RelationKey {
    fn eq(&self, other: &Self) -> bool {
        self.batch.id == other.batch.id && self.value == other.value
    }
}

impl Eq for RelationKey {}

impl Hash for RelationKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.batch.id.hash(state);
        self.value.hash(state);
    }
}

/// A request for an aggregate over the related rows of one parent.
#[derive(Debug, Clone)]
pub(crate) struct AggregateKey {
    pub(crate) batch: Arc<AggregateBatch>,
    pub(crate) value: KeyValue,
}

/// One aggregate query shape.
#[derive(Debug)]
pub(crate) struct AggregateBatch {
    pub(crate) id: String,
    pub(crate) relation: Relation,
    pub(crate) query: QuerySpec,
    pub(crate) function: Aggregate,
    pub(crate) column: String,
}

impl PartialEq for AggregateKey {
    fn eq(&self, other: &Self) -> bool {
        self.batch.id == other.batch.id && self.value == other.value
    }
}

impl Eq for AggregateKey {}

impl Hash for AggregateKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.batch.id.hash(state);
        self.value.hash(state);
    }
}

/// The loader behind relation and aggregate batching.
pub(crate) struct BatchLoader {
    pub(crate) source: Arc<dyn DataSource>,
}

fn group_by_batch<K: Clone, B: ?Sized>(keys: &[K], batch_id: impl Fn(&K) -> (&str, Arc<B>)) -> Vec<(Arc<B>, Vec<K>)> {
    let mut groups: Vec<(String, Arc<B>, Vec<K>)> = Vec::new();

    for key in keys {
        let (id, batch) = batch_id(key);
        match groups.iter_mut().find(|(existing, _, _)| existing == id) {
            Some((_, _, members)) => members.push(key.clone()),
            None => groups.push((id.to_owned(), batch, vec![key.clone()])),
        }
    }

    groups.into_iter().map(|(_, batch, members)| (batch, members)).collect()
}

/// Index links by the related key. A row may belong to several parents, or to one parent more than once.
pub(super) struct PivotRows {
    by_related: HashMap<KeyValue, Vec<Row>>,
}

impl PivotRows {
    pub(super) async fn load(
        source: &dyn DataSource,
        pivot: &Pivot,
        parents: Condition,
        related_key: &str,
        query: &mut QuerySpec,
    ) -> Result<Self, Error> {
        let mut links = QuerySpec::table(pivot.table.clone());
        links.filter(parents);
        if let Some((column, value)) = &pivot.morph {
            links.filter(Condition::eq(column.clone(), value.clone()));
        }
        // A through table may soft delete; pivot tables never do.
        links.trashed = query.trashed;
        let mut by_related: HashMap<KeyValue, Vec<Row>> = HashMap::new();
        let mut keys = Vec::new();
        for row in source.select(links).await? {
            if let Some(value) = row.get(&pivot.related_pivot_key)
                && let Some(key) = KeyValue::from_json(value)
            {
                by_related
                    .entry(key)
                    .or_insert_with(|| {
                        keys.push(value.clone());
                        Vec::new()
                    })
                    .push(row);
            }
        }
        query.filter(Condition::is_in(related_key.to_owned(), keys));
        Ok(Self { by_related })
    }

    pub(super) fn has_multiple_links(&self) -> bool {
        self.by_related.values().any(|links| links.len() > 1)
    }

    // Iterate in query order, never in hash order.
    pub(super) fn matches<'a>(
        &'a self,
        rows: &'a [Row],
        related_key: &'a str,
    ) -> impl Iterator<Item = (&'a Row, &'a Row)> + 'a {
        rows.iter().flat_map(move |row| {
            let links = row
                .get(related_key)
                .and_then(KeyValue::from_json)
                .and_then(|key| self.by_related.get(&key));
            links.into_iter().flatten().map(move |link| (row, link))
        })
    }

    pub(super) fn attach((row, link): (&Row, &Row)) -> Row {
        let mut item = row.clone();
        item.insert("pivot".to_owned(), Json::Object(link.clone()));
        item
    }
}

/// The related rows for each parent value: one query, or two with a pivot table.
pub(crate) async fn load_related(
    source: &dyn DataSource,
    relation: &Relation,
    query: &QuerySpec,
    values: &[KeyValue],
) -> Result<HashMap<KeyValue, Vec<Row>>, Error> {
    let mut out: HashMap<KeyValue, Vec<Row>> = HashMap::new();
    let parent_values: Vec<Json> = values.iter().map(KeyValue::to_json).collect();

    match &relation.pivot {
        None => {
            let mut spec = query.clone();
            spec.filter(Condition::is_in(relation.foreign.clone(), parent_values));
            if let Some((column, value)) = &relation.morph {
                spec.filter(Condition::eq(column.clone(), value.clone()));
            }

            for row in source.select(spec).await? {
                if let Some(key) = row.get(&relation.foreign).and_then(KeyValue::from_json) {
                    out.entry(key).or_default().push(row);
                }
            }
        }
        Some(pivot) => {
            let mut spec = query.clone();
            let parents = Condition::is_in(pivot.foreign_pivot_key.clone(), parent_values);
            let links = PivotRows::load(source, pivot, parents, &relation.foreign, &mut spec).await?;
            let rows = source.select(spec).await?;
            for (row, link) in links.matches(&rows, &relation.foreign) {
                if let Some(parent) = link.get(&pivot.foreign_pivot_key).and_then(KeyValue::from_json) {
                    out.entry(parent).or_default().push(PivotRows::attach((row, link)));
                }
            }
        }
    }

    Ok(out)
}

impl Loader<RelationKey> for BatchLoader {
    type Value = Vec<Row>;
    type Error = Error;

    async fn load(&self, keys: &[RelationKey]) -> Result<HashMap<RelationKey, Vec<Row>>, Error> {
        let mut out = HashMap::new();

        for (batch, members) in group_by_batch(keys, |key| (key.batch.id.as_str(), Arc::clone(&key.batch))) {
            let values: Vec<KeyValue> = members.iter().map(|key| key.value.clone()).collect();
            let mut rows = load_related(self.source.as_ref(), &batch.relation, &batch.query, &values).await?;

            for key in members {
                let mut related = rows.remove(&key.value).unwrap_or_default();
                if let Some(limit) = batch.limit {
                    related.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
                }
                out.insert(key, related);
            }
        }

        Ok(out)
    }
}

/// An aggregate computed over loaded rows, for relations through a pivot or intermediate table.
fn aggregate_rows(rows: &[Row], function: Aggregate, column: &str) -> Json {
    let values: Vec<&Json> = rows
        .iter()
        .filter_map(|row| {
            if column == "*" {
                Some(&Json::Bool(true))
            } else {
                row.get(column)
            }
        })
        .filter(|value| !value.is_null())
        .collect();
    let numbers: Vec<f64> = values
        .iter()
        .filter_map(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .collect();
    let number = |value: f64| {
        if value.fract() == 0.0 && value.abs() < 9.0e15 {
            Json::from(value as i64)
        } else {
            serde_json::Number::from_f64(value).map_or(Json::Null, Json::Number)
        }
    };

    match function {
        Aggregate::Count => Json::from(values.len()),
        Aggregate::CountDistinct => {
            let mut distinct: Vec<String> = values.iter().map(|value| value.to_string()).collect();
            distinct.sort();
            distinct.dedup();
            Json::from(distinct.len())
        }
        _ if numbers.is_empty() => Json::Null,
        Aggregate::Sum => number(numbers.iter().sum()),
        Aggregate::Avg => number(numbers.iter().sum::<f64>() / numbers.len() as f64),
        Aggregate::Min => number(numbers.iter().copied().fold(f64::INFINITY, f64::min)),
        Aggregate::Max => number(numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max)),
    }
}

impl Loader<AggregateKey> for BatchLoader {
    type Value = Json;
    type Error = Error;

    async fn load(&self, keys: &[AggregateKey]) -> Result<HashMap<AggregateKey, Json>, Error> {
        let mut out = HashMap::new();

        for (batch, members) in group_by_batch(keys, |key| (key.batch.id.as_str(), Arc::clone(&key.batch))) {
            let values: Vec<Json> = members.iter().map(|key| key.value.to_json()).collect();

            if batch.relation.pivot.is_some() {
                let parents: Vec<KeyValue> = members.iter().map(|key| key.value.clone()).collect();
                let rows = load_related(self.source.as_ref(), &batch.relation, &batch.query, &parents).await?;
                for key in members {
                    let related = rows.get(&key.value).map_or(&[][..], Vec::as_slice);
                    out.insert(key.clone(), aggregate_rows(related, batch.function, &batch.column));
                }
                continue;
            }

            let mut spec = batch.query.clone();
            spec.filter(Condition::is_in(batch.relation.foreign.clone(), values));
            if let Some((column, value)) = &batch.relation.morph {
                spec.filter(Condition::eq(column.clone(), value.clone()));
            }
            let group_column = batch.relation.foreign.clone();

            let results = self
                .source
                .aggregate(spec, batch.function, batch.column.clone(), Some(group_column))
                .await?;

            let by_key: HashMap<KeyValue, Json> = results
                .into_iter()
                .filter_map(|(key, value)| Some((KeyValue::from_json(&key)?, value)))
                .collect();

            let empty = match batch.function {
                Aggregate::Count | Aggregate::CountDistinct => Json::from(0),
                _ => Json::Null,
            };

            for key in members {
                let value = by_key.get(&key.value).cloned().unwrap_or_else(|| empty.clone());
                out.insert(key, value);
            }
        }

        Ok(out)
    }
}
