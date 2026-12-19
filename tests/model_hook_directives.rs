//! Model hooks and the built-in mutation directives.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use laravel::model::{Draft, Hooks, model};
use laravel_lighthouse::{AssertsGraphQL, Error, MakesGraphQLRequests};
use serde_json::json;

#[model(table = "countries", hooks)]
pub struct Nation {
    pub id: i64,
    pub name: String,
}

impl Hooks for Nation {
    async fn creating(nation: &mut Draft<Self>) -> laravel::Result<()> {
        let name = nation.get(Nation::name).map(|name| name.to_uppercase());
        if let Some(name) = name {
            nation.set(Nation::name, name);
        }
        Ok(())
    }
}

#[laravel::test]
async fn create_directive_skips_model_hooks_and_a_field_resolver_runs_them() {
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { nations: [Nation!]! @all }
            type Mutation {
                createNation(name: String!): Nation! @create
                createNationWithHooks(name: String!): Nation! @field(resolver: "CreateNation")
            }
            type Nation { id: ID! name: String! }
            "#,
        )
        .resolver("CreateNation", |info| async move {
            let name = info.args["name"].as_str().unwrap_or_default().to_owned();
            let nation = Nation::create().name(name).await.map_err(Error::internal)?;
            serde_json::to_value(nation).map_err(Error::internal)
        });
    let app = common::app_from(common::configure_with(
        laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<Nation>(),
    ))
    .await;

    app.graphql(r#"mutation { createNation(name: "Peru") { name } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.createNation", json!({ "name": "Peru" }));
    app.graphql(r#"mutation { createNationWithHooks(name: "Chile") { name } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.createNationWithHooks", json!({ "name": "CHILE" }));
}
