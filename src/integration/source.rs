//! The [`DataSource`] on the framework's query builder, validation, hashing and rate limiter.

mod pagination;
mod writes;

pub(super) use writes::ModelWrites;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ::laravel::db::{self, Builder, Decode, FromRow, Values, col};
use ::laravel::model::Model;
use ::laravel::validation::{DatabaseRules, Rule, Rules, ValidationError};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value as Json};

use crate::datasource::{DataSource, Mutation, MutationOutput, Row};
use crate::error::{Error, Result};
use crate::query::{
    Aggregate, Condition, DatePart, HasPivot, Operator, Partition, PartitionBatch, PartitionPage, QuerySpec,
    TextPosition, Trashed,
};
use crate::registry::ModelInfo;
use crate::rules::{FieldRules, RuleSpec, ValueKind};

/// A row decoded without a struct: every column becomes a JSON value.
struct DynRow(Row);

fn decode_column(row: &db::Row, index: usize) -> Json {
    fn attempt<T: Decode>(row: &db::Row, index: usize) -> Option<Option<T>> {
        Option::<T>::decode(row, index).ok()
    }

    if let Some(value) = attempt::<i64>(row, index) {
        return value.map_or(Json::Null, Json::from);
    }
    if let Some(value) = attempt::<f64>(row, index) {
        return value.map_or(Json::Null, |value| {
            serde_json::Number::from_f64(value).map_or(Json::Null, Json::Number)
        });
    }
    if let Some(value) = attempt::<String>(row, index) {
        return value.map_or(Json::Null, Json::String);
    }
    if let Some(value) = attempt::<bool>(row, index) {
        return value.map_or(Json::Null, Json::Bool);
    }
    if let Some(value) = attempt::<jiff::Timestamp>(row, index) {
        return value.map_or(Json::Null, |value| Json::String(value.to_string()));
    }
    if let Some(value) = attempt::<jiff::civil::DateTime>(row, index) {
        return value.map_or(Json::Null, |value| Json::String(value.to_string()));
    }
    if let Some(value) = attempt::<jiff::civil::Date>(row, index) {
        return value.map_or(Json::Null, |value| Json::String(value.to_string()));
    }
    if let Some(value) = attempt::<jiff::civil::Time>(row, index) {
        return value.map_or(Json::Null, |value| Json::String(value.to_string()));
    }
    if let Some(value) = attempt::<::laravel::numeric::Decimal>(row, index) {
        return value.map_or(Json::Null, |value| Json::String(value.to_string()));
    }
    if let Some(value) = attempt::<Json>(row, index) {
        return value.unwrap_or(Json::Null);
    }

    Json::Null
}

impl FromRow for DynRow {
    fn from_row(row: &db::Row) -> ::laravel::Result<Self> {
        let names: Vec<String> = row.column_names().into_iter().map(str::to_owned).collect();
        let mut out = Map::new();

        for (index, name) in names.into_iter().enumerate() {
            out.insert(name, decode_column(row, index));
        }

        Ok(Self(out))
    }
}

fn internal(error: impl std::fmt::Display) -> Error {
    Error::internal(error)
}

/// A JSON value as a bound database value.
fn bind(value: &Json) -> db::Value<'static> {
    match value {
        Json::Null => db::Value::Text(None),
        Json::Bool(flag) => db::Value::Boolean(Some(*flag)),
        Json::Number(number) => {
            if let Some(int) = number.as_i64() {
                db::Value::BigInteger(Some(int))
            } else if let Some(unsigned) = number.as_u64() {
                db::Value::UnsignedInteger(Some(unsigned))
            } else {
                db::Value::Double(number.as_f64())
            }
        }
        Json::String(text) => db::Value::Text(Some(Cow::Owned(text.clone()))),
        other => db::Value::Text(Some(Cow::Owned(other.to_string()))),
    }
}

pub(super) fn model_text_key<M: Model>() -> Option<&'static str> {
    use std::any::TypeId;

    (TypeId::of::<M::Key>() == TypeId::of::<String>()).then(|| M::META.key.name())
}

fn is_text_column(sql_type: &str) -> bool {
    let name = sql_type.split('(').next().unwrap_or_default().trim();
    matches!(
        name.to_ascii_lowercase().as_str(),
        "char" | "character" | "varchar" | "character varying" | "text" | "tinytext" | "mediumtext" | "longtext"
    )
}

// MySQL compares a text column numerically when bound to an integer, making `7` match `007` too.
fn text_key_value(column: &str, value: &Json, text_keys: &[String]) -> Option<String> {
    ((value.is_i64() || value.is_u64()) && text_keys.iter().any(|key| key == column)).then(|| value.to_string())
}

/// What the data source knows about a table.
#[derive(Clone, Default)]
pub(crate) struct TableInfo {
    pub(super) writes: Option<ModelWrites>,
    pub(super) text_keys: Arc<[String]>,
    pub(crate) created_at: Option<String>,
    pub(crate) updated_at: Option<String>,
    pub(crate) deleted_at: Option<String>,
}

type Tables = HashMap<String, TableInfo>;

fn compare(expr: db::Expr, operator: Operator, value: db::Value<'static>) -> db::Condition {
    match operator {
        Operator::Eq => expr.eq(value),
        Operator::Ne => expr.ne(value),
        Operator::Lt => expr.lt(value),
        Operator::Le => expr.le(value),
        Operator::Gt => expr.gt(value),
        Operator::Ge => expr.ge(value),
        Operator::Like => expr.like(value),
        Operator::NotLike => !expr.like(value),
    }
}

