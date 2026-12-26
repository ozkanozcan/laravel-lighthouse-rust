//! Batch loading for relation fields, so a list of N parents costs one query per relation instead of N.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use crate::engine::dataloader::Loader;
use indexmap::IndexMap;
use serde_json::Value as Json;
use tokio::sync::oneshot;

use super::plan::{Pivot, Relation};
use super::value::integer_id;
use crate::datasource::{Context, DataSource, Row, Spawner};
use crate::error::Error;
use crate::query::{Aggregate, Condition, Partition, PartitionBatch, QuerySpec};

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
            Json::String(text) => Some(integer_id(text).map_or_else(|| Self::Text(text.clone()), Self::Int)),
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

type PageResult = Result<Option<(Vec<Row>, u64)>, Error>;

#[derive(Default)]
struct PendingPages {
    generation: Arc<()>,
    waiters: HashMap<KeyValue, Vec<oneshot::Sender<PageResult>>>,
}

impl PendingPages {
    fn send(&mut self, key: &Json, result: PageResult) {
        if let Some(key) = KeyValue::from_json(key)
            && let Some(mut waiters) = self.waiters.remove(&key)
            && let Some(last) = waiters.pop()
        {
            for waiter in waiters {
                drop(waiter.send(result.clone()));
            }
            drop(last.send(result));
        }
    }

    fn finish(mut self, result: Result<Option<PartitionBatch>, Error>) {
        let remaining = match result {
            Ok(Some(batch)) => {
                for key in batch.retry {
                    self.send(&key, Ok(None));
                }
                for page in batch.pages {
                    self.send(&page.key, Ok(Some((page.rows, page.total))));
                }
                // A supported batch omits parents with no matches.
                Ok(Some((Vec::new(), 0)))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        };
        for waiter in self.waiters.into_values().flatten() {
            drop(waiter.send(remaining.clone()));
        }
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
    source: Arc<dyn DataSource>,
    spawner: Option<Spawner>,
    pages: Mutex<HashMap<String, PendingPages>>,
}

fn group_by_batch<'a, K: Clone, B: 'a>(
    mut keys: &'a [K],
    batch_of: impl Fn(&K) -> (&str, &B),
) -> impl Iterator<Item = (&'a B, Vec<K>)> {
    // Comparing a few query IDs is cheaper than hashing each long ID.
    const LINEAR_LIMIT: usize = 32;
    let mut linear: Vec<(&str, (&B, Vec<K>))> = Vec::new();
    let mut indexed = IndexMap::new();

    while let Some((key, rest)) = keys.split_first() {
        let (id, batch) = batch_of(key);
        if let Some((_, (_, members))) = linear.iter_mut().find(|(existing, _)| *existing == id) {
            members.push(key.clone());
        } else if linear.len() < LINEAR_LIMIT {
            linear.push((id, (batch, vec![key.clone()])));
        } else {
            indexed.extend(std::mem::take(&mut linear));
            break;
        }
        keys = rest;
    }

    // Hash each run once, even when a single query dominates a large batch.
    for run in keys.chunk_by(|a, b| batch_of(a).0 == batch_of(b).0) {
        let (id, batch) = batch_of(&run[0]);
        let (_, members) = indexed
            .entry(id)
            .or_insert_with(|| (batch, Vec::with_capacity(run.len())));
        members.extend_from_slice(run);
    }

    linear.into_iter().chain(indexed).map(|(_, group)| group)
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

/// Visit each matching link in query order, borrowing the rows until a caller needs to attach them.
async fn for_each_pivot_match(
    source: &dyn DataSource,
    pivot: &Pivot,
    related_key: &str,
    query: &QuerySpec,
    parent_values: Vec<Json>,
    mut visit: impl FnMut(KeyValue, &Row, &Row),
) -> Result<(), Error> {
    let mut spec = query.clone();
    let parents = Condition::is_in(pivot.foreign_pivot_key.clone(), parent_values);
    let links = PivotRows::load(source, pivot, parents, related_key, &mut spec).await?;
    let rows = source.select(spec).await?;
    for (row, link) in links.matches(&rows, related_key) {
        if let Some(parent) = link.get(&pivot.foreign_pivot_key).and_then(KeyValue::from_json) {
            visit(parent, row, link);
        }
    }
    Ok(())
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
            for_each_pivot_match(
                source,
                pivot,
                &relation.foreign,
                query,
                parent_values,
                |parent, row, link| {
                    out.entry(parent).or_default().push(PivotRows::attach((row, link)));
                },
            )
            .await?;
        }
    }

    Ok(out)
}

impl Loader<RelationKey> for BatchLoader {
    type Value = Vec<Row>;
    type Error = Error;

