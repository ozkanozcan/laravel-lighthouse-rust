//! Ordered pages on MySQL and MariaDB. Fetch full model rows only for visible keys.

mod indexed;
mod layout;

use ::laravel::Result;
use ::laravel::db::{self, Builder, col};
use serde_json::Value as Json;

use self::layout::Layout;
use super::super::{LaravelSource, Tables, bind, builder, decode_column};
use super::simple_column;
use crate::datasource::Row;
use crate::query::{Condition, HasPivot, Partition, PartitionBatch, PartitionPage, QuerySpec};

// A data-dependent error in one partition would otherwise reach every parent.
// In particular, keep JSON predicates (including column->path) on the original path.
fn supported(condition: &Condition) -> bool {
    let scalar = |v: &Json| !v.is_array() && !v.is_object();
    match condition {
        Condition::Compare {
            column,
            part: None,
            value,
            ..
        } => simple_column(column) && scalar(value),
        Condition::In { column, values, .. } => simple_column(column) && values.iter().all(scalar),
        Condition::Null { column, .. } => simple_column(column),
        _ => false,
    }
}

// Both protocols use a two-byte parameter count. Allow for the command header,
// null bitmap, parameter types and length prefixes as well as the actual values.
fn fits(query: &Builder, max_packet: u64, copies: usize) -> Result<bool> {
    let sql = query.to_sql()?;
    let bindings = sql.bindings();
    let mut bytes = 16 + sql.text().len() as u64 + 12 * bindings.len() as u64;
    for value in bindings {
        if let db::Value::Text(Some(value)) = value {
            bytes += value.len() as u64;
        }
    }
    Ok(bindings.len() <= u16::MAX as usize / copies && bytes < max_packet / copies as u64)
}

fn direct(query: &QuerySpec, tables: &Tables, partition: &Partition) -> Builder {
    let foreign = &partition.column;
    builder(query, tables, false)
        .filter(col(foreign).is_in(partition.keys.iter().map(bind).collect::<Vec<_>>()))
        .select((
            col(foreign).alias("__lighthouse_parent"),
            col(&query.orders[0].column).alias("__lighthouse_key"),
        ))
}

// A probe that cannot fit on the wire must also decline the batch.
async fn exceeds(query: Builder, limit: u64, max_packet: u64) -> Result<bool> {
    let probe = query.select((db::raw!("1"),)).offset(limit).limit(1);
    Ok(!fits(&probe, max_packet, 1)? || !probe.into_query().select().await?.is_empty())
}

async fn via(
    query: &QuerySpec,
    pivot: &HasPivot,
    tables: &Tables,
    partition: &Partition,
    layout: &Layout,
) -> Result<Option<Builder>> {
    let links = builder(&pivot.query, tables, false)
        .filter(col(&partition.column).is_in(partition.keys.iter().map(bind).collect::<Vec<_>>()));
    // PivotRows converts the link to a JSON key before matching it in Rust.
    // A SQL join would also match unsigned values that cannot round-trip as i64.
    if layout.unsigned_link
        && exceeds(
            links.clone().filter(col(&pivot.related_pivot_key).gt(i64::MAX)),
            0,
            layout.max_packet,
        )
        .await?
    {
        return Ok(None);
    }
    let related = builder(query, tables, false).select((
        col(&query.orders[0].column).alias("pk"),
        col(&pivot.related_key).alias("target"),
    ));
    let mut input = db::table(db::sub(links, "links"))
        .join(
            db::sub(related, "related"),
            col(format!("links.{}", pivot.related_pivot_key)).eq(col("related.target")),
        )
        .select((
            col(format!("links.{}", partition.column)).alias("__lighthouse_parent"),
            col("related.pk").alias("__lighthouse_key"),
            "links.*",
        ));
    // A single through link can match thousands of models. An indexed lookup
    // can stop at LIMIT, whereas a window must rank the entire join. Bound
    // the probe to just over the 100 matches per parent in the dense fixture.
    if layout.indexed
        && pivot.related_key != query.orders[0].column
        && exceeds(input.clone(), 100 * partition.keys.len() as u64, layout.max_packet).await?
    {
        return Ok(None);
    }
    // MySQL hides temporary tables from information_schema. Reopening a
    // shadowing link table in this same statement raises ER_CANT_REOPEN_TABLE,
    // just as joining the model a second time already does for the model.
    if layout.driver == db::Driver::MySql {
        input = input.filter(db::exists(db::table(pivot.query.table.as_str())));
    }
    Ok(Some(input))
}