/// Whether a count of zero satisfies `count <op> amount`.
fn zero_satisfies(operator: Operator, amount: i64) -> bool {
    match operator {
        Operator::Eq => amount == 0,
        Operator::Ne => amount != 0,
        Operator::Lt => 0 < amount,
        Operator::Le => 0 <= amount,
        Operator::Gt => 0 > amount,
        Operator::Ge => 0 >= amount,
        Operator::Like | Operator::NotLike => false,
    }
}

fn lookup_column<'a>(table: &str, column: &'a str) -> &'a str {
    column
        .strip_prefix(table)
        .and_then(|name| name.strip_prefix('.'))
        .unwrap_or(column)
}

fn to_condition(condition: &Condition, tables: &Tables, table: &str, text_keys: &[String]) -> db::Condition {
    let bind_lookup = |column: &str, value: &Json| {
        if !text_keys.is_empty()
            && let Some(text) = text_key_value(lookup_column(table, column), value, text_keys)
        {
            return db::Value::Text(Some(Cow::Owned(text)));
        }
        bind(value)
    };

    match condition {
        Condition::Compare {
            column,
            operator,
            value,
            part,
        } => {
            let mut expr = col(column);
            expr = match part {
                None => expr,
                Some(DatePart::Date) => expr.date(),
                Some(DatePart::Year) => expr.year(),
                Some(DatePart::Month) => expr.month(),
                Some(DatePart::Day) => expr.day(),
                Some(DatePart::Time) => expr.time(),
            };

            match (operator, value) {
                (Operator::Eq, Json::Null) => expr.is_null(),
                (Operator::Ne, Json::Null) => expr.is_not_null(),
                (Operator::Eq | Operator::Ne, value) if part.is_none() => {
                    compare(expr, *operator, bind_lookup(column, value))
                }
                (operator, value) => compare(expr, *operator, bind(value)),
            }
        }
        Condition::In { column, values, negate } => {
            let values = values
                .iter()
                .map(|value| bind_lookup(column, value))
                .collect::<Vec<_>>();
            if *negate {
                col(column).is_not_in(values)
            } else {
                col(column).is_in(values)
            }
        }
        Condition::Between {
            column,
            low,
            high,
            negate,
        } => {
            let between = col(column).between(bind(low), bind(high));
            if *negate { !between } else { between }
        }
        Condition::Null { column, negate } => {
            if *negate {
                col(column).is_not_null()
            } else {
                col(column).is_null()
            }
        }
        Condition::Text {
            column,
            position,
            value,
        } => match position {
            TextPosition::Contains => col(column).contains(value),
            TextPosition::StartsWith => col(column).starts_with(value),
            TextPosition::EndsWith => col(column).ends_with(value),
            TextPosition::Exact => col(column).eq(value.as_str()),
        },
        Condition::JsonContains { column, value } => match value {
            // Containing a list means containing each of its items.
            Json::Array(items) => db::all(
                items
                    .iter()
                    .map(|item| col(column).json_contains(bind(item)))
                    .collect::<Vec<_>>(),
            ),
            other => col(column).json_contains(bind(other)),
        },
        Condition::JsonHasKey { column } => col(column).json_has_key(),
        Condition::JsonLength {
            column,
            operator,
            value,
        } => compare(col(column).json_length(), *operator, bind(value)),
        Condition::Has(has) => {
            let related = builder(&has.related, tables, false);
            let (subquery, group) = match &has.pivot {
                None => (related.select([has.foreign.as_str()]), has.foreign.as_str()),
                Some(pivot) => {
                    let keys = related.select([pivot.related_key.as_str()]);
                    let pivot_query = builder(&pivot.query, tables, false)
                        .filter(col(&pivot.related_pivot_key).is_in(keys))
                        .select([pivot.foreign_pivot_key.as_str()]);
                    (pivot_query, pivot.foreign_pivot_key.as_str())
                }
            };
            // A null parent key has no matches. Keep null keys out of the group list so NOT IN stays definite.
            let grouped = subquery.filter(col(group).is_not_null()).group_by([group]);
            let counted = compare(col("*").count(), has.operator, db::Value::BigInteger(Some(has.amount)));
            if zero_satisfies(has.operator, has.amount) {
                col(&has.column).is_null() | col(&has.column).is_not_in(grouped.having(!counted))
            } else {
                col(&has.column).is_not_null() & col(&has.column).is_in(grouped.having(counted))
            }
        }
        Condition::All(conditions) => db::all(
            conditions
                .iter()
                .map(|item| to_condition(item, tables, table, text_keys))
                .collect::<Vec<_>>(),
        ),
        Condition::Any(conditions) => db::any(
            conditions
                .iter()
                .map(|item| to_condition(item, tables, table, text_keys))
                .collect::<Vec<_>>(),
        ),
        Condition::Not(inner) => !to_condition(inner, tables, table, text_keys),
    }
}

