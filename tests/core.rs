/*
MIT License

Copyright (c) 2018 Christopher Moore

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
*/
//! The framework-independent core: schema loading, checks, manipulation and execution over a custom data source.

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, Condition, Operator, Partition, PartitionPage, QuerySpec};
use laravel_lighthouse::schema::{Directive, Kind, document::EnumValueDef};
use laravel_lighthouse::{Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Row, SchemaError};
use serde_json::{Value, json};

/// A tiny in-memory store that understands equality, `in`, ordering and paging.
#[derive(Default)]
struct Memory {
    tables: Mutex<std::collections::HashMap<String, Vec<Row>>>,
}

impl Memory {
    fn with(table: &str, rows: Value) -> Arc<Self> {
        let memory = Self::default();
        let rows = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row.as_object().unwrap().clone())
            .collect();
        memory.tables.lock().unwrap().insert(table.to_owned(), rows);
        Arc::new(memory)
    }

    fn matches(row: &Row, condition: &Condition) -> bool {
        match condition {
            Condition::Compare {
                column,
                operator: Operator::Eq,
                value,
                ..
            } => row.get(column) == Some(value),
            Condition::All(conditions) => conditions.iter().all(|condition| Self::matches(row, condition)),
            Condition::In { column, values, negate } => {
                values.contains(row.get(column).unwrap_or(&Value::Null)) != *negate
            }
            _ => true,
        }
    }

    fn rows(&self, query: &QuerySpec) -> Vec<Row> {
        let tables = self.tables.lock().unwrap();
        let mut rows: Vec<Row> = tables
            .get(&query.table)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|row| query.conditions.iter().all(|condition| Self::matches(row, condition)))
            .collect();

        for order in query.orders.iter().rev() {
            rows.sort_by(|a, b| {
                let ordering = a[&order.column].to_string().cmp(&b[&order.column].to_string());
                if order.descending { ordering.reverse() } else { ordering }
            });
        }

        let offset = usize::try_from(query.offset.unwrap_or(0)).unwrap();
        let limit = query.limit.map_or(usize::MAX, |limit| usize::try_from(limit).unwrap());
        rows.into_iter().skip(offset).take(limit).collect()
    }
}

impl DataSource for Memory {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
        Box::pin(async move { Ok(self.rows(&query)) })
    }

    fn aggregate(
        &self,
        query: QuerySpec,
        _function: Aggregate,
        _column: String,
        group_by: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        Box::pin(async move {
            let rows = self.rows(&query);
            Ok(match group_by {
                None => vec![(Value::Null, json!(rows.len()))],
                Some(column) => {
                    let mut counts: Vec<(Value, Value)> = Vec::new();
                    for row in rows {
                        let key = row[&column].clone();
                        match counts.iter_mut().find(|(existing, _)| *existing == key) {
                            Some((_, count)) => *count = json!(count.as_u64().unwrap() + 1),
                            None => counts.push((key, json!(1))),
                        }
                    }
                    counts
                }
            })
        })
    }

    fn mutate(&self, mutations: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
        Box::pin(async move {
            let mut outputs = Vec::new();
            for mutation in mutations {
                if let Mutation::Create { table, key, mut values } = mutation {
                    let mut tables = self.tables.lock().unwrap();
                    let rows = tables.entry(table).or_default();
                    values.insert(key, json!(rows.len() + 1));
                    rows.push(values.clone());
                    outputs.push(MutationOutput::One(Some(values)));
                }
            }
            Ok(outputs)
        })
    }
}

const SCHEMA: &str = r#"
type Query {
    users(role: Role @eq): [User!]! @all @orderBy(column: "name")
    pagedUsers: [User!]! @paginate(defaultCount: 1)
    greeting(name: String! = "world"): String! @field(resolver: "Greeting")
}

extend type Query {
    countUsers: Int! @count(model: "User")
}

type Mutation {
    createUser(name: String!, role: Role!): User! @create
}

type User {
    id: ID!
    name: String!
    role: Role!
    posts: [Post!]! @hasMany
    postCount: Int! @count(relation: "posts")
}

type Post {
    id: ID!
    title: String!
}

enum Role {
    ADMIN @enum(value: "admin")
    MEMBER @enum(value: "member")
}
"#;

fn lighthouse() -> Lighthouse {
    Lighthouse::new()
        .schema_sdl(SCHEMA)
        .resolver("Greeting", |info| async move {
            Ok(json!(format!(
                "Hello, {}!",
                info.args["name"].as_str().unwrap_or_default()
            )))
        })
}

fn source() -> Arc<Memory> {
    let memory = Memory::with(
        "users",
        json!([
            { "id": 1, "name": "Taylor", "role": "admin" },
            { "id": 2, "name": "Abigail", "role": "member" }
        ]),
    );
    memory.tables.lock().unwrap().insert(
        "posts".to_owned(),
        vec![
            json!({ "id": 1, "user_id": 1, "title": "One" })
                .as_object()
                .unwrap()
                .clone(),
            json!({ "id": 2, "user_id": 1, "title": "Two" })
                .as_object()
                .unwrap()
                .clone(),
            json!({ "id": 3, "user_id": 2, "title": "Three" })
                .as_object()
                .unwrap()
                .clone(),
        ],
    );
    memory
}

tokio::task_local! { static IN_PAGE_TASK: (); }

struct PageSource(Arc<Memory>, Mutex<Vec<(Partition, bool)>>);

impl DataSource for PageSource {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
        self.0.select(query)
    }

    fn select_partitioned(
        &self,
        _query: QuerySpec,
        partition: Partition,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Option<Vec<PartitionPage>>>> {
        Box::pin(async move {
            let offset = partition.offset;
            self.1
                .lock()
                .unwrap()
                .push((partition, IN_PAGE_TASK.try_with(|_| ()).is_ok()));
            match offset {
                1 => Err(laravel_lighthouse::Error::client("partition page failed")),
                // Return out of key order and omit the parent with no matches.
                2 => Ok(Some(vec![
                    PartitionPage {
                        key: json!(2),
                        rows: vec![json!({"id": 77}).as_object().unwrap().clone()],
                        total: 3,
                    },
                    PartitionPage {
                        key: json!(1),
                        rows: Vec::new(),
                        total: 1,
                    },
                ])),
                _ => Ok(None),
            }
        })
    }

    fn aggregate(
        &self,
        query: QuerySpec,
        function: Aggregate,
        column: String,
        group_by: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        self.0.aggregate(query, function, column, group_by)
    }

    fn mutate(&self, mutations: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
        self.0.mutate(mutations)
    }
}

async fn run(graphql: &GraphQL, source: Arc<Memory>, query: &str) -> Value {
    graphql.execute_json(query, Context::new(source)).await
}

#[test]
fn paginated_has_many_works_without_a_runtime_or_custom_spawner() {
    use futures_util::FutureExt;

    // The in-memory source is immediately ready and the caller has no Tokio executor.
    assert_paginated_has_many_fallback()
        .now_or_never()
        .expect("an in-memory query should complete without spawning a task");
}

#[tokio::test]
async fn paginated_has_many_falls_back_to_a_source_with_only_select_and_aggregate() {
    assert_paginated_has_many_fallback().await;
}

#[tokio::test]
async fn a_direct_only_source_can_decline_morph_pages_and_keep_pivot_queries_per_parent() {
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            comments: [Comment!]! @morphMany(type: PAGINATOR)
            saved: [Post!]! @belongsToMany(type: PAGINATOR)
        }
        type Comment { id: ID! }
        type Post { id: ID! pivot: Bookmark }
        type Bookmark { label: String! }
        "#,
    ))
    .unwrap();
    let memory = source();
    memory.tables.lock().unwrap().extend([
        (
            "comments".to_owned(),
            serde_json::from_value(json!([
                {"id": 10, "commentable_id": 1, "commentable_type": "post"},
                {"id": 11, "commentable_id": 1, "commentable_type": "user"}
            ]))
            .unwrap(),
        ),
        (
            "post_user".to_owned(),
            serde_json::from_value(json!([
                {"user_id": 1, "post_id": 2, "label": "first"},
                {"user_id": 2, "post_id": 2, "label": "second"}
            ]))
            .unwrap(),
        ),
    ]);
    let source = Arc::new(PageSource(memory, Mutex::default()));
    let response = graphql
        .execute_json(
            "{ users {
                comments(first: 1) { data { id } paginatorInfo { total } }
                saved(first: 1) { data { id pivot { label } } }
            } }",
            Context::new(source.clone()),
        )
        .await;
    assert_eq!(
        response,
        json!({ "data": { "users": [
            {
                "comments": { "data": [{"id": "11"}], "paginatorInfo": {"total": 1} },
                "saved": { "data": [{"id": "2", "pivot": {"label": "first"}}] }
            },
            {
                "comments": { "data": [], "paginatorInfo": {"total": 0} },
                "saved": { "data": [{"id": "2", "pivot": {"label": "second"}}] }
            }
        ] } })
    );
    let calls = source.1.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0.column, "commentable_id");
    assert_eq!(calls[0].0.keys.len(), 2);
}

async fn assert_paginated_has_many_fallback() {
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        type Query { users: [User!]! @all @orderBy(column: "id") }
        type User {
            id: ID!
            posts: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id")
            postCount: Int! @count(relation: "posts")
        }
        type Post { id: ID! }
        "#,
    ))
    .unwrap();

    let response = run(
        &graphql,
        source(),
        "{ users {
            id postCount
            first: posts(first: 1) { data { id } }
            second: posts(first: 1, page: 2) { data { id } paginatorInfo { total } }
        } }",
    )
    .await;

    assert_eq!(
        response,
        json!({ "data": { "users": [
        { "id": "1", "postCount": 2, "first": { "data": [{ "id": "1" }] },
          "second": { "data": [{ "id": "2" }], "paginatorInfo": { "total": 2 } } },
        { "id": "2", "postCount": 1, "first": { "data": [{ "id": "3" }] },
          "second": { "data": [], "paginatorInfo": { "total": 1 } } }
    ] } })
    );
}

#[tokio::test]
async fn paginated_has_many_uses_custom_pages_and_preserves_totals_past_the_end() {
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        type Query { users: [User!]! @all }
        type User { posts: [Post!]! @hasMany(type: PAGINATOR) }
        type Post { id: ID! }
        "#,
    ))
    .unwrap();
    let users = Memory::with("users", json!([{"id": 1}, {"id": 2}, {"id": 3}, {"id": 2}]));
    let source = Arc::new(PageSource(users, Mutex::default()));
    let response = graphql
        .execute_json(
            "{ users { posts(first: 1, page: 3) { data { id } paginatorInfo { total } } } }",
            Context::new(source.clone()),
        )
        .await;
    assert_eq!(
        response,
        json!({"data":{"users":[
            {"posts":{"data":[],"paginatorInfo":{"total":1}}},
            {"posts":{"data":[{"id":"77"}],"paginatorInfo":{"total":3}}},
            {"posts":{"data":[],"paginatorInfo":{"total":0}}},
            {"posts":{"data":[{"id":"77"}],"paginatorInfo":{"total":3}}}
        ]}})
    );
    let calls = source.1.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let partition = &calls[0].0;
    assert_eq!(partition.column, "user_id");
    assert_eq!(
        (partition.offset, partition.limit, partition.include_total),
        (2, 1, true)
    );
    let mut keys = partition.keys.clone();
    keys.sort_by_key(Value::as_i64);
    assert_eq!(keys, [json!(1), json!(2), json!(3)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paginated_has_many_collects_siblings_before_spawning_bounded_batches() {
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        type Query { users: [User!]! @all }
        type User { id: ID! posts: [Post!]! @hasMany(type: PAGINATOR) }
        type Post { id: ID! }
        "#,
    ))
    .unwrap();
    let query = "{ users { posts(first: 1) { data { id } } } }";
    for count in [2, 1000, 1001] {
        let users = (1..=count).map(|id| json!({"id": id})).collect();
        let source = Arc::new(PageSource(Memory::with("users", Value::Array(users)), Mutex::default()));
        let context = Context::new(source.clone()).with_spawner(Arc::new(|future| {
            tokio::spawn(IN_PAGE_TASK.scope((), future));
        }));
        let response = graphql.execute_json(query, context).await;
        assert_eq!(response["data"]["users"].as_array().unwrap().len(), count);
        let batches = source.1.lock().unwrap();
        assert_eq!(batches.len(), count.div_ceil(1000));
        assert!(
            batches
                .iter()
                .all(|(batch, spawned)| *spawned && batch.keys.len() <= 1000)
        );
        assert_eq!(batches.iter().map(|(batch, _)| batch.keys.len()).sum::<usize>(), count);
    }
}

#[tokio::test]
async fn paginated_has_many_batches_staggered_siblings() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type Query { users: [User!]! @all }
                type User { posts: [Post!]! @hasMany(type: PAGINATOR) }
                type Post { id: ID! }
                "#,
            )
            .field_middleware(|info, next| {
                Box::pin(async move {
                    // After 1 dispatches [1, 3], the late waiter for 3 must not flush
                    // the next batch before 4 has joined 2.
                    if info.field_name() == "posts" {
                        let id = info.root.as_ref().unwrap()["id"].as_u64().unwrap();
                        if id.is_multiple_of(2) {
                            tokio::task::yield_now().await;
                        }
                    }
                    next.run(info).await
                })
            }),
    )
    .unwrap();
    let users = Memory::with("users", json!([{"id": 1}, {"id": 2}, {"id": 3}, {"id": 4}]));
    let source = Arc::new(PageSource(users, Mutex::default()));
    let query = "{ users { posts(first: 1, page: 3) { data { id } paginatorInfo { total } } } }";
    let response = graphql.execute_json(query, Context::new(source.clone())).await;
    assert_eq!(
        response,
        json!({"data":{"users":[
            {"posts":{"data":[],"paginatorInfo":{"total":1}}},
            {"posts":{"data":[{"id":"77"}],"paginatorInfo":{"total":3}}},
            {"posts":{"data":[],"paginatorInfo":{"total":0}}},
            {"posts":{"data":[],"paginatorInfo":{"total":0}}}
        ]}})
    );
    let batches = source.1.lock().unwrap();
    assert!(
        batches.len() <= 2,
        "expected at most two batches, got {}",
        batches.len()
    );
}

#[tokio::test]
async fn relations_and_counts_use_the_source_supplied_by_field_middleware() {
    let graphql = GraphQL::build(lighthouse().field_middleware(|mut info, next| {
        if matches!(info.field_name(), "posts" | "postCount") {
            info.context = info
                .context
                .with_source(Memory::with("posts", json!([{"id": 91, "user_id": 1}])));
        }
        next.run(info)
    }))
    .unwrap();

    let response = run(&graphql, source(), "{ users(role: ADMIN) { posts { id } postCount } }").await;
    assert_eq!(
        response,
        json!({"data":{"users":[{"posts":[{"id":"91"}],"postCount":1}]}})
    );
}

