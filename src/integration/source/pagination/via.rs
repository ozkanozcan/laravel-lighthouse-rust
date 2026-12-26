//! SQLite paging through a pivot or intermediate table.

use ::laravel::Result;
use ::laravel::db::{self, Builder, col};
use serde_json::Value as Json;

use super::super::{LaravelSource, Tables, builder, decode_column};
use super::{MAX_BINDINGS, filtered_rows, indexed_ids, normalize_keys, rowid_table, simple_column};
use crate::datasource::Row;
use crate::query::{HasPivot, Partition, PartitionBatch, PartitionPage, QuerySpec};

const BOUNDARY: &str = "__lighthouse_link_boundary";
const MODEL_START: usize = 5;

struct Layout {
    indexed_links: bool,
    indexed_through: bool,
    unique_order: bool,
    reverse: bool,
}

// A through row must be addressable by its rowid. With the related primary key as
// the sole order, an index on (foreign key, implicit rowid) or (foreign key, primary
// key) can serve both the count and the ordered page.
fn through_index(query: &QuerySpec, pivot: &HasPivot, partition: &Partition) -> Option<db::Raw> {
    let [order] = query.orders.as_slice() else {
        return None;
    };
    if !partition.has_many_through
        || !partition.include_total
        || !query.conditions.is_empty()
        || !pivot.query.conditions.is_empty()
    {
        return None;
    }

    let links = pivot.query.table.as_str();
    let parent = partition.column.as_str();
    let target = pivot.related_pivot_key.as_str();
    let table = query.table.as_str();
    let key = pivot.related_key.as_str();
    let order = order.column.as_str();

    // Keep the index and its columns in the same schema. A temporary index on an
    // unrelated table can have the same name and shadow an unqualified lookup.
    Some(db::raw!(
        "exists(select 1 from pragma_table_xinfo({links}) where name = {target} and pk = 1 and type = 'INTEGER' collate nocase) \
        and not exists(select 1 from pragma_index_list({links}) where origin = 'pk') \
        and exists(select 1 from pragma_table_xinfo({links}) where name = {parent} and type = 'INTEGER' collate nocase) \
        and exists(select 1 from pragma_table_xinfo({table}) where name = {key} and type = 'INTEGER' collate nocase) \
        and exists(select 1 from pragma_index_list({table}, 'main') i, pragma_index_info(i.name, 'main') f, main.sqlite_schema s \
        where i.partial = 0 and f.seqno = 0 and f.name = {key} and s.type = 'index' and s.name = i.name \
        and s.tbl_name = {table} collate nocase and instr(lower(s.sql), 'collate') = 0 \
        and exists(select 1 from pragma_index_xinfo(i.name, 'main') \
        where seqno = 1 and (cid = -1 or name = {order} collate nocase)))"
    ))
}

// PivotRows looks up column names case-sensitively and treats 1 and "1" as
// the same key. An untyped column can store both without SQLite matching both.
fn keyed_table(table: &str, key: &str) -> Builder {
    rowid_table(table).filter(db::raw!(
        "exists(select 1 from pragma_table_xinfo({table}) where name = {key} and \
        (instr(upper(type), 'INT') or instr(upper(type), 'CHAR') or instr(upper(type), 'TEXT') or instr(upper(type), 'CLOB')))"
    ))
}