/// The query builder for a spec: soft deletes, conditions, and optionally ordering and paging.
fn builder(spec: &QuerySpec, tables: &Tables, with_order: bool) -> Builder {
    let mut query = db::table(spec.table.as_str());

    let info = tables.get(&spec.table);
    if let Some(deleted_at) = info.and_then(|info| info.deleted_at.as_deref()) {
        query = match spec.trashed {
            Trashed::Without => query.filter(col(deleted_at).is_null()),
            Trashed::Only => query.filter(col(deleted_at).is_not_null()),
            Trashed::With => query,
        };
    }

    let text_keys = info.map_or(&[][..], |info| info.text_keys.as_ref());
    for item in &spec.conditions {
        query = query.filter(to_condition(item, tables, &spec.table, text_keys));
    }

    if with_order {
        for order in &spec.orders {
            query = query.order_by(if order.descending {
                col(&order.column).desc()
            } else {
                col(&order.column).asc()
            });
        }
        if let Some(limit) = spec.limit {
            query = query.limit(limit);
        }
        if let Some(offset) = spec.offset {
            if spec.limit.is_none() {
                query = query.limit(u64::MAX >> 1);
            }
            query = query.offset(offset);
        }
    }

    query
}

// PivotRows appends the related keys last. Count the other bindings before expanding
// the list so SQLite can still order and page all matches in one statement.
async fn select_builder(mut spec: QuerySpec, tables: &Tables) -> ::laravel::Result<Builder> {
    let membership = spec.conditions.pop_if(|item| {
        spec.limit.is_some() && matches!(item, Condition::In { values, negate: false, .. } if values.len() > 1)
    });
    let rows = builder(&spec, tables, true);
    let Some(mut item) = membership else {
        return Ok(rows);
    };
    let text_keys = tables.get(&spec.table).map_or(&[][..], |info| info.text_keys.as_ref());
    if let Condition::In { column, values, .. } = &mut item
        && db::default_connection()?.driver() == db::Driver::Sqlite
        && values.len() + rows.to_sql()?.bindings().len() > pagination::MAX_BINDINGS
    {
        let key = lookup_column(&spec.table, column);
        for value in values.iter_mut() {
            if let Some(text) = text_key_value(key, value, text_keys) {
                *value = text.into();
            } else if value.is_u64() && !value.is_i64() {
                // Let the driver reject out-of-range integers instead of rounding them to REAL in json_each.
                return Ok(rows.filter(to_condition(&item, tables, &spec.table, text_keys)));
            }
        }
        let members = sqlite_keys(&spec.table, key, values).await?;
        return Ok(rows.filter(col(column.as_str()).is_in(members)));
    }

    Ok(rows.filter(to_condition(&item, tables, &spec.table, text_keys)))
}

// An IN list applies numeric affinity even to a REAL column. Leaving json_each.value
// untyped keeps large integers exact there. Only TEXT columns need +value so SQLite
// converts numeric keys to text, just as it would for individual bindings.
async fn sqlite_keys(table: &str, column: &str, values: &[Json]) -> ::laravel::Result<Builder> {
    let columns = match table.split_once('.') {
        Some((schema, name)) => db::raw!("pragma_table_xinfo({name}, {schema})"),
        None => db::raw!("pragma_table_xinfo({table})"),
    };
    let text = db::table(columns)
        .filter(db::raw!(
            "name = {column} collate nocase and instr(upper(type), 'INT') = 0 and \
            (instr(upper(type), 'CHAR') or instr(upper(type), 'CLOB') or instr(upper(type), 'TEXT'))"
        ))
        .exists()
        .await?;
    let value = if text { db::raw!("+value") } else { db::raw!("value") };
    let keys = serde_json::to_string(values)?;
    Ok(db::table(db::raw!("json_each({keys})")).select([value]))
}

/// Lower validated helper groups iteratively; native query lowering remains unchanged.
fn enhancement_condition(condition: &Condition, table: &str, text_keys: &[String]) -> Result<db::Condition> {
    enum Task<'a> {
        Node(&'a Condition),
        Finish(usize, bool),
    }
    let mut tasks = vec![Task::Node(condition)];
    let mut results = Vec::new();
    let tables = Tables::new();
    while let Some(task) = tasks.pop() {
        match task {
            Task::Node(Condition::All(children)) | Task::Node(Condition::Any(children)) => {
                let any = matches!(task, Task::Node(Condition::Any(_)));
                tasks.push(Task::Finish(children.len(), any));
                tasks.extend(children.iter().rev().map(Task::Node));
            }
            Task::Node(leaf) => {
                let mut qualified = leaf.clone();
                match &mut qualified {
                    Condition::Compare { column, .. }
                    | Condition::In { column, .. }
                    | Condition::Between { column, .. }
                    | Condition::Null { column, .. } => *column = format!("{table}.{column}"),
                    _ => return Err(Error::internal("Query enhancement produced an unsupported condition.")),
                }
                results.push(to_condition(&qualified, &tables, table, text_keys));
            }
            Task::Finish(count, any) => {
                let children: Vec<_> = results.drain(results.len() - count..).collect();
                results.push(if any { db::any(children) } else { db::all(children) });
            }
        }
    }
    results
        .pop()
        .ok_or_else(|| Error::internal("Query enhancement produced no condition."))
}

/// Append already-validated predicates without replacing caller query state.
pub(super) fn append_filters<M: Model>(mut query: Builder<M>, spec: &QuerySpec) -> Result<Builder<M>> {
    let text_key = model_text_key::<M>().map(str::to_owned);
    for condition in &spec.conditions {
        query = query.filter(enhancement_condition(condition, &spec.table, text_key.as_slice())?);
    }
    for order in &spec.orders {
        let column = col(format!("{}.{}", spec.table, order.column));
        query = query.order_by(if order.descending { column.desc() } else { column.asc() });
    }
    Ok(query)
}

