//! A codec on another argument leaves `@whereConditions` inputs as the client sent them.

#[cfg(all(feature = "laravel", feature = "search"))]
mod common;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use laravel_lighthouse::query::{Aggregate, QuerySpec};
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{
    Context, DataSource, Error, GraphQL, Lighthouse, Mutation, MutationOutput, Request, Result, Row, ScalarCodec,
    Variables,
};
use serde_json::{Value as Json, json};

#[derive(Default)]
struct Source;

impl DataSource for Source {
    fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
        Box::pin(async { Ok(vec![json!({"id":7}).as_object().unwrap().clone()]) })
    }
    fn aggregate(
        &self,
        _: QuerySpec,
        _: Aggregate,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<(Json, Json)>>> {
        Box::pin(async { Err(Error::internal("Unexpected aggregate in input inspection.")) })
    }
    fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
        Box::pin(async { Err(Error::internal("Read-only input fixture.")) })
    }
}

fn codec() -> ScalarCodec {
    ScalarCodec::new(
        |wire| match wire {
            Value::String(value) if value == "in:7" => Ok(json!(7)),
            _ => Err(Error::client("Expected in:7")),
        },
        |_| unreachable!("input-only fixture"),
    )
}

#[tokio::test]
async fn condition_inputs_gain_no_defaults_except_beside_where_key() {
    for typed in [false, true] {
        let observed = Arc::new(Mutex::new(Vec::new()));
        let captured = observed.clone();
        let mut builder = Lighthouse::new().schema_sdl(r#"
            scalar Encoded
            input Ordinary { operator:SQLOperator = GTE limit:Int = 11 }
            type Query {
                inspect(where:_ @whereConditions(columns:["id"]), ordinary:Ordinary = {}, token:Encoded):Mixed @field(resolver:"Inspect")
                keyed(ids:[ID!] = [7] @whereKey, where:_ @whereConditions(columns:["id"]), token:Encoded):[Post!]!
                    @all(model:"Post") @validator(class:"Observe")
            }
            type Post { id:ID! }
        "#).resolver("Inspect", |info| async move { Ok(json!(info.args)) })
            .validator("Observe", move |args| { captured.lock().unwrap().push(json!(args)); Vec::new() });
        if typed {
            builder = builder.scalar_codec("Encoded", codec());
        }
        let graph = GraphQL::build(builder).unwrap();
        let token = if typed { json!(7) } else { json!("in:7") };
        for (literal, wire, expected) in [
            (
                "{AND:[{OR:[{column:ID,value:7}]}]}",
                json!({"AND":[{"OR":[{"column":"ID","value":7}]}]}),
                json!({"AND":[{"OR":[{"column":"id","value":7}]}]}),
            ),
            (
                "{column:null,AND:[{column:ID,value:7}]}",
                json!({"column":null,"AND":[{"column":"ID","value":7}]}),
                json!({"column":null,"AND":[{"column":"id","value":7}]}),
            ),
            (
                "{operator:EQ,AND:[{column:ID,value:7}]}",
                json!({"operator":"EQ","AND":[{"column":"ID","value":7}]}),
                json!({"operator":"=","AND":[{"column":"id","value":7}]}),
            ),
            (
                "{operator:null,AND:[{column:ID,value:7}]}",
                json!({"operator":null,"AND":[{"column":"ID","value":7}]}),
                json!({"operator":null,"AND":[{"column":"id","value":7}]}),
            ),
            (
                "{value:null,AND:[{column:ID,value:7}]}",
                json!({"value":null,"AND":[{"column":"ID","value":7}]}),
                json!({"value":null,"AND":[{"column":"id","value":7}]}),
            ),
            (
                "{HAS:{relation:\"posts\",condition:{OR:[{column:ID,value:7}]}}}",
                json!({"HAS":{"relation":"posts","condition":{"OR":[{"column":"ID","value":7}]}}}),
                json!({"HAS":{"relation":"posts","condition":{"OR":[{"column":"id","value":7}]}}}),
            ),
        ] {
            for variable in [false, true] {
                let query = if variable {
                    "query($w:QueryInspectWhereWhereConditions){inspect(where:$w,token:\"in:7\")}".to_owned()
                } else {
                    format!("{{inspect(where:{literal},token:\"in:7\")}}")
                };
                let request = Request::new(query).variables(Variables::from_json(json!({"w":wire})));
                let response = graph.execute_json(request, Context::new(Arc::new(Source))).await;
                assert_eq!(
                    response,
                    json!({"data":{"inspect":{"where":expected,"ordinary":{},"token":token}}}),
                    "typed={typed}, variable={variable}, {literal}"
                );
            }
        }
        // @whereKey fields apply input defaults, with or without a codec.
        let response = graph
            .execute_json(
                r#"{keyed(where:{AND:[{column:ID,value:7}]},token:"in:7"){id}}"#,
                Context::new(Arc::new(Source)),
            )
            .await;
        assert_eq!(response, json!({"data":{"keyed":[{"id":"7"}]}}));
        assert_eq!(
            *observed.lock().unwrap(),
            vec![
                json!({"ids":[7],"where":{"operator":"=","AND":[{"column":"id","operator":"=","value":7}]},"token":token})
            ]
        );
    }
}

#[cfg(all(feature = "laravel", feature = "search"))]
mod http {
    use super::{codec, common};
    use laravel::testing::prelude::*;
    use laravel_lighthouse::{AssertsGraphQL, Error, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    #[laravel::test]
    async fn omitted_group_operators_reach_helper_but_explicit_orphans_fail_before_reads() {
        for typed in [false, true] {
            let observed = Arc::new(Mutex::new(Vec::new()));
            let captured = observed.clone();
            let continued = Arc::new(AtomicUsize::new(0));
            let accepted = continued.clone();
            let mut builder = Lighthouse::new()
                .schema_sdl(
                    r#"
                scalar Encoded
                type Query {
                    report(where:_ @whereConditions(columns:["id"]), token:Encoded):Report @field(resolver:"Report")
                    sibling:Boolean! @field(resolver:"Sibling")
                }
                type Post { id:ID! }
                type Report { rows:[Post!]! total:Int! }
            "#,
                )
                .resolver("Sibling", |_| async { Ok(json!(true)) })
                .resolver("Report", move |info| {
                    let observed = captured.clone();
                    let continued = accepted.clone();
                    async move {
                        observed.lock().unwrap().push(info.args["where"].clone());
                        let count = info.enhance_builder(common::Post::query(), &[])?;
                        continued.fetch_add(1, Ordering::SeqCst);
                        let total = count.count().await.map_err(Error::internal)?;
                        let rows = info.enhance_builder(common::Post::query().order_by(common::Post::id), &[])?;
                        let rows = rows.get().await.map_err(Error::internal)?;
                        Ok(json!({"rows":rows,"total":total}))
                    }
                });
            if typed {
                builder = builder.scalar_codec("Encoded", codec());
            }
            let provider = LighthouseServiceProvider::new(builder).model::<common::Post>();
            let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
            app.graphql("{__typename}").await.assert_graphql_ok();
            let reads = Arc::new(AtomicUsize::new(0));
            let counted = reads.clone();
            app.scope(async || {
                laravel::db::listen(move |info| {
                    if info.read {
                        counted.fetch_add(1, Ordering::SeqCst);
                    }
                });
                Ok::<_, laravel::Error>(())
            })
            .await
            .unwrap();
            for (literal, wire, success) in [
                (
                    "{AND:[{OR:[{column:ID,value:1}]}]}",
                    json!({"AND":[{"OR":[{"column":"ID","value":1}]}]}),
                    true,
                ),
                (
                    "{operator:EQ,AND:[{column:ID,value:1}]}",
                    json!({"operator":"EQ","AND":[{"column":"ID","value":1}]}),
                    false,
                ),
                (
                    "{AND:[{operator:EQ,OR:[{column:ID,value:1}]}]}",
                    json!({"AND":[{"operator":"EQ","OR":[{"column":"ID","value":1}]}]}),
                    false,
                ),
                (
                    "{operator:null,AND:[{column:ID,value:1}]}",
                    json!({"operator":null,"AND":[{"column":"ID","value":1}]}),
                    false,
                ),
                (
                    "{value:null,AND:[{column:ID,value:1}]}",
                    json!({"value":null,"AND":[{"column":"ID","value":1}]}),
                    false,
                ),
            ] {
                for variable in [false, true] {
                    let query = if variable {
                        "query($w:QueryReportWhereWhereConditions){out:report(where:$w,token:\"in:7\"){rows{id} total} sibling}".to_owned()
                    } else {
                        format!("{{out:report(where:{literal},token:\"in:7\"){{rows{{id}} total}} sibling}}")
                    };
                    let before = (
                        observed.lock().unwrap().len(),
                        continued.load(Ordering::SeqCst),
                        reads.load(Ordering::SeqCst),
                    );
                    let response = app.graphql_with(&query, json!({"w":wire})).await;
                    let result = response.json();
                    assert_eq!(
                        observed.lock().unwrap().len(),
                        before.0 + 1,
                        "typed={typed}, variable={variable}: {result}"
                    );
                    assert_eq!(continued.load(Ordering::SeqCst) - before.1, usize::from(success));
                    assert_eq!(reads.load(Ordering::SeqCst) - before.2, if success { 2 } else { 0 });
                    if success {
                        response.assert_graphql_ok();
                        assert_eq!(
                            result["data"],
                            json!({"out":{"rows":[{"id":"1"}],"total":1},"sibling":true})
                        );
                        assert_eq!(
                            observed.lock().unwrap().last(),
                            Some(&json!({"AND":[{"OR":[{"column":"id","value":1}]}]}))
                        );
                    } else {
                        assert_eq!(result["data"], json!({"out":null,"sibling":true}));
                        let errors = result["errors"].as_array().unwrap();
                        assert_eq!(errors.len(), 1, "{result}");
                        assert_eq!(errors[0]["message"], "Internal server error");
                        assert_eq!(errors[0]["path"], json!(["out"]));
                        assert!(errors[0].get("extensions").is_none(), "{result}");
                    }
                }
            }
        }
    }
}
