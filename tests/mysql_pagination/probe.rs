//! Edge cases where a batched page could differ from the page of an individual query.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::db;
use laravel::testing::prelude::*;
use laravel_lighthouse::query::Condition;
use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
use serde_json::Value as Json;

use super::{app_with_pool, reads};

/// Siblings fail in any order, and the debug message quotes the statement that ran.
fn comparable(mut response: Json) -> Json {
    if let Some(errors) = response.get_mut("errors").and_then(Json::as_array_mut) {
        for error in errors.iter_mut() {
            if let Some(error) = error.as_object_mut() {
                error.remove("extensions");
            }
        }
        errors.sort_by_key(|error| error["path"].to_string());
    }
    response
}

/// The same schema with batching on and off, sharing one database.
struct Pair {
    batched: Application,
    individual: Application,
    count: Arc<AtomicUsize>,
}

impl Pair {
    async fn new(provider: impl Fn() -> Lighthouse, pool: u32) -> Self {
        let batched = app_with_pool(LighthouseServiceProvider::new(provider()), "true", pool).await;
        let individual = app_with_pool(LighthouseServiceProvider::new(provider()), "false", pool).await;
        let count = reads(&batched).await;
        Self {
            batched,
            individual,
            count,
        }
    }

    async fn run(&self, statements: &[&'static str]) {
        self.batched
            .scope(async || {
                let connection = db::default_connection()?;
                for sql in statements {
                    connection.query(*sql).unprepared().await?;
                }
                Ok::<_, laravel::Error>(())
            })
            .await
            .unwrap();
    }

    /// Compare whole responses, errors included. Return the batched response and its reads.
    async fn same(&self, query: &str) -> (Json, usize) {
        let expected = comparable(self.individual.graphql(query).await.json());
        // The first request also discovers the columns of each table.
        self.batched.graphql(query).await;
        self.count.store(0, Ordering::Relaxed);
        let actual = comparable(self.batched.graphql(query).await.json());
        let reads = self.count.load(Ordering::Relaxed);
        assert_eq!(actual, expected, "{query}");
        (actual, reads)
    }

    async fn same_data(&self, query: &str) -> usize {
        let (response, reads) = self.same(query).await;
        assert!(response.get("errors").is_none(), "{query}: {response}");
        reads
    }
}

fn keys_schema() -> Lighthouse {
    let relations: String = ["ASC", "DESC"]
        .iter()
        .flat_map(|direction| {
            ["PAGINATOR", "SIMPLE", "CONNECTION"].map(|kind| {
                format!(
                    "{kind}_{direction}(trashed: Trashed @trashed): [Child!]! \
                     @hasMany(foreignKey: \"parent_id\", scopes: [\"listed\"], type: {kind}) \
                     @orderBy(column: \"id\", direction: {direction})\n"
                )
            })
        })
        .collect();
    Lighthouse::new()
        .model_table("Parent", "probe_key_parents", "id")
        .model_table("Child", "groups", "id")
        .scope("Child", "listed", |query, _| {
            query.filter(Condition::is_in("order", vec![1.into(), 2.into(), Json::Null]));
            query.filter(Condition::Null {
                column: "key".into(),
                negate: false,
            });
        })
        .schema_sdl(format!(
            "type Query {{ parents: [Parent!]! @all @orderBy(column: \"id\") }}
             type Parent {{ id: ID! {relations} }}
             type Child {{ id: ID! order: Int }}"
        ))
}

// Negative, zero and 64-bit keys, NULL foreign keys, reserved names, a filter with
// NULL in its list, and every page around the end, with and without the index.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn extreme_keys_and_page_edges_match() {
    let pair = Pair::new(keys_schema, 4).await;
    pair.run(&[
        "CREATE TABLE probe_key_parents (id BIGINT PRIMARY KEY)",
        "INSERT INTO probe_key_parents VALUES (-9223372036854775808),(-5),(0),(1),(2),(3),(4),(5),(6),
            (3000000000),(9223372036854775807)",
        "CREATE TABLE `groups` (id BIGINT PRIMARY KEY, parent_id BIGINT NULL, `order` INT NULL,
            `key` INT NULL, parent INT NULL, pk INT NULL, deleted_at DATETIME NULL)",
        "INSERT INTO `groups` (id, parent_id, `order`, `key`, parent, pk, deleted_at) VALUES
            (-3,-5,1,NULL,9,9,NULL),(-2,-5,2,NULL,8,8,NULL),(0,0,1,NULL,7,7,NULL),(1,0,1,NULL,6,6,NULL),
            (2,0,2,NULL,5,5,NULL),(3,1,1,NULL,4,4,NULL),(4,1,3,NULL,3,3,NULL),(5,1,NULL,NULL,2,2,NULL),
            (6,2,1,1,1,1,NULL),(7,3,1,NULL,1,1,'2026-01-01'),(8,3,1,NULL,1,1,NULL),
            (9,NULL,1,NULL,1,1,NULL),(10,NULL,1,NULL,1,1,NULL),
            (11,3000000000,1,NULL,1,1,NULL),(12,3000000000,1,NULL,1,1,NULL),
            (13,3000000000,1,NULL,1,1,NULL),(14,3000000000,2,NULL,1,1,NULL),
            (15,9223372036854775807,1,NULL,1,1,NULL),(16,-9223372036854775808,1,NULL,1,1,NULL),
            (9223372036854775807,-9223372036854775808,1,NULL,1,1,NULL)",
    ])
    .await;
    for index in [false, true] {
        if index {
            pair.run(&["CREATE INDEX probe_parent ON `groups` (parent_id)"]).await;
        }
        for direction in ["ASC", "DESC"] {
            for trashed in ["WITHOUT", "WITH", "ONLY"] {
                for first in 1..=4 {
                    for page in 1..=3 {
                        for kind in ["PAGINATOR", "SIMPLE"] {
                            let info = if kind == "SIMPLE" { "" } else { "total lastPage" };
                            let reads = pair
                                .same_data(&format!(
                                    "{{ parents {{ id {kind}_{direction}(trashed: {trashed}, first: {first}, page: {page}) {{
                                        data {{ id order }} paginatorInfo {{ count hasMorePages {info} }} }} }} }}"
                                ))
                                .await;
                            assert!(reads <= 5, "{reads} reads, index: {index}");
                        }
                    }
                    pair.same_data(&format!(
                        "{{ parents {{ CONNECTION_{direction}(trashed: {trashed}, first: {first}, after: \"MQ==\") {{
                            edges {{ cursor node {{ id }} }} pageInfo {{ total count hasNextPage }} }} }} }}"
                    ))
                    .await;
                }
            }
        }
    }
}

