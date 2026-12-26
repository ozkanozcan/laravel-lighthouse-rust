//! The framework-independent description of a query that directives build and a [`DataSource`](crate::DataSource)
//! runs.

use serde_json::Value as Json;

use crate::datasource::Row;

pub(crate) const JSON_LENGTH_PREFIX: &str = "JsonLength";

/// A comparison operator, as `@where(operator: "...")` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    /// `=`
    Eq,
    /// `!=` or `<>`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `like`, case-insensitive on every database
    Like,
    /// `not like`
    NotLike,
}

impl Operator {
    /// Parse a Laravel operator string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "=" | "==" => Self::Eq,
            "!=" | "<>" => Self::Ne,
            "<" => Self::Lt,
            "<=" => Self::Le,
            ">" => Self::Gt,
            ">=" => Self::Ge,
            "like" | "ilike" => Self::Like,
            "not like" | "not ilike" => Self::NotLike,
            _ => return None,
        })
    }
}

/// A part of a date column that `@where(clause: "whereYear")` and friends compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatePart {
    /// `whereDate`
    Date,
    /// `whereYear`
    Year,
    /// `whereMonth`
    Month,
    /// `whereDay`
    Day,
    /// `whereTime`
    Time,
}

/// A condition on a query.
#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    /// `column <op> value`, or a date part of the column.
    Compare {
        /// The column.
        column: String,
        /// The operator.
        operator: Operator,
        /// The value; `null` with `Eq`/`Ne` means `is null`/`is not null`.
        value: Json,
        /// A date part to compare instead of the whole column.
        part: Option<DatePart>,
    },
    /// `column in (...)` or `not in`.
    In {
        /// The column.
        column: String,
        /// The values.
        values: Vec<Json>,
        /// `not in`.
        negate: bool,
    },
    /// `column between low and high` or `not between`.
    Between {
        /// The column.
        column: String,
        /// The lower bound.
        low: Json,
        /// The upper bound.
        high: Json,
        /// `not between`.
        negate: bool,
    },
    /// `column is null` or `is not null`.
    Null {
        /// The column.
        column: String,
        /// `is not null`.
        negate: bool,
    },
    /// A text match that escapes `%` and `_` in the value, as `@like(template: ...)` writes it.
    Text {
        /// The column.
        column: String,
        /// Where the value must appear.
        position: TextPosition,
        /// The literal text.
        value: String,
    },
    /// The JSON column (or `column->path`) contains the value, as `@whereJsonContains` writes it.
    JsonContains {
        /// The column, optionally with a `->` path.
        column: String,
        /// The value or list of values.
        value: Json,
    },
    /// The JSON column (or `column->path`) has the key.
    JsonHasKey {
        /// The column with a `->` path.
        column: String,
    },
    /// The length of the JSON array in the column compares with the value.
    JsonLength {
        /// The column, optionally with a `->` path.
        column: String,
        /// The comparison.
        operator: Operator,
        /// The length.
        value: Json,
    },
    /// The row has related rows that match conditions, a number of times (Laravel's `whereHas`).
    Has(Box<HasCondition>),
    /// Every condition must match.
    All(Vec<Condition>),
    /// Any condition must match.
    Any(Vec<Condition>),
    /// The condition must not match.
    Not(Box<Condition>),
}

impl Condition {
    /// `column = value`.
    pub fn eq(column: impl Into<String>, value: impl Into<Json>) -> Self {
        Self::compare(column, Operator::Eq, value)
    }

    /// `column <op> value`.
    pub fn compare(column: impl Into<String>, operator: Operator, value: impl Into<Json>) -> Self {
        Self::Compare {
            column: column.into(),
            operator,
            value: value.into(),
            part: None,
        }
    }

    /// `column in (values)`.
    pub fn is_in(column: impl Into<String>, values: Vec<Json>) -> Self {
        Self::In {
            column: column.into(),
            values,
            negate: false,
        }
    }
}

/// A relation existence check: `column` of the row is (or is not) among the parent keys of related rows that match.
#[derive(Debug, Clone, PartialEq)]
pub struct HasCondition {
    /// The column of the outer row that the related rows point at.
    pub column: String,
    /// The related rows.
    pub related: QuerySpec,
    /// The column of the related rows (or of the pivot) that holds the outer row's key.
    pub foreign: String,
    /// For relations through a pivot or intermediate table: the pivot query (its conditions included), the column
    /// that points at the outer row, and the column the related rows' `pivot_match` column matches.
    pub pivot: Option<HasPivot>,
    /// How the count of related rows compares with `amount`.
    pub operator: Operator,
    /// The number of related rows.
    pub amount: i64,
}