#[tokio::test]
async fn paginated_has_many_uses_field_context_source_and_batches_others() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type Query { users: [User!]! @all @orderBy(column: "id") }
                type User { id: ID! posts: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id") }
                type Post { id: ID! }
                "#,
            )
            .field_middleware(|mut info, next| {
                if info.field_name() == "posts" && info.root.as_ref().unwrap()["id"] == 1 {
                    info.context = info.context.with_source(Memory::with(
                        "posts",
                        json!([{"id":11,"user_id":1}, {"id":12,"user_id":1}, {"id":91,"user_id":1}]),
                    ));
                }
                next.run(info)
            }),
    )
    .unwrap();
    let users = Memory::with("users", json!([{"id": 1}, {"id": 2}, {"id": 3}]));
    let source = Arc::new(PageSource(users, Mutex::default()));
    let response = graphql
        .execute_json(
            "{ users { id posts(first: 1, page: 3) { data { id } paginatorInfo { total } } } }",
            Context::new(source.clone()),
        )
        .await;

    assert_eq!(
        response,
        json!({"data":{"users":[
            {"id":"1","posts":{"data":[{"id":"91"}],"paginatorInfo":{"total":3}}},
            {"id":"2","posts":{"data":[{"id":"77"}],"paginatorInfo":{"total":3}}},
            {"id":"3","posts":{"data":[],"paginatorInfo":{"total":0}}}
        ]}})
    );
    let calls = source.1.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let mut keys = calls[0].0.keys.clone();
    keys.sort_by_key(Value::as_i64);
    assert_eq!(keys, [json!(2), json!(3)]);
}

#[tokio::test]
async fn paginated_has_many_keeps_partition_errors_within_their_alias() {
    // The generated paginator is non-null, so a failed page nulls its nullable parent.
    let mut lighthouse = Lighthouse::new().schema_sdl(
        r#"
        type Query { user: User @first @orderBy(column: "id") }
        type User { id: ID! posts: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id") }
        type Post { id: ID! }
        "#,
    );
    let context = Context::new(Arc::new(PageSource(source(), Mutex::default())));
    let query = "{
        failed: user { posts(first: 1, page: 2) { data { id } } }
        fallback: user { posts(first: 1) { data { id } paginatorInfo { total } } }
    }";
    let response = GraphQL::build(lighthouse.clone())
        .unwrap()
        .execute_json(query, context.clone())
        .await;

    assert_eq!(
        response["data"],
        json!({
            "failed": null,
            "fallback": { "posts": { "data": [{ "id": "1" }], "paginatorInfo": { "total": 2 } } }
        })
    );
    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
    assert_eq!(response["errors"][0]["message"], "partition page failed");
    assert_eq!(response["errors"][0]["path"], json!(["failed", "posts"]));

    lighthouse.settings_mut().batchload_relations = false;
    let unbatched = GraphQL::build(lighthouse).unwrap().execute_json(query, context).await;
    assert_eq!(unbatched["data"]["failed"]["posts"]["data"], json!([{ "id": "2" }]));
    assert_eq!(unbatched["data"]["fallback"], response["data"]["fallback"]);
}

#[tokio::test]
async fn relay_ids_preserve_text_keys_and_canonical_integer_keys() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type Query {
                    products: [Product!]! @all
                    product(id: ID! @globalId(decode: ID) @eq): Product @find
                    parts(ids: [ID!]! @globalId): String! @field(resolver: "Parts")
                }
                type Product @node { id: ID! @globalId, name: String! }
                "#,
            )
            .resolver("Parts", |info| async move { Ok(json!(info.args["ids"].to_string())) }),
    )
    .unwrap();
    let source = Memory::with(
        "products",
        json!([
            { "id": "007", "name": "Notebook" },
            { "id": 7, "name": "Pencil" },
            { "id": "+7", "name": "Ruler" }
        ]),
    );
    let list = run(&graphql, Arc::clone(&source), "{ products { id name } }").await;
    let products = list["data"]["products"].as_array().unwrap();
    assert_eq!(products.len(), 3);
    for product in products {
        let id = &product["id"];
        let query = format!("{{ product(id: {id}) {{ id name }} node(id: {id}) {{ id ... on Product {{ name }} }} }}");
        let response = run(&graphql, Arc::clone(&source), &query).await;
        assert_eq!(response, json!({ "data": { "product": product, "node": product } }));
    }

    let ids: Vec<_> = products.iter().map(|product| &product["id"]).collect();
    let response = run(&graphql, source, &format!("{{ parts(ids: {}) }}", json!(ids))).await;
    assert_eq!(
        response["data"]["parts"],
        json!([["Product", "007"], ["Product", 7], ["Product", "+7"]]).to_string()
    );
}

#[tokio::test]
async fn validator_callback_parse_errors_fail_closed_before_resolver() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let resolver_calls = Arc::clone(&calls);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                    checked(email: String): Boolean @field(resolver: "Checked") @validator(class: "CheckedRules")
                }"#,
            )
            .validator("CheckedRules", |_| {
                vec![(
                    "email".to_owned(),
                    vec!["required".to_owned(), "unsupported_private_marker".to_owned()],
                )]
            })
            .resolver("Checked", move |_| {
                resolver_calls.fetch_add(1, Ordering::SeqCst);
                async { Ok(json!(true)) }
            }),
    )
    .unwrap();

    let response = run(&graphql, source(), r#"{ checked(email: "input_private_marker") }"#).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "invalid rules must stop before the resolver"
    );
    assert_eq!(response["errors"][0]["message"], "Internal server error");
    assert_eq!(response["data"]["checked"], Value::Null);
}

#[tokio::test]
async fn invalid_validator_rules_are_redacted_on_fields_and_nested_lists() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    for rule in ["unsupported_private_marker:parameter_private_marker", "between:1"] {
        for debug in [false, true] {
            for (query, nested_calls, field_calls) in [
                (r#"{ checked(email: "input_private_marker") }"#, 0, 1),
                (
                    r#"{ checked(input: {items: [{email: "valid"}, {email: "input_private_marker"}, {email: "unvisited"}]}) }"#,
                    2,
                    0,
                ),
                (r#"{ checked(item: {email: "input_private_marker"}) }"#, 1, 0),
            ] {
                let visits = Arc::new(AtomicUsize::new(0));
                let fields = Arc::new(AtomicUsize::new(0));
                let calls = Arc::new(AtomicUsize::new(0));
                let input_visits = Arc::clone(&visits);
                let field_visits = Arc::clone(&fields);
                let resolver_calls = Arc::clone(&calls);
                let mut lighthouse = Lighthouse::new()
                    .schema_sdl(
                        r#"input Item @validator(class: "ItemRules") { email: String }
                        input Batch { items: [Item!]! }
                        type Query {
                            checked(email: String, input: Batch, item: Item): Boolean
                                @field(resolver: "Checked") @validator(class: "FieldRules")
                        }"#,
                    )
                    .validator("ItemRules", move |input| {
                        input_visits.fetch_add(1, Ordering::SeqCst);
                        let rules = if input["email"] == "valid" {
                            vec!["email".to_owned()]
                        } else {
                            vec!["required".to_owned(), rule.to_owned()]
                        };
                        vec![("email".to_owned(), rules)]
                    })
                    .validator("FieldRules", move |_| {
                        field_visits.fetch_add(1, Ordering::SeqCst);
                        vec![("email".to_owned(), vec!["required".to_owned(), rule.to_owned()])]
                    })
                    .resolver("Checked", move |_| {
                        resolver_calls.fetch_add(1, Ordering::SeqCst);
                        async { Ok(json!(true)) }
                    });
                lighthouse.settings_mut().debug = debug;
                let response = run(&GraphQL::build(lighthouse).unwrap(), source(), query).await;
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                assert_eq!(visits.load(Ordering::SeqCst), nested_calls);
                assert_eq!(fields.load(Ordering::SeqCst), field_calls);
                assert_eq!(response["data"], json!({"checked": null}));
                assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                let error = &response["errors"][0];
                assert_eq!(error["message"], "Internal server error");
                assert_eq!(error["path"], json!(["checked"]));
                if debug {
                    assert_eq!(
                        error["extensions"],
                        json!({"debugMessage": "A registered validator returned an unsupported or malformed validation rule."})
                    );
                } else {
                    assert!(error.get("extensions").is_none());
                }
                let output = response.to_string();
                assert!(!output.contains("private_marker"), "callback details must stay private");
                assert!(!output.contains("between"), "malformed rule details must stay private");
            }
        }
    }
}

#[tokio::test]
async fn valid_and_empty_validator_callbacks_preserve_input_and_order() {
    let visits = Arc::new(Mutex::new(Vec::new()));
    let input_visits = Arc::clone(&visits);
    let field_visits = Arc::clone(&visits);
    let resolver_visits = Arc::clone(&visits);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"input CheckedItem @validator(class: "ItemRules") { email: String }
                type Query {
                    checked(items: [CheckedItem!]!): [Item!]! @field(resolver: "Checked") @validator(class: "FieldRules")
                }
                type Item { email: String }"#,
            )
            .validator("ItemRules", move |input| {
                input_visits.lock().unwrap().push(input["email"].as_str().unwrap().to_owned());
                if input["email"] == "empty" { Vec::new() } else { vec![("email".to_owned(), vec!["required".to_owned(), "email".to_owned()])] }
            })
            .validator("FieldRules", move |_| {
                field_visits.lock().unwrap().push("field".to_owned());
                Vec::new()
            })
            .resolver("Checked", move |info| {
                resolver_visits.lock().unwrap().push("resolver".to_owned());
                async move { Ok(info.args["items"].clone()) }
            }),
    ).unwrap();
    let response = run(
        &graphql,
        source(),
        r#"{ checked(items: [{email: "ok@example.com"}, {email: "empty"}]) { email } }"#,
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {"checked": [{"email": "ok@example.com"}, {"email": "empty"}]}})
    );
    assert_eq!(
        *visits.lock().unwrap(),
        ["ok@example.com", "empty", "field", "resolver"]
    );
}

#[tokio::test]
async fn attribute_field_invokes_its_registered_validator() {
    let visits = Arc::new(Mutex::new(Vec::new()));
    let validator_visits = Arc::clone(&visits);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                    item: Item! @field(resolver: "Item")
                }
                type Item {
                    value(email: String!): String @validator(class: "ValueRules")
                }"#,
            )
            .validator("ValueRules", move |input| {
                validator_visits.lock().unwrap().push(input["email"].clone());
                Vec::new()
            })
            .resolver("Item", |_| async { Ok(json!({"value": "stored"})) }),
    )
    .unwrap();

    let response = run(&graphql, source(), r#"{ item { value(email: "valid@example.com") } }"#).await;

    assert_eq!(response, json!({"data": {"item": {"value": "stored"}}}));
    assert_eq!(
        *visits.lock().unwrap(),
        vec![json!("valid@example.com")],
        "an attribute field must invoke its validator exactly once with its arguments"
    );
}

#[tokio::test]
async fn attribute_values_and_error_paths_match_with_and_without_middleware() {
    let schema = r#"
        type Query { users: [User]! @all }
        type User { id: ID! name: String! @rename(attribute: "meta.name") role: Role }
        enum Role { ADMIN @enum(value: "admin") }
    "#;
    let users = Memory::with(
        "users",
        json!([
            {"id": 1, "meta": {"name": "nested"}, "meta.name": "literal", "role": "admin"},
            {"id": 2, "role": "unknown"}
        ]),
    );

    for middleware in [false, true] {
        let mut lighthouse = Lighthouse::new().schema_sdl(schema);
        if middleware {
            lighthouse = lighthouse.field_middleware(|info, next| Box::pin(async move { next.run(info).await }));
        }
        let graphql = GraphQL::build(lighthouse).unwrap();
        let response = run(&graphql, users.clone(), "{ people: users { id access: role } }").await;
        assert_eq!(
            response["data"],
            json!({"people": [{"id": "1", "access": "ADMIN"}, {"id": "2", "access": null}]})
        );
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
        assert_eq!(response["errors"][0]["path"], json!(["people", 1, "access"]));

        let response = run(&graphql, users.clone(), "{ people: users { label: name } }").await;
        assert_eq!(response["data"], json!({"people": [{"label": "nested"}, null]}));
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
        assert_eq!(response["errors"][0]["path"], json!(["people", 1, "label"]));
    }
}

#[tokio::test]
async fn inject_preserves_builtin_roots_and_overwrites_missing_context_with_null() {
    use laravel_lighthouse::AuthUser;

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type Query {
                    userValue(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "user.id", name: "value")
                    userNested(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "user.client.id", name: "value")
                    requestValue(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "request.ip", name: "value")
                    clientValue(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "client.id", name: "value")
                    nullValue(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "user.nullable", name: "value")
                    missingValue(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "user.absent", name: "value")
                    scalarValue(value: String): String
                        @field(resolver: "EchoInjected") @inject(context: "user.scalar.id", name: "value")
                    orderedValue(value: String): String @field(resolver: "EchoInjected")
                        @inject(context: "user.id", name: "value")
                        @inject(context: "request.ip", name: "value")
                }
                "#,
            )
            .resolver("EchoInjected", |info| async move {
                Ok(info
                    .args
                    .get("value")
                    .expect("injection must insert the destination key")
                    .clone())
            }),
    )
    .unwrap();
    let source: Arc<dyn DataSource> = source();
    let attributes = json!({
        "id": "server-user",
        "client": { "id": "nested-user-client" },
        "nullable": null,
        "scalar": "not-an-object"
    })
    .as_object()
    .unwrap()
    .clone();
    let query = r#"{
        userValue(value: "caller-user")
        userNested(value: "caller-nested")
        requestValue(value: "caller-ip")
        clientValue(value: "caller-client")
        nullValue(value: "caller-null")
        missingValue(value: "caller-missing")
        scalarValue(value: "caller-scalar")
        orderedValue(value: "caller-order")
    }"#;

    let trusted = graphql
        .execute_json(
            query,
            Context::new(Arc::clone(&source))
                .with_user(Some(AuthUser::new(attributes, ())))
                .with_ip("192.0.2.8"),
        )
        .await;
    assert_eq!(
        trusted,
        json!({ "data": {
            "userValue": "server-user",
            "userNested": "nested-user-client",
            "requestValue": "192.0.2.8",
            "clientValue": null,
            "nullValue": null,
            "missingValue": null,
            "scalarValue": null,
            "orderedValue": "192.0.2.8"
        } })
    );

    // A new logical request reuses the schema, not the preceding request's context.
    let missing = graphql.execute_json(query, Context::new(source)).await;
    assert_eq!(
        missing,
        json!({ "data": {
            "userValue": null,
            "userNested": null,
            "requestValue": null,
            "clientValue": null,
            "nullValue": null,
            "missingValue": null,
            "scalarValue": null,
            "orderedValue": null
        } })
    );
}