const PIVOT_COLUMNS: [&str; 17] = [
    "key", "bits", "kind", "flags", "made", "price", "ratio", "at", "on", "time", "doc", "raw", "code", "flag", "big",
    "label", "id",
];

fn types_schema() -> Lighthouse {
    let columns = PIVOT_COLUMNS.map(|name| format!("{name}: String")).join(" ");
    Lighthouse::new()
        .model_table("Parent", "probe_type_parents", "id")
        .model_table("Page", "page", "id")
        .schema_sdl(format!(
            r#"type Query {{ parents: [Parent!]! @all @orderBy(column: "id") }}
            type Parent {{
                id: ID!
                pages: [Page!]! @belongsToMany(table: "links", foreignPivotKey: "parent_id", relatedPivotKey: "page_id", type: PAGINATOR)
                    @orderBy(column: "id")
                simple: [Page!]! @belongsToMany(relation: "pages", table: "links", foreignPivotKey: "parent_id", relatedPivotKey: "page_id", type: SIMPLE)
                    @orderBy(column: "id", direction: DESC)
                owned: [Page!]! @hasMany(foreignKey: "owner_id", type: PAGINATOR) @orderBy(column: "id")
            }}
            type Page {{ id: ID! bits: String doc: String kind: String pivot: Link }}
            type Link {{ {columns} }}"#
        ))
}