/// The tables a query and its `has` conditions touch.
fn tables_of(spec: &QuerySpec, out: &mut Vec<String>) {
    fn walk(condition: &Condition, out: &mut Vec<String>) {
        match condition {
            Condition::Has(has) => {
                tables_of(&has.related, out);
                if let Some(pivot) = &has.pivot {
                    tables_of(&pivot.query, out);
                }
            }
            Condition::All(items) | Condition::Any(items) => items.iter().for_each(|item| walk(item, out)),
            Condition::Not(inner) => walk(inner, out),
            _ => {}
        }
    }

    out.push(spec.table.clone());
    spec.conditions.iter().for_each(|condition| walk(condition, out));
}

/// The data source behind the `/graphql` route.
pub(crate) struct LaravelSource {
    known: Tables,
    custom_keys: Vec<ModelInfo>,
    discovered: Mutex<Tables>,
    transactional: bool,
}

impl LaravelSource {
    pub(crate) fn new(known: Tables, custom_keys: Vec<ModelInfo>, transactional: bool) -> Self {
        Self {
            known,
            custom_keys,
            discovered: Mutex::new(HashMap::new()),
            transactional,
        }
    }

    fn cached(&self, table: &str) -> Option<TableInfo> {
        self.known
            .get(table)
            .cloned()
            .or_else(|| self.discovered.lock().ok().and_then(|cache| cache.get(table).cloned()))
    }