#[tokio::test]
async fn injects_server_projected_context_without_client_override() {
    use laravel_lighthouse::InjectionValues;

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                    value(scope_id: String): String @field(resolver: "Echo")
                        @inject(context: "client.id", name: "scope_id")
                }"#,
            )
            .resolver("Echo", |info| async move { Ok(info.args["scope_id"].clone()) }),
    )
    .unwrap();
    let projection =
        InjectionValues::try_new(json!({ "client": { "id": "server-a" } }).as_object().unwrap().clone()).unwrap();
    let context = Context::new(source()).with_injection_values(projection).unwrap();
    let response = graphql
        .execute_json(r#"{ value(scope_id: "caller-spoof") }"#, context)
        .await;
    assert_eq!(response, json!({ "data": { "value": "server-a" } }));
}

#[tokio::test]
async fn with_source_preserves_request_state_and_uses_the_new_source_for_batches() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use laravel_lighthouse::{AuthUser, InjectionValues};

    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        type Query {
            users(id: Int @eq): [User!]! @all @inject(context: "client.id", name: "id")
        }
        type User { id: ID!, posts: [Post!]! @hasMany }
        type Post { title: String! }
        "#,
    ))
    .unwrap();

    let values = InjectionValues::try_new(Row::from_iter([("client".into(), json!({"id": 2}))])).unwrap();
    let spawned = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&spawned);
    let context = Context::new(Arc::new(Memory::default()))
        .with_user(Some(AuthUser::from_serialize(json!({"id": 7})).unwrap()))
        .with_ip("192.0.2.8")
        .with_uploads(vec![Arc::new(42_u32)])
        .with_injection_values(values)
        .unwrap()
        .with_spawner(Arc::new(move |future| {
            observed.store(true, Ordering::Relaxed);
            tokio::spawn(future);
        }))
        .with_source(source());

    assert_eq!(context.user().unwrap().attributes()["id"], 7);
    assert_eq!(context.ip(), Some("192.0.2.8"));
    assert_eq!(context.upload(0).unwrap().downcast_ref::<u32>(), Some(&42));

    let response = graphql
        .execute_json("{ users(id: 1) { id posts { title } } }", context)
        .await;
    assert_eq!(
        response,
        json!({"data": {"users": [{"id": "2", "posts": [{"title": "Three"}]}]}})
    );
    assert!(spawned.load(Ordering::Relaxed));
}

#[test]
fn injection_values_reject_reserved_and_invalid_roots_without_exposing_contents() {
    use laravel_lighthouse::InjectionValues;

    for root in ["user", "request", "", "client.id", "client*", "*"] {
        for value in [
            Value::Null,
            json!({}),
            json!({ "private_value_marker": "private_payload_marker" }),
        ] {
            let mut values = Row::new();
            values.insert("client".to_owned(), json!({ "id": "valid-other-root" }));
            values.insert(root.to_owned(), value);
            let error = InjectionValues::try_new(values).expect_err("invalid roots must reject the whole projection");
            assert!(matches!(error, laravel_lighthouse::Error::Internal(_)));
            let diagnostic = format!("{error:?} {error}");
            assert!(!diagnostic.contains("private_value_marker"));
            assert!(!diagnostic.contains("private_payload_marker"));
            if !root.is_empty() {
                assert!(
                    !diagnostic.contains(root),
                    "root names must not appear in configuration errors"
                );
            }
        }
    }
}

#[test]
fn injection_values_attach_only_once_even_when_empty_or_cloned() {
    use laravel_lighthouse::InjectionValues;

    for first in [json!({}), json!({ "client": { "id": "private_first_marker" } })] {
        let first = InjectionValues::try_new(first.as_object().unwrap().clone()).unwrap();
        let context = Context::new(source()).with_injection_values(first).unwrap();
        let second = InjectionValues::try_new(
            json!({ "client": { "id": "private_second_marker" } })
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap();
        let error = context
            .clone()
            .with_injection_values(second)
            .expect_err("attachment must not replace or merge");
        assert!(matches!(error, laravel_lighthouse::Error::Internal(_)));
        let diagnostic = format!("{error:?} {error}");
        assert!(!diagnostic.contains("private_first_marker"));
        assert!(!diagnostic.contains("private_second_marker"));
    }
}

#[test]
fn injection_values_debug_excludes_projected_keys_and_values() {
    use laravel_lighthouse::InjectionValues;

    let values = InjectionValues::try_new(
        json!({ "private_root_marker": { "private_leaf_marker": "private_value_marker" } })
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap();
    let cloned = values.clone();
    let context = Context::new(source()).with_injection_values(values.clone()).unwrap();
    for diagnostic in [format!("{values:?}"), format!("{cloned:?}"), format!("{context:?}")] {
        for marker in ["private_root_marker", "private_leaf_marker", "private_value_marker"] {
            assert!(
                !diagnostic.contains(marker),
                "new Debug output must exclude projected contents"
            );
        }
    }
}

#[tokio::test]
async fn injection_values_preserve_object_only_paths_and_nested_destination_overwrite() {
    use laravel_lighthouse::InjectionValues;

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query {
            nested(input: ScopeInput): ScopeOutput @field(resolver: "Nested")
                @inject(context: "client.id", name: "input.scope_id")
            nullValue(value: String): String @field(resolver: "Echo") @inject(context: "client.nil", name: "value")
            missing(value: String): String @field(resolver: "Echo") @inject(context: "client.absent", name: "value")
            scalar(value: String): String @field(resolver: "Echo") @inject(context: "client.scalar.id", name: "value")
            array(value: String): String @field(resolver: "Echo") @inject(context: "client.list.0.id", name: "value")
            wildcard(value: String): String @field(resolver: "Echo") @inject(context: "client.list.*.id", name: "value")
        }
        input ScopeInput { scope_id: String keep: String }
        type ScopeOutput { scope_id: String keep: String }
    "#,
            )
            .resolver("Nested", |info| async move { Ok(info.args["input"].clone()) })
            .resolver("Echo", |info| async move { Ok(info.args["value"].clone()) }),
    )
    .unwrap();
    let values = InjectionValues::try_new(
        json!({ "client": {
        "id": "server-a", "nil": null, "scalar": "not-an-object", "list": [{ "id": "not-an-index-path" }]
    } })
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    let context = Context::new(source()).with_injection_values(values).unwrap();
    let response = graphql
        .execute_json(
            r#"{
        nested(input: {scope_id: "caller-spoof", keep: "preserved"}) { scope_id keep }
        nullValue(value: "spoof") missing(value: "spoof") scalar(value: "spoof")
        array(value: "spoof") wildcard(value: "spoof")
    }"#,
            context,
        )
        .await;
    assert_eq!(
        response,
        json!({ "data": {
        "nested": { "scope_id": "server-a", "keep": "preserved" },
        "nullValue": null, "missing": null, "scalar": null, "array": null, "wildcard": null
    } })
    );
}

#[tokio::test]
async fn injection_values_isolate_overlapping_same_user_contexts_and_subsequent_missing_values() {
    use laravel_lighthouse::{AuthUser, InjectionValues};
    use std::time::Duration;

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let observed = Arc::clone(&barrier);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query { value(scope_id: String): String @field(resolver: "Echo")
            @inject(context: "client.id", name: "scope_id") }
    "#,
            )
            .resolver("Echo", move |info| {
                let barrier = Arc::clone(&observed);
                async move {
                    assert_eq!(info.context.user().unwrap().attributes()["id"], "same-user");
                    let value = info.args["scope_id"].clone();
                    if value.is_string() {
                        barrier.wait().await;
                    }
                    Ok(value)
                }
            }),
    )
    .unwrap();
    let user = || AuthUser::new(json!({ "id": "same-user" }).as_object().unwrap().clone(), ());
    let context = |values: Value| {
        Context::new(source())
            .with_user(Some(user()))
            .with_injection_values(InjectionValues::try_new(values.as_object().unwrap().clone()).unwrap())
            .unwrap()
    };
    let first = context(json!({ "client": { "id": "server-a" } }));
    let retained = first.clone();
    drop(first);
    let second = context(json!({ "client": { "id": "server-b" } }));
    let query = r#"{ value(scope_id: "caller-spoof") }"#;
    let (a, b) = tokio::time::timeout(
        Duration::from_secs(5),
        futures_util::future::join(
            graphql.execute_json(query, retained),
            graphql.execute_json(query, second),
        ),
    )
    .await
    .expect("overlapping requests must rendezvous and complete");
    assert_eq!(a, json!({ "data": { "value": "server-a" } }));
    assert_eq!(b, json!({ "data": { "value": "server-b" } }));
    for fresh in [
        Context::new(source()).with_user(Some(user())),
        context(json!({ "other": {} })),
        context(json!({ "client": {} })),
        context(json!({ "client": { "id": null } })),
        context(json!({ "client": "not-an-object" })),
    ] {
        assert_eq!(
            graphql.execute_json(query, fresh).await,
            json!({ "data": { "value": null } })
        );
    }
}

#[tokio::test]
async fn injection_values_partition_every_cache_entry_even_when_dropped_or_child_only() {
    use laravel_lighthouse::{AuthUser, InjectionValues};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[derive(Default)]
    struct RecordingCache(Mutex<std::collections::HashMap<String, Value>>);

    impl DataSource for RecordingCache {
        fn select(&self, _: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
            Box::pin(async { panic!("this fixture must not read database rows") })
        }
        fn aggregate(
            &self,
            _: QuerySpec,
            _: Aggregate,
            _: String,
            _: Option<String>,
        ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
            Box::pin(async { panic!("this fixture must not aggregate database rows") })
        }
        fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
            Box::pin(async { panic!("this fixture must not mutate database rows") })
        }
        fn cache_get(&self, key: String) -> BoxFuture<'_, laravel_lighthouse::Result<Option<Value>>> {
            let value = self.0.lock().unwrap().get(&key).cloned();
            Box::pin(async move { Ok(value) })
        }
        fn cache_put(
            &self,
            key: String,
            value: Value,
            _: Option<Duration>,
        ) -> BoxFuture<'_, laravel_lighthouse::Result<()>> {
            self.0.lock().unwrap().insert(key, value);
            Box::pin(async { Ok(()) })
        }
    }

    let leaf_calls = Arc::new(AtomicUsize::new(0));
    let renamed_calls = Arc::new(AtomicUsize::new(0));
    let parent_calls = Arc::new(AtomicUsize::new(0));
    let dropped_calls = Arc::new(AtomicUsize::new(0));
    let leaf = Arc::clone(&leaf_calls);
    let renamed = Arc::clone(&renamed_calls);
    let parent = Arc::clone(&parent_calls);
    let dropped = Arc::clone(&dropped_calls);
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        type Query {
            leaf(scope_id: String): String @field(resolver: "Leaf") @cache(private: true)
                @inject(context: "client.id", name: "scope_id")
            renamed(scope_id: String @rename(attribute: "effective_scope")): String
                @field(resolver: "Renamed") @cache(private: true) @inject(context: "client.id", name: "scope_id")
            parent: Parent @field(resolver: "Parent") @cache(private: true)
            dropped(scope_id: String @drop): String @field(resolver: "Dropped") @cache(private: true)
                @inject(context: "client.id", name: "scope_id")
        }
        type Parent {
            source: String
            child(scope_id: String): String @field(resolver: "Child")
                @inject(context: "client.id", name: "scope_id")
        }
    "#,
            )
            .resolver("Leaf", move |info| {
                leaf.fetch_add(1, Ordering::SeqCst);
                async move { Ok(info.args["scope_id"].clone()) }
            })
            .resolver("Renamed", move |info| {
                renamed.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(!info.args.contains_key("scope_id"));
                    Ok(info.args["effective_scope"].clone())
                }
            })
            .resolver("Parent", move |info| {
                parent.fetch_add(1, Ordering::SeqCst);
                async move { Ok(json!({ "source": info.context.user().unwrap().attributes()["selected_scope"] })) }
            })
            .resolver("Dropped", move |info| {
                dropped.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(!info.args.contains_key("scope_id"));
                    Ok(info.context.user().unwrap().attributes()["selected_scope"].clone())
                }
            })
            .resolver("Child", |info| async move { Ok(info.args["scope_id"].clone()) }),
    )
    .unwrap();
    let cache = Arc::new(RecordingCache::default());
    let context = |id: &str| {
        let source: Arc<dyn DataSource> = cache.clone();
        let user = AuthUser::new(
            json!({ "id": "same-user", "selected_scope": id })
                .as_object()
                .unwrap()
                .clone(),
            (),
        );
        Context::new(source)
            .with_user(Some(user))
            .with_injection_values(
                InjectionValues::try_new(json!({ "client": { "id": id } }).as_object().unwrap().clone()).unwrap(),
            )
            .unwrap()
    };
    let query = "{ leaf renamed parent { source child } dropped }";
    assert_eq!(
        graphql.execute_json(query, context("server-a")).await,
        json!({ "data": {
        "leaf": "server-a", "renamed": "server-a",
        "parent": { "source": "server-a", "child": "server-a" }, "dropped": "server-a"
    } })
    );
    for _ in 0..2 {
        // The second pass with the same values must hit every entry the first pass stored.
        assert_eq!(
            graphql.execute_json(query, context("server-b")).await,
            json!({ "data": {
            "leaf": "server-b", "renamed": "server-b",
            "parent": { "source": "server-b", "child": "server-b" }, "dropped": "server-b"
        } })
        );
    }
    assert_eq!(
        leaf_calls.load(Ordering::SeqCst),
        2,
        "retained injected arguments partition leaf cache entries"
    );
    assert_eq!(
        renamed_calls.load(Ordering::SeqCst),
        2,
        "renamed arguments remain in effective cache keys"
    );
    assert_eq!(
        parent_calls.load(Ordering::SeqCst),
        2,
        "child-only injection partitions the parent cache"
    );
    assert_eq!(
        dropped_calls.load(Ordering::SeqCst),
        2,
        "dropped injected arguments partition a private cache"
    );
}

