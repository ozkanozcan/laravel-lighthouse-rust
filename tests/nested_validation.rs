//! Nested input validation is independent of query filtering directives.

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::rules::FieldRules;
use laravel_lighthouse::{Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Row};
use laravel_lighthouse::{Request, Variables};
use serde_json::{Value, json};

/// Records the core's validation boundary; actual rule enforcement is tested over Laravel HTTP below.
#[derive(Default)]
struct RecordingSource {
    validations: Mutex<Vec<Vec<FieldRules>>>,
}

impl DataSource for RecordingSource {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
        panic!("custom resolver must not query storage")
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        panic!("custom resolver must not aggregate")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
        panic!("query must not mutate")
    }

    fn validate(&self, rules: Vec<FieldRules>, _: Row) -> BoxFuture<'_, laravel_lighthouse::Result<()>> {
        self.validations.lock().unwrap().push(rules);
        Box::pin(async { Ok(()) })
    }
}

fn request(variables: bool, literal: &str, query: &str, values: Value) -> Request {
    if variables {
        Request::new(query).variables(Variables::from_json(values))
    } else {
        Request::new(literal)
    }
}

fn key_argument(with_key: bool) -> &'static str {
    if with_key { ", id: ID @whereKey" } else { "" }
}

async fn registered_callbacks(with_key: bool) {
    for variables in [false, true] {
        let visits = Arc::new(Mutex::new(Vec::new()));
        let inputs = Arc::clone(&visits);
        let fields = Arc::clone(&visits);
        let resolvers = Arc::clone(&visits);
        let source = Arc::new(RecordingSource::default());
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    r#"input Item @validator(class: "ItemRules") {{ email: String @trim }}
                    input Envelope {{ groups: [[Item]] }}
                    type Query {{
                        checked(groups: [[Item]], deep: [[[Item]]], envelope: Envelope{}): Boolean
                            @field(resolver: "Checked") @validator(class: "FieldRules")
                    }}"#,
                    key_argument(with_key)
                ))
                .validator("ItemRules", move |row| {
                    inputs.lock().unwrap().push(row["email"].clone());
                    if row["email"] == "empty" {
                        Vec::new()
                    } else {
                        vec![("email".to_owned(), vec!["email".to_owned()])]
                    }
                })
                .validator("FieldRules", move |_| {
                    fields.lock().unwrap().push(json!("field"));
                    Vec::new()
                })
                .resolver("Checked", move |info| {
                    resolvers.lock().unwrap().push(json!(info.args));
                    async { Ok(json!(true)) }
                }),
        )
        .unwrap();
        let values = json!({
            "groups": [null, [], [null, {"email": " first@example.com "}, {"email": "empty"}]],
            "deep": [[[{"email": "deep@example.com"}]]],
            "envelope": {"groups": [[{"email": "enclosed@example.com"}]]}
        });
        let response = graphql
            .execute_json(
                request(
                    variables,
                    r#"{ alias: checked(groups: [null, [], [null, {email: " first@example.com "}, {email: "empty"}]],
                        deep: [[[{email: "deep@example.com"}]]], envelope: {groups: [[{email: "enclosed@example.com"}]]}) }"#,
                    "query($groups: [[Item]], $deep: [[[Item]]], $envelope: Envelope) { alias: checked(groups: $groups, deep: $deep, envelope: $envelope) }",
                    values,
                ),
                Context::new(source.clone()),
            )
            .await;
        assert_eq!(response, json!({"data": {"alias": true}}));
        assert_eq!(
            *visits.lock().unwrap(),
            [
                json!("first@example.com"),
                json!("empty"),
                json!("deep@example.com"),
                json!("enclosed@example.com"),
                json!("field"),
                json!({
                    "groups": [null, [], [null, {"email": "first@example.com"}, {"email": "empty"}]],
                    "deep": [[[{"email": "deep@example.com"}]]],
                    "envelope": {"groups": [[{"email": "enclosed@example.com"}]]}
                }),
            ],
            "with_key={with_key}, variables={variables}"
        );
        let validations = source.validations.lock().unwrap();
        assert_eq!(validations.len(), 1);
        assert_eq!(
            validations[0]
                .iter()
                .map(|field| field.path.as_str())
                .collect::<Vec<_>>(),
            ["groups.2.1.email", "deep.0.0.0.email", "envelope.groups.0.0.email"]
        );
    }
}

