//! Explicit through mapping selects within its parent and related visibility fences.

use laravel_lighthouse::{GraphQL, Lighthouse, SchemaError};

#[cfg(all(feature = "laravel", feature = "search"))]
mod common;

#[test]
fn through_relations_require_an_explicit_intermediate_model_at_schema_build() {
    for directive in ["hasOneThrough", "hasManyThrough"] {
        let output = if directive == "hasOneThrough" {
            "Target"
        } else {
            "[Target!]!"
        };
        let schema = format!(
            "type Query {{ parent: Parent @field(resolver: \"Parent\") }}
             type Parent {{ selected: {output} @{directive}(firstKey: \"parent_ref\", secondKey: \"link_code\", localKey: \"lookup\", secondLocalKey: \"target_ref\") }}
             type Target {{ id: ID! }}"
        );
        let result = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(schema)
                .resolver("Parent", |_| async { Ok(serde_json::json!({})) }),
        );
        match result {
            Err(SchemaError::Definition(message)) => assert_eq!(
                message,
                format!("[Parent.selected]: @{directive} needs the `through` model, such as through: \"User\".")
            ),
            other => panic!("missing through must be a definition error, got {other:?}"),
        }
    }
}

#[cfg(all(feature = "laravel", feature = "search"))]
#[laravel::test]
async fn explicit_four_key_through_selection_preserves_aliases_parent_and_related_visibility() {
    use laravel::db::{self, values};
    use laravel_lighthouse::{AssertsGraphQL, LighthouseServiceProvider, MakesGraphQLRequests};
    use serde_json::{Value, json};

    for batching in ["true", "false"] {
        let lighthouse = Lighthouse::new()
            .model_table("ParentStorage", "through_selection_parents", "parent_pk")
            .model_table("BridgeStorage", "through_selection_bridges", "bridge_pk")
            .model_table("TargetStorage", "through_selection_targets", "target_pk")
            .schema_sdl(
                r#"type Query {
                    parents: [Parent!]! @all(scopes: ["visibleParent"]) @orderBy(column: "parent_pk")
                    parent(key: ID! @whereKey): Parent @find(scopes: ["visibleParent"])
                    sibling: String! @field(resolver: "Sibling")
                }
                type Parent @model(class: "ParentStorage") {
                    id: ID! @rename(attribute: "parent_pk")
                    selected(key: ID @whereKey): Target
                        @hasOneThrough(through: "BridgeStorage", firstKey: "parent_ref", secondKey: "link_code",
                            localKey: "lookup", secondLocalKey: "target_ref", scopes: ["visibleTarget"])
                        @orderBy(column: "target_pk")
                }
                type Target @model(class: "TargetStorage") {
                    id: ID! @rename(attribute: "target_pk")
                }"#,
            )
            .scope("ParentStorage", "visibleParent", |query, _| {
                query.where_eq("visible", true);
            })
            .scope("TargetStorage", "visibleTarget", |query, _| {
                query.where_eq("visible", true);
            })
            .resolver("Sibling", |_| async { Ok(json!("ok")) });
        let app = common::app_from(
            common::configure_with(LighthouseServiceProvider::new(lighthouse))
                .with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching)
                .with_env("LIGHTHOUSE_DEBUG", "false"),
        )
        .await;
        app.scope(async || {
            let connection = db::default_connection()?;
            connection
                .schema()
                .create("through_selection_parents", |table| {
                    table.big_integer("parent_pk");
                    table.big_integer("lookup");
                    table.boolean("visible");
                    table.timestamp("deleted_at").nullable();
                })
                .await?;
            connection
                .schema()
                .create("through_selection_bridges", |table| {
                    table.big_integer("bridge_pk");
                    table.big_integer("parent_ref");
                    table.big_integer("target_ref");
                })
                .await?;
            connection
                .schema()
                .create("through_selection_targets", |table| {
                    table.big_integer("target_pk");
                    table.big_integer("link_code");
                    table.boolean("visible");
                    table.timestamp("deleted_at").nullable();
                })
                .await?;
            db::table("through_selection_parents")
                .insert([
                    values! { parent_pk: 1, lookup: 101, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 2, lookup: 202, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 3, lookup: 303, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 4, lookup: 404, visible: false, deleted_at: None::<String> },
                    values! { parent_pk: 5, lookup: 505, visible: true, deleted_at: "2026-01-01 00:00:00" },
                    values! { parent_pk: 6, lookup: 606, visible: true, deleted_at: None::<String> },
                ])
                .await?;
            db::table("through_selection_bridges")
                .insert([
                    values! { bridge_pk: 11, parent_ref: 101, target_ref: 501 },
                    values! { bridge_pk: 12, parent_ref: 202, target_ref: 502 },
                    values! { bridge_pk: 13, parent_ref: 101, target_ref: 503 },
                    values! { bridge_pk: 14, parent_ref: 101, target_ref: 504 },
                    values! { bridge_pk: 15, parent_ref: 303, target_ref: 503 },
                    values! { bridge_pk: 16, parent_ref: 404, target_ref: 505 },
                    values! { bridge_pk: 17, parent_ref: 505, target_ref: 506 },
                ])
                .await?;
            db::table("through_selection_targets")
                .insert([
                    values! { target_pk: 1001, link_code: 501, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1002, link_code: 502, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1003, link_code: 503, visible: false, deleted_at: None::<String> },
                    values! { target_pk: 1004, link_code: 504, visible: true, deleted_at: "2026-01-01 00:00:00" },
                    values! { target_pk: 1005, link_code: 505, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1006, link_code: 506, visible: true, deleted_at: None::<String> },
                ])
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        // All four mapping keys differ from the conventional names and from each table's key.
        let query = r#"{
            list: parents {
                id
                hit: selected(key: 1001) { id }
                other: selected(key: 1002) { id }
                hidden: selected(key: 1003) { id }
                deleted: selected(key: 1004) { id }
                missing: selected(key: 9999) { id }
                unfiltered: selected { id }
            }
            chosen: parent(key: 1) { id match: selected(key: 1001) { id } wrongParent: selected(key: 1002) { id } }
            excludedParent: parent(key: 4) { id selected(key: 1005) { id } }
            deletedParent: parent(key: 5) { id selected(key: 1006) { id } }
            absentParent: parent(key: 99) { id }
            sibling
        }"#;
        let row = |id: &str, hit: Value, other: Value, unfiltered: Value| {
            json!({
                "id":id, "hit":hit, "other":other, "hidden":null, "deleted":null, "missing":null, "unfiltered":unfiltered
            })
        };
        let expected = json!({
            "list":[
                row("1", json!({"id":"1001"}), Value::Null, json!({"id":"1001"})),
                row("2", Value::Null, json!({"id":"1002"}), json!({"id":"1002"})),
                row("3", Value::Null, Value::Null, Value::Null),
                row("6", Value::Null, Value::Null, Value::Null)
            ],
            "chosen":{"id":"1", "match":{"id":"1001"}, "wrongParent":null},
            "excludedParent":null, "deletedParent":null, "absentParent":null, "sibling":"ok"
        });
        let response = app.graphql(query).await;
        response.assert_graphql_ok().assert_json_path("data", expected);

        let selected =
            "query($parent: ID!, $target: ID!) { p: parent(key: $parent) { link: selected(key: $target) { id } } }";
        app.graphql_with(selected, json!({"parent":1,"target":1002}))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.p", json!({"link":null}));
        app.graphql_with(selected, json!({"parent":2,"target":1002}))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.p", json!({"link":{"id":"1002"}}));
    }
}

#[cfg(all(feature = "laravel", feature = "search"))]
#[laravel::test]
async fn four_custom_keys_keep_through_many_pages_counts_and_visibility() {
    use laravel::db::{self, values};
    use laravel_lighthouse::{AssertsGraphQL, LighthouseServiceProvider, MakesGraphQLRequests};
    use serde_json::json;

    for batching in ["true", "false"] {
        let lighthouse = Lighthouse::new()
            .model_table("ParentStorage", "r02_parents", "parent_pk")
            .model_table("BridgeStorage", "r02_bridges", "bridge_pk")
            .model_table("TargetStorage", "r02_targets", "target_pk")
            .schema_sdl(
                r#"type Query {
                    parents: [Parent!]! @all(scopes: ["visibleParent"]) @orderBy(column: "parent_pk")
                }
                type Parent @model(class: "ParentStorage") {
                    id: ID! @rename(attribute: "parent_pk")
                    selected: [Target!]!
                        @hasManyThrough(through: "BridgeStorage", firstKey: "parent_ref", secondKey: "link_code",
                            localKey: "lookup", secondLocalKey: "target_ref", scopes: ["visibleTarget"], type: PAGINATOR)
                        @orderBy(column: "target_pk")
                }
                type Target @model(class: "TargetStorage") {
                    id: ID! @rename(attribute: "target_pk")
                }"#,
            )
            .scope("ParentStorage", "visibleParent", |query, _| {
                query.where_eq("visible", true);
            })
            .scope("TargetStorage", "visibleTarget", |query, _| {
                query.where_eq("visible", true);
            });
        let app = common::app_from(
            common::configure_with(LighthouseServiceProvider::new(lighthouse))
                .with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching)
                .with_env("LIGHTHOUSE_DEBUG", "false"),
        )
        .await;
        app.scope(async || {
            let connection = db::default_connection()?;
            connection
                .schema()
                .create("r02_parents", |table| {
                    table.big_integer("parent_pk");
                    table.big_integer("lookup");
                    table.boolean("visible");
                    table.timestamp("deleted_at").nullable();
                })
                .await?;
            connection
                .schema()
                .create("r02_bridges", |table| {
                    table.big_integer("bridge_pk");
                    table.big_integer("parent_ref");
                    table.big_integer("target_ref");
                })
                .await?;
            connection
                .schema()
                .create("r02_targets", |table| {
                    table.big_integer("target_pk");
                    table.big_integer("link_code");
                    table.boolean("visible");
                    table.timestamp("deleted_at").nullable();
                })
                .await?;
            db::table("r02_parents")
                .insert([
                    values! { parent_pk: 1, lookup: 101, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 2, lookup: 202, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 3, lookup: 303, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 4, lookup: 404, visible: true, deleted_at: None::<String> },
                    values! { parent_pk: 5, lookup: 505, visible: false, deleted_at: None::<String> },
                    values! { parent_pk: 6, lookup: 606, visible: true, deleted_at: "2026-01-01 00:00:00" },
                ])
                .await?;
            db::table("r02_bridges")
                .insert([
                    values! { bridge_pk: 11, parent_ref: 101, target_ref: 501 },
                    values! { bridge_pk: 12, parent_ref: 202, target_ref: 502 },
                    values! { bridge_pk: 13, parent_ref: 101, target_ref: 503 },
                    values! { bridge_pk: 14, parent_ref: 101, target_ref: 504 },
                    values! { bridge_pk: 15, parent_ref: 101, target_ref: 505 },
                    values! { bridge_pk: 16, parent_ref: 202, target_ref: 508 },
                    values! { bridge_pk: 17, parent_ref: 303, target_ref: 503 },
                    values! { bridge_pk: 18, parent_ref: 303, target_ref: 504 },
                    values! { bridge_pk: 19, parent_ref: 505, target_ref: 506 },
                    values! { bridge_pk: 20, parent_ref: 606, target_ref: 507 },
                    values! { bridge_pk: 21, parent_ref: 101, target_ref: 9999 },
                ])
                .await?;
            db::table("r02_targets")
                .insert([
                    values! { target_pk: 1001, link_code: 501, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1002, link_code: 502, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1003, link_code: 503, visible: false, deleted_at: None::<String> },
                    values! { target_pk: 1004, link_code: 504, visible: true, deleted_at: "2026-01-01 00:00:00" },
                    values! { target_pk: 1005, link_code: 505, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1006, link_code: 506, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1007, link_code: 507, visible: true, deleted_at: None::<String> },
                    values! { target_pk: 1008, link_code: 508, visible: true, deleted_at: None::<String> },
                ])
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .unwrap();

        let query = r#"{
            parents {
                id
                first: selected(first: 1) { data { id } paginatorInfo { total count } }
                second: selected(first: 1, page: 2) { data { id } paginatorInfo { total count } }
                beyond: selected(first: 1, page: 4) { data { id } paginatorInfo { total count } }
                countOnly: selected(first: 0) { data { id } paginatorInfo { total count } }
            }
        }"#;
        let empty = json!({"data":[], "paginatorInfo":{"total":0,"count":0}});
        let count_only = json!({"data":[], "paginatorInfo":{"total":2,"count":0}});
        let expected = json!({"parents":[
            {"id":"1",
                "first":{"data":[{"id":"1001"}],"paginatorInfo":{"total":2,"count":1}},
                "second":{"data":[{"id":"1005"}],"paginatorInfo":{"total":2,"count":1}},
                "beyond":count_only,"countOnly":count_only},
            {"id":"2",
                "first":{"data":[{"id":"1002"}],"paginatorInfo":{"total":2,"count":1}},
                "second":{"data":[{"id":"1008"}],"paginatorInfo":{"total":2,"count":1}},
                "beyond":count_only,"countOnly":count_only},
            {"id":"3","first":empty,"second":empty,"beyond":empty,"countOnly":empty},
            {"id":"4","first":empty,"second":empty,"beyond":empty,"countOnly":empty}
        ]});
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path("data", expected);
    }
}