fn page_query(input: Builder, query: &QuerySpec, partition: &Partition, via: bool) -> Builder {
    let order = &query.orders[0];
    let position = if order.descending {
        db::raw!("row_number() over (partition by __lighthouse_parent order by __lighthouse_key desc)")
    } else {
        db::raw!("row_number() over (partition by __lighthouse_parent order by __lighthouse_key)")
    };
    let total = if partition.include_total {
        db::raw!("count(*) over (partition by __lighthouse_parent)")
    } else {
        db::raw!("0")
    };
    // Even a unique model order can leave multiple pivot payloads tied.
    let copies = if via {
        db::raw!("count(*) over (partition by __lighthouse_parent, __lighthouse_key)")
    } else {
        db::raw!("1")
    };
    let ranked = db::table(db::sub(input, "matches")).select((
        "matches.*",
        position.alias("__lighthouse_position"),
        total.alias("__lighthouse_total"),
        copies.alias("__lighthouse_copies"),
    ));
    let position = col("page.__lighthouse_position");
    let visible = position.clone().gt(partition.offset) & position.clone().le(partition.offset + partition.limit);
    let keep = if partition.include_total {
        // A page past the end keeps one total, without joining a model for it.
        visible.clone() | (position.clone().eq(1) & col("page.__lighthouse_total").le(partition.offset))
    } else {
        visible.clone()
    };
    db::table(db::sub(ranked, "page"))
        .left_join(
            format!("{} as model", query.table).as_str(),
            col(format!("model.{}", order.column)).eq(col("page.__lighthouse_key")) & visible.clone(),
        )
        .filter(keep | col("page.__lighthouse_parent").is_null())
        .select(("page.*", db::expr(visible), "model.*"))
        .order_by(col("page.__lighthouse_parent"))
        .order_by(position)
}

pub(super) async fn load(
    connection: &db::Connection,
    source: &LaravelSource,
    query: QuerySpec,
    pivot: Option<HasPivot>,
    partition: Partition,
) -> Result<Option<PartitionBatch>> {
    let config = connection.configuration();
    // With four pooled connections the layout read costs more than a round of
    // individual lookups on small lists. SIMPLE needs only one read per parent.
    let capacity = (config.max_connections as usize).clamp(1, 4);
    let small = if pivot.is_none() && !partition.include_total {
        2 * capacity
    } else {
        capacity
    };
    if config.read.is_some()
        || config.write.is_some()
        || connection.in_transaction()
        || partition.keys.len() <= small
        || partition.limit == 0
        || partition.offset.saturating_add(partition.limit) >= i64::MAX as u64
        || !query.conditions.iter().all(supported)
        || pivot
            .as_ref()
            .is_some_and(|link| !link.query.conditions.iter().all(supported))
    {
        return Ok(None);
    }

    let Some(layout) = layout::inspect(connection.driver(), &query, pivot.as_ref(), &partition).await? else {
        return Ok(None);
    };
    let pages = if let Some(link) = &pivot {
        let tables = source.tables(&[&query, &link.query]).await;
        let Some(input) = via(&query, link, &tables, &partition, &layout).await? else {
            return Ok(None);
        };
        page_query(input, &query, &partition, true)
    } else {
        let tables = source.tables(&[&query]).await;
        if layout.indexed {
            return indexed::load(&query, &tables, partition, capacity, &layout).await;
        }
        page_query(direct(&query, &tables, &partition), &query, &partition, false)
    };
    run(pages, &query, pivot.as_ref(), &layout).await
}