#[tokio::test]
async fn nested_registered_callbacks_without_where_key() {
    registered_callbacks(false).await;
}

#[tokio::test]
async fn nested_registered_callbacks_with_where_key() {
    registered_callbacks(true).await;
}

async fn malformed_callbacks(with_key: bool) {
    for rule in ["unsupported_private_marker:parameter_private_marker", "between:1"] {
        for debug in [false, true] {
            for variables in [false, true] {
                let visits = Arc::new(Mutex::new(Vec::new()));
                let inputs = Arc::clone(&visits);
                let fields = Arc::clone(&visits);
                let resolvers = Arc::clone(&visits);
                let source = Arc::new(RecordingSource::default());
                let mut lighthouse = Lighthouse::new()
                    .schema_sdl(format!(
                        r#"input Item @validator(class: "ItemRules") {{ email: String @rules(apply: ["email"]) }}
                        type Query {{
                            checked(groups: [[Item!]!]!, sibling: Item{}): Boolean
                                @field(resolver: "Checked") @validator(class: "FieldRules")
                            healthy: Boolean! @field(resolver: "Healthy")
                        }}"#,
                        key_argument(with_key)
                    ))
                    .validator("ItemRules", move |row| {
                        inputs.lock().unwrap().push(row["email"].clone());
                        let rule = if row["email"] == "ok@example.com" {
                            "email"
                        } else {
                            rule
                        };
                        vec![("email".to_owned(), vec![rule.to_owned()])]
                    })
                    .validator("FieldRules", move |_| {
                        fields.lock().unwrap().push(json!("field"));
                        Vec::new()
                    })
                    .resolver("Checked", move |_| {
                        resolvers.lock().unwrap().push(json!("resolver"));
                        async { Ok(json!(true)) }
                    })
                    .resolver("Healthy", |_| async { Ok(json!(true)) });
                lighthouse.settings_mut().debug = debug;
                let graphql = GraphQL::build(lighthouse).unwrap();
                let response = graphql
                    .execute_json(
                        request(
                            variables,
                            r#"{ alias: checked(groups: [[{email: "ok@example.com"}], [{email: "input_private_marker"}, {email: "unvisited"}]], sibling: {email: "unvisited_sibling"}) healthy }"#,
                            "query($groups: [[Item!]!]!, $sibling: Item) { alias: checked(groups: $groups, sibling: $sibling) healthy }",
                            json!({"groups": [[{"email": "ok@example.com"}], [{"email": "input_private_marker"}, {"email": "unvisited"}]], "sibling": {"email": "unvisited_sibling"}}),
                        ),
                        Context::new(source.clone()),
                    )
                    .await;
                assert_eq!(
                    *visits.lock().unwrap(),
                    [json!("ok@example.com"), json!("input_private_marker")]
                );
                assert!(
                    source.validations.lock().unwrap().is_empty(),
                    "parsing must finish before backend validation"
                );
                assert_eq!(response["data"], json!({"alias": null, "healthy": true}));
                assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                let error = &response["errors"][0];
                assert_eq!(error["message"], "Internal server error");
                assert_eq!(error["path"], json!(["alias"]));
                if debug {
                    assert_eq!(
                        error["extensions"],
                        json!({"debugMessage": "A registered validator returned an unsupported or malformed validation rule."})
                    );
                } else {
                    assert!(error.get("extensions").is_none());
                }
                assert!(!response.to_string().contains("private_marker"));
                assert!(!response.to_string().contains("between"));
            }
        }
    }
}

#[tokio::test]
async fn nested_malformed_callbacks_without_where_key_fail_closed() {
    malformed_callbacks(false).await;
}

#[tokio::test]
async fn nested_malformed_callbacks_with_where_key_fail_closed() {
    malformed_callbacks(true).await;
}

