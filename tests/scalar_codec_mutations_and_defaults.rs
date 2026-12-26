//! Scalar codecs parse the arguments that are present and leave omissions, defaults and writes alone.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, Condition, QuerySpec};
use laravel_lighthouse::rules::FieldRules;
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{
    Context, DataSource, Error, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row, ScalarCodec,
    Variables,
};
use serde_json::{Value as Json, json};

#[derive(Default)]
struct Probe {
    writes: Mutex<Vec<Mutation>>,
    queries: Mutex<Vec<QuerySpec>>,
    validations: Mutex<Vec<Vec<FieldRules>>>,
    reject_rules: bool,
}

impl DataSource for Probe {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async move {
            self.queries.lock().unwrap().push(query);
            Ok(vec![
                json!({"id":7,"name":"stored","visible":true})
                    .as_object()
                    .unwrap()
                    .clone(),
            ])
        })
    }
    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
        Box::pin(async { Ok(vec![(Json::Null, json!(1))]) })
    }
    fn mutate(&self, mutations: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        Box::pin(async move {
            self.writes.lock().unwrap().extend(mutations.clone());
            Ok(mutations
                .into_iter()
                .map(|mutation| match mutation {
                    Mutation::Create { key, mut values, .. } | Mutation::Upsert { key, mut values, .. } => {
                        values.entry(key).or_insert(json!(7));
                        MutationOutput::One(Some(values))
                    }
                    Mutation::Update {
                        key, id, mut values, ..
                    } => {
                        values.insert(key, id);
                        MutationOutput::One(Some(values))
                    }
                    Mutation::Delete { .. } | Mutation::Restore { .. } => {
                        MutationOutput::Many(vec![json!({"id":7}).as_object().unwrap().clone()])
                    }
                    Mutation::Insert { .. } | Mutation::UpdateWhere { .. } => MutationOutput::Affected(1),
                })
                .collect())
        })
    }
    fn validate(&self, rules: Vec<FieldRules>, _: Row) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let paths = rules
                .iter()
                .map(|rule| (rule.path.clone(), vec!["Rejected by fixture".into()]))
                .collect();
            self.validations.lock().unwrap().push(rules);
            if self.reject_rules {
                Err(Error::validation(paths))
            } else {
                Ok(())
            }
        })
    }
}

fn context() -> Context {
    Context::new(Arc::new(Probe::default()))
}

fn codec(parses: Arc<AtomicUsize>, serializes: Arc<AtomicUsize>) -> ScalarCodec {
    ScalarCodec::new(
        move |wire| {
            parses.fetch_add(1, Ordering::SeqCst);
            match wire {
                Value::String(value) => value
                    .strip_prefix("in:")
                    .and_then(|value| value.parse::<i64>().ok())
                    .map(Json::from)
                    .ok_or_else(|| Error::client("Expected in:integer")),
                _ => Err(Error::client("Expected in:integer")),
            }
        },
        move |domain| {
            serializes.fetch_add(1, Ordering::SeqCst);
            domain
                .as_i64()
                .map(|value| Value::String(format!("out:{value}")))
                .ok_or_else(|| Error::internal("private_scalar_domain_marker"))
        },
    )
}

fn safe_error(response: &Json, path: Json, message: &str) {
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{response}");
    assert_eq!(errors[0]["path"], path);
    assert_eq!(errors[0]["message"], message);
    assert_eq!(errors[0]["locations"].as_array().unwrap().len(), 1);
    assert!(errors[0].get("extensions").is_none(), "{response}");
    assert!(!response.to_string().contains("private_scalar_domain_marker"));
}