    async fn load(&self, keys: &[RelationKey]) -> Result<HashMap<RelationKey, Vec<Row>>, Error> {
        let mut out = HashMap::new();

        for (batch, members) in group_by_batch(keys, |key| (key.batch.id.as_str(), key.batch.as_ref())) {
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

impl BatchLoader {
    pub(super) fn new(context: &Context) -> Self {
        Self {
            source: Arc::clone(context.source()),
            spawner: context.spawner.clone(),
            pages: Mutex::default(),
        }
    }

    /// Collect keys in the request task before spawning the query. A zero-delay background
    /// timer can race sibling resolvers on another worker and split one list into many loads.
    pub(super) async fn page(
        &self,
        id: String,
        value: &KeyValue,
        query: &QuerySpec,
        mut partition: Partition,
        relation: &Relation,
    ) -> PageResult {
        let (send, receive) = oneshot::channel();
        let mut ready = None;
        let generation = {
            let mut pages = self.pages.lock().expect("page queue poisoned");
            let batch = pages.entry(id.clone()).or_default();
            batch.waiters.entry(value.clone()).or_default().push(send);
            let generation = Arc::clone(&batch.generation);
            if batch.waiters.len() >= 1000 {
                ready = pages.remove(&id);
            }
            generation
        };
        if ready.is_none() {
            tokio::task::yield_now().await;
            // Any sibling can dispatch if another was cancelled, but a late waiter
            // must never flush a newer batch for the same relation.
            let mut pages = self.pages.lock().expect("page queue poisoned");
            if pages
                .get(&id)
                .is_some_and(|batch| Arc::ptr_eq(&batch.generation, &generation))
            {
                ready = pages.remove(&id);
            }
        }

        if let Some(batch) = ready {
            let source = Arc::clone(&self.source);
            let mut query = query.clone();
            if relation.pivot.is_none()
                && let Some((column, morph)) = &relation.morph
            {
                query.filter(Condition::eq(column.clone(), morph.clone()));
            }
            let via = relation.pivot.as_ref().map(|pivot| {
                let mut join = pivot.join(&relation.foreign);
                join.query.trashed = query.trashed;
                join
            });
            partition.keys = batch.waiters.keys().map(KeyValue::to_json).collect();
            let load = async move {
                let result = match via {
                    Some(pivot) => source.select_partitioned_via(query, pivot, partition).await,
                    None => source
                        .select_partitioned(query, partition)
                        .await
                        .map(|pages| pages.map(Into::into)),
                };
                batch.finish(result);
            };
            if let Some(spawn) = &self.spawner {
                spawn(Box::pin(load));
            } else {
                tokio::spawn(load);
            }
        }
        receive.await.map_err(Error::internal)?
    }
}

/// The running result for one parent, without materializing its related rows.
enum AggregateAccumulator {
    Count(usize),
    CountDistinct(HashSet<String>),
    Sum(Option<f64>),
    Avg { sum: f64, count: usize },
    Min(f64),
    Max(f64),
}

impl AggregateAccumulator {
    fn new(function: Aggregate) -> Self {
        match function {
            Aggregate::Count => Self::Count(0),
            Aggregate::CountDistinct => Self::CountDistinct(HashSet::new()),
            Aggregate::Sum => Self::Sum(None),
            Aggregate::Avg => Self::Avg { sum: 0.0, count: 0 },
            Aggregate::Min => Self::Min(f64::INFINITY),
            Aggregate::Max => Self::Max(f64::NEG_INFINITY),
        }
    }

    fn push(&mut self, row: &Row, link: &Row, column: &str) {
        // Both * and the attached pivot are non-null and non-numeric. Only DISTINCT needs the link itself.
        let value = match column {
            "*" | "pivot" => &Json::Bool(true),
            _ => match row.get(column) {
                None | Some(Json::Null) => return,
                Some(value) => value,
            },
        };
        let number = || {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        };

        match self {
            Self::Count(count) => *count += 1,
            Self::CountDistinct(values) => {
                let key = if column == "pivot" {
                    serde_json::to_string(link).expect("a JSON object always serializes")
                } else {
                    value.to_string()
                };
                values.insert(key);
            }
            Self::Sum(sum) => {
                if let Some(value) = number() {
                    *sum.get_or_insert(0.0) += value;
                }
            }
            Self::Avg { sum, count } => {
                if let Some(value) = number() {
                    *sum += value;
                    *count += 1;
                }
            }
            Self::Min(min) => {
                if let Some(value) = number() {
                    *min = min.min(value);
                }
            }
            Self::Max(max) => {
                if let Some(value) = number() {
                    *max = max.max(value);
                }
            }
        }
    }

    fn finish(&self) -> Json {
        match self {
            Self::Count(count) => Json::from(*count),
            Self::CountDistinct(values) => Json::from(values.len()),
            Self::Sum(None) | Self::Avg { count: 0, .. } => Json::Null,
            Self::Sum(Some(value)) | Self::Min(value) | Self::Max(value) => aggregate_number(*value),
            Self::Avg { sum, count } => aggregate_number(sum / *count as f64),
        }
    }
}

fn aggregate_number(value: f64) -> Json {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Json::from(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Json::Null, Json::Number)
    }
}

impl Loader<AggregateKey> for BatchLoader {
    type Value = Json;
    type Error = Error;

    async fn load(&self, keys: &[AggregateKey]) -> Result<HashMap<AggregateKey, Json>, Error> {
        let mut out = HashMap::new();

        for (batch, members) in group_by_batch(keys, |key| (key.batch.id.as_str(), key.batch.as_ref())) {
            let values: Vec<Json> = members.iter().map(|key| key.value.to_json()).collect();

            let empty = match batch.function {
                Aggregate::Count | Aggregate::CountDistinct => Json::from(0),
                _ => Json::Null,
            };

            if let Some(pivot) = &batch.relation.pivot {
                let mut groups = HashMap::new();
                for_each_pivot_match(
                    self.source.as_ref(),
                    pivot,
                    &batch.relation.foreign,
                    &batch.query,
                    values,
                    |parent, row, link| {
                        groups
                            .entry(parent)
                            .or_insert_with(|| AggregateAccumulator::new(batch.function))
                            .push(row, link, &batch.column);
                    },
                )
                .await?;

                for key in members {
                    let value = groups
                        .get(&key.value)
                        .map_or_else(|| empty.clone(), AggregateAccumulator::finish);
                    out.insert(key, value);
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

            for key in members {
                let value = by_key.get(&key.value).cloned().unwrap_or_else(|| empty.clone());
                out.insert(key, value);
            }
        }

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyValue, PendingPages, group_by_batch, oneshot};
    use crate::query::{PartitionBatch, PartitionPage};

    #[test]
    fn a_partial_batch_distinguishes_retries_from_empty_and_past_end_pages() {
        let mut pending = PendingPages::default();
        let replies = [1, 2, 2, 3].map(|id| {
            let (send, receive) = oneshot::channel();
            pending.waiters.entry(KeyValue::Int(id)).or_default().push(send);
            receive
        });
        pending.finish(Ok(Some(PartitionBatch {
            pages: vec![PartitionPage {
                key: 1.into(),
                rows: Vec::new(),
                total: 4,
            }],
            retry: vec!["2".into()],
        })));
        let totals = replies.map(|mut reply| reply.try_recv().unwrap().unwrap().map(|(_, total)| total));
        assert_eq!(totals, [Some(4), None, None, Some(0)]);
    }

    #[test]
    fn groups_interleaved_keys_in_first_seen_order_with_first_representatives() {
        let keys = [("b", 0), ("a", 1), ("b", 2), ("c", 3), ("a", 4)];

        let groups = group_by_batch(&keys, |key| (key.0, &key.1)).collect::<Vec<_>>();

        assert_eq!(
            groups,
            vec![
                (&0, vec![("b", 0), ("b", 2)]),
                (&1, vec![("a", 1), ("a", 4)]),
                (&3, vec![("c", 3)]),
            ]
        );

        let empty: [(&str, usize); 0] = [];
        assert!(group_by_batch(&empty, |key| (key.0, &key.1)).next().is_none());
    }

    #[test]
    fn keeps_runs_and_later_matches_together_across_the_index_transition() {
        let ids = (0..64).flat_map(|id| [id, id]).chain(0..64);
        let keys: Vec<_> = ids.enumerate().map(|(i, id)| (id.to_string(), i)).collect();

        let groups = group_by_batch(&keys, |key| (key.0.as_str(), &key.1)).collect::<Vec<_>>();

        assert_eq!(groups.len(), 64);
        for (i, (&first, members)) in groups.into_iter().enumerate() {
            assert_eq!(first, 2 * i);
            assert_eq!(
                members,
                [keys[first].clone(), keys[first + 1].clone(), keys[128 + i].clone()]
            );
        }
    }
}