#[tokio::test]
async fn nested_non_null_coercion_stops_before_validation_and_resolver() {
    for with_key in [false, true] {
        let visits = Arc::new(Mutex::new(Vec::new()));
        let inputs = Arc::clone(&visits);
        let resolvers = Arc::clone(&visits);
        let source = Arc::new(RecordingSource::default());
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    r#"input Item @validator(class: "ItemRules") {{ email: String }}
                    type Query {{ checked(groups: [[Item!]!]!{}): Boolean @field(resolver: "Checked") }}"#,
                    key_argument(with_key)
                ))
                .validator("ItemRules", move |_| {
                    inputs.lock().unwrap().push("input");
                    Vec::new()
                })
                .resolver("Checked", move |_| {
                    resolvers.lock().unwrap().push("resolver");
                    async { Ok(json!(true)) }
                }),
        )
        .unwrap();
        for variables in [false, true] {
            for (literal, values) in [
                ("{ checked }", json!({})),
                ("{ checked(groups: null) }", json!({"groups": null})),
                ("{ checked(groups: [null]) }", json!({"groups": [null]})),
                ("{ checked(groups: [[null]]) }", json!({"groups": [[null]]})),
            ] {
                let response = graphql
                    .execute_json(
                        request(
                            variables,
                            literal,
                            "query($groups: [[Item!]!]!) { checked(groups: $groups) }",
                            values,
                        ),
                        Context::new(source.clone()),
                    )
                    .await;
                assert!(!response["errors"].as_array().unwrap().is_empty());
                assert!(visits.lock().unwrap().is_empty());
                assert!(source.validations.lock().unwrap().is_empty());
            }
        }
    }
}

#[test]
fn invalid_nested_sdl_rules_reject_schema_before_any_request() {
    for rule in ["unsupported_private_marker:parameter_private_marker", "between:1"] {
        let lighthouse = Lighthouse::new()
            .schema_sdl(format!(
                r#"input Item {{ email: String @rules(apply: ["email", "{rule}"]) }}
                type Query {{ checked(groups: [[Item]]): Boolean @field(resolver: "Checked") }}"#
            ))
            .resolver("Checked", |_| async { panic!("invalid schema must never resolve") });
        assert!(GraphQL::build(lighthouse).is_err());
    }
}

/// An actual model-read plan, so `@whereKey` enables its filter/coercion path.
#[derive(Default)]
struct ModelSource {
    boundary: RecordingSource,
    selections: Mutex<Vec<QuerySpec>>,
}

impl DataSource for ModelSource {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<Row>>> {
        self.selections.lock().unwrap().push(query);
        Box::pin(async { Ok(vec![json!({"id": 1}).as_object().unwrap().clone()]) })
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<(Value, Value)>>> {
        panic!("model read must not aggregate")
    }

    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, laravel_lighthouse::Result<Vec<MutationOutput>>> {
        panic!("model read must not mutate")
    }

    fn validate(&self, rules: Vec<FieldRules>, input: Row) -> BoxFuture<'_, laravel_lighthouse::Result<()>> {
        self.boundary.validate(rules, input)
    }
}