#[tokio::test]
async fn where_key_keeps_each_constraint_on_the_model_key() {
    let graphql = GraphQL::build(Lighthouse::new().model_table("Role", "roles", "name").schema_sdl(
        r#"
        type Query {
            roles(keys: [ID!] @whereKey, other: [ID!] @whereKey, key: ID @whereKey): [Role!]! @all
        }
        type Role { name: ID! }
        "#,
    ))
    .unwrap();
    let source = Memory::with("roles", json!([{"name":"a"}, {"name":"b"}, {"name":"c"}]));
    let response = run(
        &graphql,
        source,
        r#"query ($missing: [ID!], $empty: [ID!] = [], $nothing: [ID!] = null) {
            omitted: roles { name }
            empty: roles(keys: []) { name }
            explicitNull: roles(key: null) { name }
            overlap: roles(keys: ["a", "b"], other: ["b", "c"]) { name }
            disjoint: roles(keys: ["a"], key: "b") { name }
            missing: roles(keys: ["a"], other: $missing) { name }
            defaulted: roles(keys: ["a"], other: $empty) { name }
            nullDefault: roles(keys: ["a"], other: $nothing) { name }
        }"#,
    )
    .await;

    assert_eq!(
        response,
        json!({"data": {
            "omitted": [{"name":"a"}, {"name":"b"}, {"name":"c"}],
            "empty": [], "explicitNull": [], "overlap": [{"name":"b"}],
            "disjoint": [], "missing": [{"name":"a"}], "defaulted": [], "nullDefault": []
        }})
    );
}

#[tokio::test]
async fn where_key_uses_defaults_from_the_selected_operation() {
    use laravel_lighthouse::{Request, Variables};

    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        input Filter { ids: [ID!] = [2] @whereKey }
        type Query {
            rows(ids: [ID!] = [2] @whereKey): [Post!]! @all
            nested(input: Filter): [Post!]! @all
        }
        type Post { id: ID! }
        "#,
    ))
    .unwrap();

    let doc = r#"
        query First($k: [ID!] = [1]) { ...Rows }
        query Second($k: [ID!]) { ...Rows }
        query Third($k: [ID!] = null) { ...Rows }
        fragment Rows on Query {
            aliased: rows(ids: $k) { id }
            inside: nested(input: {ids: $k}) { id }
            omitted: rows { id }
            sibling: rows(ids: [3]) { id }
        }
    "#;
    let runs = [
        ("First", json!({}), json!([{"id":"1"}])),
        ("Second", json!({}), json!([{"id":"2"}])),
        ("Third", json!({}), json!([])),
        ("Second", json!({"k":null}), json!([])),
        ("First", json!({"k":null}), json!([])),
        ("Second", json!({"k":["3"]}), json!([{"id":"3"}])),
    ];

    let check = |(name, vars, expected): (&'static str, Value, Value)| {
        let graphql = &graphql;
        async move {
            let req = Request::new(doc)
                .operation_name(name)
                .variables(Variables::from_json(vars));
            let result = graphql.execute_json(req, Context::new(source())).await;
            assert_eq!(
                result,
                json!({"data": {
                    "aliased": expected, "inside": expected,
                    "omitted": [{"id":"2"}], "sibling": [{"id":"3"}]
                }}),
                "{name}"
            );
        }
    };
    futures_util::future::join_all(runs.into_iter().map(check)).await;
}

#[tokio::test]
async fn where_key_filters_nested_inputs_and_each_list_item() {
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(
        r#"
        input Filter { ids: [ID!] = [] @whereKey, other: [ID!] @whereKey }
        input Wrapper { filter: Filter = {ids: [3]}, next: Wrapper }
        type Query {
            posts(filter: Filter @spread): [Post!]! @all
            post(filters: [[Wrapper!]!]!): Post @find
        }
        type Post { id: ID! }
        "#,
    ))
    .unwrap();
    let response = run(
        &graphql,
        source(),
        r#"query ($missing: [ID!]) {
            omitted: posts { id }
            defaulted: posts(filter: {}) { id }
            singleton: posts(filter: {ids: "2"}) { id }
            nested: post(filters: [[{}]]) { id }
            selected: post(filters: [[{filter: {ids: [1, 2], other: $missing}}], [{filter: {ids: [2, 3]}}]]) { id }
            empty: post(filters: [[{next: {filter: {ids: []}}}]]) { id }
        }"#,
    )
    .await;

    assert_eq!(
        response,
        json!({"data": {
            "omitted": [{"id":"1"}, {"id":"2"}, {"id":"3"}],
            "defaulted": [], "singleton": [{"id":"2"}],
            "nested": {"id":"3"}, "selected": {"id":"2"}, "empty": null
        }})
    );
}

#[tokio::test]
async fn supplied_spread_inputs_apply_defaults_on_custom_queries_only() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                input Filter { status: String = "published" }
                type Query { report(status: String, filter: Filter @spread): String @field(resolver: "Status") }
                type Mutation { save(filter: Filter @spread): String @field(resolver: "Status") }
                "#,
            )
            .resolver("Status", |info| async move {
                Ok(info.args.get("status").cloned().unwrap_or(Value::Null))
            }),
    )
    .unwrap();
    let query = r#"query ($status: String) {
        empty: report(filter: {})
        omitted: report(filter: {status: $status})
        explicit: report(filter: {status: null})
        absent: report
        direct: report(status: "draft", filter: {})
        missingDirect: report(status: $status, filter: {})
        nullDirect: report(status: null, filter: {})
    }"#;
    assert_eq!(
        run(&graphql, source(), query).await,
        json!({"data": {
            "empty":"published", "omitted":"published", "explicit":null, "absent":null,
            "direct":"draft", "missingDirect":"published", "nullDirect":null
        }})
    );
    assert_eq!(
        run(&graphql, source(), "mutation { save(filter: {}) }").await,
        json!({"data": {"save":null}})
    );
}

#[tokio::test]
async fn spread_defaults_preserve_direct_and_nested_injections() {
    use laravel_lighthouse::InjectionValues;

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                input Filter { id: ID = 1 @eq }
                input Options { id: ID }
                input Renamed { selected: ID = 1 @rename(attribute: "id") }
                input Outer { wrapper: Wrapper }
                input Wrapper { id: ID, child: Filter @spread }
                type Query {
                    direct(id: ID @eq, filter: Filter @spread): [Post!]! @all @inject(context: "client.id", name: "id")
                    dropped(id: ID @eq @drop, filter: Filter @spread): [Post!]!
                        @all @inject(context: "client.id", name: "id")
                    hidden(f: Filter @spread @drop, filter: Filter @spread): [Post!]!
                        @all @inject(context: "client.id", name: "f.id")
                    nested(id: ID @eq(key: "user_id"), filter: Filter @spread): [Post!]!
                        @all @inject(context: "client.id", name: "filter.id")
                    sibling(options: Options @spread, filter: Filter @spread): ID @field(resolver: "Selected")
                        @inject(context: "client.id", name: "options.id")
                    object(options: Options @spread, filter: Filter @spread): ID @field(resolver: "Selected")
                        @inject(context: "client", name: "options")
                    renamed(id: ID, filter: Renamed @spread): ID @field(resolver: "Selected")
                        @inject(context: "client.id", name: "id")
                    wrapped(input: Outer @spread): ID @field(resolver: "Wrapped")
                    injected(input: Outer @spread): ID @field(resolver: "Wrapped")
                        @inject(context: "client.id", name: "input.wrapper.id")
                }
                type Post { id: ID! }
                "#,
            )
            .resolver("Selected", |info| async move { Ok(info.args["id"].clone()) })
            .resolver("Wrapped", |info| async move { Ok(info.args["wrapper"]["id"].clone()) }),
    )
    .unwrap();
    let values = InjectionValues::try_new(Row::from_iter([("client".into(), json!({"id": 2}))])).unwrap();
    let context = Context::new(source()).with_injection_values(values).unwrap();
    let query = "{
        direct(filter: {}) { id }
        dropped(filter: {}) { id }
        hidden(filter: {}) { id }
        nested(id: 1, filter: {}) { id }
        sibling(options: {}, filter: {})
        object(filter: {})
        renamed(filter: {})
        wrapped(input: {wrapper: {id: 2, child: {}}})
        injected(input: {wrapper: {child: {}}})
    }";
    assert_eq!(
        graphql.execute_json(query, context).await,
        json!({"data": {
            "direct":[{"id":"2"}], "dropped":[{"id":"2"}], "hidden":[{"id":"2"}],
            "nested":[{"id":"2"}], "sibling":"2", "object":"2", "renamed":"2",
            "wrapped":"2", "injected":"2"
        }})
    );
}

#[tokio::test]
async fn nested_where_key_does_not_enable_scope_removal() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .global_scope("Post", "visible", |query| {
                query.where_eq("user_id", json!(1));
            })
            .scope("Post", "others", |query, _| {
                query.where_eq("user_id", json!(2));
            })
            .schema_sdl(
                r#"
                input Settings { all: Boolean @withoutGlobalScopes(names: ["visible"]) }
                input Filter { ids: [ID!] @whereKey, settings: Settings = {all: true} @spread }
                input Comparison {
                    id: ID @eq
                    settings: Settings = {all: true} @spread
                    others: Boolean = true @scope @withoutGlobalScopes(names: ["visible"])
                }
                type Query {
                    nested(filter: Filter): [Post!]! @all
                    spread(filter: Filter @spread): [Post!]! @all
                    posts(filter: Comparison = {id: 2} @spread): [Post!]! @all
                }
                type Post { id: ID! }
                "#,
            ),
    )
    .unwrap();
    let response = run(
        &graphql,
        source(),
        "{
            nested(filter: {ids: [2, 3], settings: {all: true}}) { id }
            defaulted: spread(filter: {ids: [2, 3]}) { id }
            spread(filter: {ids: [2, 3], settings: {all: true}}) { id }
        }",
    )
    .await;

    assert_eq!(
        response,
        json!({"data": {"nested": [{"id":"2"}], "defaulted": [{"id":"2"}], "spread": [{"id":"2"}, {"id":"3"}]}})
    );

    let response = run(
        &graphql,
        source(),
        "query ($id: ID, $settings: Settings, $filter: Comparison, $others: Boolean) {
            omitted: posts(filter: {id: $id, settings: $settings, others: $others}) { id }
            requested: posts(filter: {others: true}) { id }
            defaulted: posts(filter: $filter) { id }
        }",
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {"omitted": [{"id":"1"}, {"id":"2"}], "requested": [{"id":"3"}], "defaulted": [{"id":"2"}]}})
    );
}

#[test]
fn where_key_rejects_authorizing_deletes_and_restores_after_the_write() {
    for resolver in ["delete", "forceDelete", "restore"] {
        for gate in [
            r#"@canResolved(ability: "write")"#,
            r#"@can(ability: "write", resolved: true)"#,
        ] {
            let schema = format!(
                "type Query {{ post: Post }} type Post {{ id: ID! }}
                 type Mutation {{ change(id: ID @whereKey): Post @{resolver} {gate} }}"
            );
            let result = GraphQL::build(
                Lighthouse::new()
                    .gate("write", |_| async { Ok(false) })
                    .schema_sdl(schema),
            );
            assert!(matches!(result, Err(error) if error.to_string().contains("Use @canFind or @canQuery")));
        }
    }
}

#[tokio::test]
async fn executes_directives_over_a_custom_data_source() {
    let graphql = GraphQL::build(lighthouse()).unwrap();
    let source = source();

    let response = run(
        &graphql,
        Arc::clone(&source),
        "{ users { name role posts { title } postCount } countUsers greeting }",
    )
    .await;
    assert_eq!(
        response,
        json!({ "data": {
            "users": [
                { "name": "Abigail", "role": "MEMBER", "posts": [{ "title": "Three" }], "postCount": 1 },
                { "name": "Taylor", "role": "ADMIN", "posts": [{ "title": "One" }, { "title": "Two" }], "postCount": 2 }
            ],
            "countUsers": 2,
            "greeting": "Hello, world!"
        } })
    );

    let response = run(&graphql, Arc::clone(&source), "{ users(role: ADMIN) { id } }").await;
    assert_eq!(response, json!({ "data": { "users": [{ "id": "1" }] } }));

    let response = run(
        &graphql,
        Arc::clone(&source),
        "{ pagedUsers(page: 2) { paginatorInfo { total lastPage } data { id } } }",
    )
    .await;
    assert_eq!(
        response["data"]["pagedUsers"],
        json!({ "paginatorInfo": { "total": 2, "lastPage": 2 }, "data": [{ "id": "2" }] })
    );

    let response = run(
        &graphql,
        Arc::clone(&source),
        r#"mutation { createUser(name: "Jess", role: MEMBER) { id role } }"#,
    )
    .await;
    assert_eq!(
        response,
        json!({ "data": { "createUser": { "id": "3", "role": "MEMBER" } } })
    );
    assert_eq!(source.tables.lock().unwrap()["users"][2]["role"], "member");
}

fn value_twice(query: &mut QuerySpec, conditions: &Value) {
    let column = conditions["column"].as_str().unwrap();
    let value = conditions["value"].as_str().unwrap();
    query.where_eq(column, format!("{value}{value}"));
}

fn where_conditions_source() -> Arc<Memory> {
    Memory::with(
        "users",
        json!([{ "id": 1, "name": "foo" }, { "id": 2, "name": "foofoo" }]),
    )
}

fn where_conditions_with_handler(handler: &str) -> Lighthouse {
    Lighthouse::new()
        .schema_sdl(format!(
            r#"
            type User {{ id: ID! }}
            type Query {{
                users(where: _ @whereConditions(columns: ["name"], handler: {handler})): [User!]! @all
            }}
            "#,
        ))
        .builder_method("ValueTwice", value_twice)
}

// Port of nuwave/lighthouse v6.77.1, 66fcd2d85abd64891ffed227ab884c2ce174ed7f:
// tests/Integration/WhereConditions/WhereConditionsDirectiveTest.php::testHandler.
#[tokio::test]
async fn where_conditions_handler_doubles_the_prepared_value() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type User { id: ID! }
                type Query {
                    users(where: _ @whereConditions(columns: ["name"], handler: "ValueTwice")): [User!]! @all
                }
                "#,
            )
            .builder_method("ValueTwice", |query, conditions| {
                let column = conditions["column"].as_str().expect("the column should be prepared");
                let value = conditions["value"].as_str().expect("the value should be a string");
                query.where_eq(column, format!("{value}{value}"));
            }),
    )
    .unwrap();
    let source = Memory::with(
        "users",
        json!([{ "id": 1, "name": "foo" }, { "id": 2, "name": "foofoo" }]),
    );

    let response = run(
        &graphql,
        source,
        r#"{ users(where: { column: NAME, value: "foo" }) { id } }"#,
    )
    .await;

    assert_eq!(response, json!({ "data": { "users": [{ "id": "2" }] } }));
}

#[test]
fn where_conditions_rejects_unknown_handler_at_schema_build() {
    let result = GraphQL::build(where_conditions_with_handler("\"valuetwice\""));

    match result {
        Err(SchemaError::Definition(message)) => {
            assert_eq!(
                message,
                "[Query.users](where:): no builder method [valuetwice] is registered for @whereConditions(handler:)."
            );
        }
        other => panic!("expected an unknown-handler definition error, got {other:?}"),
    }
}