#[tokio::test]
async fn stored_scalar_and_list_arguments_cannot_bypass_typed_input_or_guards() {
    let parses = Arc::new(AtomicUsize::new(0));
    let serializes = Arc::new(AtomicUsize::new(0));
    let graph = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        scalar Encoded
        type Query { node: Node! @field(resolver: "Node") }
        type Node {
            name(token: Encoded!): String
            names(token: Encoded!): [String]
            guarded(token: Encoded!): String @guard
            plain: Encoded
        }
    "#,
            )
            .scalar_codec("Encoded", codec(parses.clone(), serializes.clone()))
            .resolver("Node", |_| async {
                Ok(json!({"name":"stored","names":["one","two"],"guarded":"secret","plain":42}))
            }),
    )
    .unwrap();
    for (field, expected) in [("name", json!("stored")), ("names", json!(["one", "two"]))] {
        let before = parses.load(Ordering::SeqCst);
        let rejected = graph
            .execute_json(format!("{{ node {{ alias: {field}(token: 7) plain }} }}"), context())
            .await;
        assert_eq!(rejected["data"], json!({"node":{"alias":null,"plain":"out:42"}}));
        safe_error(&rejected, json!(["node", "alias"]), "Expected in:integer");
        assert_eq!(parses.load(Ordering::SeqCst) - before, 1);
        let valid = graph
            .execute_json(format!(r#"{{ node {{ alias: {field}(token: "in:7") }} }}"#), context())
            .await;
        assert_eq!(valid, json!({"data":{"node":{"alias":expected}}}));
        assert_eq!(parses.load(Ordering::SeqCst) - before, 2);
    }
    assert_eq!(
        serializes.load(Ordering::SeqCst),
        2,
        "stored scalar output serializes once per selected leaf"
    );
    let before = parses.load(Ordering::SeqCst);
    let denied = graph
        .execute_json(r#"{ node { alias: guarded(token: "in:7") } }"#, context())
        .await;
    assert_eq!(denied["data"], json!({"node":{"alias":null}}));
    assert_eq!(denied["errors"].as_array().unwrap().len(), 1);
    assert_eq!(denied["errors"][0]["message"], "Unauthenticated.");
    assert_eq!(denied["errors"][0]["path"], json!(["node", "alias"]));
    assert_eq!(parses.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn stored_attribute_checks_nested_rules_without_a_codec() {
    let source = Arc::new(Probe {
        reject_rules: true,
        ..Probe::default()
    });

    let graph = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"
        input RuleInput { value: String @rules(apply: ["min:3"]) }
        type Query { node: Node! @field(resolver: "Node") }
        type Node { name(input: RuleInput!): String names(input: RuleInput!): [String] }
    "#,
            )
            .resolver("Node", |_| async { Ok(json!({"name":"stored","names":["one"]})) }),
    )
    .unwrap();
    for field in ["name", "names"] {
        let response = graph
            .execute_json(
                format!(r#"{{ node {{ alias: {field}(input: {{value:"x"}}) }} }}"#),
                Context::new(source.clone()),
            )
            .await;
        assert_eq!(response["data"], json!({"node":{"alias":null}}));
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
        assert_eq!(response["errors"][0]["path"], json!(["node", "alias"]));
        assert_eq!(
            response["errors"][0]["extensions"]["validation"],
            json!({"input.value":["Rejected by fixture"]})
        );
    }
    let validations = source.validations.lock().unwrap();
    assert_eq!(validations.len(), 2);
    assert!(
        validations
            .iter()
            .all(|rules| rules.len() == 1 && rules[0].path == "input.value")
    );
}

#[tokio::test]
async fn only_defaults_that_apply_without_a_codec_are_parsed() {
    for typed in [false, true] {
        let parses = Arc::new(AtomicUsize::new(0));
        let mut builder = Lighthouse::new()
            .schema_sdl(
                r#"
                scalar Encoded
                scalar Mixed
                input Item { size: Int = 5 token: Encoded = "in:7" }
                type Query {
                    value(input: Item = {token: "in:7"}): Mixed @field(resolver: "Value")
                    guarded(input: Item = {token: "in:7"}): Mixed @guard @field(resolver: "Value")
                }
                "#,
            )
            .resolver("Value", |info| async move { Ok(json!(info.args)) });
        if typed {
            builder = builder.scalar_codec("Encoded", codec(parses.clone(), Arc::default()));
        }
        let graph = GraphQL::build(builder).unwrap();
        let token = if typed { json!(7) } else { json!("in:7") };
        for (query, expected, parsed) in [
            ("{ value }", json!({"input":{"token":token}}), 1),
            ("query($v: Item) { value(input: $v) }", json!({"input":null}), 0),
            ("{ value(input: null) }", json!({"input":null}), 0),
            ("{ value(input: {}) }", json!({"input":{}}), 0),
            ("{ value(input: {token: null}) }", json!({"input":{"token":null}}), 0),
            (
                r#"{ value(input: {token: "in:7"}) }"#,
                json!({"input":{"token":token}}),
                1,
            ),
        ] {
            let before = parses.load(Ordering::SeqCst);
            assert_eq!(
                graph.execute_json(query, context()).await,
                json!({"data":{"value":expected}}),
                "typed={typed} {query}"
            );
            assert_eq!(
                parses.load(Ordering::SeqCst) - before,
                if typed { parsed } else { 0 },
                "{query}"
            );
        }
        let before = parses.load(Ordering::SeqCst);
        let denied = graph.execute_json("{ guarded }", context()).await;
        assert_eq!(denied["errors"][0]["message"], "Unauthenticated.");
        assert_eq!(parses.load(Ordering::SeqCst), before);
    }
}

#[tokio::test]
async fn a_codec_does_not_rerun_the_check_of_another_scalar() {
    let counts = Arc::new(AtomicUsize::new(0));
    let mut deltas = Vec::new();
    for typed in [false, true] {
        let counter = counts.clone();
        let mut builder = Lighthouse::new()
            .schema_sdl(
                r#"scalar Legacy scalar Encoded
            input Supplied { legacy: Legacy token: Encoded }
            type Query { value(input:Supplied!):Int @field(resolver:"Value") }"#,
            )
            .scalar("Legacy", move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
                true
            })
            .resolver("Value", |_| async { Ok(json!(1)) });
        if typed {
            builder = builder.scalar_codec(
                "Encoded",
                codec(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))),
            );
        }
        let graph = GraphQL::build(builder).unwrap();
        let before = counts.load(Ordering::SeqCst);
        let response = graph
            .execute_json(r#"{ value(input:{legacy:"allowed",token:"in:7"}) }"#, context())
            .await;
        assert_eq!(response, json!({"data":{"value":1}}));
        deltas.push(counts.load(Ordering::SeqCst) - before);
    }
    assert!(deltas[0] > 0);
    assert_eq!(deltas[1], deltas[0], "a codec on another scalar reran the scalar check");
}

#[tokio::test]
async fn keyed_update_preserves_omitted_attributes_with_and_without_scalar_codecs() {
    for typed in [false, true] {
        let parses = Arc::new(AtomicUsize::new(0));
        let mut builder = Lighthouse::new()
            .schema_sdl(
                r#"
                scalar Encoded
                scalar Mixed
                input Edit { title: String = "default-title" votes: Int token: Encoded }
                type Post { id: ID! }
                type Query { inspect(input: Edit!): Mixed @field(resolver: "Inspect") }
                type Mutation { change(id: ID! @whereKey, input: Edit! @spread): Post! @update }
                "#,
            )
            .resolver("Inspect", |info| async move { Ok(info.args["input"].clone()) });
        if typed {
            builder = builder.scalar_codec("Encoded", codec(parses.clone(), Arc::new(AtomicUsize::new(0))));
        }
        let graph = GraphQL::build(builder).unwrap();
        for (query, variables, expected) in [
            (
                "mutation { change(id: 7, input: {votes: 22}) { id } }",
                json!({}),
                json!({"votes":22}),
            ),
            (
                "mutation($input: Edit!) { change(id: 7, input: $input) { id } }",
                json!({"input":{"votes":22}}),
                json!({"votes":22}),
            ),
            (
                "mutation { change(id: 7, input: {votes: 22, title: null}) { id } }",
                json!({}),
                json!({"votes":22,"title":null}),
            ),
            (
                "mutation { change(id: 7, input: {votes: 22, title: \"default-title\"}) { id } }",
                json!({}),
                json!({"votes":22,"title":"default-title"}),
            ),
            (
                "mutation($input: Edit!) { change(id: 7, input: $input) { id } }",
                json!({"input":{"votes":22,"title":"supplied","token":"in:8"}}),
                if typed {
                    json!({"votes":22,"title":"supplied","token":8})
                } else {
                    json!({"votes":22,"title":"supplied","token":"in:8"})
                },
            ),
        ] {
            let source = Arc::new(Probe::default());
            let response = graph
                .execute_json(
                    Request::new(query).variables(Variables::from_json(variables)),
                    Context::new(source.clone()),
                )
                .await;
            assert_eq!(response, json!({"data":{"change":{"id":"7"}}}), "typed={typed} {query}");
            let writes = source.writes.lock().unwrap();
            assert_eq!(writes.len(), 1, "typed={typed}: {writes:?}");
            let (table, values) = write_values(&writes[0]);
            assert_eq!(table, "posts");
            assert_eq!(Json::Object(values.clone()), expected, "typed={typed} {query}");
        }
        assert_eq!(parses.load(Ordering::SeqCst), usize::from(typed));
        for request in [
            Request::new("{ inspect(input: {}) }"),
            Request::new("query($input: Edit!) { inspect(input: $input) }")
                .variables(Variables::from_json(json!({"input":{}}))),
        ] {
            assert_eq!(
                graph.execute_json(request, context()).await,
                json!({"data":{"inspect":{}}}),
                "a custom resolver received an omitted default, typed={typed}"
            );
        }
    }
}

fn write_values(mutation: &Mutation) -> (&str, &Row) {
    match mutation {
        Mutation::Create { table, values, .. }
        | Mutation::Update { table, values, .. }
        | Mutation::Upsert { table, values, .. } => (table, values),
        _ => panic!("unexpected write: {mutation:?}"),
    }
}

#[tokio::test]
async fn model_mutation_defaults_never_manufacture_nested_writes_or_scope_opt_outs() {
    for action in ["create", "update", "upsert", "createMany", "updateMany", "upsertMany"] {
        let bulk = action.ends_with("Many");
        let argument = if bulk {
            "inputs:[UserInput!]!"
        } else {
            "input:UserInput! @spread"
        };
        let output = if bulk { "[User!]!" } else { "User!" };
        let graph = GraphQL::build(Lighthouse::new().schema_sdl(format!(r#"
            scalar Encoded
            type Query {{ users:[User!]! @all }}
            type User {{ id:ID! posts:[Post!]! @hasMany }}
            type Post {{ id:ID! user_id:ID title:String comments:[Comment!]! @hasMany }}
            type Comment {{ id:ID! post_id:ID body:String }}
            input CommentInput {{ body:String }}
            input CommentOps {{ create:CommentInput }}
            input PostInput {{ title:String = "ordinary-post" comments:CommentOps = {{create:{{body:"default-grandchild"}}}} }}
            input PostOps {{ create:PostInput = {{title:"default-post"}} }}
            input Group {{ posts:PostOps = {{create:{{title:"default-nest"}}}} }}
            input UserInput {{ id:ID = 7 name:String = "ordinary-root" token:Encoded = "in:7"
                posts:PostOps = {{create:{{title:"default-post"}}}}
                group:Group @nest bypass:Boolean = true @withoutGlobalScopes(names:["visible"]) }}
            type Mutation {{ save({argument}):{output} @{action} }}
        "#)).scalar_codec("Encoded", codec(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))))
            .global_scope("User", "visible", |query| query.conditions.push(Condition::eq("visible", true)))).unwrap();
        let supplied = if bulk {
            r#"inputs:[{id:7,token:"in:7",group:{}}]"#
        } else {
            r#"input:{id:7,token:"in:7",group:{}}"#
        };
        let source = Arc::new(Probe::default());
        let response = graph
            .execute_json(
                format!("mutation {{ save({supplied}) {{ id }} }}"),
                Context::new(source.clone()),
            )
            .await;
        assert!(response.get("errors").is_none(), "{action}: {response}");
        {
            let writes = source.writes.lock().unwrap();
            assert_eq!(writes.len(), 1, "{action}: {writes:?}");
            let (table, values) = write_values(&writes[0]);
            assert_eq!(table, "users");
            assert_eq!(values["token"], json!(7));
            for key in ["name", "posts", "bypass"] {
                assert!(!values.contains_key(key), "{action}: {values:?}");
            }
        }
        for query in source
            .queries
            .lock()
            .unwrap()
            .iter()
            .filter(|query| query.table == "users")
        {
            assert!(
                query.conditions.contains(&Condition::eq("visible", true)),
                "scope default opted out: {query:?}"
            );
        }
        if bulk {
            continue;
        } // Existing bulk resolver writes rows, not nested relation operations.
        for (arguments, variables, expected_posts) in [
            ("input:{id:7,posts:null}", json!({}), 0),
            ("input:{id:7,posts:{}}", json!({}), 0),
            ("input:{id:7,posts:$p}", json!({}), 0),
            ("input:{id:7,posts:{create:{title:\"explicit\"}}}", json!({}), 1),
            ("input:{id:7,group:{posts:{create:{title:\"explicit\"}}}}", json!({}), 1),
        ] {
            let source = Arc::new(Probe::default());
            let query = if arguments.contains('$') {
                format!("mutation($p:PostOps) {{ save({arguments}) {{ id }} }}")
            } else {
                format!("mutation {{ save({arguments}) {{ id }} }}")
            };
            let response = graph
                .execute_json(
                    Request::new(query).variables(Variables::from_json(variables)),
                    Context::new(source.clone()),
                )
                .await;
            assert!(response.get("errors").is_none(), "{action} {arguments}: {response}");
            let writes = source.writes.lock().unwrap();
            assert_eq!(writes.len(), 1 + expected_posts, "{action} {arguments}: {writes:?}");
            assert_eq!(
                writes
                    .iter()
                    .filter(|mutation| write_values(mutation).0 == "posts")
                    .count(),
                expected_posts
            );
            assert!(!writes.iter().any(|mutation| write_values(mutation).0 == "comments"));
            if expected_posts == 1 {
                let (_, post) = writes
                    .iter()
                    .map(write_values)
                    .find(|(table, _)| *table == "posts")
                    .unwrap();
                assert_eq!(post["title"], json!("explicit"));
                assert_eq!(post["user_id"], json!(7));
            }
        }
    }
}

#[tokio::test]
async fn custom_handler_singleton_shape_is_unchanged_by_unrelated_codec_work() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut payloads = Vec::new();
    let mut array_payloads = Vec::new();
    for typed in [false, true] {
        let seen = captured.clone();
        let mut builder = Lighthouse::new()
            .schema_sdl(
                r#"
            scalar Encoded
            input WhereConditions { column:String operator:SQLOperator value:Mixed AND:[WhereConditions!] }
            type Query { probe(custom:_ @whereConditions(handler:"Custom"), token:Encoded):[Post!]! @all }
            type Post { id:ID! }
        "#,
            )
            .builder_method("Custom", move |_, payload| seen.lock().unwrap().push(payload.clone()));
        if typed {
            builder = builder.scalar_codec(
                "Encoded",
                codec(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))),
            );
        }
        let graph = GraphQL::build(builder).unwrap();
        for request in [
            Request::new(r#"{ probe(custom:{AND:{column:" id ",operator:EQ,value:7}},token:"in:7") {id} }"#),
            Request::new("query($w:WhereConditions){probe(custom:$w,token:\"in:7\"){id}}").variables(
                Variables::from_json(json!({"w":{"AND":{"column":" id ","operator":"EQ","value":7}}})),
            ),
        ] {
            let before = captured.lock().unwrap().len();
            let response = graph.execute_json(request, context()).await;
            assert!(response.get("errors").is_none(), "{response}");
            let values = captured.lock().unwrap();
            assert_eq!(values.len(), before + 1);
            let payload = values.last().unwrap().clone();
            assert!(payload["AND"].is_object(), "custom subtree was wrapped: {payload}");
            payloads.push(payload);
        }
        for request in [
            Request::new(r#"{ probe(custom:{AND:[{column:" id ",operator:EQ,value:7}]},token:"in:7") {id} }"#),
            Request::new("query($w:WhereConditions){probe(custom:$w,token:\"in:7\"){id}}").variables(
                Variables::from_json(json!({"w":{"AND":[{"column":" id ","operator":"EQ","value":7}]}})),
            ),
        ] {
            let before = captured.lock().unwrap().len();
            let response = graph.execute_json(request, context()).await;
            assert!(response.get("errors").is_none(), "{response}");
            let values = captured.lock().unwrap();
            assert_eq!(values.len(), before + 1);
            let payload = values.last().unwrap().clone();
            assert!(payload["AND"].is_array(), "explicit array shape changed: {payload}");
            array_payloads.push(payload);
        }
    }
    assert_eq!(payloads.len(), 4);
    assert!(payloads.iter().all(|payload| payload == &payloads[0]));
    assert_eq!(payloads[0], json!({"AND":{"column":" id ","operator":"EQ","value":7}}));
    assert_eq!(array_payloads.len(), 4);
    assert!(array_payloads.iter().all(|payload| payload == &array_payloads[0]));
    assert_eq!(
        array_payloads[0],
        json!({"AND":[{"column":"id","operator":"=","value":7}]})
    );
}

#[tokio::test]
async fn multiple_non_null_item_errors_complete_every_leaf_once_and_isolate_next_request() {
    for (ty, values, query, expected, paths, call_count) in [
        (
            "[Encoded!]",
            json!(["bad", 7, "bad", 9]),
            "{ alias:values sibling }",
            json!({"alias":null,"sibling":1}),
            vec![json!(["alias", 0]), json!(["alias", 2])],
            4,
        ),
        (
            "[[Encoded!]!]",
            json!([["bad", 7], ["bad", 9], [11]]),
            "{ outer:node { alias:values } sibling }",
            json!({"outer":{"alias":null},"sibling":1}),
            vec![json!(["outer", "alias", 0, 0]), json!(["outer", "alias", 1, 0])],
            5,
        ),
        (
            "[[Encoded!]!]!",
            json!([["bad", 7], ["bad", 9], [11]]),
            "{ outer:node { alias:values } sibling }",
            Json::Null,
            vec![json!(["outer", "alias", 0, 0]), json!(["outer", "alias", 1, 0])],
            5,
        ),
    ] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let capture = seen.clone();
        let node_values = values.clone();
        let graph = GraphQL::build(Lighthouse::new().schema_sdl(format!(r#"scalar Encoded
            type Query {{ values:{ty} @field(resolver:"Values") node:Node! @field(resolver:"Node") sibling:Int! @field(resolver:"Sibling") }}
            type Node {{ values:{ty} }}"#))
            .scalar_codec("Encoded", ScalarCodec::new(|_| unreachable!("output only"), move |domain| {
                capture.lock().unwrap().push(domain.clone());
                domain.as_i64().map(|value| Value::String(format!("out:{value}")))
                    .ok_or_else(|| Error::internal("private_scalar_domain_marker"))
            }))
            .resolver("Values", move |_| { let values = values.clone(); async move { Ok(values) } })
            .resolver("Node", move |_| { let values = node_values.clone(); async move { Ok(json!({"values":values})) } })
            .resolver("Sibling", |_| async { Ok(json!(1)) })).unwrap();
        let response = graph.execute_json(query, context()).await;
        assert_eq!(response["data"], expected, "{ty}: {response}");
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 2, "{response}");
        for path in paths {
            let error = errors.iter().find(|error| error["path"] == path).unwrap();
            assert_eq!(error["message"], "Internal server error");
            assert!(error.get("extensions").is_none());
            assert_eq!(error["locations"].as_array().unwrap().len(), 1);
        }
        assert!(!response.to_string().contains("private_scalar_domain_marker"));
        {
            let calls = seen.lock().unwrap();
            assert_eq!(calls.len(), call_count);
            for number in [7, 9] {
                assert_eq!(calls.iter().filter(|value| **value == json!(number)).count(), 1);
            }
            assert_eq!(calls.iter().filter(|value| **value == json!("bad")).count(), 2);
            if call_count == 5 {
                assert_eq!(calls.iter().filter(|value| **value == json!(11)).count(), 1);
            }
        }
        assert_eq!(
            graph.execute_json("{ sibling }", context()).await,
            json!({"data":{"sibling":1}})
        );
        assert_eq!(seen.lock().unwrap().len(), call_count);
    }
}

#[tokio::test]
async fn successful_domain_null_is_opaque_even_for_required_wire_scalar() {
    let parses = Arc::new(AtomicUsize::new(0));
    let parsed = parses.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let business = calls.clone();
    let graph = GraphQL::build(
        Lighthouse::new()
            .schema_sdl(
                r#"scalar Encoded
        type Query { value(input:Encoded!):Int @field(resolver:"Value") }"#,
            )
            .scalar_codec(
                "Encoded",
                ScalarCodec::new(
                    move |wire| {
                        parsed.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(wire, &Value::String("domain-null".into()));
                        Ok(Json::Null)
                    },
                    |_| unreachable!("Int output"),
                ),
            )
            .resolver("Value", move |info| {
                business.fetch_add(1, Ordering::SeqCst);
                async move {
                    assert!(info.args.contains_key("input"));
                    assert!(info.args["input"].is_null());
                    Ok(json!(1))
                }
            }),
    )
    .unwrap();
    for request in [
        Request::new(r#"{ value(input:"domain-null") }"#),
        Request::new("query($v:Encoded!){value(input:$v)}").variables(Variables::from_json(json!({"v":"domain-null"}))),
    ] {
        assert_eq!(
            graph.execute_json(request, context()).await,
            json!({"data":{"value":1}})
        );
    }
    assert_eq!(parses.load(Ordering::SeqCst), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let rejected = graph.execute_json("{ value(input:null) }", context()).await;
    assert!(rejected.get("errors").is_some());
    assert_eq!(parses.load(Ordering::SeqCst), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn argument_writes_follow_argument_defaults_only() {
    for typed in [false, true] {
        let mut builder = Lighthouse::new().schema_sdl(
            r#"
        scalar Encoded
        type Query { users:[User!]! @all }
        type User { id:ID! posts:[Post!]! @hasMany }
        type Post { id:ID! comments:[Comment!]! @hasMany }
        type Comment { id:ID! }
        input CommentInput { body:String }
        input CommentOps { create:CommentInput }
        input PostInput { title:String = "ordinary" comments:CommentOps = {create:{body:"default-grandchild"}} }
        type Mutation {
            save(token:Encoded = "in:7", posts:[PostInput!] = [{}] @create(relation:"posts")):User! @create
        }
    "#,
        );
        if typed {
            builder = builder.scalar_codec("Encoded", codec(Arc::default(), Arc::default()));
        }
        let graph = GraphQL::build(builder).unwrap();
        for (query, posts) in [
            ("mutation { save {id} }", 1),
            ("mutation($p:[PostInput!]) { save(posts:$p) {id} }", 0),
            ("mutation { save(posts:null) {id} }", 0),
            ("mutation { save(posts:[{}]) {id} }", 1),
        ] {
            let source = Arc::new(Probe::default());
            let response = graph.execute_json(query, Context::new(source.clone())).await;
            assert!(response.get("errors").is_none(), "{query}: {response}");
            let writes = source.writes.lock().unwrap();
            assert_eq!(writes.len(), 1 + posts, "{query}: {writes:?}");
            assert_eq!(
                writes
                    .iter()
                    .filter(|mutation| write_values(mutation).0 == "posts")
                    .count(),
                posts
            );
            assert!(!writes.iter().any(|mutation| write_values(mutation).0 == "comments"));
            let (_, user) = writes
                .iter()
                .map(write_values)
                .find(|(table, _)| *table == "users")
                .unwrap();
            assert_eq!(user["token"], if typed { json!(7) } else { json!("in:7") });
            if posts == 1 {
                let (_, values) = writes
                    .iter()
                    .map(write_values)
                    .find(|(table, _)| *table == "posts")
                    .unwrap();
                assert!(!values.contains_key("title"), "{query}: {values:?}");
                assert_eq!(values["user_id"], json!(7));
            }
        }
    }
}

#[tokio::test]
async fn delete_force_delete_and_restore_keep_default_write_and_scope_fences() {
    for action in ["delete", "forceDelete", "restore"] {
        let graph = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(format!(
                    r#"
            scalar Encoded
            type Query {{ users:[User!]! @all }}
            type User {{ id:ID! posts:[Post!]! @hasMany }}
            type Post {{ id:ID! }}
            input PostInput {{ title:String }}
            input PostOps {{ create:PostInput = {{title:"default-post"}} }}
            input Group {{ posts:PostOps = {{create:{{title:"default-post"}}}}
                bypass:Boolean = true @withoutGlobalScopes(names:["visible"]) }}
            input DeleteInput {{ token:Encoded = "in:7" group:Group @nest }}
            type Mutation {{ remove(id:ID! @whereKey,input:DeleteInput! @spread):User @{action} }}
        "#
                ))
                .scalar_codec(
                    "Encoded",
                    codec(Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))),
                )
                .global_scope("User", "visible", |query| {
                    query.conditions.push(Condition::eq("visible", true))
                }),
        )
        .unwrap();
        let source = Arc::new(Probe::default());
        let response = graph
            .execute_json(
                "mutation { remove(id:7,input:{group:{}}) {id} }",
                Context::new(source.clone()),
            )
            .await;
        assert!(response.get("errors").is_none(), "{action}: {response}");
        let writes = source.writes.lock().unwrap();
        assert_eq!(writes.len(), 1, "{action}: {writes:?}");
        let query = match (&writes[0], action) {
            (Mutation::Delete { query, force }, "delete") => {
                assert!(!force);
                query
            }
            (Mutation::Delete { query, force }, "forceDelete") => {
                assert!(*force);
                query
            }
            (Mutation::Restore { query }, "restore") => query,
            _ => panic!("wrong {action} write: {writes:?}"),
        };
        assert!(query.conditions.contains(&Condition::eq("visible", true)), "{query:?}");
    }
}