// The derived tables may change a column's type, and the tables share their names with the
// aliases of the batch. Repeated links appear on, before and after the visible page.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn pivot_and_model_column_types_match() {
    let pair = Pair::new(types_schema, 4).await;
    pair.run(&[
        "CREATE TABLE probe_type_parents (id INT PRIMARY KEY)",
        "INSERT INTO probe_type_parents VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
        "CREATE TABLE `page` (id INT UNSIGNED PRIMARY KEY, owner_id INT NULL, bits BIT(8), doc JSON, kind ENUM('b','a'))",
        "INSERT INTO `page` VALUES (1,1,b'101','{\"a\": [1, 2.50]}','a'),(2,1,b'0','[]','b'),(3,2,NULL,NULL,NULL)",
        "CREATE TABLE links (id BIGINT AUTO_INCREMENT PRIMARY KEY, parent_id INT NOT NULL, page_id INT NULL,
            `key` INT, bits BIT(8), kind ENUM('b','a'), flags SET('x','y'), made YEAR, price DECIMAL(20,4),
            ratio FLOAT, `at` TIMESTAMP(6) NULL, `on` DATE, `time` TIME(3), doc JSON, raw VARBINARY(4),
            code CHAR(4), flag BOOLEAN, big BIGINT UNSIGNED, label MEDIUMTEXT)",
        "INSERT INTO links (parent_id,page_id,`key`,bits,kind,flags,made,price,ratio,`at`,`on`,`time`,doc,raw,code,flag,big,label) VALUES
            (1,1,1,b'101','a','x,y',2026,12.3400,0.1,'2026-01-02 03:04:05.123456','2026-01-02','03:04:05.120','{\"a\": 1.50}',x'00ff','a',1,18446744073709551615,'one'),
            (1,2,2,b'0','b','',1999,5.0000,3,NULL,NULL,'23:59:59','[1]',x'41','b ',0,5,'two'),
            (2,3,3,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
    ])
    .await;
    let columns = PIVOT_COLUMNS.join(" ");
    for first in 1..=2 {
        for page in 1..=2 {
            for field in ["pages", "simple"] {
                let reads = pair
                    .same_data(&format!(
                        "{{ parents {{ {field}(first: {first}, page: {page}) {{
                            data {{ id bits doc kind pivot {{ {columns} }} }} paginatorInfo {{ hasMorePages }} }} }} }}"
                    ))
                    .await;
                assert!(reads <= 5, "{reads} reads");
            }
        }
    }
    for index in [false, true] {
        if index {
            pair.run(&["CREATE INDEX probe_owner ON `page` (owner_id)"]).await;
        }
        let reads = pair
            .same_data("{ parents { owned(first: 2) { data { id bits doc kind } paginatorInfo { total } } } }")
            .await;
        assert!(reads <= 5, "{reads} reads");
    }

    // A NULL link, links to a missing model, and repeats around each page edge.
    pair.run(&[
        "INSERT INTO `page` (id) VALUES (4),(5)",
        "INSERT INTO links (parent_id,page_id,label) VALUES (1,NULL,'null'),(1,99,'missing'),(1,2,'two again'),
            (3,1,'a'),(3,2,'b'),(3,2,'b'),(3,3,'c'),(3,4,'d'),(4,5,'e'),(4,5,'e'),(4,5,'e')",
    ])
    .await;
    for first in 1..=4 {
        for page in 1..=4 {
            for field in ["pages", "simple"] {
                let info = if field == "simple" { "" } else { "total lastPage" };
                pair.same_data(&format!(
                    "{{ parents {{ {field}(first: {first}, page: {page}) {{
                        data {{ id pivot {{ label }} }} paginatorInfo {{ count hasMorePages {info} }} }} }} }}"
                ))
                .await;
            }
        }
    }
}

