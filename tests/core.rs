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
            async_graphql::Value::from("Missing"),
            Some("no builder method [Missing]"),
        ),
        (
            "\"ValueTwice\"",
            async_graphql::Value::Null,
            Some("must be a non-empty string"),
        ),
        ("null", async_graphql::Value::from("ValueTwice"), None),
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
