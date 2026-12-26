//! Ordered direct pages with a foreign-key index.

use ::laravel::Result;
use ::laravel::db::{self, Builder, col};

use super::{Layout, Tables, bind, builder, fits, run};
use crate::query::{Partition, PartitionBatch, QuerySpec};

// An index on the foreign key lets each UNION member stop at LIMIT, even on a
// parent with millions of children. Count separately without ranking the rows.
fn page_query(query: &QuerySpec, tables: &Tables, partition: &Partition) -> Builder {
    let order = &query.orders[0];
    let foreign = &partition.column;
    let base = builder(query, tables, false);
    let slices = db::union_all(partition.keys.iter().map(|key| {
        let pk = col(format!("{}.{}", query.table, order.column));
        base.clone()
            .filter(col(foreign).eq(bind(key)))
            .select((col(foreign).alias("parent"), pk.clone().alias("pk")))
            .order_by(if order.descending { pk.desc() } else { pk.asc() })
            .limit(partition.limit)
            .offset(partition.offset)
    }));
    let (page, parent, total) = if partition.include_total {
        let totals = db::union_all(partition.keys.iter().map(|key| {
            base.clone()
                .filter(col(foreign).eq(bind(key)))
                .group_by([col(foreign)])
                .select((col(foreign).alias("parent"), col("*").count().alias("total")))
        }));
        (
            db::table(db::sub(totals, "totals"))
                .left_join(db::sub(slices, "slice"), col("totals.parent").eq(col("slice.parent"))),
            col("totals.parent"),
            col("totals.total"),
        )
    } else {
        (db::table(db::sub(slices, "slice")), col("slice.parent"), db::expr(0))
    };
    let pk = col("slice.pk");
    page.left_join(
        format!("{} as model", query.table).as_str(),
        col(format!("model.{}", order.column)).eq(pk.clone()),
    )
    .select((
        parent.clone(),
        total.alias("__lighthouse_total"),
        db::raw!("1"),
        db::expr(pk.clone().is_not_null()),
        "model.*",
    ))
    .order_by(parent)
    .order_by(if order.descending { pk.desc() } else { pk.asc() })
}

pub(super) async fn load(
    query: &QuerySpec,
    tables: &Tables,
    partition: Partition,
    capacity: usize,
    layout: &Layout,
) -> Result<Option<PartitionBatch>> {
    // Parallelize only independent index seeks. Keep short lists in one
    // statement and bound the size of each UNION on larger lists.
    let n = partition.keys.len();
    let workers = capacity.min((n / 16).max(1));
    let chunk = n.div_ceil(workers);
    // Reject oversized filters before cloning any large bound strings.
    if !fits(
        &builder(query, tables, false),
        layout.max_packet,
        chunk * (1 + usize::from(partition.include_total)),
    )? {
        return Ok(None);
    }
    let pages = partition.keys.chunks(chunk).map(|keys| {
        let part = Partition {
            column: partition.column.clone(),
            keys: keys.to_vec(),
            ..partition
        };
        run(page_query(query, tables, &part), query, None, layout)
    });
    let mut result = PartitionBatch::default();
    for batch in futures_util::future::try_join_all(pages).await? {
        let Some(batch) = batch else { return Ok(None) };
        result.pages.extend(batch.pages);
    }
    Ok(Some(result))
}