    /// Read a table's columns once. A table that cannot be inspected counts as plain.
    async fn info(&self, table: &str) -> TableInfo {
        if let Some(found) = self.cached(table) {
            return found;
        }

        let columns = match db::default_connection() {
            Ok(connection) => connection.schema().columns(table).await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let has = |name: &str| {
            columns
                .iter()
                .any(|column| column.name == name)
                .then(|| name.to_owned())
        };
        let found = TableInfo {
            writes: None,
            text_keys: columns
                .iter()
                .filter(|column| {
                    column.name == "id"
                        || self
                            .custom_keys
                            .iter()
                            .any(|model| model.table == table && model.key == column.name)
                })
                .filter(|column| is_text_column(&column.type_name))
                .map(|column| column.name.clone())
                .collect(),
            created_at: has("created_at"),
            updated_at: has("updated_at"),
            deleted_at: has("deleted_at"),
        };

        if let Ok(mut cache) = self.discovered.lock() {
            cache.insert(table.to_owned(), found.clone());
        }

        found
    }

    /// The table information for every table of these queries.
    async fn tables(&self, specs: &[&QuerySpec]) -> Tables {
        let mut names = Vec::new();
        for spec in specs {
            tables_of(spec, &mut names);
        }

        let mut tables = HashMap::new();
        for name in names {
            if let std::collections::hash_map::Entry::Vacant(entry) = tables.entry(name) {
                let info = self.info(entry.key()).await;
                entry.insert(info);
            }
        }
        tables
    }
}

fn values(row: &Row) -> Values {
    row.iter()
        .fold(Values::new(), |values, (column, value)| values.set(column, bind(value)))
}

fn now() -> Json {
    Json::String(::laravel::now().timestamp().strftime("%Y-%m-%d %H:%M:%S").to_string())
}

async fn find(table: &str, key: &str, id: &Json) -> ::laravel::Result<Option<Row>> {
    let row: Option<DynRow> = db::table(table).filter(col(key).eq(bind(id))).first().await?;
    Ok(row.map(|row| row.0))
}

async fn create(table: &str, key: &str, mut row: Row, info: &TableInfo) -> ::laravel::Result<Option<Row>> {
    if let Some(writes) = info.writes {
        return (writes.save)(key, None, row).await;
    }

    for column in [&info.created_at, &info.updated_at].into_iter().flatten() {
        row.entry(column.clone()).or_insert_with(now);
    }

    match row.get(key).filter(|id| !id.is_null()).cloned() {
        Some(id) => {
            db::table(table).insert(values(&row)).await?;
            find(table, key, &id).await
        }
        None => {
            let id = db::table(table).insert_get_id(values(&row), key).await?;
            find(table, key, &Json::from(id)).await
        }
    }
}

async fn update(
    table: &str,
    key: &str,
    id: &Json,
    mut row: Row,
    info: &TableInfo,
    existing: Option<Row>,
) -> ::laravel::Result<Option<Row>> {
    if let Some(writes) = info.writes {
        return (writes.save)(key, Some(id.clone()), row).await;
    }

    let existing = match existing {
        Some(row) => row,
        None => {
            let Some(row) = find(table, key, id).await? else {
                return Ok(None);
            };
            row
        }
    };
    if info
        .deleted_at
        .as_ref()
        .is_some_and(|column| existing.get(column).is_some_and(|value| !value.is_null()))
    {
        return Ok(None);
    }

    row.remove(key);
    if let Some(column) = &info.updated_at {
        row.entry(column.clone()).or_insert_with(now);
    }

    if !row.is_empty() {
        db::table(table)
            .filter(col(key).eq(bind(id)))
            .update(values(&row))
            .await?;
    }

    find(table, key, id).await
}

// Writes that take a primary key directly skip the QuerySpec condition builder.
fn prepare_mutation_key(mutation: &mut Mutation, tables: &Tables) {
    let (table, key, id) = match mutation {
        Mutation::Update { table, key, id, .. } => (table, key, id),
        Mutation::Create { table, key, values } | Mutation::Upsert { table, key, values, .. } => {
            let Some(id) = values.get_mut(key.as_str()) else { return };
            (table, key, id)
        }
        _ => return,
    };
    if let Some(info) = tables.get(table.as_str())
        && let Some(text) = text_key_value(key, id, &info.text_keys)
    {
        *id = Json::String(text);
    }
}

async fn run(mutation: &Mutation, tables: &Tables) -> ::laravel::Result<MutationOutput> {
    let empty = TableInfo::default();
    let info = |table: &str| tables.get(table).unwrap_or(&empty).clone();

    match mutation {
        Mutation::Create { table, key, values } => Ok(MutationOutput::One(
            create(table, key, values.clone(), &info(table)).await?,
        )),
        Mutation::Update { table, key, id, values } => Ok(MutationOutput::One(
            update(table, key, id, values.clone(), &info(table), None).await?,
        )),
        Mutation::Upsert {
            table,
            key,
            identifying,
            values,
        } => {
            let table_info = info(table);
            let mut existing = None;
            if !identifying.is_empty() {
                let mut query = db::table(table.as_str());
                for column in identifying {
                    let Some(value) = values.get(column).filter(|value| !value.is_null()) else {
                        return Err(::laravel::Error::msg("Missing upsert identifying column"));
                    };
                    query = query.filter(col(column.as_str()).eq(bind(value)));
                }
                let found: Option<DynRow> = query.first().await?;
                existing = found.map(|row| row.0);
            }

            if existing.is_none()
                && let Some(id) = values.get(key).filter(|id| !id.is_null())
            {
                existing = find(table, key, id).await?;
            }

            match existing.as_ref().and_then(|row| row.get(key).cloned()) {
                Some(id) => Ok(MutationOutput::One(
                    update(table, key, &id, values.clone(), &table_info, existing).await?,
                )),
                None => Ok(MutationOutput::One(
                    create(table, key, values.clone(), &table_info).await?,
                )),
            }
        }
        Mutation::Delete { query, force } => {
            let selection = builder(query, tables, true);
            if let Some(writes) = info(&query.table).writes {
                return (writes.delete)(selection).await.map(MutationOutput::Many);
            }
            let rows: Vec<DynRow> = selection.get().await?;
            if !rows.is_empty() {
                let soft = info(&query.table).deleted_at.filter(|_| !force);
                match soft {
                    Some(column) => {
                        let stamp = now();
                        builder(query, tables, false)
                            .update(Values::new().set(column.as_str(), bind(&stamp)))
                            .await?;
                        return Ok(MutationOutput::Many(
                            rows.into_iter()
                                .map(|row| {
                                    let mut row = row.0;
                                    row.insert(column.clone(), stamp.clone());
                                    row
                                })
                                .collect(),
                        ));
                    }
                    None => {
                        builder(query, tables, false).delete().await?;
                    }
                }
            }
            Ok(MutationOutput::Many(rows.into_iter().map(|row| row.0).collect()))
        }
        Mutation::Restore { query } => {
            let Some(column) = info(&query.table).deleted_at else {
                return Ok(MutationOutput::Many(Vec::new()));
            };
            let rows: Vec<DynRow> = builder(query, tables, true).get().await?;
            if !rows.is_empty() {
                builder(query, tables, false)
                    .update(Values::new().set(column.as_str(), db::Value::Text(None)))
                    .await?;
            }
            Ok(MutationOutput::Many(
                rows.into_iter()
                    .map(|row| {
                        let mut row = row.0;
                        row.insert(column.clone(), Json::Null);
                        row
                    })
                    .collect(),
            ))
        }
        Mutation::Insert { table, values: row } => {
            let affected = db::table(table.as_str()).insert(values(row)).await?;
            Ok(MutationOutput::Affected(affected))
        }
        Mutation::UpdateWhere { query, values: row } => {
            let affected = builder(query, tables, false).update(values(row)).await?;
            Ok(MutationOutput::Affected(affected))
        }
    }
}

fn aggregate_expr(function: Aggregate, column: &str) -> db::Expr {
    let expr = col(column);
    match function {
        Aggregate::Count => expr.count(),
        Aggregate::CountDistinct => expr.count_distinct(),
        Aggregate::Sum => expr.sum(),
        Aggregate::Avg => expr.avg(),
        Aggregate::Min => expr.min(),
        Aggregate::Max => expr.max(),
    }
}

/// An error that rolls the transaction back and carries the resolver's error out of it.
#[derive(Debug, thiserror::Error)]
#[error("lighthouse: the mutation failed")]
struct Rollback;

impl DataSource for LaravelSource {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            let tables = self.tables(&[&query]).await;
            let selection = select_builder(query, &tables).await.map_err(internal)?;
            let rows: Vec<DynRow> = selection.get().await.map_err(internal)?;
            Ok(rows.into_iter().map(|row| row.0).collect())
        })
    }

    fn select_partitioned(
        &self,
        query: QuerySpec,
        partition: Partition,
    ) -> BoxFuture<'_, Result<Option<Vec<PartitionPage>>>> {
        Box::pin(async move {
            Ok(pagination::select(self, query, None, partition)
                .await?
                .map(|batch| batch.pages))
        })
    }

    fn select_partitioned_via(
        &self,
        query: QuerySpec,
        pivot: HasPivot,
        partition: Partition,
    ) -> BoxFuture<'_, Result<Option<PartitionBatch>>> {
        Box::pin(pagination::select(self, query, Some(pivot), partition))
    }

    fn aggregate(
        &self,
        query: QuerySpec,
        function: Aggregate,
        column: String,
        group_by: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
        Box::pin(async move {
            let tables = self.tables(&[&query]).await;
            let base = builder(&query, &tables, false);
            let expr = aggregate_expr(function, &column).alias("lighthouse_aggregate");

            let rows: Vec<DynRow> = match &group_by {
                Some(group) => base
                    .select((group.as_str(), expr))
                    .group_by([group.as_str()])
                    .get()
                    .await
                    .map_err(internal)?,
                None => base.select([expr]).get().await.map_err(internal)?,
            };

            Ok(rows
                .into_iter()
                .map(|row| {
                    let key = group_by
                        .as_ref()
                        .and_then(|group| row.0.get(group).cloned())
                        .unwrap_or(Json::Null);
                    let value = row.0.get("lighthouse_aggregate").cloned().unwrap_or(Json::Null);
                    (key, value)
                })
                .collect())
        })
    }

    fn mutate(&self, mutations: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        Box::pin(async move {
            let mut specs: Vec<QuerySpec> = Vec::new();
            for mutation in &mutations {
                specs.push(match mutation {
                    Mutation::Create { table, .. }
                    | Mutation::Update { table, .. }
                    | Mutation::Upsert { table, .. }
                    | Mutation::Insert { table, .. } => QuerySpec::table(table.clone()),
                    Mutation::Delete { query, .. }
                    | Mutation::Restore { query }
                    | Mutation::UpdateWhere { query, .. } => query.clone(),
                });
            }
            let tables = self.tables(&specs.iter().collect::<Vec<_>>()).await;
            let transactional = self.transactional && mutations.len() > 1;
            let tables = &tables;
            let work = async move || {
                let mut outputs = Vec::with_capacity(mutations.len());
                for mut mutation in mutations {
                    prepare_mutation_key(&mut mutation, tables);
                    outputs.push(run(&mutation, tables).await?);
                }
                Ok::<_, ::laravel::Error>(outputs)
            };

            if transactional {
                db::transaction(async |_| work().await).await.map_err(internal)
            } else {
                work().await.map_err(internal)
            }
        })
    }

    fn transaction<'a>(&'a self, work: BoxFuture<'a, Result<Json>>) -> BoxFuture<'a, Result<Json>> {
        Box::pin(async move {
            if !self.transactional {
                return work.await;
            }

            let failure: Mutex<Option<Error>> = Mutex::new(None);
            let outcome = db::transaction(async |_| match work.await {
                Ok(value) => Ok(value),
                Err(error) => {
                    if let Ok(mut slot) = failure.lock() {
                        *slot = Some(error);
                    }
                    Err(::laravel::Error::msg(Rollback.to_string()))
                }
            })
            .await;

            match outcome {
                Ok(value) => Ok(value),
                Err(error) => Err(failure
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take())
                    .unwrap_or_else(|| internal(error))),
            }
        })
    }

    fn prepare(&self, tables: Vec<String>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            for table in tables {
                self.info(&table).await;
            }
            Ok(())
        })
    }

    fn cache_get(&self, key: String) -> BoxFuture<'_, Result<Option<Json>>> {
        Box::pin(async move { ::laravel::cache::get::<Json>(&key).await.map_err(internal) })
    }

    fn cache_put(&self, key: String, value: Json, ttl: Option<Duration>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let ttl = ttl.unwrap_or(Duration::from_secs(60 * 60 * 24 * 365));
            let span = jiff::SignedDuration::try_from(ttl).map_err(internal)?;
            ::laravel::cache::put(&key, value, span).await.map_err(internal)
        })
    }

    fn cache_increment(&self, key: String) -> BoxFuture<'_, Result<i64>> {
        Box::pin(async move {
            let span = jiff::SignedDuration::from_secs(60 * 60 * 24 * 365);
            ::laravel::cache::increment_or_add(&key, 1, span)
                .await
                .map_err(internal)
        })
    }

    fn store_upload(
        &self,
        upload: std::sync::Arc<dyn std::any::Any + Send + Sync>,
        disk: Option<String>,
        path: String,
        public: bool,
    ) -> BoxFuture<'_, Result<String>> {
        let _ = public;
        Box::pin(async move {
            let file = upload
                .downcast::<::laravel::http::UploadedFile>()
                .map_err(|_| Error::internal("the upload is not a file"))?;
            let pending = file.store(path);
            let pending = match disk {
                Some(disk) => pending.disk(disk),
                None => pending,
            };
            pending.await.map_err(internal)
        })
    }

    fn validate(&self, rules: Vec<FieldRules>, input: Row) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut set = Rules::new();

            for field in rules {
                let mut list = Vec::new();
                for spec in &field.rules {
                    match spec.name.as_str() {
                        "nullable" => set = set.nullable(field.path.clone()),
                        "sometimes" => set = set.sometimes(field.path.clone()),
                        _ => {}
                    }

                    let message = field
                        .messages
                        .iter()
                        .find(|(rule, _)| rule == &spec.name)
                        .map(|(_, message)| message.clone());

                    for rule in to_rules(spec, field.kind, &field.path)? {
                        list.push(match &message {
                            Some(message) => rule.message(message.clone()),
                            None => rule,
                        });
                    }
                }

                set = set.field(field.path.clone(), list);
                if let Some(attribute) = field.attribute {
                    set = set.label(field.path, attribute);
                }
            }

            match set.validate(&input).await {
                Ok(()) => Ok(()),
                Err(ValidationError::Invalid(errors)) => Err(Error::validation(errors.errors().clone())),
                Err(ValidationError::Failed(error)) => Err(internal(error)),
            }
        })
    }

    fn hash(&self, value: String) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            let hashed = ::laravel::hash::make(&value).await.map_err(internal)?;
            Ok(String::from(hashed))
        })
    }

    fn throttle(&self, key: String, max_attempts: u32, decay: Duration) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            let span = jiff::SignedDuration::try_from(decay).map_err(internal)?;
            let limit = ::laravel::rate_limit::Limit::per(max_attempts.max(1), span);

            match ::laravel::rate_limit::attempt(&key, limit).await.map_err(internal)? {
                Ok(_) => Ok(true),
                Err(_) => Ok(false),
            }
        })
    }
}