#[test]
fn where_has_conditions_rejects_a_handler_at_schema_build() {
    let result = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type User { id: ID! posts: [Post!]! @hasMany }
                type Post { id: ID! title: String }
                type Query {
                    users(where: _ @whereHasConditions(relation: "posts", columns: ["title"], handler: "ValueTwice")): [User!]! @all
                }
                "#,
            )
            .builder_method("ValueTwice", |_, _| {}),
    );

    match result {
        Err(SchemaError::Definition(message)) => assert_eq!(
            message,
            "[Query.users](where:): @whereHasConditions(handler:) is not supported; remove it or use @whereConditions(handler:)."
        ),
        other => panic!("expected a whereHasConditions handler definition error, got {other:?}"),
    }
}

#[test]
fn field_null_filters_require_a_non_null_boolean_value() {
    for directive in ["whereNull", "whereNotNull"] {
        for value in ["", "(value: null)", "(value: \"true\")"] {
            let schema = Lighthouse::new().schema_sdl(format!(
                "type Query {{ posts: [Post!]! @all @{directive}{value} }} type Post {{ id: ID! }}"
            ));
            let error = GraphQL::build(schema).unwrap_err().to_string();
            assert!(error.contains(directive) && error.contains("value"), "{error}");
        }
    }

    for location in [
        "type Query { posts(flag: Boolean @whereNull(value: true)): [Post!]! @all }",
        "input Filter { missing: Boolean @whereNotNull(value: false) } type Query { posts(filter: Filter): [Post!]! @all }",
    ] {
        let schema = Lighthouse::new().schema_sdl(format!("{location} type Post {{ id: ID! }}"));
        let error = GraphQL::build(schema).unwrap_err().to_string();
        assert!(error.contains("value"), "{error}");
    }
}

#[test]
fn field_null_filters_reject_invalid_keys() {
    for key in ["body", "\"\"", "\"   \"", "null", "true"] {
        let schema = Lighthouse::new().schema_sdl(format!(
            "type Query {{ posts: [Post!]! @all @whereNull(key: {key}, value: true) }} type Post {{ id: ID! }}"
        ));
        let error = GraphQL::build(schema).unwrap_err().to_string();
        assert!(error.contains("whereNull") && error.contains("key"), "{error}");
    }
}

#[test]
fn where_conditions_treat_the_explicit_php_default_handler_as_built_in() {
    for directive in [
        r#"@whereConditions(columns: ["title"], handler: "\\Nuwave\\Lighthouse\\WhereConditions\\WhereConditionsHandler")"#,
        r#"@whereHasConditions(relation: "posts", columns: ["title"], handler: "Nuwave\\Lighthouse\\WhereConditions\\WhereConditionsHandler")"#,
    ] {
        let sdl = format!(
            r#"
            type User {{ id: ID! posts: [Post!]! @hasMany }}
            type Post {{ id: ID! title: String }}
            type Query {{ users(where: _ {directive}): [User!]! @all }}
            "#
        );
        let result = GraphQL::build(Lighthouse::new().schema_sdl(sdl));
        assert!(result.is_ok(), "{directive}: {:?}", result.err());
    }
}

#[test]
fn where_conditions_rejects_malformed_explicit_handlers() {
    let mut accepted = Vec::new();
    for handler in [
        "null",
        "true",
        "7",
        "[\"ValueTwice\"]",
        "{ name: \"ValueTwice\" }",
        "ValueTwice",
        "\"\"",
    ] {
        let result = GraphQL::build(where_conditions_with_handler(handler));
        match result {
            Err(SchemaError::Definition(message)) => {
                assert_eq!(
                    message, "[Query.users](where:): @whereConditions(handler:) must be a non-empty string.",
                    "handler {handler}; previously accepted malformed handlers: {accepted:?}"
                );
            }
            Ok(_) => accepted.push(handler),
            Err(other) => panic!("expected a handler definition error for {handler}, got {other:?}"),
        }
    }
    assert!(accepted.is_empty(), "malformed handlers accepted: {accepted:?}");
}

#[tokio::test]
async fn where_conditions_preserves_omitted_null_and_default_values() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                type User { id: ID! }
                type Query {
                    users(where: _ @whereConditions(columns: ["name"])): [User!]! @all
                    handled(where: _ @whereConditions(columns: ["name"], handler: "ValueTwice")): [User!]! @all
                    defaulted(where: _ = { column: NAME, value: "foo" }
                        @whereConditions(columns: ["name"], handler: "ValueTwice")): [User!]! @all
                }
                "#,
            )
            .builder_method("ValueTwice", value_twice),
    )
    .unwrap();
    let source = where_conditions_source();
    let response = run(
        &graphql,
        source,
        r#"{
            omitted: handled { id }
            explicitNull: handled(where: null) { id }
            defaulted { id }
            overrideDefault: defaulted(where: null) { id }
            builtin: users(where: { column: NAME, value: "foo" }) { id }
        }"#,
    )
    .await;
    assert_eq!(
        response,
        json!({ "data": {
            "omitted": [{ "id": "1" }, { "id": "2" }],
            "explicitNull": [{ "id": "1" }, { "id": "2" }],
            "defaulted": [{ "id": "2" }],
            "overrideDefault": [{ "id": "1" }, { "id": "2" }],
            "builtin": [{ "id": "1" }]
        } })
    );
}

#[tokio::test]
async fn where_conditions_validates_handlers_after_ast_changes() {
    for (source_handler, final_handler, expected_error) in [
        (
            "\"ValueTwice\"",
            laravel_lighthouse::schema::Value::from("Missing"),
            Some("no builder method [Missing]"),
        ),
        (
            "\"ValueTwice\"",
            laravel_lighthouse::schema::Value::Null,
            Some("must be a non-empty string"),
        ),
        ("null", laravel_lighthouse::schema::Value::from("ValueTwice"), None),
    ] {
        let result = GraphQL::build(
            where_conditions_with_handler(source_handler).manipulate_ast(move |event| {
                let query = event.document.types.get_mut("Query").unwrap();
                let users = query
                    .fields_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|field| field.name == "users")
                    .unwrap();
                let directive = users.args[0]
                    .directives
                    .iter_mut()
                    .find(|directive| directive.name == "whereConditions")
                    .unwrap();
                directive.args.insert("handler".into(), final_handler.clone());
                Ok(())
            }),
        );
        match (result, expected_error) {
            (Err(SchemaError::Definition(message)), Some(expected)) => assert!(message.contains(expected), "{message}"),
            (Ok(graphql), None) => {
                let source = where_conditions_source();
                let response = run(
                    &graphql,
                    source,
                    r#"{ users(where: { column: NAME, value: "foo" }) { id } }"#,
                )
                .await;
                assert_eq!(response, json!({ "data": { "users": [{ "id": "2" }] } }));
            }
            (result, expected) => panic!("expected {expected:?}, got {result:?}"),
        }
    }
}

#[test]
fn with_rejects_bare_enum_scopes_at_schema_build() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query { user: User @first }
            type User {
                posts: [Post!]! @hasMany
                loaded: [Post!]! @with(relation: "posts", scopes: visible) @method(name: "loaded")
            }
            type Post { id: ID! }"#,
        )
        .scope("Post", "visible", |_, _| {})
        .method("User", "loaded", |_, _| Ok(Value::Null));

    match GraphQL::build(lighthouse) {
        Err(SchemaError::Definition(message)) => {
            assert!(message.contains("[User.loaded]"), "{message}");
            assert!(message.contains("@with") && message.contains("scopes"), "{message}");
        }
        other => panic!("bare enum scopes must fail schema definition, got {other:?}"),
    }
}

#[test]
fn with_count_rejects_bare_enum_scopes_at_schema_build() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query { user: User @first }
            type User {
                posts: [Post!]! @hasMany
                loaded: Int! @withCount(relation: "posts", scopes: visible) @method(name: "loaded")
            }
            type Post { id: ID! }"#,
        )
        .scope("Post", "visible", |_, _| {})
        .method("User", "loaded", |_, _| Ok(Value::Null));

    match GraphQL::build(lighthouse) {
        Err(SchemaError::Definition(message)) => {
            assert!(message.contains("[User.loaded]"), "{message}");
            assert!(
                message.contains("@withCount") && message.contains("scopes"),
                "{message}"
            );
        }
        other => panic!("bare enum scopes must fail schema definition, got {other:?}"),
    }
}

#[test]
fn eager_scopes_reject_unknown_names_in_bare_and_list_forms() {
    for directive in ["with", "withCount"] {
        for literal in ["nope", r#""nope""#, "[nope]", r#"["nope"]"#] {
            let lighthouse = Lighthouse::new()
                .schema_sdl(format!(
                    r#"type Query {{ user: User @first }}
                    type User {{
                        posts: [Post!]! @hasMany
                        loaded: Int @{directive}(relation: "posts", scopes: {literal}) @method(name: "loaded")
                    }}
                    type Post {{ id: ID! }}"#,
                ))
                .method("User", "loaded", |_, _| Ok(Value::Null));
            match GraphQL::build(lighthouse) {
                Err(SchemaError::Definition(message)) => {
                    assert!(message.contains("[User.loaded]"), "{message}");
                    if literal == "nope" {
                        assert!(
                            message.contains(&format!("@{directive}")) && message.contains("scopes"),
                            "{message}"
                        );
                    } else {
                        assert!(
                            message.contains("no scope [nope]") && message.contains("[Post]"),
                            "{message}"
                        );
                    }
                }
                other => panic!("unknown eager scopes must fail schema definition, got {other:?}"),
            }
        }
    }
}

#[test]
fn with_rejects_mixed_scope_literals_at_schema_build() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query { user: User @first }
            type User {
                posts: [Post!]! @hasMany
                loaded: [Post!]! @with(relation: "posts", scopes: ["visible", 123]) @method(name: "loaded")
            }
            type Post { id: ID! }"#,
        )
        .scope("Post", "visible", |_, _| {})
        .method("User", "loaded", |_, _| Ok(Value::Null));

    match GraphQL::build(lighthouse) {
        Err(SchemaError::Definition(message)) => {
            assert!(message.contains("[User.loaded]"), "{message}");
            assert!(message.contains("@with") && message.contains("scopes"), "{message}");
        }
        other => panic!("mixed scope literals must fail schema definition, got {other:?}"),
    }
}

#[test]
fn with_count_rejects_mixed_scope_literals_at_schema_build() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query { user: User @first }
            type User {
                posts: [Post!]! @hasMany
                loaded: Int! @withCount(relation: "posts", scopes: ["visible", 123]) @method(name: "loaded")
            }
            type Post { id: ID! }"#,
        )
        .scope("Post", "visible", |_, _| {})
        .method("User", "loaded", |_, _| Ok(Value::Null));

    match GraphQL::build(lighthouse) {
        Err(SchemaError::Definition(message)) => {
            assert!(message.contains("[User.loaded]"), "{message}");
            assert!(
                message.contains("@withCount") && message.contains("scopes"),
                "{message}"
            );
        }
        other => panic!("mixed scope literals must fail schema definition, got {other:?}"),
    }
}

#[test]
fn eager_scopes_preserve_nullable_and_legacy_string_forms() {
    for directive in ["with", "withCount"] {
        for argument in [
            "",
            ", scopes: null",
            ", scopes: []",
            r#", scopes: "visible""#,
            r#", scopes: ["visible", visible]"#,
        ] {
            let lighthouse = Lighthouse::new()
                .schema_sdl(format!(
                    r#"type Query {{ user: User @first }}
                    type User {{
                        posts: [Post!]! @hasMany
                        loaded: Int @{directive}(relation: "posts"{argument}) @method(name: "loaded")
                    }}
                    type Post {{ id: ID! }}"#,
                ))
                .scope("Post", "visible", |_, _| {})
                .method("User", "loaded", |_, _| Ok(Value::Null));
            assert!(GraphQL::build(lighthouse).is_ok(), "@{directive}{argument}");
        }
    }
}

#[test]
fn eager_scopes_reject_registration_on_the_method_return_type() {
    for (directive, result, wrong_model) in [("with", "[ID!]!", "ID"), ("withCount", "Int!", "Int")] {
        let lighthouse = Lighthouse::new()
            .schema_sdl(format!(
                r#"type Query {{ user: User @first }}
                type User {{
                    posts: [Post!]! @hasMany
                    loaded: {result} @{directive}(relation: "posts", scopes: ["onlyPost"]) @method(name: "loaded")
                }}
                type Post {{ id: ID! }}"#,
            ))
            .scope(wrong_model, "onlyPost", |_, _| {})
            .method("User", "loaded", |_, _| Ok(Value::Null));
        let error = GraphQL::build(lighthouse)
            .expect_err("eager scopes belong to the related model")
            .to_string();
        assert!(
            error.contains("no scope [onlyPost] is registered for the model [Post]"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn eager_missing_keys_skip_reads_and_source_errors_stop_methods() {
    use laravel_lighthouse::{Error, Result};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct FailedReads(AtomicUsize);
    impl DataSource for FailedReads {
        fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(Error::internal("eager source failed")) })
        }
        fn aggregate(
            &self,
            _: QuerySpec,
            _: Aggregate,
            _: String,
            _: Option<String>,
        ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
            Box::pin(async { Err(Error::internal("unexpected aggregate")) })
        }
        fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
            Box::pin(async { Err(Error::internal("unexpected mutation")) })
        }
    }

    for debug in [false, true] {
        let methods = Arc::new(AtomicUsize::new(0));
        let scopes = Arc::new(AtomicUsize::new(0));
        let calls = Arc::clone(&methods);
        let scope_calls = Arc::clone(&scopes);
        let source = Arc::new(FailedReads::default());
        let mut lighthouse = Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                    absent: User @field(resolver: "Absent")
                    missing: User @field(resolver: "Missing")
                    nullKey: User @field(resolver: "NullKey")
                    present: User @field(resolver: "Present")
                }
                type User {
                    posts: [Post!]! @hasMany
                    summary: Summary @with(relation: "posts", scopes: ["visible"])
                        @withCount(relation: "posts", scopes: ["visible"]) @method(name: "summary")
                    native: Summary @with(relation: "posts") @withCount(relation: "posts") @method(name: "summary")
                }
                type Summary { rows: [Post!]! total: Int! }
                type Post { id: ID! }"#,
            )
            .resolver("Absent", |_| async { Ok(Value::Null) })
            .resolver("Missing", |_| async { Ok(json!({})) })
            .resolver("NullKey", |_| async { Ok(json!({"id": null})) })
            .resolver("Present", |_| async { Ok(json!({"id": 1})) })
            .scope("Post", "visible", move |_, value| {
                assert_eq!(value, &Value::Null);
                scope_calls.fetch_add(1, Ordering::SeqCst);
            })
            .method("User", "summary", move |row, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"rows": row["posts"], "total": row["posts_count"]}))
            });
        lighthouse.settings_mut().debug = debug;
        let graphql = GraphQL::build(lighthouse).unwrap();
        let response = graphql.execute_json("{ absent { summary { rows { id } total } } missing { summary { rows { id } total } } nullKey { summary { rows { id } total } } }", Context::new(source.clone())).await;
        assert_eq!(
            response,
            json!({"data": {"absent": null, "missing": {"summary": {"rows": [], "total": 0}}, "nullKey": {"summary": {"rows": [], "total": 0}}}})
        );
        assert_eq!(source.0.load(Ordering::SeqCst), 0);
        assert_eq!(methods.load(Ordering::SeqCst), 2);
        assert_eq!(
            scopes.load(Ordering::SeqCst),
            4,
            "missing keys preserve scope callback timing"
        );

        let response = graphql
            .execute_json(
                "{ broken: present { summary { rows { id } total } } }",
                Context::new(source.clone()),
            )
            .await;
        let native = graphql
            .execute_json(
                "{ broken: present { summary: native { rows { id } total } } }",
                Context::new(source.clone()),
            )
            .await;
        assert_eq!(response["data"], json!({"broken": {"summary": null}}));
        assert_eq!(response["data"], native["data"]);
        let errors = |response: &Value| {
            response["errors"].as_array().unwrap().iter().map(|error| {
            json!({"message": error["message"], "path": error["path"], "extensions": error["extensions"]})
        }).collect::<Vec<_>>()
        };
        assert_eq!(
            errors(&response),
            errors(&native),
            "scopes must preserve native error completion"
        );
        assert_eq!(response["errors"][0]["message"], "Internal server error");
        assert_eq!(response["errors"][0]["path"], json!(["broken", "summary"]));
        if debug {
            assert_eq!(
                response["errors"][0]["extensions"]["debugMessage"],
                "eager source failed"
            );
        } else {
            assert!(response["errors"][0].get("extensions").is_none());
        }
        assert_eq!(
            source.0.load(Ordering::SeqCst),
            2,
            "one read per field, without fallback"
        );
        assert_eq!(scopes.load(Ordering::SeqCst), 5);
        assert_eq!(
            methods.load(Ordering::SeqCst),
            2,
            "failed reads must stop before the method"
        );
    }
}