fn unsigned_schema() -> Lighthouse {
    Lighthouse::new()
        .model_table("Parent", "probe_unsigned_parents", "id")
        .model_table("Author", "probe_unsigned_authors", "id")
        .model_table("Post", "probe_unsigned_posts", "id")
        .schema_sdl(
            r#"type Query { parents: [Parent!]! @all @orderBy(column: "id") }
            type Parent {
                id: ID!
                authors: [Author!]! @hasMany(foreignKey: "parent_id", type: PAGINATOR) @orderBy(column: "id", direction: DESC)
                posts(trashed: Trashed @trashed): [Post!]! @hasManyThrough(through: "Author", firstKey: "parent_id", secondKey: "code", secondLocalKey: "code", type: PAGINATOR)
                    @orderBy(column: "id")
            }
            type Author { id: ID! }
            type Post { id: ID! }"#,
        )
}

// Unsigned keys beyond i64::MAX, a through key shared by several rows, and soft deletes on
// both sides of the through relation.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn unsigned_and_shared_through_keys_match() {
    let pair = Pair::new(unsigned_schema, 4).await;
    pair.run(&[
        "CREATE TABLE probe_unsigned_parents (id BIGINT UNSIGNED PRIMARY KEY)",
        "INSERT INTO probe_unsigned_parents VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
        "CREATE TABLE probe_unsigned_authors (id BIGINT UNSIGNED PRIMARY KEY, parent_id BIGINT UNSIGNED,
            code BIGINT, deleted_at DATETIME NULL)",
        "CREATE TABLE probe_unsigned_posts (id BIGINT UNSIGNED PRIMARY KEY, code BIGINT UNSIGNED, deleted_at DATETIME NULL)",
        "INSERT INTO probe_unsigned_authors VALUES (1,1,7,NULL),(2,1,7,NULL),(3,1,8,NULL),(4,2,-1,NULL),
            (5,3,8,'2026-01-01'),(6,3,1,NULL),(18446744073709551615,4,NULL,NULL),(18446744073709551614,4,7,NULL)",
        "INSERT INTO probe_unsigned_posts VALUES (1,7,NULL),(2,7,NULL),(3,8,NULL),(4,8,'2026-01-01'),
            (5,18446744073709551615,NULL),(6,1,NULL),(18446744073709551615,7,NULL)",
    ])
    .await;
    for page in 1..=5 {
        for query in [
            format!(
                "{{ parents {{ authors(first: 1, page: {page}) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}"
            ),
            format!("{{ parents {{ posts(first: 1, page: {page}) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}"),
            format!(
                "{{ parents {{ posts(trashed: WITH, first: 2, page: {page}) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}"
            ),
            format!(
                "{{ parents {{ posts(trashed: ONLY, first: 2, page: {page}) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}"
            ),
        ] {
            pair.same_data(&query).await;
        }
    }
    // An unsigned link that JSON cannot hold as i64 must not match in SQL only.
    pair.run(&[
        "ALTER TABLE probe_unsigned_authors MODIFY code BIGINT",
        "UPDATE probe_unsigned_authors SET code = NULL WHERE code < 0",
        "ALTER TABLE probe_unsigned_authors MODIFY code BIGINT UNSIGNED",
        "UPDATE probe_unsigned_authors SET code = 18446744073709551615 WHERE id = 4",
    ])
    .await;
    pair.same("{ parents { posts(first: 5) { data { id } paginatorInfo { total } } } }")
        .await;
}

fn owned_schema(table: &'static str, parents: &'static str) -> impl Fn() -> Lighthouse {
    move || {
        Lighthouse::new()
            .model_table("Parent", parents, "id")
            .model_table("Child", table, "id")
            .schema_sdl(
                r#"type Query { parents: [Parent!]! @all @orderBy(column: "id") }
                type Parent {
                    id: ID!
                    children(since: String @where(key: "on", operator: ">=")): [Child!] @hasMany(foreignKey: "parent_id", type: PAGINATOR) @orderBy(column: "id")
                    simple: [Child!]! @hasMany(foreignKey: "parent_id", type: SIMPLE) @orderBy(column: "id", direction: DESC)
                }
                type Child { id: ID! body: String }"#,
            )
    }
}

