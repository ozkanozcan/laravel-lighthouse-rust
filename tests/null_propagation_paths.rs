//! Package output-completion controls, independent of input validation and engine subscriptions.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{Context, DataSource, Error, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row};
use serde_json::{Value, json};

struct NoData;

impl DataSource for NoData {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        panic!("output-completion controls must not access a database")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("output-completion controls must not access a database")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        panic!("output-completion controls must not access a database")
    }
}

const QUERY: &str = "\
{
  __typename
  groups: teams {
    id
    members: users {
      id
      label: name
    }
  }
}";

fn nested_graph(users_type: &str, failing: Arc<AtomicBool>, failure: fn() -> Error) -> GraphQL {
    let mut lighthouse = Lighthouse::new()
        .schema_sdl(format!(
            r#"
            type Query {{ teams: [Team!]! @field(resolver: "Teams") }}
            type Team {{ id: ID! users: {users_type} }}
            type User {{ id: ID! name: String! @field(resolver: "Name") }}
            "#,
        ))
        .resolver("Teams", |_| async {
            Ok(json!([
                {"id": 1, "users": [{"id": 11, "name": "one"}, {"id": 12, "name": "two"}]},
                {"id": 2, "users": [{"id": 21, "name": "three"}, {"id": 22, "name": "four"}]}
            ]))
        })
        .resolver("Name", move |info| {
            let failing = Arc::clone(&failing);
            async move {
                let root = info.root.expect("name resolver must receive its user");
                if root["id"] == 22 && failing.load(Ordering::SeqCst) {
                    return Err(failure());
                }
                Ok(root["name"].clone())
            }
        });
    lighthouse.settings_mut().debug = false;
    GraphQL::build(lighthouse).unwrap()
}

fn complete_data() -> Value {
    json!({
        "__typename": "Query",
        "groups": [
            {"id": "1", "members": [{"id": "11", "label": "one"}, {"id": "12", "label": "two"}]},
            {"id": "2", "members": [{"id": "21", "label": "three"}, {"id": "22", "label": "four"}]}
        ]
    })
}

fn data_at_boundary(users_type: &str) -> Value {
    let mut data = complete_data();
    match users_type {
        "[User]!" => data["groups"][1]["members"][1] = Value::Null,
        "[User!]" => data["groups"][1]["members"] = Value::Null,
        _ => panic!("unsupported output-list boundary"),
    }
    data
}

async fn assert_nested_failure(users_type: &str, failure: fn() -> Error, expected_error: Value) -> Value {
    let failing = Arc::new(AtomicBool::new(true));
    let graphql = nested_graph(users_type, Arc::clone(&failing), failure);
    let response = graphql.execute_json(QUERY, Context::new(Arc::new(NoData))).await;

    assert_eq!(
        response["data"],
        data_at_boundary(users_type),
        "{users_type}: {response}"
    );
    // One failing leaf: no assertion about ordering among multiple errors or resolver scheduling.
    assert_eq!(response["errors"], json!([expected_error]), "{users_type}: {response}");

    failing.store(false, Ordering::SeqCst);
    let recovered = graphql.execute_json(QUERY, Context::new(Arc::new(NoData))).await;
    assert_eq!(recovered["data"], complete_data(), "{users_type}: {recovered}");
    assert!(recovered.get("errors").is_none(), "{users_type}: {recovered}");

    response
}

fn validation_failure() -> Error {
    let messages = [("name".into(), vec!["invalid".into()])];
    Error::validation(messages.into())
}

#[tokio::test]
async fn nested_validation_keeps_both_alias_indices_and_nearest_nullable_boundary() {
    for users_type in ["[User]!", "[User!]"] {
        let response = assert_nested_failure(
            users_type,
            validation_failure,
            json!({
                "message": "Validation failed for the field [groups.1.members.1.label].",
                "path": ["groups", 1, "members", 1, "label"],
                "locations": [{"line": 7, "column": 7}],
                "extensions": {"validation": {"name": ["invalid"]}}
            }),
        )
        .await;
        assert!(response["errors"][0]["extensions"].get("debugMessage").is_none());
    }
}

fn internal_failure() -> Error {
    Error::internal("private_nested_resolver_detail_marker")
}

#[tokio::test]
async fn nested_internal_errors_keep_alias_indices_and_redact_private_details() {
    for users_type in ["[User]!", "[User!]"] {
        let response = assert_nested_failure(
            users_type,
            internal_failure,
            json!({
                "message": "Internal server error",
                "path": ["groups", 1, "members", 1, "label"],
                "locations": [{"line": 7, "column": 7}]
            }),
        )
        .await;
        assert!(response["errors"][0].get("extensions").is_none());
        assert!(
            !response.to_string().contains("private_nested_resolver_detail_marker"),
            "internal resolver details must remain private: {response}"
        );
    }
}