#[test]
fn eager_missing_relation_and_unknown_related_scope_are_rejected() {
    for directive in ["with", "withCount"] {
        for (arguments, expected) in [
            (String::new(), "requires the argument `relation`"),
            (
                r#"(relation: "missing")"#.to_owned(),
                "needs a relation field [missing]",
            ),
            (
                r#"(relation: "posts", scopes: ["missing"])"#.to_owned(),
                "no scope [missing] is registered for the model [Post]",
            ),
        ] {
            let lighthouse = Lighthouse::new()
                .schema_sdl(format!("type Query {{ user: User @first }} type User {{ posts: [Post!]! @hasMany loaded: Int @{directive}{arguments} @method(name: \"loaded\") }} type Post {{ id: ID! }}"))
                .method("User", "loaded", |_, _| Ok(json!(0)));
            let error = GraphQL::build(lighthouse)
                .expect_err("invalid eager configuration must fail at build time")
                .to_string();
            assert!(error.contains(expected), "{error}");
        }
    }
}

#[test]
fn prints_the_client_schema_with_generated_types() {
    let sdl = GraphQL::build(lighthouse()).unwrap().sdl();

    assert!(sdl.contains("type UserPaginator"), "{sdl}");
    assert!(sdl.contains("paginatorInfo: PaginatorInfo!"), "{sdl}");
    assert!(sdl.contains("pagedUsers(\n"), "{sdl}");
    assert!(sdl.contains("first: Int! = 1"), "{sdl}");
    assert!(!sdl.contains("@all"), "{sdl}");
}

fn build_error(sdl: &str) -> String {
    match GraphQL::build(Lighthouse::new().schema_sdl(sdl)) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("the schema should be rejected: {sdl}"),
    }
}

#[test]
fn rejects_invalid_pagination_types() {
    for directive in [
        "paginate",
        "hasMany",
        "belongsToMany",
        "hasManyThrough",
        "morphMany",
        "morphToMany",
        "morphedByMany",
    ] {
        let through = if directive == "hasManyThrough" {
            r#", through: "User""#
        } else {
            ""
        };
        for value in ["BOGUS", "123", "true", "[PAGINATOR]", "{kind: PAGINATOR}"] {
            let error = build_error(&format!(
                "type Query {{ a: A }} type A {{ b: [A!]! @{directive}(type: {value}{through}) }}"
            ));
            assert!(
                error.contains(&format!(
                    "The pagination type [{value}] of @{directive} is not one of PAGINATOR, SIMPLE or CONNECTION."
                )),
                "{error}"
            );
        }
    }
}

#[test]
fn rejects_invalid_pagination_types_on_hidden_fields() {
    let error =
        build_error(r#"type Query { id: ID! hidden: [ID!]! @hide(env: ["production"]) @paginate(type: true) }"#);
    assert!(error.contains("pagination type [true] of @paginate"), "{error}");
}

#[test]
fn null_pagination_type_keeps_the_directive_default() {
    let schema = GraphQL::build(Lighthouse::new().schema_sdl(
        "type Query { users: [User!]! @paginate(type: null) }
         type User { friends: [User!]! @hasMany(type: null) }",
    ))
    .unwrap()
    .sdl();
    assert!(schema.contains("): UserPaginator!"), "{schema}");
    assert!(schema.contains("friends: [User!]!"), "{schema}");
}

#[test]
fn rejects_invalid_pagination_types_set_by_ast_hooks() {
    let sdl = r#"type Query { users: [User!]! @paginate(resolver: "Page") } type User { id: ID! }"#;
    let declaration = "directive @paginate(type: String, resolver: String) on FIELD_DEFINITION";
    for schema in [sdl.to_owned(), format!("{declaration} {sdl}")] {
        let lighthouse = Lighthouse::new()
            .schema_sdl(schema)
            .resolver("Page", |_| async { Ok(Value::Null) })
            .manipulate_ast(|event| {
                let fields = event.document.types.get_mut("Query").unwrap().fields_mut().unwrap();
                fields[0].directives[0].args.insert("type".to_owned(), true.into());
                Ok(())
            });
        let error = GraphQL::build(lighthouse).unwrap_err().to_string();
        assert!(error.contains("pagination type"), "{error}");
    }
}

#[test]
fn rejects_invalid_schemas_with_clear_messages() {
    assert!(build_error("type Query { a: String @nope }").contains("No directive found for `nope`"));
    assert!(build_error("type Query { a: String @async }").contains("not supported"));
    assert!(build_error("type Query { a: String @field(resolver: \"Missing\") }").contains("no resolver [Missing]"));
    assert!(build_error("type Query { a: Missing }").contains("[Missing]"));
    assert!(build_error("type Query { a: String @eq }").contains("needs a `key`"));
    assert!(
        build_error("type Query { a(x: Int @rules(apply: [\"what\"])): String }").contains("[what] is not supported")
    );
    assert!(
        build_error("type Query { a: [String] @paginate } type Subscription { b: String }").contains("Subscriptions")
    );
    assert!(build_error("type Mutation { a: String }").contains("Query type"));
    assert!(build_error("type Query { a: String").contains("Syntax error"));
    assert!(matches!(
        GraphQL::build(Lighthouse::new().schema_path("does/not/exist.graphql")),
        Err(SchemaError::Io { .. })
    ));
}

#[test]
fn upsert_identifying_columns_must_form_a_non_empty_list_of_strings() {
    for location in [
        "save: User @upsert(identifyingColumns: [])",
        "batch: [User!]! @upsertMany(identifyingColumns: [])",
        "save(user: Input @upsert(identifyingColumns: [])): User @create",
        "save: User @upsert(identifyingColumns: [\"email\", null])",
        "save: User @upsert(identifyingColumns: [\"email\", \"email\"])",
    ] {
        let sdl = format!(
            "type Query {{ ok: Int }} type User {{ id: ID }} input Input {{ id: ID }} type Mutation {{ {location} }}"
        );
        assert!(build_error(&sdl).contains("identifyingColumns"));
    }

    let input = "type Query { ok: Int } input Input { post: PostInput @upsert(identifyingColumns: []) } input PostInput { id: ID }";
    assert!(build_error(input).contains("identifyingColumns"));

    for args in ["", "(identifyingColumns: null)", "(identifyingColumns: \"email\")"] {
        GraphQL::build(Lighthouse::new().schema_sdl(format!(
            "type Query {{ ok: Int }} type User {{ id: ID }} type Mutation {{ save(email: String): User @upsert{args} }}"
        )))
        .unwrap();
    }
}

#[test]
fn rejects_resolved_authorization_on_mutation_fields() {
    for directives in [
        r#"@update @canResolved(ability: "edit")"#,
        r#"@field(resolver: "Save") @can(ability: "edit", resolved: true)"#,
        r#"@canFind(ability: "edit", find: "id") @canResolved(ability: "edit") @update"#,
    ] {
        let error = GraphQL::build(
            Lighthouse::new()
                .gate("edit", |_| async { Ok(true) })
                .resolver("Save", |_| async { Ok(Value::Null) })
                .schema_sdl(format!(
                    "type Query {{ post: Post }} type Post {{ id: ID! }}
                     type Mutation {{ save(id: ID!): Post {directives} }}"
                )),
        )
        .expect_err("mutations must authorize before resolution");
        let message = error.to_string();
        assert!(message.contains("[Mutation.save]"), "{message}");
        assert!(message.contains("@canResolved"), "{message}");
        assert!(message.contains("@can(resolved: true)"), "{message}");
    }
}

#[test]
fn allows_resolved_reads_and_pre_authorized_mutations() {
    let schema = r#"
        type Query { post: Post @canResolved(ability: "access") }
        type Post { id: ID!, author: User @can(ability: "access", resolved: true) }
        type User { id: ID! }
        type Mutation {
            edit(id: ID!): Post @update @canFind(ability: "access", find: "id")
            remove(id: ID! @eq): Post @delete @canQuery(ability: "access")
            create: Post @create @canModel(ability: "access")
            legacy: Post @create @can(ability: "access", resolved: false)
        }
    "#;
    GraphQL::build(
        Lighthouse::new()
            .schema_sdl(schema)
            .gate("access", |_| async { Ok(true) }),
    )
    .unwrap();
}

#[test]
fn loads_imports_relative_to_the_schema_file() {
    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_path(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/graphql/schema.graphql"))
            .resolver("Secret", |_| async { Ok(json!(null)) })
            .resolver("App\\GraphQL\\Queries\\Hello", |_| async { Ok(json!(null)) })
            .resolver("Ping", |_| async { Ok(json!(null)) })
            .method("User", "shout", |_, _| Ok(json!(null)))
            .scalar("Email", |_| true)
            .method("User", "postTitles", |_, _| Ok(json!(null)))
            .method("User", "postsTotal", |_, _| Ok(json!(null)))
            .resolver("Counter", |_| async { Ok(json!(null)) })
            .resolver("EchoFile", |_| async { Ok(json!(null)) })
            .resolver("AllNamed", |_| async { Ok(json!(null)) })
            .resolver("SearchAll", |_| async { Ok(json!(null)) })
            .type_resolver("NamedResolver", |_| None)
            .type_resolver("SearchResultType", |_| None)
            .complexity("Ten", |_, _| 10)
            .builder_method("minVotes", |_, _| {})
            .builder_method("orderById", |_, _| {})
            .validator("ValidatedInputValidator", |_| Vec::new())
            .validator("FieldValidator", |_| Vec::new())
            .event("PostCreated", |_, _| async { Ok(()) })
            .scope("Post", "published", |_, _| {})
            .scope("Post", "status", |_, _| {})
            .builder("MinVotes", |_, _| {})
            .search("Post", |_| async { Ok(Vec::new()) })
            .gate("admin", |_| async { Ok(true) })
            .gate("view", |_| async { Ok(true) })
            .gate("update", |_| async { Ok(true) }),
    )
    .unwrap();

    assert!(graphql.document().get("Post").is_some());
    assert!(graphql.document().get("Role").is_some());
}
// nuwave/lighthouse 574cdcfe20331cb8bb8c3a82288a3d78f9656561,
// ErrorTest::testReturnsPartialDataIfNullableFieldFails. Same Int fixture and
// literal success/fail values; native errors replace PHP exception identity.
#[tokio::test]
async fn nullable_field_failure_preserves_original_success_fixture() {
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(r#"type Query { success: Int! @field(resolver: "Success") fail: Int @field(resolver: "Fail") }"#)
        .resolver("Success", |_| async { Ok(json!(1)) })
        .resolver("Fail", |_| async { Err(laravel_lighthouse::Error::internal("fail")) });
    lighthouse.settings_mut().debug = true;
    let graphql = GraphQL::build(lighthouse).unwrap();
    let response = run(&graphql, Arc::new(Memory::default()), "{ success fail }").await;
    assert_eq!(response["data"], json!({"success":1,"fail":null}));
    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
    assert_eq!(response["errors"][0]["message"], "Internal server error");
    assert_eq!(response["errors"][0]["extensions"], json!({"debugMessage":"fail"}));
    assert_eq!(response["errors"][0]["path"], json!(["fail"]));
}

#[tokio::test]
async fn failed_nullable_fields_return_null_with_only_the_original_error() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"
            scalar DateTimeTz
            enum Status { READY }
            type Query { records: [Record!]! @field(resolver: "Records") }
            interface Named { name: String! }
            type Profile implements Named { name: String! @field(resolver: "Name") }
            union Subject = Profile
            type Record {
                id: ID!
                date: DateTimeTz @field(resolver: "Fail")
                status: Status @field(resolver: "Fail")
                profile: Profile @field(resolver: "Fail")
                named: Named @field(resolver: "Fail")
                subject: Subject @field(resolver: "Fail")
                dates: [DateTimeTz!] @field(resolver: "Fail")
            }
            "#,
        )
        .resolver("Records", |_| async { Ok(json!([{"id": 1}])) })
        .resolver("Name", |_| async {
            panic!("a failed profile must not resolve its name")
        })
        .resolver("Fail", |_| async { Err(laravel_lighthouse::Error::client("denied")) });
    let graphql = GraphQL::build(lighthouse).unwrap();

    for field in [
        "date",
        "status",
        "profile { name }",
        "named { name }",
        "subject { ... on Profile { name } }",
        "dates",
    ] {
        let query = format!("{{ records {{ id result: {field} }} }}");
        let response = run(&graphql, Arc::new(Memory::default()), &query).await;
        assert_eq!(
            response["data"],
            json!({"records":[{"id":"1","result":null}]}),
            "{query}"
        );
        assert_eq!(response["errors"].as_array().unwrap().len(), 1, "{response}");
        assert_eq!(response["errors"][0]["message"], "denied");
        assert_eq!(response["errors"][0]["path"], json!(["records", 0, "result"]));
    }
}