// Check both tables in one read. An INTEGER PRIMARY KEY without a separate primary
// index aliases the rowid, so including it in the order rules out ties between records.
async fn layout(query: &QuerySpec, pivot: &HasPivot, partition: &Partition) -> Result<Option<Layout>> {
    let limit = partition.limit;
    let key = pivot.related_key.as_str();
    let table = query.table.as_str();
    let links = pivot.query.table.as_str();
    let mut model = keyed_table(table, &pivot.related_key);
    if limit == 0 && !query.orders.is_empty() {
        // Even a count-only page runs the ordered query for parents with repeated links.
        // Leave missing sort columns to the loader so only those parents see an error.
        let columns = serde_json::to_string(&query.orders.iter().map(|o| &o.column).collect::<Vec<_>>())?;
        model = model.filter(db::raw!(
            "not exists(select 1 from json_each({columns}) where value collate nocase \
            not in (select name from pragma_table_xinfo({table})))"
        ));
    }
    let mut check = model.add_select((
        db::expr(keyed_table(links, &pivot.related_pivot_key)),
        db::raw!("exists(select 1 from pragma_index_list({table}))"),
        db::raw!("exists(select 1 from pragma_index_list({links}))"),
        db::raw!(
            "(select name from pragma_table_xinfo({table}) where pk = 1 and type = 'INTEGER' collate nocase \
                and not exists(select 1 from pragma_index_list({table}) where origin = 'pk'))"
        ),
        db::raw!("(select reverse_unordered_selects from pragma_reverse_unordered_selects)"),
        db::raw!(
            "exists(select 1 from pragma_index_list({table}) i, pragma_index_info(i.name) f \
                where i.\"unique\" = 0 and f.seqno = 0 and f.name = {key} collate nocase)"
        ),
    ));
    let index = through_index(query, pivot, partition);
    let check_through = index.is_some();
    if let Some(index) = index {
        check = check.add_select([index]);
    }
    let rows = check.into_query().select().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.try_get::<i64>(0)? == 0 || row.try_get::<i64>(1)? == 0 {
        return Ok(None);
    }
    // A through key can match many rows per link. Ranking reads all of them, while an indexed
    // SIMPLE lookup can stop at the extra row.
    if !partition.include_total && row.try_get::<i64>(6)? != 0 {
        return Ok(None);
    }
    // With no explicit order a single parent's IN list can choose a different index scan.
    if limit > 0 && query.orders.is_empty() && (row.try_get::<i64>(2)? != 0 || !query.conditions.is_empty()) {
        return Ok(None);
    }
    let primary: Option<String> = row.try_get(4)?;
    let unique_order = query.orders.is_empty()
        || primary.is_some_and(|pk| query.orders.iter().any(|o| o.column.eq_ignore_ascii_case(&pk)));
    Ok(Some(Layout {
        indexed_links: row.try_get::<i64>(3)? != 0,
        indexed_through: check_through && unique_order && row.try_get::<i64>(7)? != 0,
        unique_order,
        reverse: row.try_get::<i64>(5)? != 0,
    }))
}

// The per-parent loader iterates related rows first, then all links to each row.
// Only generated aliases, numeric indices and fixed directions enter these expressions.
fn ranking(query: &QuerySpec, layout: &Layout) -> (db::Raw, db::Raw) {
    let direction = if layout.reverse { " desc" } else { "" };
    let mut order = String::new();
    let mut peers = "partition by links.fk".to_owned();
    for (i, column) in query.orders.iter().enumerate() {
        let dir = if column.descending { " desc" } else { "" };
        order.push_str(&format!("related.s{i}{dir}, "));
        peers.push_str(&format!(", related.s{i}"));
    }
    let position = db::raw!(db::AssertSqlSafe(format!(
        "row_number() over (partition by links.fk order by {order}related.rid{direction}, links.rid{direction})"
    )));
    // A repeated link only has ambiguous order if the pivot has an index.
    let tied = if layout.indexed_links {
        if query.orders.is_empty() {
            peers.push_str(", related.rid");
        }
        db::raw!(db::AssertSqlSafe(format!("count(*) over ({peers}) > 1")))
    } else if layout.unique_order {
        db::raw!("0")
    } else {
        db::raw!(db::AssertSqlSafe(format!(
            "min(related.rid) over ({peers}) <> max(related.rid) over ({peers})"
        )))
    };
    (position, tied)
}