#[tokio::test]
async fn nested_model_reads_with_and_without_where_key_preserve_validation_fencing() {
    for with_key in [false, true] {
        for variables in [false, true] {
            for rule in [
                "email",
                "unsupported_private_marker:parameter_private_marker",
                "between:1",
            ] {
                let visits = Arc::new(Mutex::new(Vec::new()));
                let inputs = Arc::clone(&visits);
                let source = Arc::new(ModelSource::default());
                let graphql = GraphQL::build(
                    Lighthouse::new()
                        .schema_sdl(format!(
                            r#"input Item @validator(class: "ItemRules") {{ email: String }}
                            type Query {{ checked(groups: [[Item!]!]!{}): [Record!] @all }}
                            type Record {{ id: ID! }}"#,
                            key_argument(with_key)
                        ))
                        .validator("ItemRules", move |row| {
                            inputs.lock().unwrap().push(row["email"].clone());
                            let rule = if row["email"] == "first@example.com" {
                                "email"
                            } else {
                                rule
                            };
                            vec![("email".to_owned(), vec![rule.to_owned()])]
                        }),
                )
                .unwrap();
                let key = if with_key { ", id: \"1\"" } else { "" };
                let literal = format!(
                    r#"{{ alias: checked(groups: [[{{email: "first@example.com"}}], [{{email: "second@example.com"}}, {{email: "third@example.com"}}]]{key}) {{ id }} }}"#
                );
                let query = format!("query($groups: [[Item!]!]!) {{ alias: checked(groups: $groups{key}) {{ id }} }}");
                let response = graphql
                    .execute_json(
                        request(
                            variables,
                            &literal,
                            &query,
                            json!({"groups": [[{"email": "first@example.com"}], [{"email": "second@example.com"}, {"email": "third@example.com"}]]}),
                        ),
                        Context::new(source.clone()),
                    )
                    .await;
                if rule == "email" {
                    assert_eq!(response, json!({"data": {"alias": [{"id": "1"}]}}));
                    assert_eq!(visits.lock().unwrap().len(), 3);
                    assert_eq!(source.selections.lock().unwrap().len(), 1);
                    let validations = source.boundary.validations.lock().unwrap();
                    assert_eq!(validations.len(), 1);
                    assert_eq!(
                        validations[0]
                            .iter()
                            .map(|field| field.path.as_str())
                            .collect::<Vec<_>>(),
                        ["groups.0.0.email", "groups.1.0.email", "groups.1.1.email"]
                    );
                } else {
                    assert_eq!(
                        *visits.lock().unwrap(),
                        [json!("first@example.com"), json!("second@example.com")]
                    );
                    assert!(source.selections.lock().unwrap().is_empty());
                    assert!(source.boundary.validations.lock().unwrap().is_empty());
                    assert_eq!(response["data"], json!({"alias": null}));
                    assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                    assert_eq!(response["errors"][0]["message"], "Internal server error");
                    assert_eq!(response["errors"][0]["path"], json!(["alias"]));
                    assert!(!response.to_string().contains("private_marker"));
                    assert!(!response.to_string().contains("between"));
                }
            }
        }
    }
}

async fn implicit_attribute_callbacks(list: bool, malformed: bool) {
    for variables in [false, true] {
        for debug in [false, true] {
            let visits = Arc::new(Mutex::new(Vec::new()));
            let inputs = Arc::clone(&visits);
            let source = Arc::new(RecordingSource::default());
            let stored = if list { json!(["stored"]) } else { json!("stored") };
            let parent_value = stored.clone();
            let mut lighthouse = Lighthouse::new()
                .schema_sdl(format!(
                    r#"input RuleItem @validator(class: "ItemRules") {{ email: String }}
                    type Query {{ item: Payload! @field(resolver: "Item") }}
                    type Payload {{ value(groups: [[RuleItem]]): {} plain: String! }}"#,
                    if list { "[String!]" } else { "String" }
                ))
                .validator("ItemRules", move |row| {
                    inputs.lock().unwrap().push(row["email"].clone());
                    let rule = if malformed && row["email"] == "input_private_marker" {
                        "between:1"
                    } else {
                        "email"
                    };
                    vec![("email".to_owned(), vec![rule.to_owned()])]
                })
                .resolver("Item", move |_| {
                    let value = parent_value.clone();
                    async move { Ok(json!({"value": value, "plain": "plain-stored"})) }
                });
            lighthouse.settings_mut().debug = debug;
            let graphql = GraphQL::build(lighthouse).unwrap();
            let response = graphql.execute_json(
                request(variables,
                    r#"{ parent: item { alias: value(groups: [[{email: "ok@example.com"}], [{email: "input_private_marker"}, {email: "later@example.com"}]]) sibling: plain } }"#,
                    "query($groups: [[RuleItem]]) { parent: item { alias: value(groups: $groups) sibling: plain } }",
                    json!({"groups": [[{"email": "ok@example.com"}], [{"email": "input_private_marker"}, {"email": "later@example.com"}]]})),
                Context::new(source.clone()),
            ).await;
            if malformed {
                assert_eq!(
                    *visits.lock().unwrap(),
                    [json!("ok@example.com"), json!("input_private_marker")]
                );
                assert!(source.validations.lock().unwrap().is_empty());
                assert_eq!(
                    response["data"],
                    json!({"parent": {"alias": null, "sibling": "plain-stored"}})
                );
                assert_eq!(response["errors"].as_array().unwrap().len(), 1);
                let error = &response["errors"][0];
                assert_eq!(error["message"], "Internal server error");
                assert_eq!(error["path"], json!(["parent", "alias"]));
                if debug {
                    assert_eq!(
                        error["extensions"],
                        json!({"debugMessage": "A registered validator returned an unsupported or malformed validation rule."})
                    );
                } else {
                    assert!(error.get("extensions").is_none());
                }
                assert!(!response.to_string().contains("private_marker"));
                assert!(!response.to_string().contains("between"));
            } else {
                assert_eq!(
                    *visits.lock().unwrap(),
                    [
                        json!("ok@example.com"),
                        json!("input_private_marker"),
                        json!("later@example.com")
                    ]
                );
                assert_eq!(
                    response,
                    json!({"data": {"parent": {"alias": stored, "sibling": "plain-stored"}}})
                );
                let validations = source.validations.lock().unwrap();
                assert_eq!(validations.len(), 1);
                assert_eq!(
                    validations[0]
                        .iter()
                        .map(|field| field.path.as_str())
                        .collect::<Vec<_>>(),
                    ["groups.0.0.email", "groups.1.0.email", "groups.1.1.email"]
                );
            }
        }
    }
}