/// A schema whose failing fields sit below nullable and non-null parents.
fn null_propagation_graph() -> GraphQL {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"
            scalar DateTimeTz
            type Query {
                wrap: Wrap @field(resolver: "One")
                strict: Wrap! @field(resolver: "One")
                outer: Outer @field(resolver: "One")
                items: [Wrap] @field(resolver: "Two")
                strictItems: [Wrap!] @field(resolver: "Two")
                fail: String! @field(resolver: "Fail")
            }
            type Mutation { change: Wrap! @field(resolver: "One") }
            type Outer { id: ID! inner: Wrap! @field(resolver: "One") }
            type Wrap {
                id: ID!
                ok: String!
                req: String! @field(resolver: "FailFirst")
                date: DateTimeTz
                strictDate: DateTimeTz!
                dates: [DateTimeTz]
                strictDates: [DateTimeTz!]
            }
            "#,
        )
        .resolver("One", |_| async { Ok(null_propagation_row(1)) })
        .resolver("Two", |_| async {
            Ok(json!([null_propagation_row(1), null_propagation_row(2)]))
        })
        .resolver("Fail", |_| async { Err(laravel_lighthouse::Error::client("denied")) })
        .resolver("FailFirst", |info| async move {
            if info.root.as_ref().is_some_and(|root| root["id"] == 1) {
                return Err(laravel_lighthouse::Error::client("denied"));
            }
            Ok(json!("fine"))
        });
    GraphQL::build(lighthouse).unwrap()
}

fn null_propagation_row(id: i64) -> Value {
    json!({
        "id": id, "ok": "x", "date": 5, "strictDate": 5,
        "dates": ["2026-12-02T10:11:12Z", 5], "strictDates": ["2026-12-02T10:11:12Z", 5]
    })
}

/// Run a query and expect the data and one error with this path and a location.
async fn assert_nulled(query: &str, data: Value, path: Value) {
    let response = run(&null_propagation_graph(), Arc::new(Memory::default()), query).await;
    assert_eq!(response["data"], data, "{query}: {response}");
    assert_eq!(response["errors"].as_array().unwrap().len(), 1, "{query}: {response}");
    let error = &response["errors"][0];
    assert_eq!(error["path"], path, "{query}: {response}");
    assert_eq!(error["locations"].as_array().unwrap().len(), 1, "{query}: {response}");
}

#[tokio::test]
async fn failed_non_null_fields_null_their_nullable_parent() {
    assert_nulled("{ wrap { ok req } }", json!({"wrap": null}), json!(["wrap", "req"])).await;
    assert_nulled(
        "{ outer { id inner { ok req } } }",
        json!({"outer": null}),
        json!(["outer", "inner", "req"]),
    )
    .await;
}

#[tokio::test]
async fn failed_non_null_fields_null_a_parent_selected_twice() {
    for query in [
        "{ a: wrap { ok } a: wrap { req } }",
        "{ a: wrap { req } a: wrap { ok } }",
        "{ ...F a: wrap { req } } fragment F on Query { a: wrap { ok } }",
    ] {
        assert_nulled(query, json!({"a": null}), json!(["a", "req"])).await;
    }
}

#[tokio::test]
async fn failed_non_null_fields_without_a_nullable_ancestor_null_the_data() {
    assert_nulled("{ __typename fail }", Value::Null, json!(["fail"])).await;
    assert_nulled(
        "{ __typename strict { ok req } }",
        Value::Null,
        json!(["strict", "req"]),
    )
    .await;
    assert_nulled(
        "mutation { __typename change { ok req } }",
        Value::Null,
        json!(["change", "req"]),
    )
    .await;
}

#[tokio::test]
async fn failed_non_null_fields_null_only_their_nullable_list_item() {
    assert_nulled(
        "{ items { ok req } }",
        json!({"items": [null, {"ok": "x", "req": "fine"}]}),
        json!(["items", 0, "req"]),
    )
    .await;
}

#[tokio::test]
async fn failed_non_null_fields_in_non_null_list_items_null_the_list() {
    assert_nulled(
        "{ __typename strictItems { ok req } }",
        json!({"__typename": "Query", "strictItems": null}),
        json!(["strictItems", 0, "req"]),
    )
    .await;
}

#[tokio::test]
async fn rejected_scalar_values_null_the_nearest_nullable_position() {
    for (query, data, path) in [
        (
            "{ wrap { date } }",
            json!({"wrap": {"date": null}}),
            json!(["wrap", "date"]),
        ),
        (
            "{ wrap { ok date } }",
            json!({"wrap": {"ok": "x", "date": null}}),
            json!(["wrap", "date"]),
        ),
        (
            "{ wrap { ok strictDate } }",
            json!({"wrap": null}),
            json!(["wrap", "strictDate"]),
        ),
        (
            "{ wrap { ok dates } }",
            json!({"wrap": {"ok": "x", "dates": ["2026-12-02T10:11:12+00:00", null]}}),
            json!(["wrap", "dates", 1]),
        ),
        (
            "{ wrap { ok strictDates } }",
            json!({"wrap": {"ok": "x", "strictDates": null}}),
            json!(["wrap", "strictDates", 1]),
        ),
    ] {
        assert_nulled(query, data, path).await;
    }
}

#[tokio::test]
async fn validation_messages_use_response_aliases_and_list_indices() {
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"
            type Query { users: [User!]! @all }
            type User { name: String @field(resolver: "Invalid") }
            "#,
        )
        .resolver("Invalid", |_| async {
            let messages = [("name".into(), vec!["invalid".into()])];
            Err(laravel_lighthouse::Error::validation(messages.into()))
        });
    let graphql = GraphQL::build(lighthouse).unwrap();
    let users = Memory::with("users", json!([{"id": 1}]));
    let response = run(&graphql, users, "{ team: users { label: name } }").await;

    assert_eq!(response["data"], json!({"team": [{"label": null}]}));
    let error = &response["errors"][0];
    assert_eq!(error["message"], "Validation failed for the field [team.0.label].");
    assert_eq!(error["path"], json!(["team", 0, "label"]));
    assert_eq!(error["extensions"]["validation"], json!({"name": ["invalid"]}));
}

const S5A_USERS_SCHEMA: &str = r#"
    type User { id: ID! }
    type Query { users(where: _ @whereConditions(columns: ["id"])): [User!]! @all }
"#;

fn s5a_users_schema() -> Lighthouse {
    Lighthouse::new().schema_sdl(S5A_USERS_SCHEMA)
}

fn s5a_operator_rows() -> Arc<Memory> {
    Memory::with("users", json!([{ "id": 2 }, { "id": 4 }]))
}

fn s5a_with_operators(
    lighthouse: Lighthouse,
    change: impl Fn(&mut Vec<EnumValueDef>) + Send + Sync + 'static,
) -> Lighthouse {
    lighthouse.manipulate_ast(move |event| {
        let Kind::Enum { values } = &mut event.document.types.get_mut("SQLOperator").unwrap().kind else {
            panic!("SQLOperator should be an enum");
        };
        change(values);
        Ok(())
    })
}

fn s5a_alias(name: &str, internal: &str) -> EnumValueDef {
    EnumValueDef {
        name: name.to_owned(),
        description: None,
        directives: vec![Directive::new("enum").arg("value", internal)],
    }
}

fn s5a_reject(lighthouse: Lighthouse, fragments: &[&str]) {
    let error = GraphQL::build(lighthouse).expect_err("invalid operator configuration should fail");
    let SchemaError::Definition(message) = error else {
        panic!("{error}");
    };
    for fragment in fragments {
        assert!(message.contains(fragment), "{message}");
    }
}

fn s5a_registered_operator_schema() -> Lighthouse {
    s5a_users_schema().where_operator("DOUBLE_EQ", |column, value| {
        let value = value
            .and_then(Value::as_i64)
            .and_then(|value| value.checked_mul(2))
            .ok_or_else(|| laravel_lighthouse::Error::client("DOUBLE_EQ requires a doubling-safe integer."))?;
        Ok(Condition::eq(column, value))
    })
}

fn s5a_operator_schema() -> Lighthouse {
    s5a_registered_operator_schema()
}

#[tokio::test]
async fn registered_where_operator_translates_leaf_value() {
    let graphql = GraphQL::build(s5a_operator_schema()).expect("the advertised operator schema should build");
    assert!(graphql.sdl_sorted().contains("DOUBLE_EQ"));
    let source = Memory::with("users", json!([{ "id": 2 }, { "id": 4 }]));
    let response = run(
        &graphql,
        source,
        "{ users(where: { column: ID, operator: DOUBLE_EQ, value: 2 }) { id } }",
    )
    .await;
    println!("S5A_TRACER_RESPONSE {response}");
    assert_eq!(response, json!({ "data": { "users": [{ "id": "4" }] } }));
}

#[tokio::test]
async fn registered_where_operator_supplies_generated_enum() {
    let graphql =
        GraphQL::build(s5a_registered_operator_schema()).expect("the registered operator schema should build");
    let source = s5a_operator_rows();
    let response = run(
        &graphql,
        source,
        "{ users(where: { column: ID, operator: DOUBLE_EQ, value: 2 }) { id } }",
    )
    .await;
    println!("S5A_GENERATED_RESPONSE {response}");
    assert_eq!(response, json!({ "data": { "users": [{ "id": "4" }] } }));
    assert!(graphql.sdl_sorted().contains("DOUBLE_EQ"));
}

#[test]
fn registered_where_operators_reject_duplicate_names() {
    s5a_reject(
        s5a_registered_operator_schema().where_operator("DOUBLE_EQ", |column, value| {
            Ok(Condition::eq(column, value.cloned().unwrap_or(Value::Null)))
        }),
        &["DOUBLE_EQ", "registered more than once"],
    );
}

fn s5a_unused_operator(name: &str) -> Lighthouse {
    Lighthouse::new()
        .schema_sdl("type Query { value: Int }")
        .where_operator(name, |column, value| {
            Ok(Condition::eq(column, value.cloned().unwrap_or(Value::Null)))
        })
}

#[test]
fn registered_where_operators_reject_invalid_enum_names() {
    for name in ["", "9BAD", "BAD-NAME", "BAD NAME", " BAD", "X} enum Other { Y"] {
        s5a_reject(s5a_unused_operator(name), &["valid GraphQL enum name"]);
    }
}

#[test]
fn registered_where_operators_reject_reserved_enum_names() {
    for name in ["__PRIVATE", "true", "false", "null"] {
        s5a_reject(s5a_unused_operator(name), &[name, "reserved"]);
    }
}

#[test]
fn registered_where_operators_reject_native_names_and_internal_values() {
    for name in ["EQ", "JSON_CONTAINS", "In", "Null", "JsonLengthEq"] {
        s5a_reject(s5a_unused_operator(name), &[name, "native operator"]);
    }
}

#[test]
fn registered_where_operators_reject_native_parse_aliases() {
    for name in ["ILIKE", "ilike", "LiKe", "like"] {
        s5a_reject(s5a_unused_operator(name), &[name, "native operator"]);
    }
}

#[test]
fn registered_where_operators_reject_native_json_length_prefix() {
    for name in ["JsonLengthUnexpected", "JsonLength"] {
        s5a_reject(s5a_unused_operator(name), &[name, "native operator"]);
    }
}

#[test]
fn registered_where_operators_reject_final_ast_removal() {
    s5a_reject(
        s5a_with_operators(s5a_registered_operator_schema(), |values| {
            values.retain(|value| value.name != "DOUBLE_EQ");
        }),
        &["DOUBLE_EQ", "missing from final SQLOperator"],
    );
}

#[test]
fn registered_where_operators_reject_final_ast_remapping() {
    for target in [json!("="), json!("OTHER"), json!(7)] {
        s5a_reject(
            s5a_with_operators(s5a_registered_operator_schema(), move |values| {
                let value = values.iter_mut().find(|value| value.name == "DOUBLE_EQ").unwrap();
                value.directives.push(
                    Directive::new("enum").arg("value", laravel_lighthouse::schema::Value::from_json(target.clone())),
                );
            }),
            &["DOUBLE_EQ", "must map to itself"],
        );
    }
}

#[test]
fn registered_where_operators_reject_shadowed_native_aliases() {
    for alias in ["EQ", "ILIKE", "Null", "JsonLengthHidden"] {
        s5a_reject(
            s5a_with_operators(s5a_registered_operator_schema(), move |values| {
                values.retain(|value| value.name != alias);
                values.push(s5a_alias(alias, "DOUBLE_EQ"));
            }),
            &[alias, "shadows a native operator"],
        );
    }
}

#[test]
fn registered_where_operators_reject_duplicate_final_enum_entries() {
    s5a_reject(
        s5a_with_operators(s5a_registered_operator_schema(), |values| {
            let value = values.iter().find(|value| value.name == "DOUBLE_EQ").unwrap().clone();
            values.push(value);
        }),
        &["DOUBLE_EQ", "more than once in final SQLOperator"],
    );
}

#[tokio::test]
async fn registered_where_operator_alias_and_default_controls() {
    let graphql = GraphQL::build(s5a_with_operators(
        s5a_registered_operator_schema()
            .where_operator("ZZ_EQ", |_, _| {
                Err(laravel_lighthouse::Error::client("unused operator"))
            })
            .where_operator("AA_EQ", |_, _| {
                Err(laravel_lighthouse::Error::client("unused operator"))
            }),
        |values| {
            for (name, internal) in [("TWICE", "DOUBLE_EQ"), ("PLAIN_EQ", "=")] {
                values.push(s5a_alias(name, internal));
            }
        },
    ))
    .unwrap();

    let operator = graphql.document().types.get("SQLOperator").unwrap();
    let Kind::Enum { values } = &operator.kind else {
        panic!("operator enum")
    };
    let names: Vec<_> = values
        .iter()
        .filter(|value| ["AA_EQ", "DOUBLE_EQ", "ZZ_EQ"].contains(&value.name.as_str()))
        .map(|value| value.name.as_str())
        .collect();
    assert_eq!(names, ["AA_EQ", "DOUBLE_EQ", "ZZ_EQ"]);
    let source = s5a_operator_rows();
    let response = run(
        &graphql,
        source,
        "{
        native: users(where: { column: ID, operator: EQ, value: 2 }) { id }
        defaulted: users(where: { column: ID, value: 2 }) { id }
        nativeAlias: users(where: { column: ID, operator: PLAIN_EQ, value: 2 }) { id }
        customAlias: users(where: { column: ID, operator: TWICE, value: 2 }) { id }
        omitted: users { id }
        explicitNull: users(where: null) { id }
    }",
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {
            "native": [{"id":"2"}], "defaulted": [{"id":"2"}], "nativeAlias": [{"id":"2"}],
            "customAlias": [{"id":"4"}], "omitted": [{"id":"2"},{"id":"4"}], "explicitNull": [{"id":"2"},{"id":"4"}]
        }})
    );
}

