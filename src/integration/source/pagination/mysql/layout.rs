//! Check actual parent, model and link keys before relying on SQL equality and order.

use std::collections::HashMap;

use ::laravel::Result;
use ::laravel::db::{self, Driver};

use super::super::simple_column;
use crate::query::{HasPivot, Partition, QuerySpec};

pub(super) struct Layout {
    pub(super) driver: Driver,
    pub(super) max_packet: u64,
    pub(super) unsigned_link: bool,
    pub(super) indexed: bool,
}

#[derive(Default)]
struct Table {
    integers: HashMap<String, Integer>,
    primary: Vec<String>,
    base: bool,
    indexed: bool,
}

struct Integer {
    bits: u32,
    unsigned: bool,
}

impl Integer {
    fn contains(&self, value: i64) -> bool {
        let bound = 1_i128 << (self.bits - u32::from(!self.unsigned));
        let min = if self.unsigned { 0 } else { -bound };
        (min..bound).contains(&i128::from(value))
    }
}

pub(super) async fn inspect(
    driver: Driver,
    query: &QuerySpec,
    pivot: Option<&HasPivot>,
    partition: &Partition,
) -> Result<Option<Layout>> {
    let [order] = query.orders.as_slice() else {
        return Ok(None);
    };
    let model_table = query.table.as_str();
    let link_table = pivot.map_or(model_table, |link| &link.query.table);
    let model_key = pivot.map_or(&partition.column, |link| &link.related_key);
    if ![model_table, link_table, model_key, &order.column, &partition.column]
        .into_iter()
        .all(simple_column)
        || pivot.is_some_and(|link| link_table == model_table || !simple_column(&link.related_pivot_key))
        || partition.keys.iter().any(|key| key.as_i64().is_none())
    {
        return Ok(None);
    }

    // Keep these lookups separate inside one statement. Joining the catalog
    // views can force MariaDB to inspect unrelated schemas on every batch.
    // A session row limit can truncate a parent's original link query or
    // hide part of a composite primary key. Require the unlimited default.
    let rows = db::query!(
        "SELECT VERSION(), @@max_allowed_packet, table_name, table_type, NULL, NULL, NULL, NULL \
         FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name IN ({model_table}, {link_table}) \
          AND @@sql_select_limit = 18446744073709551615 \
         UNION ALL \
         SELECT VERSION(), @@max_allowed_packet, table_name, 'column', column_name, data_type, column_type, extra \
         FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name IN ({model_table}, {link_table}) \
         UNION ALL \
         SELECT VERSION(), @@max_allowed_packet, table_name, 'index', column_name, index_name, NULL, NULL \
         FROM information_schema.statistics \
         WHERE table_schema = DATABASE() AND table_name = {model_table} AND (index_name = 'PRIMARY' OR seq_in_index = 1)"
    )
    .select()
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let version: String = first.try_get(0)?;
    let supported = match driver {
        Driver::MySql => version.starts_with("8.4.") && !version.contains("MariaDB"),
        Driver::MariaDb => version.starts_with("11.4.") && version.contains("MariaDB"),
        _ => false,
    };
    if !supported {
        return Ok(None);
    }

    let mut model = Table::default();
    let mut link = Table::default();
    for row in &rows {
        let name: String = row.try_get(2)?;
        let table = if name == model_table {
            &mut model
        } else if name == link_table {
            &mut link
        } else {
            return Ok(None);
        };
        match row.try_get::<String>(3)?.as_str() {
            "BASE TABLE" => {
                table.base = true;
                continue;
            }
            "index" => {
                if let Some(column) = row.try_get::<Option<String>>(4)? {
                    if row.try_get::<String>(5)? == "PRIMARY" {
                        table.primary.push(column.clone());
                    }
                    table.indexed |= column == *model_key;
                }
                continue;
            }
            "column" => {}
            // MariaDB also reports temporary tables hiding a base table.
            _ => return Ok(None),
        }
        let column: String = row.try_get(4)?;
        let extra = row.try_get::<String>(7)?.to_ascii_lowercase();
        if extra.contains(" generated")
            || extra.contains("invisible")
            || column.to_ascii_lowercase().starts_with("__lighthouse_")
        {
            return Ok(None);
        }
        let bits = match row.try_get::<String>(5)?.as_str() {
            "tinyint" => 8,
            "smallint" => 16,
            "mediumint" => 24,
            "int" => 32,
            "bigint" => 64,
            _ => continue,
        };
        table.integers.insert(
            column,
            Integer {
                bits,
                unsigned: row.try_get::<String>(6)?.contains("unsigned"),
            },
        );
    }

    if !model.base
        || (pivot.is_some() && !link.base)
        || model.primary.as_slice() != [order.column.as_str()]
        || !model.integers.contains_key(&order.column)
    {
        return Ok(None);
    }
    let Some(related) = model.integers.get(model_key) else {
        return Ok(None);
    };
    let (parent, unsigned_link) = if let Some(pivot) = pivot {
        let Some(target) = link.integers.get(&pivot.related_pivot_key) else {
            return Ok(None);
        };
        let Some(parent) = link.integers.get(&partition.column) else {
            return Ok(None);
        };
        (parent, target.unsigned && target.bits == 64)
    } else {
        (related, false)
    };
    if !partition
        .keys
        .iter()
        .all(|key| key.as_i64().is_some_and(|value| parent.contains(value)))
    {
        return Ok(None);
    }

    Ok(Some(Layout {
        driver,
        max_packet: first.try_get(1)?,
        unsigned_link,
        indexed: model.indexed,
    }))
}