fn memberships(
    query: &QuerySpec,
    pivot: &HasPivot,
    tables: &Tables,
    keys: &str,
    partition: &Partition,
    layout: &Layout,
) -> Builder {
    let parents = db::table(db::raw!("json_each({keys})")).select([db::raw!("+value")]);
    let links = builder(&pivot.query, tables, false).filter(col(&partition.column).is_in(parents));
    let links = filtered_rows(links).select((
        col("_rowid_").alias("rid"),
        col(&partition.column).alias("fk"),
        col(&pivot.related_pivot_key).alias("target"),
    ));
    let mut related = filtered_rows(builder(query, tables, false))
        .select((col("_rowid_").alias("rid"), col(&pivot.related_key).alias("target")));
    for (index, order) in query.orders.iter().enumerate() {
        related = related.add_select([col(&order.column).alias(format!("s{index}"))]);
    }

    // SQL IN uses the related column's affinity, then the loader matches exact
    // decoded keys. A match such as '001' to 1 could change even an off-page total.
    let exact = db::raw!(
        "min(typeof(links.target) in ('text', 'integer') and typeof(related.target) in ('text', 'integer') \
        and cast(related.target as text) collate binary = cast(links.target as text)) over (partition by links.fk)"
    );
    let (position, tied) = ranking(query, layout);
    let total = if partition.include_total {
        db::raw!("count(*) over (partition by links.fk)")
    } else {
        db::raw!("0")
    };
    // Keep an undecodable link even without a SQL match. The loader can
    // decode a blob as a key that SQLite would not join to a text or integer.
    db::table(db::sub(links, "links"))
        .left_join(
            db::sub(related, "related"),
            col("related.target").eq(db::raw!("+links.target")),
        )
        .filter(col("related.rid").is_not_null() | db::raw!("typeof(links.target) not in ('integer', 'text', 'null')"))
        .select((
            col("links.fk").alias("fk"),
            col("related.rid").alias("record"),
            col("links.rid").alias("link"),
            position.alias("position"),
            total.alias("total"),
            tied.alias("tied"),
            exact.alias("exact"),
        ))
}

// Group through IDs once, even without an index on the parent key. Skip empty links
// here so neither the count nor the ordered lookup has to unpack their IDs.
fn indexed(query: &QuerySpec, pivot: &HasPivot, tables: &Tables, keys: &str, partition: &Partition) -> Builder {
    let requested = db::table(db::raw!("json_each({keys})")).select([db::raw!("+value")]);
    let children = db::table(format!("{} as child", query.table).as_str())
        .filter(col(format!("child.{}", pivot.related_key)).eq(col("link._rowid_")))
        .select([db::raw!("1")]);
    let groups = db::table(format!("{} as link", pivot.query.table).as_str())
        .filter(col(&partition.column).is_in(requested))
        .filter(db::exists(children))
        .select((
            col(&partition.column).alias("fk"),
            db::raw!("json_group_array(_rowid_)").alias("targets"),
        ))
        .group_by([&partition.column]);

    let targets = db::table(db::raw!("json_each(parents.targets)")).select([db::raw!("+value")]);
    let related = col(&pivot.related_key).is_in(targets);
    let total = builder(query, tables, false)
        .filter(related.clone())
        .select([db::raw!("count(*)")]);
    let offset = partition.offset;
    let ids = indexed_ids(query, tables, related, offset, partition.limit);
    // Keep the subquery from being flattened and counting again for each visible row.
    let pages = db::table(db::raw!("json_each({keys}) as requested"))
        .cross_join(db::sub(groups, "parents"))
        .filter(col("parents.fk").eq(db::raw!("+requested.value")))
        .select((
            col("requested.key").alias("n"),
            db::expr(total).alias("t"),
            ids.alias("ids"),
        ))
        .limit(partition.keys.len() as u64);

    // Keep the total even past the last page. Each visible model identifies exactly one link.
    db::table(db::sub(pages, "page"))
        .left_join(db::raw!("json_each(page.ids) as item"), db::raw!("1"))
        .left_join(
            format!("{} as model", query.table).as_str(),
            col("model._rowid_").eq(col("item.value")),
        )
        .left_join(
            format!("{} as links", pivot.query.table).as_str(),
            col("links._rowid_").eq(col(format!("model.{}", pivot.related_key))),
        )
        .select((
            col("page.n"),
            db::raw!("coalesce(item.key + {offset} + 1, 0)"),
            col("page.t"),
            db::raw!("0").alias("tied"),
            db::raw!("1").alias("exact"),
            "model.*",
            db::raw!("0").alias(BOUNDARY),
            "links.*",
        ))
        .order_by(col("page.n"))
        .order_by(col("item.key"))
}