#[tokio::test]
async fn implicit_scalar_attribute_rejects_malformed_nested_callback() {
    implicit_attribute_callbacks(false, true).await;
}

#[tokio::test]
async fn implicit_list_attribute_rejects_malformed_nested_callback() {
    implicit_attribute_callbacks(true, true).await;
}

#[tokio::test]
async fn implicit_scalar_attribute_validates_before_returning_stored_value() {
    implicit_attribute_callbacks(false, false).await;
}

#[tokio::test]
async fn implicit_list_attribute_validates_before_returning_stored_value() {
    implicit_attribute_callbacks(true, false).await;
}

#[cfg(feature = "laravel")]
mod http {
    use laravel::config::database::ConnectionConfig;
    use laravel::testing::prelude::*;
    use laravel_lighthouse::{AssertsGraphQL, LighthouseServiceProvider, MakesGraphQLRequests};

    use super::*;

    #[laravel::test]
    async fn implicit_attribute_enforces_sdl_only_nested_rules_over_http() {
        let provider = LighthouseServiceProvider::new(
            Lighthouse::new()
                .schema_sdl(
                    r#"input RuleItem { email: String @rules(apply: ["required", "email"]) }
                    type Query { item: Payload! @field(resolver: "Item") }
                    type Payload { value(groups: [[RuleItem]]): String plain: String! }"#,
                )
                .resolver("Item", |_| async {
                    Ok(json!({"value": "stored", "plain": "plain-stored"}))
                }),
        );
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_DEBUG", "false"),
                ("CACHE_STORE", "memory"),
                ("SESSION_DRIVER", "memory"),
                ("QUEUE_CONNECTION", "sync"),
                ("BROADCAST_CONNECTION", "discard"),
                ("WORKFLOW_STORE", "memory"),
                ("FEATURE_STORE", "memory"),
                ("OTEL_SDK_DISABLED", "true"),
            ])
            .with_config(|config, _| {
                config.database.default = "nested_attribute".into();
                let mut connection = ConnectionConfig::new("sqlite::memory:");
                connection.max_connections = 1;
                config.database.add_connection("nested_attribute", connection);
            })
            .with_providers(move |providers| {
                providers.add(provider);
            })
            .create();
        for variables in [false, true] {
            let response = if variables {
                app.graphql_with(
                    "query($groups: [[RuleItem]]) { parent: item { alias: value(groups: $groups) sibling: plain } }",
                    json!({"groups": [[{"email": "ok@example.com"}], [{"email": "bad"}, {}]]}),
                )
                .await
            } else {
                app.graphql(r#"{ parent: item { alias: value(groups: [[{email: "ok@example.com"}], [{email: "bad"}, {}]]) sibling: plain } }"#).await
            };
            response
                .assert_graphql_validation_keys(&["groups.1.0.email", "groups.1.1.email"])
                .assert_json_path("data", json!({"parent": {"alias": null, "sibling": "plain-stored"}}));
            assert_eq!(response.json()["errors"].as_array().unwrap().len(), 1);
            assert_eq!(response.json()["errors"][0]["path"], json!(["parent", "alias"]));
            app.graphql(r#"{ item { value(groups: [[{email: "ok@example.com"}]]) plain } }"#)
                .await
                .assert_graphql_ok()
                .assert_json_path("data", json!({"item": {"value": "stored", "plain": "plain-stored"}}));
        }
    }

    #[laravel::test]
    async fn nested_registered_and_sdl_rules_enforce_indexed_failures_over_http() {
        for with_key in [false, true] {
            let visits = Arc::new(Mutex::new(Vec::new()));
            let inputs = Arc::clone(&visits);
            let fields = Arc::clone(&visits);
            let resolvers = Arc::clone(&visits);
            let provider = LighthouseServiceProvider::new(
                Lighthouse::new()
                    .schema_sdl(format!(
                        r#"input Item @validator(class: "ItemRules") {{
                            email: String
                            label: String @rules(apply: ["min:3"])
                        }}
                        type Query {{
                            checked(groups: [[Item!]!]!{}): Boolean @field(resolver: "Checked") @validator(class: "FieldRules")
                            healthy: Boolean! @field(resolver: "Healthy")
                        }}"#,
                        key_argument(with_key)
                    ))
                    .validator("ItemRules", move |row| {
                        inputs.lock().unwrap().push(row.get("email").cloned().unwrap_or(Value::Null));
                        vec![("email".to_owned(), vec!["required".to_owned(), "email".to_owned()])]
                    })
                    .validator("FieldRules", move |_| {
                        fields.lock().unwrap().push(json!("field"));
                        Vec::new()
                    })
                    .resolver("Checked", move |_| {
                        resolvers.lock().unwrap().push(json!("resolver"));
                        async { Ok(json!(true)) }
                    })
                    .resolver("Healthy", |_| async { Ok(json!(true)) }),
            );
            let app = Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([
                    ("APP_DEBUG", "false"),
                    ("CACHE_STORE", "memory"),
                    ("SESSION_DRIVER", "memory"),
                    ("QUEUE_CONNECTION", "sync"),
                    ("BROADCAST_CONNECTION", "discard"),
                    ("WORKFLOW_STORE", "memory"),
                    ("FEATURE_STORE", "memory"),
                    ("OTEL_SDK_DISABLED", "true"),
                ])
                .with_config(|config, _| {
                    config.database.default = "nested_validation".into();
                    let mut connection = ConnectionConfig::new("sqlite::memory:");
                    connection.max_connections = 1;
                    config.database.add_connection("nested_validation", connection);
                })
                .with_providers(move |providers| {
                    providers.add(provider);
                })
                .create();
            for variables in [false, true] {
                let response = if variables {
                    app.graphql_with(
                        "query($groups: [[Item!]!]!) { alias: checked(groups: $groups) healthy }",
                        json!({"groups": [[{"email": "bad"}], [{"email": "ok@example.com"}, {"label": "x"}]]}),
                    )
                    .await
                } else {
                    app.graphql(r#"{ alias: checked(groups: [[{email: "bad"}], [{email: "ok@example.com"}, {label: "x"}]]) healthy }"#).await
                };
                response
                    .assert_graphql_validation_keys(&["groups.0.0.email", "groups.1.1.email", "groups.1.1.label"])
                    .assert_json_path("data", json!({"alias": null, "healthy": true}));
                assert_eq!(response.json()["errors"].as_array().unwrap().len(), 1);
                assert_eq!(response.json()["errors"][0]["path"], json!(["alias"]));
                assert_eq!(
                    *visits.lock().unwrap(),
                    [json!("bad"), json!("ok@example.com"), Value::Null, json!("field")]
                );
                visits.lock().unwrap().clear();
                app.graphql(r#"{ checked(groups: [[{email: "ok@example.com", label: "good"}]]) }"#)
                    .await
                    .assert_graphql_ok()
                    .assert_json_path("data.checked", true);
                assert_eq!(
                    *visits.lock().unwrap(),
                    [json!("ok@example.com"), json!("field"), json!("resolver")]
                );
                visits.lock().unwrap().clear();
            }
        }
    }
}
