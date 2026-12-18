//! Processed middleware arguments must agree with native query and mutation plans.
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::{Context, DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row};
use serde_json::{Value, json};

#[derive(Default)]
struct RecordingSource(Mutex<Vec<String>>);

impl DataSource for RecordingSource {
    fn select(&self, query: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        self.0.lock().unwrap().push(format!("select: {query:?}"));
        Box::pin(async { Ok(Vec::new()) })
    }

    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
        panic!("these fields do not aggregate")
    }

    fn mutate(&self, mutations: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        self.0.lock().unwrap().push(format!("mutate: {mutations:?}"));
        Box::pin(async move {
            Ok(mutations
                .into_iter()
                .map(|mutation| match mutation {
                    Mutation::Create { mut values, .. } => {
                        values.insert("id".into(), json!(1));
                        MutationOutput::One(Some(values))
                    }
                    other => panic!("unexpected mutation: {other:?}"),
                })
                .collect())
        })
    }

    fn transaction<'a>(&'a self, work: BoxFuture<'a, Result<Value>>) -> BoxFuture<'a, Result<Value>> {
        self.0.lock().unwrap().push("transaction".into());
        work
    }

    fn cache_get(&self, _: String) -> BoxFuture<'_, Result<Option<Value>>> {
        self.0.lock().unwrap().push("cache_get".into());
        Box::pin(async { Ok(None) })
    }
}

const SDL: &str = r#"
    type Query {
        sibling: Int @field(resolver: "Sibling")
        custom(name: String): String @field(resolver: "Custom") @cache
        equal(name: String @eq): [User!]! @all
        filtered(name: String @where(operator: "like")): [User!]! @all
        ordered(orderBy: _ @orderBy(columns: ["name"])): [User!]! @all
        processed(input: Input! @spread): String @field(resolver: "Processed")
    }
    input Input { display: String @rename(attribute: "name") ignored: String @drop }
    type User { id: ID! name: String }
    type Post { id: ID! title: String author: User @belongsTo }
    input Author { create: NewUser }
    input NewUser { name: String! }
    type Mutation { createPost(title: String!, author: Author): Post! @create }
"#;

fn configured(source: Arc<RecordingSource>, change: bool) -> Lighthouse {
    let custom_source = Arc::clone(&source);
    Lighthouse::new()
        .schema_sdl(SDL)
        .model_table("User", "users", "id")
        .model_table("Post", "posts", "id")
        .resolver("Sibling", |_| async { Ok(json!(7)) })
        .resolver("Custom", move |info| {
            custom_source.0.lock().unwrap().push("resolver".into());
            async move { Ok(info.args["name"].clone()) }
        })
        .resolver("Processed", |info| async move {
            assert_eq!(info.args, json!({"name":"original"}).as_object().unwrap().clone());
            Ok(info.args["name"].clone())
        })
        .field_middleware(move |mut info, next| {
            if info.field_name() != "sibling" && change {
                info.args.insert("name".into(), json!("sensitive-changed-value"));
            }
            next.run(info)
        })
}

#[tokio::test]
async fn changed_processed_arguments_are_rejected_before_native_effects() {
    for operation in [
        r#"{ alias: custom(name: "original") sibling }"#,
        r#"{ alias: equal(name: "original") { id } sibling }"#,
        r#"{ alias: filtered(name: "original") { id } sibling }"#,
        r#"{ alias: ordered(orderBy: [{column: NAME, order: ASC}]) { id } sibling }"#,
        r#"{ alias: processed(input: {display: "original", ignored: "removed"}) sibling }"#,
        r#"mutation { alias: createPost(title: "original", author: {create: {name: "original"}}) { id } }"#,
    ] {
        let source = Arc::new(RecordingSource::default());
        let graphql = GraphQL::build(configured(Arc::clone(&source), true)).unwrap();
        let response = graphql.execute_json(operation, Context::new(source.clone())).await;
        assert_eq!(
            response["errors"][0]["message"], "Field middleware cannot change processed arguments.",
            "{operation}: {response}"
        );
        assert_eq!(
            response["errors"].as_array().unwrap().len(),
            1,
            "{operation}: {response}"
        );
        assert_eq!(response["data"]["alias"], Value::Null);
        if operation.contains("custom(") || operation.contains("processed(") {
            assert_eq!(response["errors"][0]["path"], json!(["alias"]));
            assert_eq!(response["data"]["sibling"], 7);
        } else if operation.starts_with("mutation") {
            assert_eq!(response["data"], Value::Null);
        } else {
            assert_eq!(response["data"], json!({"sibling": 7}));
        }
        assert_eq!(
            *source.0.lock().unwrap(),
            Vec::<String>::new(),
            "no downstream native effects: {operation}"
        );
    }
}

#[tokio::test]
async fn unchanged_processed_arguments_keep_native_plans_and_nested_operations() {
    let source = Arc::new(RecordingSource::default());
    let graphql = GraphQL::build(configured(source.clone(), false)).unwrap();
    let response = graphql.execute_json(r#"{ equal(name: "original") { id } filtered(name: "original") { id } ordered(orderBy: [{column: NAME, order: ASC}]) { id } processed(input: {display: "original", ignored: "removed"}) }"#, Context::new(source.clone())).await;
    assert_eq!(
        response,
        json!({"data":{"equal":[],"filtered":[],"ordered":[],"processed":"original"}})
    );
    let calls = source.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert!(
        calls
            .iter()
            .any(|call| call.contains("operator: Eq") && call.contains("original"))
    );
    assert!(
        calls
            .iter()
            .any(|call| call.contains("operator: Like") && call.contains("original"))
    );
    assert!(
        calls
            .iter()
            .any(|call| call.contains("descending: false") && call.contains("name"))
    );
    source.0.lock().unwrap().clear();
    let response = graphql
        .execute_json(
            r#"mutation { createPost(title: "original", author: {create: {name: "original"}}) { id title } }"#,
            Context::new(source.clone()),
        )
        .await;
    assert_eq!(response, json!({"data":{"createPost":{"id":"1","title":"original"}}}));
    let calls = source.0.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0], "transaction");
    assert!(calls[1].contains("table: \"users\"") && calls[1].contains("original"));
    assert!(calls[2].contains("table: \"posts\"") && calls[2].contains("author_id"));
}