fn ranked(
    query: &QuerySpec,
    pivot: &HasPivot,
    tables: &Tables,
    keys: &str,
    partition: &Partition,
    layout: &Layout,
) -> Builder {
    let members = memberships(query, pivot, tables, keys, partition, layout);
    let offset = partition.offset;
    let end = offset + partition.limit;
    let visible = col("page.position").gt(offset) & col("page.position").le(end);
    // Keep one row carrying the total even for a count-only or past-end page.
    let keep = if partition.limit == 0 {
        col("page.position").eq(1)
    } else if partition.include_total {
        visible.clone() | (col("page.total").le(offset) & col("page.position").eq(1))
    } else {
        visible.clone() | (col("page.exact").eq(0) & col("page.position").eq(1))
    };
    // Keep placeholder rows for totals, without loading their model or link payloads.
    db::table(db::raw!("json_each({keys}) as parents"))
        .join(db::sub(members, "page"), col("page.fk").eq(db::raw!("+parents.value")))
        .left_join(
            format!("{} as model", query.table).as_str(),
            col("model._rowid_").eq(col("page.record")) & visible.clone(),
        )
        .left_join(
            format!("{} as links", pivot.query.table).as_str(),
            col("links._rowid_").eq(col("page.link")) & visible,
        )
        .filter(keep)
        .select((
            col("parents.key"),
            col("page.position"),
            col("page.total"),
            col("page.tied"),
            col("page.exact"),
            "model.*",
            db::raw!("0").alias(BOUNDARY),
            "links.*",
        ))
        .order_by(col("parents.key"))
        .order_by(col("page.position"))
}

pub(super) async fn load(
    source: &LaravelSource,
    mut query: QuerySpec,
    pivot: HasPivot,
    mut partition: Partition,
) -> Result<Option<PartitionBatch>> {
    if !simple_column(&pivot.query.table)
        || !simple_column(&pivot.related_pivot_key)
        || !simple_column(&pivot.related_key)
    {
        return Ok(None);
    }
    let Some(layout) = layout(&query, &pivot, &partition).await? else {
        return Ok(None);
    };
    let tables = source.tables(&[&query, &pivot.query]).await;
    normalize_keys(&tables, &pivot.query.table, &mut partition);
    let keys = serde_json::to_string(&partition.keys)?;
    let page = if layout.indexed_through
        && partition.keys.iter().all(Json::is_i64)
        && tables.values().all(|table| table.deleted_at.is_none())
    {
        indexed(&query, &pivot, &tables, &keys, &partition)
    } else {
        if partition.limit == 0 {
            query.orders.clear();
        }
        ranked(&query, &pivot, &tables, &keys, &partition, &layout)
    };
    if page.to_sql()?.bindings().len() > MAX_BINDINGS {
        return Ok(None);
    }
    let rows = page.into_query().select().await?;
    decode_pages(&rows, &partition)
}

fn decode_pages(rows: &[db::Row], partition: &Partition) -> Result<Option<PartitionBatch>> {
    let mut batch = PartitionBatch::default();
    let Some(first) = rows.first() else {
        return Ok(Some(batch));
    };
    let columns = first.column_names();
    // Model and link columns may have the same names. Only the separator must be unique.
    let mut markers = columns.iter().enumerate().filter(|(_, name)| **name == BOUNDARY);
    let (Some((boundary, _)), None) = (markers.next(), markers.next()) else {
        return Ok(None);
    };
    for row in rows {
        let index: usize = row.try_get(0)?;
        let key = &partition.keys[index];
        // Rows are contiguous by parent. A later tie invalidates any earlier rows of this page.
        if batch.retry.last() == Some(key) {
            continue;
        }
        let position: u64 = row.try_get(1)?;
        let visible = partition.limit != 0 && position > partition.offset;
        // An inexact join can change totals even off-page. A tie only matters on a
        // visible row, never on a total placeholder or SIMPLE's extra row.
        let check_order = visible && (partition.include_total || position < partition.offset + partition.limit);
        if row.try_get::<i64>(4)? == 0 || (check_order && row.try_get::<i64>(3)? != 0) {
            if batch.pages.last().is_some_and(|page| &page.key == key) {
                batch.pages.pop();
            }
            batch.retry.push(key.clone());
            continue;
        }
        let page = match batch.pages.last_mut() {
            Some(page) if &page.key == key => page,
            _ => batch.pages.push_mut(PartitionPage {
                key: key.clone(),
                rows: Vec::new(),
                total: row.try_get(2)?,
            }),
        };
        if !visible {
            continue;
        }
        let decode = |range: std::ops::Range<usize>| -> Row {
            range.map(|i| (columns[i].to_owned(), decode_column(row, i))).collect()
        };
        let mut model = decode(MODEL_START..boundary);
        model.insert("pivot".to_owned(), Json::Object(decode(boundary + 1..columns.len())));
        page.rows.push(model);
    }
    Ok(Some(batch))
}