async fn run(
    mut pages: Builder,
    query: &QuerySpec,
    pivot: Option<&HasPivot>,
    layout: &Layout,
) -> Result<Option<PartitionBatch>> {
    let maria = layout.driver == db::Driver::MariaDb;
    if maria {
        // The metadata read may use another pooled session. On MariaDB, check
        // again inside the page statement, even if the temporary table is empty.
        let table = query.table.as_str();
        let link = pivot.map_or(table, |p| p.query.table.as_str());
        let shadow = db::table("information_schema.tables")
            .filter(db::raw!(
                "table_schema = database() and table_name in ({table}, {link}) and table_type = 'TEMPORARY'"
            ))
            .select((col("*").count().alias("n"),));
        pages = pages
            .right_join(db::sub(shadow, "shadow"), col("shadow.n").eq(0))
            .add_select((col("shadow.n"),));
    }
    // The page can run on a different pooled session. Its implicit SELECT
    // limit must never cut off the last parents in a combined result.
    let pages = pages.limit(u64::MAX);
    if !fits(&pages, layout.max_packet, 1)? {
        return Ok(None);
    }
    let rows = pages.into_query().select().await?;
    decode(&rows, pivot.is_some(), maria)
}

pub(super) fn cannot_batch(error: &::laravel::Error) -> bool {
    match error.downcast_ref::<db::DatabaseError>() {
        // max_join_size can reject the layout read, a probe or the page (1104).
        // A temporary table cannot be reopened in the same statement (1137).
        Some(db::DatabaseError::Database(server)) => matches!(server.mysql_errno, Some(1104 | 1137)),
        // The original queries receive the pivot and model separately. The
        // driver's packet codec wraps an oversized combined row as an I/O error.
        Some(db::DatabaseError::Io(io)) => io.to_string() == "Packet is larger than max_allowed_packet",
        _ => false,
    }
}

fn decode(rows: &[db::Row], via: bool, maria: bool) -> Result<Option<PartitionBatch>> {
    let mut batch = PartitionBatch::default();
    let Some(first) = rows.first() else {
        return Ok(Some(batch));
    };
    let mut columns = first.column_names();
    if maria {
        columns.pop();
        if first.try_get::<u64>(columns.len())? != 0 {
            return Ok(None);
        }
        if first.try_get::<Option<i64>>(0)?.is_none() {
            return Ok(Some(batch));
        }
    }
    // Both plans return the parent first, then optional ranking data and
    // link columns, followed by the total, multiplicity, visibility and model.*.
    let Some(marker) = columns.iter().position(|name| *name == "__lighthouse_total") else {
        return Ok(None);
    };
    for row in rows {
        let key = Json::from(row.try_get::<i64>(0)?);
        if batch.retry.last() == Some(&key) {
            continue;
        }
        let visible = row.try_get::<i64>(marker + 2)? != 0;
        if visible && row.try_get::<u64>(marker + 1)? > 1 {
            // The individual lookup defines the order of duplicate pivot links.
            if batch.pages.last().is_some_and(|page| page.key == key) {
                batch.pages.pop();
            }
            batch.retry.push(key);
            continue;
        }
        let page = match batch.pages.last_mut() {
            Some(page) if page.key == key => page,
            _ => batch.pages.push_mut(PartitionPage {
                key,
                rows: Vec::new(),
                total: row.try_get(marker)?,
            }),
        };
        if visible {
            let decode = |range: std::ops::Range<usize>| -> Row {
                range.map(|i| (columns[i].to_owned(), decode_column(row, i))).collect()
            };
            let mut model = decode(marker + 3..columns.len());
            if via {
                model.insert("pivot".to_owned(), Json::Object(decode(2..marker - 1)));
            }
            page.rows.push(model);
        }
    }
    Ok(Some(batch))
}