// One pooled connection puts all 1,000 parents in a single UNION. The server may run out of
// thread stack or table handles where the individual queries succeed.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn one_connection_loads_a_thousand_indexed_parents() {
    let pair = Pair::new(owned_schema("probe_many", "probe_many_parents"), 1).await;
    pair.run(&[
        "CREATE TABLE probe_many_parents (id INT PRIMARY KEY)",
        "INSERT INTO probe_many_parents WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<1000) SELECT i FROM seq",
        "CREATE TABLE probe_many (id INT AUTO_INCREMENT PRIMARY KEY, parent_id INT, body TEXT, `on` DATE, INDEX (parent_id))",
        "INSERT INTO probe_many (parent_id, body) SELECT id, 'a' FROM probe_many_parents UNION ALL SELECT id, 'b' FROM probe_many_parents",
    ])
    .await;
    for field in [
        "children(first: 1) { data { id body } paginatorInfo { total } }",
        "simple(first: 1) { data { id body } paginatorInfo { hasMorePages } }",
    ] {
        let reads = pair.same_data(&format!("{{ parents {{ {field} }} }}")).await;
        assert!(reads <= 3, "{reads} reads");
    }
}

// The batch sorts whole model rows, which the primary key order of a single parent avoids.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn rows_larger_than_the_sort_buffer_match() {
    let pair = Pair::new(owned_schema("probe_large", "probe_large_parents"), 4).await;
    pair.run(&[
        "CREATE TABLE probe_large_parents (id INT PRIMARY KEY)",
        "INSERT INTO probe_large_parents VALUES (1),(2),(3),(4),(5),(6),(7),(8),(9),(10)",
        "CREATE TABLE probe_large (id INT AUTO_INCREMENT PRIMARY KEY, parent_id INT, body MEDIUMTEXT, doc JSON, `on` DATE)",
        "INSERT INTO probe_large (parent_id, body, doc)
            SELECT id, REPEAT('x', 1000000), JSON_QUOTE(REPEAT('y', 1000000)) FROM probe_large_parents",
    ])
    .await;
    for index in [false, true] {
        if index {
            pair.run(&["CREATE INDEX probe_parent ON probe_large (parent_id)"])
                .await;
        }
        for field in ["children", "simple"] {
            pair.same_data(&format!(
                "{{ parents {{ {field}(first: 1) {{ data {{ id body }} }} }} }}"
            ))
            .await;
        }
    }
}

// A pivot row close to 65,535 bytes leaves no room for the ranking columns in a temporary table.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn wide_pivot_rows_match() {
    let schema = || {
        Lighthouse::new()
            .model_table("Parent", "probe_wide_parents", "id")
            .model_table("Role", "probe_wide_roles", "id")
            .schema_sdl(
                r#"type Query { parents: [Parent!]! @all @orderBy(column: "id") }
                type Parent { roles: [Role!]! @belongsToMany(table: "probe_wide_links", foreignPivotKey: "parent_id", relatedPivotKey: "role_id", type: PAGINATOR) @orderBy(column: "id") }
                type Role { id: ID! pivot: Link }
                type Link { label: String extra: String }"#,
            )
    };
    let pair = Pair::new(schema, 4).await;
    pair.run(&[
        "CREATE TABLE probe_wide_parents (id INT PRIMARY KEY)",
        "INSERT INTO probe_wide_parents VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
        "CREATE TABLE probe_wide_roles (id INT PRIMARY KEY)",
        "INSERT INTO probe_wide_roles VALUES (1),(2)",
        "CREATE TABLE probe_wide_links (parent_id BIGINT NOT NULL, role_id BIGINT NOT NULL,
            label VARCHAR(16000) NOT NULL, extra VARCHAR(370) NOT NULL) CHARACTER SET utf8mb4",
        "INSERT INTO probe_wide_links SELECT p.id, r.id, 'label', 'extra' FROM probe_wide_parents p CROSS JOIN probe_wide_roles r",
    ])
    .await;
    pair.same_data("{ parents { roles(first: 1) { data { id pivot { label extra } } paginatorInfo { total } } } }")
        .await;
}