#[test]
fn registered_where_operator_does_not_activate_unused_schemas() {
    let plain = GraphQL::build(Lighthouse::new().schema_sdl("type Query { value: Int }")).unwrap();
    for name in ["DOUBLE_EQ", "_", "True", "double_eq"] {
        let graphql = GraphQL::build(s5a_unused_operator(name)).unwrap();
        assert_eq!(graphql.sdl_sorted(), plain.sdl_sorted());
        assert!(!graphql.document().types.contains_key("SQLOperator"));
        GraphQL::build(graphql.lighthouse().clone()).expect("a cloned validated registration should build again");
    }
}

#[tokio::test]
async fn registered_where_operator_source_enum_and_registration_scope_controls() {
    let schema = |internal: &str| {
        format!(
            r#"
        enum SQLOperator {{ EQ @enum(value: "=") GTE @enum(value: ">=") DOUBLE_EQ @enum(value: "{internal}") ILIKE @enum(value: "=") }}
        type User {{ id: ID! }}
        type Query {{ users(where: _ @whereConditions(columns: ["id"])): [User!]! @all }}
    "#
        )
    };
    for (lighthouse, expected) in [
        (Lighthouse::new().schema_sdl(schema("=")), "2"),
        (s5a_registered_operator_schema().schema_sdl(schema("DOUBLE_EQ")), "4"),
    ] {
        let graphql = GraphQL::build(lighthouse).unwrap();
        let source = s5a_operator_rows();
        let response = run(
            &graphql,
            source,
            "{ users(where: { column: ID, operator: DOUBLE_EQ, value: 2 }) { id } }",
        )
        .await;
        assert_eq!(response, json!({"data":{"users":[{"id":expected}]}}));
    }
    s5a_reject(
        s5a_registered_operator_schema().schema_sdl(schema("=")),
        &["DOUBLE_EQ", "must map to itself"],
    );
}

#[tokio::test]
async fn registered_where_operator_runtime_value_and_error_controls() {
    let graphql = GraphQL::build(s5a_with_operators(
        s5a_registered_operator_schema().where_operator("OPTION_EQ", |column, value| {
            Ok(Condition::eq(
                column,
                match value {
                    None => json!(2),
                    Some(Value::Null) => json!(4),
                    Some(value) => value.clone(),
                },
            ))
        }),
        |values| values.push(s5a_alias("UNKNOWN_TOKEN", "UNREGISTERED_INTERNAL")),
    ))
    .unwrap();
    let source = s5a_operator_rows;
    let response = run(
        &graphql,
        source(),
        "{
        literal: users(where: {column: ID, operator: DOUBLE_EQ, value: 2}) {id}
        missing: users(where: {column: ID, operator: OPTION_EQ}) {id}
        explicitNull: users(where: {column: ID, operator: OPTION_EQ, value: null}) {id}
    }",
    )
    .await;
    assert_eq!(
        response,
        json!({"data":{"literal":[{"id":"4"}],"missing":[{"id":"2"}],"explicitNull":[{"id":"4"}]}})
    );
    let aliased = GraphQL::build(s5a_with_operators(s5a_registered_operator_schema(), |values| {
        values.push(s5a_alias("TWICE", "DOUBLE_EQ"));
    }))
    .unwrap();
    for (graphql, operator) in [(&graphql, "DOUBLE_EQ"), (&aliased, "TWICE")] {
        let request = laravel_lighthouse::Request::new(
            "query($where: QueryUsersWhereWhereConditions) {users(where: $where) {id}}",
        )
        .variables(laravel_lighthouse::Variables::from_json(
            json!({"where":{"column":"ID","operator":operator,"value":2}}),
        ));
        let response = graphql.execute_json(request, Context::new(source())).await;
        assert_eq!(response, json!({"data":{"users":[{"id":"4"}]}}));
    }
    for (predicate, message) in [
        ("column: ID, operator: BOGUS, value: 2", "BOGUS"),
        (
            "column: ID, operator: UNKNOWN_TOKEN, value: 2",
            "The operator UNREGISTERED_INTERNAL is not supported.",
        ),
        (
            "column: ID, operator: DOUBLE_EQ, value: \"bad\"",
            "DOUBLE_EQ requires a doubling-safe integer.",
        ),
        (
            "column: ID, operator: DOUBLE_EQ, value: null",
            "DOUBLE_EQ requires a doubling-safe integer.",
        ),
        (
            "column: ID, operator: DOUBLE_EQ",
            "DOUBLE_EQ requires a doubling-safe integer.",
        ),
        ("column: NOPE, operator: DOUBLE_EQ, value: 2", "NOPE"),
    ] {
        let response = run(&graphql, source(), &format!("{{users(where: {{{predicate}}}) {{id}}}}")).await;
        assert!(response["data"].is_null(), "{response}");
        assert!(
            response["errors"].as_array().is_some_and(|errors| errors
                .iter()
                .any(|error| error["message"].as_str().is_some_and(|text| text.contains(message)))),
            "{response}"
        );
    }
}

#[tokio::test]
async fn registered_where_operator_instance_and_handler_controls() {
    let first = GraphQL::build(s5a_registered_operator_schema()).unwrap();
    let second =
        GraphQL::build(s5a_users_schema().where_operator("DOUBLE_EQ", |column, _| Ok(Condition::eq(column, 2))))
            .unwrap();
    let query = "{users(where: {column: ID, operator: DOUBLE_EQ, value: 2}) {id}}";
    for (graphql, expected) in [(&first, "4"), (&second, "2"), (&first, "4")] {
        let response = run(graphql, s5a_operator_rows(), query).await;
        assert_eq!(response, json!({"data":{"users":[{"id":expected}]}}));
    }
    let plain = GraphQL::build(s5a_users_schema()).unwrap();
    let response = run(&plain, s5a_operator_rows(), query).await;
    assert!(
        response["data"].is_null()
            && response["errors"][0]["message"]
                .as_str()
                .is_some_and(|message| message.contains("DOUBLE_EQ")),
        "{response}"
    );
    let handled = GraphQL::build(Lighthouse::new().schema_sdl(
        "type User {id: ID!} type Query {users(where: _ @whereConditions(columns: [\"id\"], handler: \"Existing\")): [User!]! @all}",
    ).where_operator("DOUBLE_EQ", |_, _| Err(laravel_lighthouse::Error::client("leaf callback must not run")))
      .builder_method("Existing", |query, value| { query.where_eq(value["column"].as_str().unwrap(), value["value"].clone()); })).unwrap();
    let response = run(&handled, s5a_operator_rows(), query).await;
    assert_eq!(response, json!({"data":{"users":[{"id":"2"}]}}));
}

#[tokio::test]
async fn argument_builder_filters_native_queries_and_propagates_errors() {
    let sdl = "
        type Query {
            users(term: String @matches): [User!] @all
            user(term: String! @matches): User @find
        }
        type User { name: String! }
    ";
    let graphql = GraphQL::build(Lighthouse::new().schema_sdl(sdl).directive(
        laravel_lighthouse::DirectiveExtension::argument_builder(
            r#"directive @matches(column: String! = "name") on ARGUMENT_DEFINITION"#,
            |info, query| {
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    assert_eq!(info.parent, "Query");
                    assert_eq!(info.argument, "term");
                    assert_eq!(&info.args["term"], info.value);
                    assert!(info.context.user().is_none());
                    if info.value.is_null() {
                        return Err(laravel_lighthouse::Error::client("expected a name"));
                    }
                    query.filter(Condition::eq(
                        info.directive.string("column").unwrap(),
                        info.value.clone(),
                    ));
                    Ok(())
                })
            },
        ),
    ))
    .unwrap();
    let source = Memory::with("users", json!([{"name":"Ada"},{"name":"Lin"}]));
    let request = r#"{
        all: users { name }
        one: users(term: "Ada") { name }
        user(term: "Lin") { name }
        bad: users(term: null) { name }
    }"#;
    let result = graphql.execute_json(request, Context::new(source)).await;
    assert_eq!(
        result["data"],
        json!({
            "all":[{"name":"Ada"},{"name":"Lin"}], "one":[{"name":"Ada"}], "user":{"name":"Lin"}, "bad":null
        }),
        "{result}"
    );
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["errors"][0]["message"], "expected a name");
}

#[test]
fn argument_builder_rejects_wrong_locations_and_non_query_resolvers() {
    for (location, sdl) in [
        ("FIELD_DEFINITION", "type Query { value: Int @filter }"),
        ("ARGUMENT_DEFINITION", "type Query { value(id: ID @filter): Int }"),
        (
            "ARGUMENT_DEFINITION",
            "type Query { value: Int } interface Node { value(id: ID @filter): Int }",
        ),
    ] {
        let config =
            Lighthouse::new()
                .schema_sdl(sdl)
                .directive(laravel_lighthouse::DirectiveExtension::argument_builder(
                    format!("directive @filter on {location}"),
                    |_, _| Box::pin(async { Ok(()) }),
                ));
        assert!(matches!(GraphQL::build(config), Err(SchemaError::Definition(message)) if message.contains("@filter")));
    }
}

#[tokio::test]
async fn argument_builders_compose_with_native_filters_before_pagination() {
    let schema = "
        type Query {
            users(active: Boolean @eq, desc: Boolean = true @sort): [User!]! @paginate(defaultCount: 1)
        }
        type User { name: String! }
    ";
    let graph = GraphQL::build(Lighthouse::new().schema_sdl(schema).directive(
        laravel_lighthouse::DirectiveExtension::argument_builder(
            "directive @sort on ARGUMENT_DEFINITION",
            |info, query| {
                Box::pin(async move {
                    assert_eq!(query.conditions.len(), 1);
                    query.order_by("name", info.value.as_bool().unwrap());
                    Ok(())
                })
            },
        ),
    ))
    .unwrap();
    let source = Memory::with(
        "users",
        json!([
            {"name":"Ada","active":true}, {"name":"Lin","active":true}, {"name":"Zoe","active":false}
        ]),
    );
    let response = graph
        .execute_json(
            "{ users(active: true) { data { name } paginatorInfo { total } } }",
            Context::new(source),
        )
        .await;
    assert_eq!(
        response["data"]["users"],
        json!({"data":[{"name":"Lin"}],"paginatorInfo":{"total":2}}),
        "{response}"
    );
}

#[tokio::test]
async fn argument_builder_runs_after_builder_methods_and_before_where_conditions() {
    let schema = r#"
        type User { id: ID! }
        type Query {
            users(
                where: _ @whereConditions(columns: ["name"])
                team: Int @byTeam
                active: Boolean @builder(method: "active")
            ): [User!]! @all
        }
    "#;
    let graph = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(schema)
            .builder_method("active", |query, value| {
                query.filter(Condition::eq("active", value.clone()));
            })
            .directive(laravel_lighthouse::DirectiveExtension::argument_builder(
                "directive @byTeam on ARGUMENT_DEFINITION",
                |info, query| {
                    Box::pin(async move {
                        assert_eq!(query.conditions, [Condition::eq("active", true)]);
                        query.filter(Condition::eq("team", info.value.clone()));
                        Ok(())
                    })
                },
            )),
    )
    .unwrap();
    let source = Memory::with(
        "users",
        json!([
            {"id": 1, "name": "Ada", "active": true, "team": 2},
            {"id": 2, "name": "Lin", "active": true, "team": 2},
            {"id": 3, "name": "Ada", "active": true, "team": 3},
            {"id": 4, "name": "Ada", "active": false, "team": 2}
        ]),
    );
    let query = r#"{ users(where: { column: NAME, value: "Ada" }, team: 2, active: true) { id } }"#;
    assert_eq!(run(&graph, source, query).await, json!({"data":{"users":[{"id":"1"}]}}));
}

#[tokio::test]
async fn single_values_are_one_item_lists_for_every_list_argument() {
    use laravel_lighthouse::{Request, Variables};

    let graphql = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
                input Filter { ids: [ID!], grid: [[Int]] }
                type Query {
                    posts(ids: [ID!] @in(key: "id")): [Post!]! @all
                    echo(ids: [ID!], grid: [[Int]], filter: Filter, filters: [Filter!],
                        fallback: [Int] = 7): String! @field(resolver: "Echo")
                    global(ids: [ID!] @globalId): String! @field(resolver: "Echo")
                }
                type Post { id: ID! }
                "#,
            )
            .resolver("Echo", |info| async move { Ok(json!(json!(info.args).to_string())) }),
    )
    .unwrap();

    let response = run(
        &graphql,
        source(),
        "{ single: posts(ids: 2) { id } list: posts(ids: [2]) { id } unfiltered: posts(ids: null) { id } }",
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {
            "single": [{"id":"2"}], "list": [{"id":"2"}],
            "unfiltered": [{"id":"1"}, {"id":"2"}, {"id":"3"}]
        }})
    );

    let response = graphql
        .execute_json(
            Request::new("query($id: ID!) { posts(ids: $id) { id } }")
                .variables(Variables::from_json(json!({"id":"2"}))),
            Context::new(source()),
        )
        .await;
    assert_eq!(response, json!({"data": {"posts": [{"id":"2"}]}}));

    // Base64 of "Post:2", which decodes to one [type, id] pair inside the list.
    for (query, variables, expected) in [
        (
            r#"{ out: echo(ids: 2, grid: 1, filter: {ids: 3, grid: [4, null]}, filters: {grid: [[5]]}) }"#,
            json!({}),
            json!({"ids":[2], "grid":[[1]], "filter":{"ids":[3], "grid":[[4], null]},
                "filters":[{"grid":[[5]]}], "fallback":[7]}),
        ),
        (
            "query($ids: [ID!], $grid: [[Int]], $filter: Filter) { out: echo(ids: $ids, grid: $grid, filter: $filter) }",
            json!({"ids":"2", "grid":1, "filter":{"ids":"3"}}),
            json!({"ids":[2], "grid":[[1]], "filter":{"ids":[3]}, "fallback":[7]}),
        ),
        (
            "{ out: echo(ids: null, grid: [null], filter: {ids: null}, fallback: null) }",
            json!({}),
            json!({"ids":null, "grid":[null], "filter":{"ids":null}, "fallback":null}),
        ),
        (
            "{ out: echo(ids: [2, 3], grid: [[1], [2]]) }",
            json!({}),
            json!({"ids":[2, 3], "grid":[[1], [2]], "fallback":[7]}),
        ),
        (
            r#"{ out: global(ids: "UG9zdDoy") }"#,
            json!({}),
            json!({"ids":[["Post", 2]]}),
        ),
    ] {
        let response = graphql
            .execute_json(
                Request::new(query).variables(Variables::from_json(variables)),
                Context::new(source()),
            )
            .await;
        let out: Value = serde_json::from_str(response["data"]["out"].as_str().unwrap_or("null")).unwrap();
        assert_eq!(out, expected, "{query}: {response}");
    }
}