fn number(value: &str) -> Result<f64> {
    value
        .parse::<f64>()
        .map_err(|_| Error::internal(format!("the rule parameter [{value}] is not a number")))
}

fn size(value: &str) -> Result<usize> {
    value
        .parse::<usize>()
        .map_err(|_| Error::internal(format!("the rule parameter [{value}] is not a whole number")))
}

fn strip_delimiters(pattern: &str) -> String {
    let mut chars = pattern.chars();
    match (chars.next(), pattern.rfind(|ch: char| !ch.is_ascii_alphabetic())) {
        (Some(delimiter), Some(end))
            if !delimiter.is_alphanumeric() && end > 0 && pattern[end..].starts_with(delimiter) =>
        {
            let flags = &pattern[end + delimiter.len_utf8()..];
            let body = &pattern[delimiter.len_utf8()..end];
            if flags.is_empty() {
                body.to_owned()
            } else {
                format!("(?{flags}){body}")
            }
        }
        _ => pattern.to_owned(),
    }
}

/// Map a Laravel rule string onto the framework's rules.
fn to_rules(spec: &RuleSpec, kind: ValueKind, path: &str) -> Result<Vec<Rule>> {
    let params = &spec.params;
    let first = params.first().map(String::as_str).unwrap_or_default();
    let second = params.get(1).map(String::as_str).unwrap_or_default();
    let field_name = path.rsplit('.').next().unwrap_or(path).to_owned();

    Ok(match spec.name.as_str() {
        "nullable" | "sometimes" | "integer" | "numeric" | "boolean" | "array" => Vec::new(),
        "required" => vec![Rule::required()],
        "filled" => vec![Rule::filled()],
        "present" => vec![Rule::present()],
        "missing" => vec![Rule::missing()],
        "prohibited" => vec![Rule::prohibited()],
        "accepted" => vec![Rule::accepted()],
        "declined" => vec![Rule::declined()],
        "bail" => vec![Rule::bail()],
        "string" => vec![Rule::string()],
        "email" => vec![Rule::email()],
        "url" => vec![Rule::url(params.clone())],
        "uuid" => vec![Rule::uuid(
            params.first().and_then(|version| version.parse::<u8>().ok()),
        )],
        "ulid" => vec![Rule::ulid()],
        "ip" => vec![Rule::ip()],
        "ipv4" => vec![Rule::ipv4()],
        "ipv6" => vec![Rule::ipv6()],
        "mac_address" => vec![Rule::mac_address()],
        "json" => vec![Rule::json()],
        "alpha" => vec![Rule::alpha()],
        "alpha_num" => vec![Rule::alpha_num()],
        "alpha_dash" => vec![Rule::alpha_dash()],
        "ascii" => vec![Rule::ascii()],
        "lowercase" => vec![Rule::lowercase()],
        "uppercase" => vec![Rule::uppercase()],
        "confirmed" => vec![Rule::confirmed()],
        "date" => vec![Rule::date()],
        "timezone" => vec![Rule::timezone()],
        "hex_color" => vec![Rule::hex_color()],
        "base64" => vec![Rule::base64()],
        "distinct" => vec![Rule::distinct()],
        "list" => vec![Rule::list()],
        "file" => vec![Rule::file()],
        "image" => vec![Rule::image()],
        "min" => match kind {
            ValueKind::Number => vec![Rule::min_value(number(first)?)],
            ValueKind::List => vec![Rule::min_items(size(first)?)],
            _ => vec![Rule::min_length(size(first)?)],
        },
        "max" => match kind {
            ValueKind::Number => vec![Rule::max_value(number(first)?)],
            ValueKind::List => vec![Rule::max_items(size(first)?)],
            _ => vec![Rule::max_length(size(first)?)],
        },
        "size" => match kind {
            ValueKind::Number => vec![Rule::between(number(first)?, number(first)?)],
            ValueKind::List => vec![Rule::min_items(size(first)?), Rule::max_items(size(first)?)],
            _ => vec![Rule::min_length(size(first)?), Rule::max_length(size(first)?)],
        },
        "between" => match kind {
            ValueKind::Number => vec![Rule::between(number(first)?, number(second)?)],
            ValueKind::List => vec![Rule::min_items(size(first)?), Rule::max_items(size(second)?)],
            _ => vec![Rule::min_length(size(first)?), Rule::max_length(size(second)?)],
        },
        "in" => vec![Rule::one_of(params.clone())],
        "not_in" => vec![Rule::not_one_of(params.clone())],
        "starts_with" => vec![Rule::starts_with(params.clone())],
        "ends_with" => vec![Rule::ends_with(params.clone())],
        "doesnt_start_with" => vec![Rule::doesnt_start_with(params.clone())],
        "doesnt_end_with" => vec![Rule::doesnt_end_with(params.clone())],
        "same" => vec![Rule::same(first)],
        "different" => vec![Rule::different(first)],
        "gt" => vec![Rule::gt(first)],
        "gte" => vec![Rule::gte(first)],
        "lt" => vec![Rule::lt(first)],
        "lte" => vec![Rule::lte(first)],
        "digits" => vec![Rule::digits(size(first)?)],
        "digits_between" => vec![Rule::digits_between(size(first)?, size(second)?)],
        "min_digits" => vec![Rule::min_digits(size(first)?)],
        "max_digits" => vec![Rule::max_digits(size(first)?)],
        "decimal" => match params.get(1) {
            Some(max) => vec![Rule::decimal_between(size(first)?, size(max)?)],
            None => vec![Rule::decimal(size(first)?)],
        },
        "multiple_of" => vec![Rule::multiple_of(number(first)?)],
        "date_format" => vec![Rule::date_format(params.clone()).map_err(internal)?],
        "after" => match first {
            "today" => vec![Rule::after_today()],
            other => vec![Rule::after(other)],
        },
        "after_or_equal" => match first {
            "today" => vec![Rule::today_or_after()],
            other => vec![Rule::after_or_equal(other)],
        },
        "before" => match first {
            "today" => vec![Rule::before_today()],
            other => vec![Rule::before(other)],
        },
        "before_or_equal" => match first {
            "today" => vec![Rule::today_or_before()],
            other => vec![Rule::before_or_equal(other)],
        },
        "date_equals" => vec![Rule::date_equals(first)],
        "regex" => vec![Rule::regex(strip_delimiters(first)).map_err(internal)?],
        "not_regex" => vec![Rule::not_regex(strip_delimiters(first)).map_err(internal)?],
        "required_if" => vec![Rule::required_if(first, second)],
        "required_unless" => vec![Rule::required_unless(first, second)],
        "required_with" => vec![Rule::required_with(params.clone())],
        "required_with_all" => vec![Rule::required_with_all(params.clone())],
        "required_without" => vec![Rule::required_without(params.clone())],
        "required_without_all" => vec![Rule::required_without_all(params.clone())],
        "required_if_accepted" => vec![Rule::required_if_accepted(first)],
        "required_if_declined" => vec![Rule::required_if_declined(first)],
        "prohibited_if" => vec![Rule::prohibited_if(first, second)],
        "prohibited_unless" => vec![Rule::prohibited_unless(first, second)],
        "prohibited_if_accepted" => vec![Rule::prohibited_if_accepted(first)],
        "prohibited_if_declined" => vec![Rule::prohibited_if_declined(first)],
        "prohibits" => vec![Rule::prohibits(params.clone())],
        "accepted_if" => vec![Rule::accepted_if(first, second)],
        "declined_if" => vec![Rule::declined_if(first, second)],
        "present_if" => vec![Rule::present_if(first, second)],
        "present_unless" => vec![Rule::present_unless(first, second)],
        "present_with" => vec![Rule::present_with(params.clone())],
        "present_with_all" => vec![Rule::present_with_all(params.clone())],
        "missing_if" => vec![Rule::missing_if(first, second)],
        "missing_unless" => vec![Rule::missing_unless(first, second)],
        "missing_with" => vec![Rule::missing_with(params.clone())],
        "missing_with_all" => vec![Rule::missing_with_all(params.clone())],
        "unique" | "exists" => {
            let table = first.to_owned();
            let column = params
                .get(1)
                .filter(|column| !column.is_empty() && *column != "NULL")
                .cloned()
                .unwrap_or(field_name);

            if spec.name == "exists" {
                vec![match kind {
                    ValueKind::Number => Rule::exists_in::<f64>(table, column).into(),
                    _ => Rule::exists_in::<String>(table, column).into(),
                }]
            } else {
                let rule = match kind {
                    ValueKind::Number => Rule::unique_in::<f64>(table, column),
                    _ => Rule::unique_in::<String>(table, column),
                };
                let rule = match params.get(2).filter(|id| !id.is_empty() && *id != "NULL") {
                    Some(id) => rule.ignore(id.clone()),
                    None => rule,
                };
                vec![rule.into()]
            }
        }
        other => {
            return Err(Error::internal(format!(
                "the validation rule [{other}] is not supported"
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enhancement_lowering_rejects_unsupported_leaves() {
        let text = Condition::Text {
            column: "title".into(),
            position: TextPosition::Contains,
            value: "rust".into(),
        };
        for condition in [text.clone(), Condition::All(vec![text])] {
            let result = enhancement_condition(&condition, "posts", &[]);
            assert!(matches!(result, Err(Error::Internal(_))));
        }
    }
}