// Each layout breaks one assumption of the batch, so every parent keeps its own queries.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn unsupported_layouts_keep_individual_queries() {
    let setup = Pair::new(owned_schema("probe_layout_base", "probe_layout_parents"), 4).await;
    setup
        .run(&[
            "CREATE TABLE probe_layout_parents (id INT PRIMARY KEY)",
            "INSERT INTO probe_layout_parents VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
            "CREATE TABLE probe_layout_base (id INT PRIMARY KEY, parent_id INT, body TEXT, `on` DATE)",
            "INSERT INTO probe_layout_base VALUES (1,1,'a',NULL),(2,1,'b',NULL),(3,2,'c',NULL)",
            "CREATE VIEW probe_layout_view AS SELECT * FROM probe_layout_base",
            "CREATE TABLE probe_layout_composite (id INT, parent_id INT, body TEXT, `on` DATE, PRIMARY KEY (id, parent_id))",
            "INSERT INTO probe_layout_composite SELECT * FROM probe_layout_base",
            "CREATE TABLE probe_layout_text (id INT PRIMARY KEY, parent_id VARCHAR(8), body TEXT, `on` DATE)",
            "INSERT INTO probe_layout_text VALUES (1,'1','a',NULL),(2,'01','b',NULL),(3,'2x','c',NULL)",
            "CREATE TABLE probe_layout_generated (id INT PRIMARY KEY, parent_id INT, body TEXT, `on` DATE,
                extra INT GENERATED ALWAYS AS (id + 1) VIRTUAL)",
            "INSERT INTO probe_layout_generated (id, parent_id, body) SELECT id, parent_id, body FROM probe_layout_base",
        ])
        .await;
    for table in [
        "probe_layout_view",
        "probe_layout_composite",
        "probe_layout_text",
        "probe_layout_generated",
    ] {
        let pair = Pair::new(owned_schema(table, "probe_layout_parents"), 4).await;
        let reads = pair
            .same_data("{ parents { children(first: 1) { data { id body } paginatorInfo { total } } } }")
            .await;
        assert!(reads >= 17, "{table}: {reads} reads");
    }
}

// MySQL rejects an invalid date literal. The batch must report it as the individual queries do.
#[laravel::test]
#[ignore = "requires a fresh disposable MySQL or MariaDB database named lighthouse_test"]
async fn invalid_filter_values_report_the_same_errors() {
    let pair = Pair::new(owned_schema("probe_dates", "probe_date_parents"), 4).await;
    pair.run(&[
        "CREATE TABLE probe_date_parents (id INT PRIMARY KEY)",
        "INSERT INTO probe_date_parents VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
        "CREATE TABLE probe_dates (id INT PRIMARY KEY, parent_id INT, body TEXT, `on` DATE)",
        "INSERT INTO probe_dates VALUES (1,1,'a','2026-01-01'),(2,1,'b','2026-02-01'),(3,2,'c',NULL)",
    ])
    .await;
    for index in [false, true] {
        if index {
            pair.run(&["CREATE INDEX probe_parent ON probe_dates (parent_id)"])
                .await;
        }
        for since in ["2026-01-15", "not a date"] {
            pair.same(&format!(
                "{{ parents {{ children(since: \"{since}\", first: 1) {{ data {{ id }} paginatorInfo {{ total }} }} }} }}"
            ))
            .await;
        }
    }
}