/// A pivot or intermediate table used by a [`HasCondition`] or
/// [`DataSource::select_partitioned_via`](crate::DataSource::select_partitioned_via).
#[derive(Debug, Clone, PartialEq)]
pub struct HasPivot {
    /// The pivot table query, with any type condition.
    pub query: QuerySpec,
    /// The pivot column that holds the outer row's key.
    pub foreign_pivot_key: String,
    /// The pivot column that the related rows match.
    pub related_pivot_key: String,
    /// The related column that matches `related_pivot_key`.
    pub related_key: String,
}

/// Which soft-deleted rows a query sees, as `@trashed` and `@softDeletes` choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Trashed {
    /// Only rows that are not soft deleted (the default global scope).
    #[default]
    Without,
    /// Every row.
    With,
    /// Only soft-deleted rows.
    Only,
}

/// Where a [`Condition::Text`] value must appear in the column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPosition {
    /// Anywhere (`%{}%`).
    Contains,
    /// At the start (`{}%`).
    StartsWith,
    /// At the end (`%{}`).
    EndsWith,
    /// The whole value (`{}`).
    Exact,
}

/// A sort order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// The column.
    pub column: String,
    /// Descending.
    pub descending: bool,
}

/// A query on one table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QuerySpec {
    /// The table.
    pub table: String,
    /// The conditions, combined with `and`.
    pub conditions: Vec<Condition>,
    /// The ordering, applied in order.
    pub orders: Vec<Order>,
    /// The maximum number of rows.
    pub limit: Option<u64>,
    /// The number of rows to skip.
    pub offset: Option<u64>,
    /// Which soft-deleted rows the query sees, on tables that soft delete.
    pub trashed: Trashed,
}

impl QuerySpec {
    /// A query on every row of a table.
    pub fn table(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            ..Self::default()
        }
    }

    /// Add a condition.
    pub fn filter(&mut self, condition: Condition) -> &mut Self {
        self.conditions.push(condition);
        self
    }

    /// Add `column = value`.
    pub fn where_eq(&mut self, column: impl Into<String>, value: impl Into<Json>) -> &mut Self {
        self.filter(Condition::eq(column, value))
    }

    /// Add an ordering.
    pub fn order_by(&mut self, column: impl Into<String>, descending: bool) -> &mut Self {
        self.orders.push(Order {
            column: column.into(),
            descending,
        });
        self
    }

    /// Set the limit.
    pub fn limit(&mut self, limit: u64) -> &mut Self {
        self.limit = Some(limit);
        self
    }
}

/// How [direct](crate::DataSource::select_partitioned) and [indirect](crate::DataSource::select_partitioned_via)
/// lookups page each key of a column.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Partition {
    /// The column that points to the parent, on the related or pivot table.
    pub column: String,
    /// The parent keys to match.
    pub keys: Vec<Json>,
    /// How many matching rows to skip per key.
    pub offset: u64,
    /// How many rows to fetch per key, including any extra row needed to detect a next page.
    pub limit: u64,
    /// Whether to count all matching rows per key, even when the requested page is empty.
    /// If false, the last requested row only indicates whether there is another page.
    pub include_total: bool,
    /// Distinguish a through field from a pivot with the same physical keys.
    pub(crate) has_many_through: bool,
}

/// One key's page, in the order specified by the query.
#[derive(Debug, Clone, PartialEq)]
pub struct PartitionPage {
    /// The matching parent key.
    pub key: Json,
    /// The rows after applying the per-key offset and limit.
    pub rows: Vec<Row>,
    /// The number of matches before paging, or zero when [`Partition::include_total`] is false.
    pub total: u64,
}

/// Pages through a pivot or intermediate table. Omitted keys have no matches.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PartitionBatch {
    /// Parent pages resolved by the source.
    pub pages: Vec<PartitionPage>,
    /// Keys the engine must load individually instead of using a batched page.
    pub retry: Vec<Json>,
}

impl From<Vec<PartitionPage>> for PartitionBatch {
    fn from(pages: Vec<PartitionPage>) -> Self {
        Self {
            pages,
            retry: Vec::new(),
        }
    }
}

/// An aggregate function, as `@aggregate(function: ...)` and `@count` use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aggregate {
    /// `count(column)`; `*` counts rows.
    Count,
    /// `count(distinct column)`.
    CountDistinct,
    /// `sum(column)`
    Sum,
    /// `avg(column)`
    Avg,
    /// `min(column)`
    Min,
    /// `max(column)`
    Max,
}

impl Aggregate {
    /// Parse a `@aggregate(function: ...)` value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_uppercase().as_str() {
            "COUNT" => Self::Count,
            "SUM" => Self::Sum,
            "AVG" => Self::Avg,
            "MIN" => Self::Min,
            "MAX" => Self::Max,
            _ => return None,
        })
    }
}
