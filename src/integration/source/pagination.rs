//! Per-parent pagination. The builder applies the model predicates and binds the values.

mod mysql;
mod via;

use ::laravel::Result;
use ::laravel::db::{self, Builder, col};

use super::{DynRow, LaravelSource, Tables, builder, decode_column, internal, text_key_value};
use crate::query::{HasPivot, Partition, PartitionBatch, PartitionPage, QuerySpec};

// Parent index, row number, total and ambiguity flag precede the model columns.
const MODEL_START: usize = 4;

// SQLite's default limit on the bound values of one statement.
pub(super) const MAX_BINDINGS: usize = 32_766;

// Only simple, quoted identifiers and fixed directions enter raw SQL.
fn simple_column(column: &str) -> bool {
    !column.is_empty() && column.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

// Derived tables do not inherit SQLite's implicit rowid aliases.
fn page_column(column: &str) -> bool {
    simple_column(column)
        && !["rowid", "oid", "_rowid_"]
            .iter()
            .any(|alias| column.eq_ignore_ascii_case(alias))
}

fn order_clause(query: &QuerySpec) -> String {
    let mut clause = String::new();
    for (index, order) in query.orders.iter().enumerate() {
        clause.push_str(if index == 0 { " order by " } else { ", " });
        clause.push_str(&format!("`{}`", order.column));
        if order.descending {
            clause.push_str(" desc");
        }
    }
    clause
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Plan {
    Seek,
    Group,
}

// A matching prefix can also be scanned backwards. Lookups ordered by the primary
// key can use a foreign-key index without repeating a sort for tied rows.
fn supports_order(query: &QuerySpec, primary: Option<&str>, indexes: &[Vec<(Option<String>, u8)>]) -> bool {
    if query.orders.is_empty()
        || primary.is_some_and(|pk| query.orders.iter().any(|o| o.column.eq_ignore_ascii_case(pk)))
    {
        return true;
    }
    indexes.iter().any(|index| {
        let Some(prefix) = index.get(..query.orders.len()) else {
            return false;
        };
        let forward = prefix[0].1 == u8::from(query.orders[0].descending);
        prefix.iter().zip(&query.orders).all(|((column, desc), order)| {
            column
                .as_ref()
                .is_some_and(|name| name.eq_ignore_ascii_case(&order.column))
                && (*desc == u8::from(order.descending)) == forward
        })
    })
}

// Inspect once per batch. A long-lived source can outlive a schema change or see
// a temporary table shadowing the original. Views and virtual columns may evaluate
// expressions outside the requested page, even on a row fetched only to detect ties.
fn rowid_table(table: &str) -> Builder {
    db::table(db::raw!("pragma_table_list({table})")).select([db::raw!(
        "count(*) = 1 and max(type) = 'table' and max(wr) = 0 and not exists \
        (select 1 from pragma_table_xinfo({table}) where hidden = 2 or name = '_rowid_' collate nocase)"
    )])
}

async fn page_plan(query: &QuerySpec, foreign: &str) -> Result<Option<Plan>> {
    let table = query.table.as_str();
    let info = rowid_table(table)
        .add_select((
            // Only complete indexes beginning with the foreign key. An explicit COLLATE
            // can override the column's collation, leaving a full scan for every parent.
            db::raw!(
                "(select json_group_array(json((select json_group_array(json_array(c.name, c.desc) order by c.seqno) \
                from pragma_index_xinfo(i.name) c where c.seqno > 0 and c.key = 1))) \
                from pragma_index_list({table}) i, pragma_index_info(i.name) f, sqlite_schema s \
                where i.partial = 0 and f.seqno = 0 and f.name = {foreign} collate nocase \
                and s.type = 'index' and s.name = i.name and instr(lower(s.sql), 'collate') = 0)"
            ),
            db::raw!("(select max(name) from pragma_table_xinfo({table}) where pk > 0 having count(*) = 1)"),
        ))
        .into_query()
        .select()
        .await?;
    let Some(row) = info.first() else {
        return Ok(None);
    };
    if row.try_get::<i64>(0)? != 1 {
        return Ok(None);
    }
    let indexes: Vec<Vec<(Option<String>, u8)>> = serde_json::from_str(&row.try_get::<String>(1)?)?;
    if indexes.is_empty() {
        return Ok(Some(Plan::Group));
    }
    let primary: Option<String> = row.try_get(2)?;
    Ok(supports_order(query, primary.as_deref(), &indexes).then_some(Plan::Seek))
}

// Aggregate input order is not guaranteed. The page and the array need the same explicit order.
// For an unindexed scan with no user predicates, preserve SQLite's table scan direction. On an
// indexed table the order can differ per key, so ambiguous results will be read back individually.
fn rowids(column: &'static str, query: &QuerySpec) -> db::Raw {
    let order = if query.orders.is_empty() {
        format!(
            " order by case when (select reverse_unordered_selects from pragma_reverse_unordered_selects) \
                 then ~{column} else {column} end"
        )
    } else {
        order_clause(query)
    };
    db::raw!(db::AssertSqlSafe(format!("json_group_array({column}{order})")))
}

// With a matching index, the subquery can stop after the page and its neighbours.
// Project only what the aggregate needs so a covering index can satisfy this lookup.
fn indexed(query: &QuerySpec, tables: &Tables, partition: &Partition, keys: &str, start: u64, limit: u64) -> Builder {
    let parents = db::table(db::raw!("json_each({keys})")).select((
        col("key").alias("__lighthouse_index"),
        db::raw!("+value").alias("__lighthouse_key"),
    ));
    let parent = col(&partition.column).eq(db::raw!("+parents.__lighthouse_key"));
    let total = if partition.include_total {
        db::expr(
            builder(query, tables, false)
                .filter(parent.clone())
                .select([db::raw!("count(*)")]),
        )
    } else {
        db::expr(0)
    };
    // Prevent subquery flattening from repeating the count per visible row.
    let pages = db::table(db::sub(parents, "parents"))
        .select((col("parents.__lighthouse_index").alias("n"), total.alias("t")))
        .limit(partition.keys.len() as u64);
    if partition.limit == 0 {
        return pages;
    }

    let ids = indexed_ids(query, tables, parent, start, limit);
    pages.add_select([ids.alias("ids")])
}

// Both direct and through pages pick ordered rowids before loading the model columns.
fn indexed_ids(query: &QuerySpec, tables: &Tables, parent: db::Condition, start: u64, limit: u64) -> db::Expr {
    let mut page = builder(query, tables, true)
        .filter(parent)
        .select([col("_rowid_").alias("__lighthouse_id")])
        .limit(limit)
        .offset(start);
    for order in &query.orders {
        page = page.add_select([order.column.as_str()]);
    }
    db::expr(db::table(db::sub(page, "picked")).select([rowids("__lighthouse_id", query)]))
}

// SQLite lets WHERE refer to SELECT aliases. Filter in a separate scope so
// a missing column cannot silently resolve to a batch alias such as fk or rid.
fn filtered_rows(query: Builder) -> Builder {
    let rows = query.select(("*", col("_rowid_").alias("_rowid_")));
    db::table(db::sub(rows, "filtered"))
}

// A lookup per parent would repeatedly scan an unindexed table. Group compact rowids
// instead, and load model columns only for the requested slice.
fn grouped(query: &QuerySpec, tables: &Tables, partition: &Partition, keys: &str) -> Builder {
    let foreign = &partition.column;
    let values = db::table(db::raw!("json_each({keys})")).select([db::raw!("+value")]);
    let input = filtered_rows(builder(query, tables, false).filter(col(foreign).is_in(values)));
    let total = db::raw!("count(*)");
    let groups = if partition.limit > 0 && query.orders.is_empty() && !query.conditions.is_empty() {
        // A filter can change scan order even without an ORDER BY. Record it before grouping.
        let scanned = input.select((
            col(foreign).alias("fk"),
            col("_rowid_").alias("rid"),
            db::raw!("row_number() over ()").alias("seq"),
        ));
        db::table(db::sub(scanned, "scanned"))
            .select((
                col("fk"),
                total.alias("t"),
                db::raw!("json_group_array(rid order by seq)").alias("ids"),
            ))
            .group_by(["fk"])
    } else {
        let ids = if partition.limit == 0 {
            db::raw!("null")
        } else {
            rowids("_rowid_", query)
        };
        input
            .select((col(foreign).alias("fk"), total.alias("t"), ids.alias("ids")))
            .group_by([foreign.as_str()])
    };
    db::table(db::raw!("json_each({keys}) as parents"))
        .left_join(db::sub(groups, "g"), col("g.fk").eq(db::raw!("+parents.value")))
        .select((
            col("parents.key").alias("n"),
            db::raw!("coalesce(g.t, 0)").alias("t"),
            col("g.ids"),
        ))
        .limit(partition.keys.len() as u64)
}

fn page_query(query: &QuerySpec, tables: &Tables, partition: &Partition, keys: &str, plan: Plan) -> Builder {
    // Include a neighbour at both edges so we can detect a tie even when it crosses a
    // page boundary. SIMPLE already asks for the following row to detect a next page.
    let start = partition.offset.saturating_sub(1);
    let limit = partition.limit + u64::from(partition.include_total) + u64::from(partition.offset > 0);
    let (pages, offset, wanted) = if plan == Plan::Seek {
        (
            indexed(query, tables, partition, keys, start, limit),
            start,
            db::raw!("1").into(),
        )
    } else {
        (
            grouped(query, tables, partition, keys),
            0,
            col("item.key").ge(start) & col("item.key").lt(start.saturating_add(limit)),
        )
    };
    if partition.limit == 0 {
        // As for a page past the end, only the parent index and total carry information.
        return db::table(db::sub(pages, "sliced")).select((
            col("sliced.n"),
            db::raw!("0"),
            col("sliced.t"),
            db::raw!("0"),
        ));
    }
    let ambiguous = if query.orders.is_empty() {
        let table = query.table.as_str();
        db::raw!("exists(select 1 from pragma_index_list({table}))")
    } else {
        let mut peers = "count(*) over (partition by sliced.n".to_owned();
        for order in &query.orders {
            peers.push_str(&format!(", model.`{}`", order.column));
        }
        peers.push_str(") > 1");
        db::raw!(db::AssertSqlSafe(peers))
    };
    db::table(db::sub(pages, "sliced"))
        .left_join(db::raw!("json_each(sliced.ids) as item"), wanted)
        .left_join(
            format!("{} as model", query.table).as_str(),
            col("model._rowid_").eq(col("item.value")),
        )
        .select((
            col("sliced.n"),
            db::raw!("coalesce(item.key + {offset} + 1, 0)"),
            col("sliced.t"),
            ambiguous,
            "model.*",
        ))
        .order_by(col("sliced.n"))
        .order_by(col("item.key"))
}

pub(super) async fn select(
    source: &LaravelSource,
    mut query: QuerySpec,
    pivot: Option<HasPivot>,
    partition: Partition,
) -> crate::error::Result<Option<PartitionBatch>> {
    let connection = db::default_connection().map_err(internal)?;
    match connection.driver() {
        db::Driver::MySql | db::Driver::MariaDb => {
            return match mysql::load(&connection, source, query, pivot, partition).await {
                Err(error) if mysql::cannot_batch(&error) => Ok(None),
                result => result.map_err(internal),
            };
        }
        db::Driver::Sqlite => {}
        _ => return Ok(None),
    }
    // Direct counts never evaluate the requested sort columns.
    if partition.limit == 0 && pivot.is_none() {
        query.orders.clear();
    }
    // When each parent would have its own lookup, skip even the layout check.
    let capacity = (connection.configuration().max_connections as usize).clamp(1, 8);
    if partition.keys.len() <= capacity
        || partition.offset.saturating_add(partition.limit) >= i64::MAX as u64
        || !simple_column(&query.table)
        || query.table.eq_ignore_ascii_case("parents")
        || !page_column(&partition.column)
        || query.orders.iter().any(|o| !page_column(&o.column))
    {
        return Ok(None);
    }
    let result = match pivot {
        Some(pivot) => via::load(source, query, pivot, partition).await,
        // An unordered SIMPLE lookup can stop at the lookahead. For two keys,
        // even an indexed batch needs two reads including the layout check.
        None if !partition.include_total && (query.orders.is_empty() || partition.keys.len() <= 2) => return Ok(None),
        None => load(source, query, partition, capacity)
            .await
            .map(|pages| pages.map(Into::into)),
    };
    // SQLite uses generic errors for malformed JSON and for a combined model/pivot result wider
    // than its column limit. Retry per parent to isolate malformed JSON or use narrower projections.
    // Propagate other SQL errors.
    if let Err(error) = &result
        && let Some(db::DatabaseError::Database(server)) = error.downcast_ref()
        && matches!(
            server.message.as_str(),
            "malformed JSON" | "too many columns in result set"
        )
    {
        return Ok(None);
    }
    result.map_err(internal)
}

fn normalize_keys(tables: &Tables, table: &str, partition: &mut Partition) {
    if let Some(info) = tables.get(table) {
        for key in &mut partition.keys {
            if let Some(text) = text_key_value(&partition.column, key, &info.text_keys) {
                *key = text.into();
            }
        }
    }
}

async fn load(
    source: &LaravelSource,
    query: QuerySpec,
    mut partition: Partition,
    capacity: usize,
) -> Result<Option<Vec<PartitionPage>>> {
    let n = partition.keys.len();
    let Some(plan) = page_plan(&query, &partition.column).await? else {
        return Ok(None);
    };
    // A grouped scan must collect and sort all matches. In the SQLite benchmarks that
    // paid off at about ten parents per connection. SIMPLE can stop much earlier.
    if plan == Plan::Group && (!partition.include_total || n < 10 * capacity) {
        return Ok(None);
    }
    let tables = source.tables(&[&query]).await;
    normalize_keys(&tables, &query.table, &mut partition);

    // A correlated lookup can resolve a missing column to an alias in the outer query.
    // Check the original SQL before adding those aliases. Bound values are separate.
    if plan == Plan::Seek && (!query.conditions.is_empty() || !query.orders.is_empty()) {
        let sql = builder(&query, &tables, true).to_sql()?;
        if sql.text().to_ascii_lowercase().contains("__lighthouse_") {
            return Ok(None);
        }
    }

    // A batched statement can bind the filters twice, for the count and for the page. The separate
    // per-parent statements bind them once, so use those when the batch would exceed the limit.
    // The keys are bound as one value, so their contents don't change the number of bindings.
    if page_query(&query, &tables, &partition, "[]", plan)
        .to_sql()?
        .bindings()
        .len()
        > MAX_BINDINGS
    {
        return Ok(None);
    }

    if plan != Plan::Seek || capacity == 1 {
        return run(&query, partition, plan, &tables).await;
    }

    // Only indexed lookups benefit from splitting. Never multiply a full table scan.
    let requests = partition.keys.chunks(n.div_ceil(capacity)).map(|keys| {
        let part = Partition {
            column: partition.column.clone(),
            keys: keys.to_vec(),
            ..partition
        };
        run(&query, part, plan, &tables)
    });
    let pages = futures_util::future::try_join_all(requests).await?;
    Ok(pages
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .map(|pages| pages.into_iter().flatten().collect()))
}

async fn run(
    query: &QuerySpec,
    partition: Partition,
    plan: Plan,
    tables: &Tables,
) -> Result<Option<Vec<PartitionPage>>> {
    let parents = serde_json::to_string(&partition.keys)?;
    let rows = page_query(query, tables, &partition, &parents, plan)
        .into_query()
        .select()
        .await?;
    decode_pages(tables, query, &rows, partition).await
}

async fn decode_pages(
    tables: &Tables,
    query: &QuerySpec,
    rows: &[db::Row],
    partition: Partition,
) -> Result<Option<Vec<PartitionPage>>> {
    let mut pages: Vec<PartitionPage> = Vec::new();
    let Some(first) = rows.first() else {
        return Ok(Some(pages));
    };
    let columns = first.column_names();
    let end = partition.offset + partition.limit;
    let unordered = query.orders.is_empty();
    if columns
        .iter()
        .skip(MODEL_START)
        .any(|name| name.to_ascii_lowercase().starts_with("__lighthouse_"))
    {
        return Ok(None);
    }

    // Rows are grouped by json_each.key, the index in the requested array.
    let mut retried = None;
    let mut retries = Vec::new();
    for row in rows {
        let index: usize = row.try_get(0)?;
        if retried == Some(index) {
            continue;
        }
        let position: u64 = row.try_get(1)?;
        // A left join also produces a placeholder for a key without any matches.
        if position == 0 && row.try_get::<u64>(2)? == 0 {
            continue;
        }
        let key = &partition.keys[index];
        let page = match pages.last_mut() {
            Some(page) if &page.key == key => page,
            _ => pages.push_mut(PartitionPage {
                key: key.clone(),
                rows: Vec::new(),
                total: row.try_get(2)?,
            }),
        };

        if position > partition.offset && position <= end {
            let order_matters = if unordered {
                page.total > 1
            } else {
                // Equal sort keys confined to the SIMPLE lookahead do not change the page.
                partition.include_total || position - partition.offset < partition.limit
            };
            let ambiguous: i64 = row.try_get(3)?;
            if order_matters && ambiguous != 0 {
                // Ordering can change the rows, never their total. Repeat only this parent's SELECT.
                let mut parent = query.clone();
                parent.where_eq(&partition.column, key.clone()).limit(partition.limit);
                parent.offset = (partition.offset > 0).then_some(partition.offset);
                let n = pages.len() - 1;
                let retry = builder(&parent, tables, true).get::<DynRow>();
                retries.push(async move { retry.await.map(|rows| (n, rows)) });
                retried = Some(index);
                continue;
            }
            let record = columns
                .iter()
                .enumerate()
                .skip(MODEL_START)
                .map(|(index, name)| ((*name).to_owned(), decode_column(row, index)))
                .collect();
            page.rows.push(record);
        }
    }

    for (n, rows) in futures_util::future::try_join_all(retries).await? {
        pages[n].rows = rows.into_iter().map(|row| row.0).collect();
    }
    Ok(Some(pages))
}
