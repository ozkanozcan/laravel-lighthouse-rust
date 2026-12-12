//! The framework-independent core: schema loading, checks, manipulation and execution over a custom data source.

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, Condition, Operator, QuerySpec};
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

async fn run(graphql: &GraphQL, source: Arc<Memory>, query: &str) -> Value {
    graphql.execute_json(query, Context::new(source)).await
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

// Adapted from nuwave/lighthouse at 574cdcfe20331cb8bb8c3a82288a3d78f9656561,
// tests/Integration/ErrorTest.php::testReturnsNoDataIfNonNullableFieldFails.
// Rust serializes root null as `data: null` rather than omitting `data`.
// Alias/path and exact error-count assertions are additional Rust regressions.
#[tokio::test]
async fn preserves_aliased_non_null_error_path() {
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                success: Int! @field(resolver: "Success")
                failure: String! @field(resolver: "Failure")
            }"#,
        )
        .resolver("Success", |_| async { Ok(json!(1)) })
        .resolver("Failure", |_| async {
            Err(laravel_lighthouse::Error::internal("fail"))
        });
    lighthouse.settings_mut().debug = true;
    let graphql = GraphQL::build(lighthouse).unwrap();

    let response = run(
        &graphql,
        Arc::new(Memory::default()),
        "{ success visibleFailure: failure }",
    )
    .await;

    assert_eq!(response["data"], Value::Null, "{response}");
    assert_eq!(response["errors"].as_array().unwrap().len(), 1, "{response}");
    assert_eq!(response["errors"][0]["message"], "Internal server error");
    assert_eq!(response["errors"][0]["extensions"], json!({ "debugMessage": "fail" }));
    assert_eq!(response["errors"][0]["path"], json!(["visibleFailure"]), "{response}");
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
