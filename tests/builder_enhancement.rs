//! Opt-in typed builder enhancement through the public HTTP/SQLite seam.
#![cfg(all(feature = "laravel", feature = "search"))]

mod common;

use common::query_event_counter as enhancement_read_counter;
use laravel::testing::prelude::*;
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};
use serde_json::Value;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[laravel::test]
async fn enhancement_applies_singleton_order_like_explicit_list() {
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("sort: _ @orderBy(columns: [\"id\"])").resolver("Report", move |info| {
        calls.fetch_add(1, Ordering::SeqCst);
        async move {
            let query = common::Post::query().filter(common::Post::user_id.eq(1));
            let query = info.enhance_builder(query, &[])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        }
    });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for (index, sort) in ["[{column: ID, order: DESC}]", "{column: ID, order: DESC}"]
        .into_iter()
        .enumerate()
    {
        let response = app
            .graphql(&format!("{{ report(sort: {sort}) {{ rows {{ id }} total }} }}"))
            .await;
        response
            .assert_ok()
            .assert_graphql_ok()
            .assert_json_path("data.report", json!({"rows":[{"id":"2"},{"id":"1"}],"total":2}));
        assert_eq!(entered.load(Ordering::SeqCst), index + 1);
        assert_eq!(reads.load(Ordering::SeqCst), (index + 1) * 2);
    }
}

#[laravel::test]
async fn enhancement_applies_nested_singleton_boolean_lists() {
    let lighthouse = enhancement_lighthouse("where: _ @whereConditions(columns: [\"id\"])");
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for (index, condition) in [
        "{AND:[{OR:[{column:ID,operator:EQ,value:2}]}]}",
        "{AND:{OR:{column:ID,operator:EQ,value:2}}}",
        "{OR:{AND:{column:ID,operator:EQ,value:2}}}",
    ]
    .into_iter()
    .enumerate()
    {
        app.graphql(&format!("{{ report(where: {condition}) {{ rows {{ id }} total }} }}"))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.report", json!({"rows":[{"id":"2"}],"total":1}));
        assert_eq!(reads.load(Ordering::SeqCst), (index + 1) * 2);
    }
    for boolean in ["AND", "OR"] {
        for children in [
            json!([{"AND":{"OR":{"column":"ID","operator":"EQ","value":2}}}]),
            json!({"AND":{"OR":{"column":"ID","operator":"EQ","value":2}}}),
        ] {
            app.graphql_with(
                &format!("query($children: [QueryReportWhereWhereConditions!]) {{ report(where: {{{boolean}: $children}}) {{ rows {{ id }} total }} }}"),
                json!({"children":children}),
            ).await.assert_graphql_ok()
                .assert_json_path("data.report", json!({"rows":[{"id":"2"}],"total":1}));
        }
    }
    assert_eq!(reads.load(Ordering::SeqCst), 14);
}

#[laravel::test]
async fn enhancement_applies_singleton_order_list_variables() {
    let lighthouse =
        enhancement_lighthouse("sort: _ @orderBy(columns: [\"id\"])").resolver("Report", |info| async move {
            let query = common::Post::query().filter(common::Post::user_id.eq(1));
            let query = info.enhance_builder(query, &[])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    for sort in [
        json!([{"column":"ID","order":"DESC"}]),
        json!({"column":"ID","order":"DESC"}),
    ] {
        app.graphql_with(
            "query($sort: [QueryReportSortOrderByClause!]) { report(sort: $sort) { rows { id } total } }",
            json!({"sort":sort}),
        )
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"2"},{"id":"1"}],"total":2}));
    }
}

#[laravel::test]
async fn preparation_preserves_declared_singular_condition_edges_before_validation() {
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&observed);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
            input WhereConditions {
                column: String
                operator: SQLOperator
                value: Mixed
                AND: WhereConditions
            }
            type Query {
                probe(where: _ @whereConditions): Boolean!
                    @validator(class: "ObserveSingular") @field(resolver: "Probe")
                native(where: _ @whereConditions): [Post!]!
                    @validator(class: "ObserveSingular") @all(model: "Post")
            }
            type Post { id: ID! }
            "#,
        )
        .validator("ObserveSingular", move |args| {
            captured.lock().unwrap().push(args["where"].clone());
            Vec::new()
        })
        .resolver("Probe", |info| async move {
            Ok(json!(info.args["where"]["AND"].is_object()))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let expected = json!({
        "column":"id", "operator":"=", "value":2,
        "AND":{"column":"id", "operator":">=", "value":1}
    });
    let variables = json!({"where":{
        "column":" id ", "operator":"EQ", "value":2,
        "AND":{"column":" id ", "operator":"GTE", "value":1}
    }});
    for (index, (query, variables, path, result)) in [
        (
            r#"{ probe(where:{column:" id ",operator:EQ,value:2,AND:{column:" id ",operator:GTE,value:1}}) }"#,
            json!({}),
            "data.probe",
            json!(true),
        ),
        (
            r#"{ native(where:{column:" id ",operator:EQ,value:2,AND:{column:" id ",operator:GTE,value:1}}) {id} }"#,
            json!({}),
            "data.native",
            json!([{"id":"2"}]),
        ),
        (
            "query($where: WhereConditions) { probe(where:$where) }",
            variables.clone(),
            "data.probe",
            json!(true),
        ),
        (
            "query($where: WhereConditions) { native(where:$where) {id} }",
            variables,
            "data.native",
            json!([{"id":"2"}]),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let response = app.graphql_with(query, variables).await;
        {
            let seen = observed.lock().unwrap();
            assert_eq!(seen.len(), index + 1);
            assert_eq!(
                seen.last(),
                Some(&expected),
                "validator must observe the declared singular AND shape"
            );
        }
        response.assert_ok().assert_graphql_ok().assert_json_path(path, result);
    }
}

#[laravel::test]
async fn native_preparation_preserves_declared_singular_or_before_validation() {
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&observed);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"input WhereConditions { column: String operator: SQLOperator value: Mixed OR: WhereConditions }
            type Query { native(where: _ @whereConditions): [Post!]!
                @validator(class: "ObserveSingular") @all(model: "Post") }
            type Post { id: ID! }"#,
        )
        .validator("ObserveSingular", move |args| {
            captured.lock().unwrap().push(args["where"].clone());
            Vec::new()
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let expected = json!({"column":"id","operator":"=","value":2,
        "OR":{"column":"id","operator":">=","value":1}});
    for (index, (query, variables)) in [
        (
            r#"{ native(where:{column:" id ",operator:EQ,value:2,OR:{column:" id ",operator:GTE,value:1}}) {id} }"#,
            json!({}),
        ),
        (
            "query($where: WhereConditions) { native(where:$where) {id} }",
            json!({"where":{
            "column":" id ","operator":"EQ","value":2,
            "OR":{"column":" id ","operator":"GTE","value":1}}}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let response = app.graphql_with(query, variables).await;
        {
            let seen = observed.lock().unwrap();
            assert_eq!(seen.len(), index + 1);
            assert_eq!(seen.last(), Some(&expected));
        }
        response
            .assert_graphql_ok()
            .assert_json_path("data.native", json!([{"id":"2"}]));
    }
}

#[laravel::test]
async fn native_preparation_coerces_declared_condition_and_order_lists() {
    let lighthouse = laravel_lighthouse::Lighthouse::new().schema_sdl(
        r#"type Query { native(where: _ @whereConditions(columns: ["id"]), sort: _ @orderBy(columns: ["id"])):
            [Post!]! @all(model: "Post") } type Post { id: ID! }"#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    for (query, expected) in [
        (
            "{ native(where:{AND:[{OR:[{column:ID,value:1},{column:ID,value:2}]}]},sort:[{column:ID,order:DESC}]) {id} }",
            json!([{"id":"2"},{"id":"1"}]),
        ),
        (
            "{ native(where:{AND:{OR:[{column:ID,value:1},{column:ID,value:2}]}},sort:{column:ID,order:DESC}) {id} }",
            json!([{"id":"2"},{"id":"1"}]),
        ),
        (
            "{ native(where:{OR:{AND:{column:ID,operator:EQ,value:2}}}) {id} }",
            json!([{"id":"2"}]),
        ),
    ] {
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path("data.native", expected);
    }
    for children in [
        json!([{"OR":[{"column":"ID","value":1},{"column":"ID","value":2}]}]),
        json!({"OR":[{"column":"ID","value":1},{"column":"ID","value":2}]}),
    ] {
        for sort in [
            json!([{"column":"ID","order":"DESC"}]),
            json!({"column":"ID","order":"DESC"}),
        ] {
            app.graphql_with(
                "query($children:[QueryNativeWhereWhereConditions!],$sort:[QueryNativeSortOrderByClause!]) { native(where:{AND:$children},sort:$sort) {id} }",
                json!({"children":children,"sort":sort}),
            ).await.assert_graphql_ok().assert_json_path("data.native", json!([{"id":"2"},{"id":"1"}]));
        }
    }
    app.graphql_with(
        "query($children:[QueryNativeWhereWhereConditions!]) { native(where:{OR:$children}) {id} }",
        json!({"children":{"AND":{"column":"ID","operator":"EQ","value":2}}}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.native", json!([{"id":"2"}]));
}

#[laravel::test]
async fn native_preparation_coerces_singleton_where_has_condition_lists() {
    let lighthouse = laravel_lighthouse::Lighthouse::new().schema_sdl(
        r#"
        type Query {
            posts(hasCompany: _ @whereHasConditions(columns: ["id"])): [Post!]! @all @orderBy(column: "id")
        }
        type Post { id: ID! company: Company! @belongsTo(foreignKey: "user_id") }
        type Company @model(table: "users") { id: ID! }
        "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    for (condition, expected) in [
        ("{AND:[{column:ID,value:999}]}", json!([])),
        ("{AND:{column:ID,value:999}}", json!([])),
        ("{AND:[{column:ID,value:1}]}", json!([{"id":"1"},{"id":"2"}])),
        ("{AND:{column:ID,value:1}}", json!([{"id":"1"},{"id":"2"}])),
    ] {
        app.graphql(&format!("{{ posts(hasCompany: {condition}) {{ id }} }}"))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.posts", expected);
    }
}

#[laravel::test]
async fn enhancement_singleton_groups_preserve_depth_and_leaf_arity() {
    fn nested(levels: usize) -> Value {
        let mut value = json!({"column":"ID","operator":"EQ","value":2});
        for level in 1..levels {
            value = if level % 2 == 0 {
                json!({"AND":value})
            } else {
                json!({"OR":value})
            };
        }
        value
    }
    let scopes = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&scopes);
    let lighthouse = enhancement_lighthouse("where: _ @whereConditions(columns: [\"id\"])")
        .scope("Post", "observed", move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", |info| enhanced_post_report(info, &["observed"]));
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    let request = "query($w: QueryReportWhereWhereConditions) {report(where:$w) {rows {id} total}}";
    app.graphql_with(request, json!({"w":nested(16)}))
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"2"}],"total":1}));
    assert_eq!(scopes.load(Ordering::SeqCst), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    scopes.store(0, Ordering::SeqCst);
    reads.store(0, Ordering::SeqCst);
    app.graphql_with(request, json!({"w":nested(17)}))
        .await
        .assert_graphql_error_message("Query enhancement input nesting exceeds supported depth.");
    for operator in ["BETWEEN", "NOT_BETWEEN"] {
        for value in [json!([1]), json!([1, 2, 3]), json!([[1], 2])] {
            app.graphql_with(
                request,
                json!({"w":{"AND":{"column":"ID","operator":operator,"value":value}}}),
            )
            .await
            .assert_graphql_error_message("Internal server error");
        }
    }
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn key_bearing_singletons_prepare_once_before_validation_and_native_reads() {
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&observed);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
            enum Column { ID @enum(value: "id") id @enum(value: "title") }
            type Query {
                native(ids: [ID!] = [1,2] @whereKey,
                    where: _ @whereConditions(columnsEnum: "Column"),
                    sort: _ = {column: ID, order: DESC} @orderBy(columnsEnum: "Column")):
                    [Post!]! @all(model: "Post") @validator(class: "Observe")
            }
            type Post { id: ID! }
            "#,
        )
        .validator("Observe", move |args| {
            captured.lock().unwrap().push(json!(args));
            Vec::new()
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for (query, variables, expected_args, expected_rows) in [
        (
            "{ native(where:{AND:{OR:{column:ID,operator:EQ,value:2}}},sort:{column:ID,order:DESC}) {id} }",
            json!({}),
            json!({"ids":[1,2],"where":{"operator":"=","AND":[{"operator":"=","OR":[{"column":"id","operator":"=","value":2}]}]},"sort":[{"column":"id","order":"DESC"}]}),
            json!([{"id":"2"}]),
        ),
        (
            "query($ids:[ID!],$children:[QueryNativeWhereWhereConditions!],$sort:[QueryNativeSortOrderByClause!]) { native(ids:$ids,where:{OR:$children},sort:$sort) {id} }",
            json!({"ids":"2","children":{"AND":{"column":"ID","operator":"EQ","value":2}},"sort":{"column":"ID","order":"DESC"}}),
            json!({"ids":[2],"where":{"operator":"=","OR":[{"operator":"=","AND":[{"column":"id","operator":"=","value":2}]}]},"sort":[{"column":"id","order":"DESC"}]}),
            json!([{"id":"2"}]),
        ),
        (
            "{ native {id} }",
            json!({}),
            json!({"ids":[1,2],"sort":[{"column":"id","order":"DESC"}]}),
            json!([{"id":"2"},{"id":"1"}]),
        ),
        (
            "{ native(where:null,sort:null) {id} }",
            json!({}),
            json!({"ids":[1,2],"where":null,"sort":null}),
            json!([{"id":"1"},{"id":"2"}]),
        ),
        (
            "{ native(ids:null,where:null,sort:null) {id} }",
            json!({}),
            json!({"ids":null,"where":null,"sort":null}),
            json!([]),
        ),
    ] {
        app.graphql_with(query, variables)
            .await
            .assert_ok()
            .assert_graphql_ok()
            .assert_json_path("data.native", expected_rows);
        assert_eq!(observed.lock().unwrap().last(), Some(&expected_args));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 5);
}

#[laravel::test]
async fn key_bearing_preparation_preserves_singular_and_custom_handler_shapes() {
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&observed);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"input WhereConditions { column: String operator: SQLOperator value: Mixed AND: WhereConditions }
            type Query { probe(ids: [ID!] @whereKey, where: _ @whereConditions,
                custom: _ @whereConditions(handler: "Custom")): [Post!]!
                @validator(class: "Observe") @all(model: "Post") }
            type Post { id: ID! }"#,
        )
        .validator("Observe", move |args| {
            captured.lock().unwrap().push(json!(args));
            Vec::new()
        })
        .builder_method("Custom", |_, _| {});
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for (query, variables) in [
        (
            r#"{ probe(ids:"2",where:{AND:{column:" id ",operator:EQ,value:2}},custom:{AND:{column:" id ",operator:EQ,value:2}}) {id} }"#,
            json!({}),
        ),
        (
            "query($w:WhereConditions) {probe(ids:[2],where:$w,custom:$w) {id}}",
            json!({"w":{"AND":{"column":" id ","operator":"EQ","value":2}}}),
        ),
    ] {
        app.graphql_with(query, variables)
            .await
            .assert_graphql_ok()
            .assert_json_path("data.probe", json!([{"id":"2"}]));
        assert_eq!(
            observed.lock().unwrap().last(),
            Some(&json!({"ids":[2],
            "where":{"AND":{"column":"id","operator":"=","value":2}},
            "custom":{"AND":{"column":"id","operator":"=","value":2}}}))
        );
    }
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_escaped_and_cloned_info_keeps_original_inputs_after_callback() {
    let saved = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = Arc::clone(&saved);
    let scope_calls = Arc::new(AtomicUsize::new(0));
    let applied = Arc::clone(&scope_calls);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"type Query { keep(title: String! @eq): Boolean! @field(resolver: "Keep") } type Post { id: ID! }"#,
        )
        .scope("Post", "original", move |query, args| {
            applied.fetch_add(1, Ordering::SeqCst);
            assert_eq!(args["title"], "Rust tips");
            query.where_eq("published", true);
        })
        .resolver("Keep", move |mut info| {
            let original = info.clone();
            info.args.insert("title".into(), json!("changed in callback"));
            captured.lock().unwrap().extend([info, original]);
            async { Ok(json!(true)) }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    app.graphql(r#"{ keep(title: "Rust tips") }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.keep", json!(true));
    assert_eq!(reads.load(Ordering::SeqCst), 0, "unused helper must not read");
    assert_eq!(
        scope_calls.load(Ordering::SeqCst),
        0,
        "unused helper must not invoke scopes"
    );
    let infos = std::mem::take(&mut *saved.lock().unwrap());
    assert_eq!(infos.len(), 2);
    for (index, mut info) in infos.into_iter().enumerate() {
        info.args.clear();
        for invocation in 1..=2 {
            let info = &info;
            let ids = app
                .scope(async move || {
                    let query = common::Post::query()
                        .filter(common::Post::user_id.eq(1))
                        .order_by(common::Post::id);
                    let query = info
                        .enhance_builder(query, &["original"])
                        .expect("escaped private inputs remain usable");
                    Ok::<_, laravel::Error>(query.get().await?.into_iter().map(|post| post.id).collect::<Vec<_>>())
                })
                .await
                .unwrap();
            assert_eq!(ids, [1]);
            assert_eq!(
                scope_calls.load(Ordering::SeqCst),
                index * 2 + invocation,
                "each helper call must invoke its scope, even when reusing escaped info",
            );
        }
    }
    assert_eq!(reads.load(Ordering::SeqCst), 4);
}

#[laravel::test]
async fn enhancement_preserves_flat_eq_with_deep_opaque_scope_arguments() {
    let mut opaque = json!(1);
    for _ in 1..40 {
        opaque = json!({"nested":opaque});
    }
    let original = opaque.clone();
    let scopes = Arc::new(AtomicUsize::new(0));
    let applied = Arc::clone(&scopes);
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = laravel_lighthouse::Lighthouse::new().schema_sdl(r#"
        scalar Any @scalar(class: "Any")
        type Query {
            flat(title: String! @eq, opaque: Any): Report @field(resolver: "Report")
            optional(title: String! @eq, opaque: Any, where: _ @whereConditions(columns: ["id"])): Report @field(resolver: "Report")
        }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#).scalar("Any", |_| true)
        .scope("Post", "original", move |query, args| {
            assert_eq!(args["opaque"], original);
            applied.fetch_add(1, Ordering::SeqCst);
            query.where_eq("published", true);
        })
        .resolver("Report", move |mut info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                info.args.insert("opaque".into(), json!("changed in callback"));
                let query = common::Post::query().filter(common::Post::user_id.eq(1)).order_by(common::Post::id);
                let query = info.enhance_builder(query, &["original"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for (index, (field, grouped)) in [
        ("flat", ""),
        ("optional", ""),
        ("optional", ", where:{column:ID,value:1}"),
    ]
    .into_iter()
    .enumerate()
    {
        let response = app.graphql_with(&format!(r#"query($opaque: Any) {{result: {field}(title:"Rust tips", opaque:$opaque{grouped}) {{rows {{id}} total}}}}"#), json!({"opaque":opaque})).await;
        assert_eq!(entered.load(Ordering::SeqCst), index + 1);
        response
            .assert_graphql_ok()
            .assert_json_path("data.result", json!({"rows":[{"id":"1"}],"total":1}));
    }
    assert_eq!(scopes.load(Ordering::SeqCst), 3);
    assert_eq!(reads.load(Ordering::SeqCst), 6);
}

#[laravel::test]
async fn enhancement_rejects_excessive_nesting_before_scopes_or_reads() {
    fn conditions(levels: usize) -> Value {
        let mut value = json!({"column":"ID","value":1});
        for level in 1..levels {
            value = if level % 2 == 0 {
                json!({"AND":[value,{"column":"ID","operator":"GTE","value":1}]})
            } else {
                json!({"OR":[value,{"column":"ID","value":999}]})
            };
        }
        value
    }
    fn nested_value(levels: usize) -> Value {
        let mut value = json!(1);
        for _ in 1..levels {
            value = json!({"nested":value});
        }
        value
    }
    fn grouped_value(levels: usize) -> Value {
        // Null checks ignore their value, but the newly captured grouped payload still owns it.
        json!({"column":"ID","operator":"IS_NOT_NULL","value":nested_value(levels),"AND":[{"column":"ID","value":1}]})
    }
    let scopes = Arc::new(AtomicUsize::new(0));
    let named = Arc::clone(&scopes);
    let global = Arc::clone(&scopes);
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
        scalar Any @scalar(class: "Any")
        type Query {
            native(where: _ @whereConditions(columns: ["id"])): [Post!]! @all(model: "Post")
            report(where: _ @whereConditions(columns: ["id"]), extra: Any): Report @field(resolver: "Report")
            untouched(where: _ @whereConditions(columns: ["id"]), extra: Any): Boolean! @field(resolver: "Untouched")
        }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
        )
        .scalar("Any", |_| true)
        .resolver("Untouched", |info| async move {
            Ok(json!(info.args["extra"].get("nested").is_some()))
        })
        .scope("Post", "checked", move |query, _| {
            named.fetch_add(1, Ordering::SeqCst);
            query.where_eq("published", true);
        })
        .global_scope("Post", "visible", move |query| {
            global.fetch_add(1, Ordering::SeqCst);
            query.where_eq("status", "published");
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &["checked"])
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql_with(
        "query($w: QueryNativeWhereWhereConditions) {native(where:$w) {id}}",
        json!({"w":conditions(17)}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.native", json!([{"id":"1"}]));
    let reads = enhancement_read_counter(&app).await;
    let request = "query($w: QueryReportWhereWhereConditions, $x: Any) {report(where:$w,extra:$x) {rows {id} total}}";
    for (where_value, extra) in [(conditions(17), Value::Null), (grouped_value(32), Value::Null)] {
        scopes.store(0, Ordering::SeqCst);
        reads.store(0, Ordering::SeqCst);
        app.graphql_with(request, json!({"w":where_value,"x":extra}))
            .await
            .assert_graphql_error_message("Query enhancement input nesting exceeds supported depth.");
        assert_eq!(scopes.load(Ordering::SeqCst), 0);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
    let wide = json!({"AND":(0..128).map(|_| json!({"column":"ID","value":1})).collect::<Vec<_>>()});
    for (where_value, extra) in [
        (conditions(16), Value::Null),
        (grouped_value(31), Value::Null),
        (wide, Value::Null),
    ] {
        scopes.store(0, Ordering::SeqCst);
        reads.store(0, Ordering::SeqCst);
        app.graphql_with(request, json!({"w":where_value,"x":extra}))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
        assert_eq!(scopes.load(Ordering::SeqCst), 2);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }
    assert_eq!(entered.load(Ordering::SeqCst), 5);
    scopes.store(0, Ordering::SeqCst);
    reads.store(0, Ordering::SeqCst);
    app.graphql_with(
        "query($w: QueryUntouchedWhereWhereConditions, $x: Any) {untouched(where:$w,extra:$x)}",
        json!({"w":conditions(17),"x":nested_value(33)}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.untouched", json!(true));
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn excessive_enhancement_nesting_keeps_arguments_for_can_and_cache() {
    fn conditions(levels: usize) -> Value {
        let mut value = json!({"column":"ID","value":1});
        for level in 1..levels {
            value = if level % 2 == 0 {
                json!({"AND":[value,{"column":"ID","operator":"GTE","value":1}]})
            } else {
                json!({"OR":[value,{"column":"ID","value":999}]})
            };
        }
        value
    }
    let subjects = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&subjects);
    let resolved = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&resolved);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
        type Query {
            found(id: ID, where: _ @whereConditions(columns: ["id"])): Boolean!
                @field(resolver: "Plain") @can(ability: "view", find: "id", model: "Post")
            queried(where: _ @whereConditions(columns: ["id"])): Boolean!
                @field(resolver: "Plain") @can(ability: "view", query: true, model: "Post")
            cached(tag: String, where: _ @whereConditions(columns: ["id"])): String
                @field(resolver: "Echo") @cache
        }
        type Post { id: ID! }
    "#,
        )
        .gate("view", move |check| {
            let id = check.subject.and_then(|row| row.get("id").cloned());
            seen.lock().unwrap().push(id.clone());
            async move { Ok(id == Some(json!(1))) }
        })
        .resolver("Plain", |_| async { Ok(json!(true)) })
        .resolver("Echo", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move { Ok(info.args.get("tag").cloned().unwrap_or(Value::Null)) }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let deep = conditions(17);

    // `@can(find:)` must still see the requested key and deny post 2.
    app.graphql_with(
        "query($w: QueryFoundWhereWhereConditions) {found(id: 2, where: $w)}",
        json!({"w":deep}),
    )
    .await
    .assert_graphql_error_message("This action is unauthorized.");
    assert_eq!(std::mem::take(&mut *subjects.lock().unwrap()), [Some(json!(2))]);

    // `@can(query:)` must authorize against the filtered query, which matches only post 1.
    app.graphql_with(
        "query($w: QueryQueriedWhereWhereConditions) {queried(where: $w)}",
        json!({"w":deep}),
    )
    .await
    .assert_graphql_ok()
    .assert_json_path("data.queried", json!(true));
    assert_eq!(std::mem::take(&mut *subjects.lock().unwrap()), [Some(json!(1))]);

    // The `@cache` key must keep the arguments, so different inputs never share an entry.
    let request = "query($t: String, $w: QueryCachedWhereWhereConditions) {cached(tag: $t, where: $w)}";
    for tag in ["first", "second"] {
        app.graphql_with(request, json!({"t":tag,"w":deep}))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.cached", json!(tag));
    }
    assert_eq!(resolved.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_nullable_operator_matches_native_equality() {
    let lighthouse = enhancement_lighthouse("").schema_sdl(
        r#"
        type Query {
            native(where: _ @whereConditions(columns: ["id"])): [Post!]! @all(model: "Post")
            report(where: _ @whereConditions(columns: ["id"])): Report @field(resolver: "Report")
        }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
    );
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql("{ native(where: {column:ID,operator:null,value:1}) {id} }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.native", json!([{"id":"1"}]));
    app.graphql("{ report(where: {column:ID,operator:null,value:1}) {rows {id} total} }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
}

#[laravel::test]
async fn custom_report_enhances_grouped_builtin_conditions() {
    use laravel::db::{self, col, values};

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("where: _ @whereConditions(columns: [\"id\"])")
        .global_scope("Post", "visible", |query| {
            query.filter(laravel_lighthouse::query::Condition::compare(
                "status",
                laravel_lighthouse::query::Operator::Ne,
                "hidden",
            ));
        })
        .scope("Post", "published", |query, _| {
            query.where_eq("published", true);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .join("users", col("users.id").eq(col("posts.user_id")))
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::votes.desc());
                let query = info.enhance_builder(query, &["published"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows": rows, "total": total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id: 1, title: "Grouped", votes: 30, published: true, status: "published", deleted_at: None::<String> },
                values! { user_id: 1, title: "Hidden", votes: 30, published: true, status: "hidden", deleted_at: None::<String> },
                values! { user_id: 1, title: "Deleted", votes: 30, published: true, status: "published", deleted_at: "2026-12-01 00:00:00" },
            ])
            .await
    })
    .await
    .unwrap();
    let response = app.graphql("{ report(where: {OR: [{column: ID, value: 1}, {column: ID, value: 2}, {column: ID, value: 3}, {column: ID, value: 5}, {column: ID, value: 6}, {column: ID, value: 7}]}) { rows { id } total } }").await;
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    response
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows": [{"id": "5"}, {"id": "1"}], "total": 2}));
}

#[laravel::test]
async fn enhancement_appends_plain_order_after_caller_prefix_before_tiebreaker() {
    use laravel::db::{self, col, values};

    let lighthouse = enhancement_lighthouse("sort: _ @orderBy(columns: [\"title\", \"id\"])")
        .scope("Post", "published", |query, _| {
            query.where_eq("published", true);
        })
        .resolver("Report", |info| async move {
            let base = common::Post::query()
                .join("users", col("users.id").eq(col("posts.user_id")))
                .filter(common::Post::user_id.eq(1))
                .order_by(common::Post::votes.desc());
            let count = info.enhance_builder(base.clone(), &["published"])?;
            let rows = info
                .enhance_builder(base.limit(2).offset(1), &["published"])?
                .order_by(common::Post::id);
            let total = count.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = rows.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id:1,title:"Alpha",votes:30,published:true,status:"published" },
                values! { user_id:1,title:"Zulu",votes:10,published:true,status:"published" },
                values! { user_id:1,title:"Alpha",votes:10,published:true,status:"published" },
            ])
            .await
    })
    .await
    .unwrap();
    let reads = enhancement_read_counter(&app).await;
    app.graphql("{ report(sort: [{column: TITLE, order: ASC}, {column: TITLE, order: ASC}]) { rows { id } total } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"7"},{"id":"1"}],"total":4}));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_rejects_omitted_custom_condition_handler_before_scopes_or_reads() {
    let scopes = Arc::new(AtomicUsize::new(0));
    let applied = Arc::clone(&scopes);
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse(r#"where: _ @whereConditions(handler: "Custom")"#)
        .builder_method("Custom", |query, _| {
            query.where_eq("published", true);
        })
        .global_scope("Post", "visible", move |_| {
            applied.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &[])
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    let response = app.graphql("{ report { rows { id } total } }").await;
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    response.assert_graphql_error_message("Internal server error");
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn enhancement_preserves_native_mixed_node_conjunction() {
    use laravel::db::{self, col, values};

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"
        type Query {
            native(where: _ @whereConditions(columns: ["id", "published"])): [Post!]! @all(model: "Post")
            report(where: _ @whereConditions(columns: ["id", "published"])): Report! @field(resolver: "Report")
        }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
        )
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = info.enhance_builder(common::Post::query().order_by(common::Post::id), &[])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .filter(col("id").eq(1))
            .update(values! {published:false})
            .await?;
        db::table("posts")
            .filter(col("id").eq(2))
            .update(values! {published:true})
            .await?;
        db::table("posts")
            .filter(col("id").eq(3))
            .update(values! {published:false})
            .await
    })
    .await
    .unwrap();
    let condition = "{OR:[{column:ID,value:1,AND:[{column:PUBLISHED,value:true}]},{column:ID,value:3}]}";
    let response = app
        .graphql(&format!(
            "{{ native(where:{condition}) {{ id }} report(where:{condition}) {{ rows {{ id }} total }} }}"
        ))
        .await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.native", json!([{"id":"3"}]))
        .assert_json_path("data.report", json!({"rows":[{"id":"3"}],"total":1}));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    app.graphql("{ native(where:{OR:[]}) { id } report(where:{OR:[]}) { rows { id } total } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.native", json!([]))
        .assert_json_path(
            "data.report",
            json!({"rows":[{"id":"1"},{"id":"2"},{"id":"3"},{"id":"4"}],"total":4}),
        );
    assert_eq!(entered.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_omits_empty_groups_and_preserves_builtin_leaf_values() {
    let lighthouse = enhancement_lighthouse(r#"where: _ @whereConditions(columns: ["id", "title", "body"])"#);
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    for (supplied, expected) in [
        ("", vec!["1", "2"]),
        ("(where:null)", vec!["1", "2"]),
        ("(where:{})", vec!["1", "2"]),
        ("(where:{AND:[],OR:[]})", vec!["1", "2"]),
        ("(where:{OR:[{}, {OR:[]}]})", vec!["1", "2"]),
        ("(where:{OR:[{}, {OR:[]}, {column:ID,value:2}]})", vec!["2"]),
        ("(where:{column:ID,operator:IN,value:[1,3]})", vec!["1"]),
        ("(where:{column:ID,operator:IN,value:[]})", vec![]),
        ("(where:{column:ID,operator:NOT_IN,value:[]})", vec!["1", "2"]),
        ("(where:{column:ID,operator:BETWEEN,value:[1,2]})", vec!["1", "2"]),
        ("(where:{column:ID,operator:NOT_BETWEEN,value:[1,1]})", vec!["2"]),
        ("(where:{column:BODY,operator:IS_NULL})", vec!["2"]),
        ("(where:{column:BODY,value:null})", vec!["2"]),
        (r#"(where:{column:TITLE,operator:LIKE,value:"Rust%"})"#, vec!["1"]),
        (r#"(where:{column:TITLE,operator:NOT_LIKE,value:"Rust%"})"#, vec!["2"]),
    ] {
        let response = app
            .graphql(&format!("{{ report{supplied} {{ rows {{ id }} total }} }}"))
            .await;
        response.assert_graphql_ok();
        let result = response.json();
        let rows: Vec<_> = result["data"]["report"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(rows, expected, "{supplied}");
        assert_eq!(result["data"]["report"]["total"], json!(expected.len()), "{supplied}");
    }
}

#[laravel::test]
async fn enhancement_rejects_unknown_columns_and_unsupported_group_leaves_without_dispatch_or_reads() {
    use laravel_lighthouse::query::Condition;
    let operators = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&operators);
    let scopes = Arc::new(AtomicUsize::new(0));
    let applied = Arc::clone(&scopes);
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("where: _ @whereConditions")
        .where_operator("CUSTOM", move |column, _| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            Ok(Condition::eq(column, 1))
        })
        .global_scope("Post", "visible", move |_| {
            applied.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &[])
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for condition in [
        r#"{column:"missing",operator:CUSTOM,value:1}"#,
        r#"{OR:[{column:"id",value:1},{column:"missing",operator:CUSTOM,value:2}]}"#,
        r#"{column:"id",operator:JSON_CONTAINS,value:1}"#,
        r#"{HAS:{relation:"users"}}"#,
        r#"{column:"missing",value:1}"#,
        r#"{column:"id"}"#,
        r#"{column:"id",operator:IN,value:1}"#,
        r#"{column:"id",operator:BETWEEN,value:[1]}"#,
        r#"{column:"id",operator:BETWEEN,value:[1,2,3]}"#,
        r#"{column:"id",value:{nested:1}}"#,
    ] {
        app.graphql(&format!("{{ report(where:{condition}) {{ rows {{ id }} total }} }}"))
            .await
            .assert_graphql_error_message("Internal server error");
    }
    assert_eq!(entered.load(Ordering::SeqCst), 10);
    assert_eq!(operators.load(Ordering::SeqCst), 0);
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn enhancement_preserves_group_defaults_variables_and_order_validation() {
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse(r#"where: _ = {column: ID, value: 2} @whereConditions(columns: ["id"]), sort: _ = [{column: ID, order: DESC}] @orderBy(columns: ["id"])"#)
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = info.enhance_builder(common::Post::query().filter(common::Post::user_id.eq(1)), &[])?
                    .order_by(common::Post::id);
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    for (arguments, expected) in [
        ("", vec!["2"]),
        ("(where:null)", vec!["2", "1"]),
        ("(where:null, sort:null)", vec!["1", "2"]),
        ("(where:{column:ID,value:1}, sort:[{column:ID,order:DESC}])", vec!["1"]),
    ] {
        let response = app
            .graphql(&format!("{{report{arguments} {{rows {{id}} total}}}}"))
            .await;
        response.assert_graphql_ok();
        let data = response.json();
        let rows: Vec<_> = data["data"]["report"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(rows, expected);
        assert_eq!(data["data"]["report"]["total"], json!(expected.len()));
    }
    app.graphql_with(
        "query($w: QueryReportWhereWhereConditions, $s: [QueryReportSortOrderByClause!]) { report(where:$w,sort:$s) {rows {id} total} }",
        json!({"w":{"column":"ID","value":1},"s":[{"column":"ID","order":"DESC"}]}),
    ).await.assert_graphql_ok().assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
    let reads = enhancement_read_counter(&app).await;
    for arguments in [
        "(sort:[{column:ID}])",
        "(sort:[{column:ID,order:null}])",
        "(sort:[{column:UNKNOWN,order:ASC}])",
        "(where:{column:ID,operator:UNKNOWN,value:1})",
    ] {
        let response = app.graphql(&format!("{{report{arguments} {{total}}}}")).await;
        assert!(!response.json()["errors"].as_array().unwrap().is_empty());
    }
    assert_eq!(
        entered.load(Ordering::SeqCst),
        5,
        "invalid inputs must fail before callback"
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn custom_report_enhances_caller_builder_with_explicit_scopes() {
    use laravel::db::{self, values};

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { report: PublicationReport! @field(resolver: "Report") }
            type PublicationReport { rows: [Post!]! total: Int! }
            type Post { id: ID! }
            "#,
        )
        .scope("Post", "eligible", |query, _| {
            query.where_eq("published", true);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let query = info.enhance_builder(query, &["eligible"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({ "rows": rows, "total": total }))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id: 1, title: "Distinctive", body: None::<String>, votes: 10, published: true, status: "published", tags: None::<String> },
                values! { user_id: 1, title: "Unpublished", body: None::<String>, votes: 10, published: false, status: "draft", tags: None::<String> },
            ])
            .await
    }).await.expect("report alternatives should be inserted");

    let response = app.graphql("{ report { rows { id } total } }").await;
    response.assert_ok().assert_graphql_ok().assert_json_path(
        "data.report",
        json!({ "rows": [{ "id": "1" }, { "id": "5" }], "total": 2 }),
    );
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn custom_report_enhances_caller_builder_for_changed_input() {
    use laravel::db::{self, values};

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = common::lighthouse()
        .schema_sdl(
            r#"
            type Query { report(title: String! @eq): PublicationReport! @field(resolver: "Report") }
            type PublicationReport { rows: [Post!]! total: Int! }
            type Post { id: ID! }
            "#,
        )
        .scope("Post", "eligible", |query, _| {
            query.where_eq("published", true);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let query = info.enhance_builder(query, &["eligible"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({ "rows": rows, "total": total }))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert([
                values! { user_id: 1, title: "Distinctive", body: None::<String>, votes: 10, published: true, status: "published", tags: None::<String> },
                values! { user_id: 1, title: "Unpublished", body: None::<String>, votes: 10, published: false, status: "draft", tags: None::<String> },
            ])
            .await
    }).await.expect("report alternatives should be inserted");

    let response = app
        .graphql(r#"{ report(title: "Distinctive") { rows { id } total } }"#)
        .await;
    response
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({ "rows": [{ "id": "5" }], "total": 1 }));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

fn enhancement_lighthouse(arguments: &str) -> laravel_lighthouse::Lighthouse {
    let arguments = if arguments.is_empty() {
        String::new()
    } else {
        format!("({arguments})")
    };
    laravel_lighthouse::Lighthouse::new()
        .schema_sdl(format!(
            r#"type Query {{ report{arguments}: Report @field(resolver: "Report") }}
            type Report {{ rows: [Post!]! total: Int! }} type Post {{ id: ID! }}"#,
        ))
        .resolver("Report", |info| enhanced_post_report(info, &[]))
}

async fn enhanced_post_report(
    info: laravel_lighthouse::ResolveInfo,
    scopes: &[&str],
) -> laravel_lighthouse::Result<Value> {
    let query = common::Post::query()
        .filter(common::Post::user_id.eq(1))
        .order_by(common::Post::id);
    let query = info.enhance_builder(query, scopes)?;
    let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
    let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
    Ok(json!({ "rows": rows, "total": total }))
}

#[laravel::test]
async fn enhancement_rebinding_requires_fresh_canonical_provenance() {
    use laravel_lighthouse::LighthouseServiceProvider;

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("").resolver("Report", move |info| {
        calls.fetch_add(1, Ordering::SeqCst);
        enhanced_post_report(info, &[])
    });
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .model_as::<common::Post>("Post");
    let app = common::app_from(common::configure_with(provider)).await;
    let response = app.graphql("{ report { rows { id } total } }").await;
    response
        .assert_ok()
        .assert_graphql_error_message("Internal server error");
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn enhancement_provenance_reconciliation_preserves_no_helper_paths() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::atomic::Ordering;

    for mode in 0..9 {
        let lighthouse = if mode == 8 {
            enhancement_lighthouse("").schema_sdl(
                r#"type Query { report: Report @field(resolver: "Report") }
                type Report { rows: [Post!]! total: Int! } type Post @model(table: "users") { id: ID! }"#,
            )
        } else {
            enhancement_lighthouse("")
        };
        let provider = LighthouseServiceProvider::new(lighthouse);
        let provider = match mode {
            0 => provider.model::<common::Post>(),
            1 => provider,
            2 => provider.model_as::<common::Post>("Alias"),
            3 => provider
                .model::<common::Post>()
                .configure(|l| l.model_table("Post", "users", "id")),
            4 => provider
                .model::<common::Post>()
                .configure(|l| l.model_table("Post", "posts", "user_id")),
            5 => provider.model_as::<common::Post>("Post").model::<common::Post>(),
            6 => provider
                .model::<common::Post>()
                .configure(|l| l.model_table("Post", "posts", "id")),
            7 => provider.model::<common::Post>().model_as::<common::User>("Post"),
            _ => provider.model::<common::Post>(),
        };
        let app = common::app_from(common::configure_with(provider)).await;
        let reads = enhancement_read_counter(&app).await;
        let response = app.graphql("{ report { rows { id } total } }").await;
        if mode == 0 || mode == 5 {
            response.assert_graphql_ok().assert_json_path("data.report.total", 2);
            assert_eq!(reads.load(Ordering::SeqCst), 2);
        } else {
            response.assert_graphql_error_message("Internal server error");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "mode {mode} must reject before reads");
        }
    }

    let lighthouse = enhancement_lighthouse("").schema_sdl(
        r#"
        type Query {
            report: Report @field(resolver: "Report")
            native: [Post!]! @all(model: "Alias")
        }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
    );
    let provider = LighthouseServiceProvider::new(lighthouse).model_as::<common::Post>("Alias");
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql("{ native { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.native", json!([{"id":"1"},{"id":"2"},{"id":"3"},{"id":"4"}]));
}

#[laravel::test]
async fn enhancement_scopes_deletion_and_independent_queries_preserve_caller_state() {
    use laravel::db::{self, values};
    use laravel_lighthouse::{
        LighthouseServiceProvider,
        query::{Condition, Operator},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let named = Arc::new(AtomicUsize::new(0));
    let global = Arc::new(AtomicUsize::new(0));
    let n = Arc::clone(&named);
    let g = Arc::clone(&global);
    let lighthouse = enhancement_lighthouse("")
        .scope("Post", "eligible", move |q, args| {
            assert_eq!(args, &json!({}));
            n.fetch_add(1, Ordering::SeqCst);
            q.where_eq("published", true);
        })
        .global_scope("Post", "visible", move |q| {
            g.fetch_add(1, Ordering::SeqCst);
            q.filter(Condition::compare("votes", Operator::Ge, 0));
        })
        .resolver("Report", |info| async move {
            let base = common::Post::query()
                .filter(common::Post::user_id.eq(1))
                .order_by(common::Post::id.desc());
            let count = info.enhance_builder(base.clone(), &["eligible"])?;
            let rows = info.enhance_builder(base.limit(1).offset(1), &["eligible"])?;
            let total = count.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = rows.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts").insert([
            values! { user_id: 1, title: "Hidden", votes: -1, published: true, status: "published", deleted_at: None::<String> },
            values! { user_id: 1, title: "Deleted", votes: 10, published: true, status: "published", deleted_at: Some("2026-12-01 00:00:00") },
            values! { user_id: 1, title: "Draft", votes: 10, published: false, status: "draft", deleted_at: None::<String> },
            values! { user_id: 2, title: "Other owner", votes: 10, published: true, status: "published", deleted_at: None::<String> },
            values! { user_id: 1, title: "Second", votes: 10, published: true, status: "published", deleted_at: None::<String> },
        ]).await
    }).await.unwrap();
    let reads = enhancement_read_counter(&app).await;
    app.graphql("{ report { rows { id } total } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":2}));
    assert_eq!(named.load(Ordering::SeqCst), 2);
    assert_eq!(global.load(Ordering::SeqCst), 2);
    assert_eq!(reads.load(Ordering::SeqCst), 2, "enhancement must not add reads");

    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"type Query { report: UserReport! @field(resolver: "Users") }
            type UserReport { rows: [User!]! total: Int! } type User { id: ID! }"#,
        )
        .global_scope("User", "visible", |q| {
            q.filter(Condition::compare("id", Operator::Le, 2));
        })
        .resolver("Users", |info| async move {
            let query = info.enhance_builder(common::User::query().order_by(common::User::id), &[])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows":rows,"total":total}))
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::User>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql("{ report { rows { id } total } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"},{"id":"2"}],"total":2}));
}

#[laravel::test]
async fn enhancement_rejects_unsupported_operations_before_scopes_or_reads() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    for (argument, supplied) in [
        (
            r#"title: String @where(operator: "=")"#,
            r#"(title: "private-marker-987")"#,
        ),
        ("mode: String @trashed", r#"(mode: "WITH")"#),
        (
            r#"disabled: Boolean @withoutGlobalScopes(names: ["visible"])"#,
            "(disabled: true)",
        ),
        ("take: Int @limit", "(take: 2)"),
        (
            r#"where: _ @whereConditions(columns: ["title"])"#,
            r#"(where: {HAS: {relation: "users"}})"#,
        ),
        (
            r#"title: String @eq(key: "not_a_column")"#,
            r#"(title: "private-marker-987")"#,
        ),
        ("title: String @neq", r#"(title: "private-marker-987")"#),
        (r#"sort: _ @orderBy"#, r#"(sort: [{column: "missing", order: ASC}])"#),
        ("empty: Boolean @whereNull(key: \"body\")", "(empty: true)"),
    ] {
        for debug in [false, true] {
            let entered = Arc::new(AtomicUsize::new(0));
            let scopes = Arc::new(AtomicUsize::new(0));
            let calls = Arc::clone(&entered);
            let applied = Arc::clone(&scopes);
            let lighthouse = enhancement_lighthouse(argument)
                .global_scope("Post", "visible", move |_| {
                    applied.fetch_add(1, Ordering::SeqCst);
                })
                .resolver("Report", move |info| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    enhanced_post_report(info, &[])
                });
            let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
            let app = common::app_from(
                common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", if debug { "true" } else { "false" }),
            )
            .await;
            let reads = enhancement_read_counter(&app).await;
            let response = app
                .graphql(&format!("{{ report{supplied} {{ rows {{ id }} total }} }}"))
                .await;
            response
                .assert_ok()
                .assert_graphql_error_message("Internal server error");
            assert_eq!(entered.load(Ordering::SeqCst), 1, "must reach callback: {argument}");
            assert_eq!(scopes.load(Ordering::SeqCst), 0);
            assert_eq!(reads.load(Ordering::SeqCst), 0);
            let result = response.json();
            assert!(!result.to_string().contains("private-marker-987"));
            if !debug {
                assert!(result["errors"][0]["extensions"]["debugMessage"].is_null());
            }
        }
    }
}

#[laravel::test]
async fn enhancement_rejects_blank_unrestricted_order_lists_before_scopes_or_reads() {
    let scopes = Arc::new(AtomicUsize::new(0));
    let applied = Arc::clone(&scopes);
    let globals = Arc::new(AtomicUsize::new(0));
    let global = Arc::clone(&globals);
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("sort: _ @orderBy")
        .scope("Post", "observed", move |_, _| {
            applied.fetch_add(1, Ordering::SeqCst);
        })
        .global_scope("Post", "observed", move |_| {
            global.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &["observed"])
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let reads = enhancement_read_counter(&app).await;
    for blank in ["", " ", " \\t\\n "] {
        for sort in [
            format!(r#"[{{column: "{blank}", order: DESC}}]"#),
            format!(r#"[{{column: "id", order: DESC}}, {{column: "{blank}", order: ASC}}]"#),
            format!(r#"[{{column: "{blank}", order: ASC}}, {{column: "id", order: DESC}}]"#),
        ] {
            let response = app
                .graphql(&format!("{{ report(sort: {sort}) {{ rows {{ id }} total }} }}"))
                .await;
            assert_eq!(scopes.load(Ordering::SeqCst), 0, "named scope ran for {sort}");
            assert_eq!(globals.load(Ordering::SeqCst), 0, "global scope ran for {sort}");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "database read ran for {sort}");
            response
                .assert_ok()
                .assert_graphql_error_message("Internal server error");
        }
    }
    assert_eq!(entered.load(Ordering::SeqCst), 9);
}

#[laravel::test]
async fn enhancement_preserves_absent_null_and_valid_unrestricted_order_lists() {
    let scopes = Arc::new(AtomicUsize::new(0));
    let applied = Arc::clone(&scopes);
    let globals = Arc::new(AtomicUsize::new(0));
    let global = Arc::clone(&globals);
    let lighthouse = enhancement_lighthouse("sort: _ @orderBy")
        .scope("Post", "observed", move |_, _| {
            applied.fetch_add(1, Ordering::SeqCst);
        })
        .global_scope("Post", "observed", move |_| {
            global.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", |info| async move {
            let query =
                info.enhance_builder(common::Post::query().filter(common::Post::user_id.eq(1)), &["observed"])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query
                .order_by(common::Post::id)
                .get()
                .await
                .map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({"rows": rows, "total": total}))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    for (index, (arguments, ids)) in [
        ("", vec!["1", "2"]),
        ("(sort: null)", vec!["1", "2"]),
        ("(sort: [])", vec!["1", "2"]),
        (r#"(sort: [{column: "id", order: DESC}])"#, vec!["2", "1"]),
        (
            r#"(sort: [{column: "id", order: ASC}, {column: "id", order: DESC}])"#,
            vec!["1", "2"],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let response = app
            .graphql(&format!("{{ report{arguments} {{ rows {{ id }} total }} }}"))
            .await;
        response.assert_ok().assert_graphql_ok().assert_json_path(
            "data.report",
            json!({"rows": ids.into_iter().map(|id| json!({"id": id})).collect::<Vec<_>>(), "total": 2}),
        );
        assert_eq!(scopes.load(Ordering::SeqCst), index + 1);
        assert_eq!(globals.load(Ordering::SeqCst), index + 1);
        assert_eq!(reads.load(Ordering::SeqCst), 2 * (index + 1));
    }
}

#[laravel::test]
async fn enhancement_rejects_scope_mutation_and_unknown_columns_before_reads() {
    use laravel_lighthouse::{
        LighthouseServiceProvider,
        query::{Condition, Order, Trashed},
    };
    use std::sync::atomic::Ordering;

    for mode in 0..12 {
        let lighthouse = enhancement_lighthouse(r#"title: String @eq, sort: _ @orderBy(columns: ["id"])"#)
            .scope("Post", "checked", move |q, _| match mode {
                0 => q.conditions.clear(),
                1 => q.conditions[0] = Condition::eq("title", "different"),
                2 => q.table = "users".into(),
                3 => q.trashed = Trashed::With,
                4 => q.limit = Some(1),
                5 => q.offset = Some(1),
                6 => q.orders.push(Order {
                    column: "id".into(),
                    descending: true,
                }),
                7 => q.conditions.push(Condition::eq("missing_column", 1)),
                8 => q
                    .conditions
                    .push(Condition::Any(vec![Condition::eq("published", true)])),
                _ => {
                    q.where_eq("published", true);
                }
            })
            .global_scope("Post", "global", move |q| {
                if mode == 10 {
                    q.conditions.clear();
                }
            })
            .resolver("Report", move |info| async move {
                enhanced_post_report(info, &[if mode == 11 { "missing" } else { "checked" }]).await
            });
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider)).await;
        let reads = enhancement_read_counter(&app).await;
        let response = app
            .graphql(r#"{ report(title: "Rust tips", sort:[{column:ID,order:ASC}]) { rows { id } total } }"#)
            .await;
        if mode == 9 {
            response
                .assert_graphql_ok()
                .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
            assert_eq!(reads.load(Ordering::SeqCst), 2);
        } else {
            response.assert_graphql_error_message("Internal server error");
            assert_eq!(reads.load(Ordering::SeqCst), 0, "scope mode {mode}");
        }
    }
}

#[laravel::test]
async fn enhancement_preserves_prepared_spread_rename_and_immutable_scope_arguments() {
    use laravel_lighthouse::LighthouseServiceProvider;

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            type Query {
                report(input: ReportFilter! @spread, options: Options = {marker: true} @spread): Report @field(resolver: "Report")
            }
            input ReportFilter { requested: String! @eq(key: "title") @rename(attribute: "title") }
            input Options { marker: Boolean }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scope("Post", "eligible", |q, args| {
            assert_eq!(args, &json!({"title":"Rust tips"}));
            q.where_eq("published", true);
        })
        .resolver("Report", move |mut info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(info.args, json!({"title":"Rust tips"}).as_object().unwrap().clone());
                info.args
                    .insert("title".into(), json!("mutated after native preparation"));
                enhanced_post_report(info, &["eligible"]).await
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let response = app
        .graphql_with(
            "query($filter: ReportFilter!, $options: Options) {
                aliased: report(input: $filter, options: $options) { rows { id } total }
            }",
            json!({"filter":{"requested":"Rust tips"}}),
        )
        .await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.aliased", json!({"rows":[{"id":"1"}],"total":1}));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn enhancement_values_preserve_null_omission_defaults_and_bound_json() {
    use laravel::db::{self, values};
    use laravel_lighthouse::LighthouseServiceProvider;

    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            scalar Any @scalar(class: "Any")
            type Query {
                report(body: Any @eq, votes: Float @eq, published: Boolean @eq): Report @field(resolver: "Report")
                defaulted(body: String = "Borrow wisely" @eq): Report @field(resolver: "Report")
            }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scalar("Any", |_| true);
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts").insert(values! { user_id: 1, title: "Structured", body: r#"{"k":1}"#, votes: 7, published: true, status: "published" }).await
    }).await.unwrap();
    for (query, path, expected) in [
        (
            "{ report { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"1"},{"id":"2"},{"id":"5"}],"total":3}),
        ),
        (
            "{ report(body: null) { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"2"}],"total":1}),
        ),
        (
            "{ report(body: {k: 1}) { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"5"}],"total":1}),
        ),
        (
            "{ report(votes: 10.0, published: true) { rows { id } total } }",
            "report",
            json!({"rows":[{"id":"1"}],"total":1}),
        ),
        (
            "{ report(votes: -2) { rows { id } total } }",
            "report",
            json!({"rows":[],"total":0}),
        ),
        (
            "{ defaulted { rows { id } total } }",
            "defaulted",
            json!({"rows":[{"id":"1"}],"total":1}),
        ),
        (
            "{ defaulted(body: null) { rows { id } total } }",
            "defaulted",
            json!({"rows":[{"id":"2"}],"total":1}),
        ),
    ] {
        app.graphql(query)
            .await
            .assert_graphql_ok()
            .assert_json_path(&format!("data.{path}"), expected);
    }
    for (value, id) in [(json!({"k":1}), "5"), (json!(" Borrow wisely "), "1"), (json!(""), "2")] {
        app.graphql_with(
            "query($body: Any) { report(body: $body) { rows { id } total } }",
            json!({"body":value}),
        )
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":id}],"total":1}));
    }

    let query = "query ($missing: Any, $body: Any, $text: String) {
        omitted: report(body: $missing) { rows { id } total }
        explicit: report(body: $body) { rows { id } total }
        defaulted(body: $text) { rows { id } total }
    }";
    app.graphql_with(query, json!({"body": null}))
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data.omitted",
            json!({"rows":[{"id":"1"},{"id":"2"},{"id":"5"}],"total":3}),
        )
        .assert_json_path("data.explicit", json!({"rows":[{"id":"2"}],"total":1}))
        .assert_json_path("data.defaulted", json!({"rows":[{"id":"1"}],"total":1}));
}

#[laravel::test]
async fn enhancement_preserves_native_scope_conventions_and_middleware_forwarding() {
    use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};
    use std::sync::{Arc, Mutex};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&seen);
    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
            report(marker: String!): Report @field(resolver: "Report")
            native(marker: Int @scope(name: "seen")): [Post!]! @all(scopes: ["seen"])
        } type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
        )
        .scope("Post", "seen", move |_, args| {
            observed.lock().unwrap().push(args.clone());
        })
        .field_middleware(|mut info, next| {
            Box::pin(async move {
                if info.parent_type() == "Query" && info.field_name() == "report" {
                    info.root = Some(json!({"forwarded":true}).as_object().unwrap().clone());
                }
                next.run(info).await
            })
        })
        .resolver("Report", |info| async move {
            assert_eq!(info.root.as_ref().unwrap()["forwarded"], true);
            enhanced_post_report(info, &["seen"]).await
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.graphql(r#"{ report(marker: "custom") { total } native(marker: 9) { id } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.report.total", 2);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(seen.contains(&Value::Null));
    assert!(seen.contains(&json!(9)));
    assert!(seen.contains(&json!({"marker":"custom"})));
}

#[laravel::test]
async fn enhancement_isolates_overlapping_authenticated_requests_and_aliases() {
    use laravel_lighthouse::{LighthouseServiceProvider, query::Condition};
    use std::sync::Arc;

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let lighthouse = enhancement_lighthouse("title: String! @eq")
        .scope("Post", "eligible", |q, args| {
            assert!(args["title"] == "Rust tips" || args["title"] == "GraphQL 101");
            q.filter(Condition::eq("published", true));
        })
        .resolver("Report", move |info| {
            let barrier = Arc::clone(&barrier);
            async move {
                let owner = info.context.user().unwrap().attributes()["id"].as_i64().unwrap();
                let base = common::Post::query()
                    .filter(common::Post::user_id.eq(owner))
                    .order_by(common::Post::id);
                let query = info.enhance_builder(base, &["eligible"])?;
                barrier.wait().await;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::Post>()
        .auth::<common::User>();
    let app = common::app_from(common::configure_with(provider)).await;
    let first = common::user(&app, 1).await;
    let second = common::user(&app, 2).await;
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(
            app.graphql_with(
                "query($title: String!) { alpha: report(title: $title) { rows { id } total } }",
                json!({"title":"Rust tips"})
            )
            .acting_as(&first),
            app.graphql_with(
                "query($title: String!) { beta: report(title: $title) { rows { id } total } }",
                json!({"title":"GraphQL 101"})
            )
            .acting_as(&second),
        )
    })
    .await
    .expect("both requests must overlap and complete");
    a.assert_graphql_ok()
        .assert_json_path("data.alpha", json!({"rows":[{"id":"1"}],"total":1}));
    b.assert_graphql_ok()
        .assert_json_path("data.beta", json!({"rows":[{"id":"3"}],"total":1}));
}

#[laravel::test]
async fn enhancement_keeps_admission_guards_and_resolver_overrides_separate() {
    use laravel_lighthouse::{DirectiveExtension, GraphQL, LighthouseServiceProvider, SchemaError};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let error = GraphQL::build(
        enhancement_lighthouse(r#"scope: Boolean @scope(name: "eligible")"#).scope("Post", "eligible", |_, _| {}),
    )
    .unwrap_err();
    assert!(matches!(error, SchemaError::Definition(_)));
    assert!(error.to_string().contains("model [Report]"));

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
        type Query { report: Report @field(resolver: "Report") @guard }
        type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
    "#,
        )
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &[])
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    app.graphql("{ report { total } }")
        .await
        .assert_graphql_error_message("Unauthenticated.");
    assert_eq!(entered.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    for builtin in [false, true] {
        let mut lighthouse = enhancement_lighthouse("");
        if builtin {
            lighthouse = lighthouse.directive(
                DirectiveExtension::resolver("directive @field(resolver: String!) on FIELD_DEFINITION", |_, info| {
                    enhanced_post_report(info, &[])
                })
                .override_builtin(),
            );
        } else {
            lighthouse = lighthouse
                .schema_sdl(
                    r#"
                type Query { report: Report @replacement }
                type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
            "#,
                )
                .directive(DirectiveExtension::resolver(
                    "directive @replacement on FIELD_DEFINITION",
                    |_, info| enhanced_post_report(info, &[]),
                ));
        }
        let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(common::configure_with(provider)).await;
        let reads = enhancement_read_counter(&app).await;
        app.graphql("{ report { total } }")
            .await
            .assert_graphql_error_message("Internal server error");
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
}

#[laravel::test]
async fn enhancement_qualifies_only_canonical_columns_on_joined_model_queries() {
    use laravel::db::{self, col, values};
    use laravel_lighthouse::{
        LighthouseServiceProvider,
        query::{Condition, Operator},
    };

    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("minimum: Int!, id: Int @eq")
        .scope("Post", "minimum", |query, args| {
            query.filter(Condition::compare("id", Operator::Ge, args["minimum"].clone()));
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let query = common::Post::query()
                    .join("users", col("users.id").eq(col("posts.user_id")))
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::votes.desc());
                let query = info.enhance_builder(query, &["minimum"])?;
                let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    app.scope(async || {
        db::table("posts")
            .insert(values! {user_id:1,title:"Joined",votes:30,published:true,status:"published"})
            .await
    })
    .await
    .unwrap();
    let response = app.graphql("{ ranged: report(minimum: 2) { rows { id } total } exact: report(minimum: 1, id: 5) { rows { id } total } }").await;
    response
        .assert_graphql_ok()
        .assert_json_path("data.ranged", json!({"rows":[{"id":"5"},{"id":"2"}],"total":2}))
        .assert_json_path("data.exact", json!({"rows":[{"id":"5"}],"total":1}));
    assert_eq!(entered.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_rejects_nonspread_recursive_eq_before_scopes_or_reads() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let entered = Arc::new(AtomicUsize::new(0));
    let scopes = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let named = Arc::clone(&scopes);
    let global = Arc::clone(&scopes);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            input Filter { title: String @eq next: Filter }
            type Query { report(input: Filter @spread): Report @field(resolver: "Report") }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scope("Post", "eligible", move |_, _| {
            named.fetch_add(1, Ordering::SeqCst);
        })
        .global_scope("Post", "visible", move |_| {
            global.fetch_add(1, Ordering::SeqCst);
        })
        .resolver("Report", move |info| {
            calls.fetch_add(1, Ordering::SeqCst);
            enhanced_post_report(info, &["eligible"])
        });
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    let response = app
        .graphql(r#"{ report(input: {next: {title: "Nested filter"}}) { rows { id } total } }"#)
        .await;
    response
        .assert_ok()
        .assert_graphql_error_message("Internal server error");
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    assert_eq!(scopes.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[laravel::test]
async fn enhancement_preserves_recursive_plain_inputs_and_shared_input_types() {
    use laravel_lighthouse::LighthouseServiceProvider;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let scopes = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&scopes);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            input Plain { title: String next: Plain left: Leaf right: Leaf }
            input Leaf { note: String }
            type Query { report(input: Plain @spread): Report @field(resolver: "Report") }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }
        "#,
        )
        .scope("Post", "observed", move |query, args| {
            assert_eq!(
                args,
                &json!({"title":"Outer","next":{"title":"Inner"},"left":{"note":"L"},"right":{"note":"R"}})
            );
            observed.fetch_add(1, Ordering::SeqCst);
            query.where_eq("published", true);
        })
        .resolver("Report", |info| enhanced_post_report(info, &["observed"]));
    let provider = LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    app.graphql(r#"{ report(input: {title: "Outer", next: {title: "Inner"}, left: {note: "L"}, right: {note: "R"}}) { rows { id } total } }"#)
        .await.assert_ok().assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
    assert_eq!(scopes.load(Ordering::SeqCst), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_debug_excludes_private_captured_arguments() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const PRIVATE_MARKER: &str = "captured-only-value-417";
    const PUBLIC_CONTROL: &str = "visible-public-control";
    let entered = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse("")
        .schema_sdl(
            r#"
            type Query { report(title: String! @eq): DebugReport! @field(resolver: "Report") }
            type DebugReport {
                received: Boolean! publicVisible: Boolean! argsEmpty: Boolean!
                privateLeaked: Boolean! cloneLeaked: Boolean!
            }
        "#,
        )
        .resolver("Report", move |mut info| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                let received = info.args.get("title").and_then(Value::as_str) == Some(PRIVATE_MARKER);
                info.args.insert("public_control".to_owned(), json!(PUBLIC_CONTROL));
                let public_visible = format!("{info:?}").contains(PUBLIC_CONTROL);
                info.args.clear();
                let rendered = format!("{info:?}");
                let cloned = format!("{:?}", info.clone());
                Ok(json!({
                    "received": received, "publicVisible": public_visible, "argsEmpty": info.args.is_empty(),
                    "privateLeaked": rendered.contains(PRIVATE_MARKER), "cloneLeaked": cloned.contains(PRIVATE_MARKER)
                }))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let query = format!(
        r#"{{ report(title: "{PRIVATE_MARKER}") {{ received publicVisible argsEmpty privateLeaked cloneLeaked }} }}"#
    );
    app.graphql(&query)
        .await
        .assert_ok()
        .assert_graphql_ok()
        .assert_json_path(
            "data.report",
            json!({"received":true,"publicVisible":true,"argsEmpty":true,"privateLeaked":false,"cloneLeaked":false}),
        );
    assert_eq!(entered.load(Ordering::SeqCst), 1);
}

#[laravel::test]
async fn enhancement_dispatches_registered_leaf_for_independent_count_and_rows() {
    use laravel_lighthouse::query::Condition;

    let operators = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&operators);
    let entered = Arc::new(AtomicUsize::new(0));
    let reached = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse(r#"where: _ @whereConditions(columns: ["published"])"#)
        .where_operator("CUSTOM", move |column, value| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            assert_eq!(column, "published");
            assert_eq!(value, Some(&json!(true)));
            Ok(Condition::eq(
                column,
                value.cloned().expect("supplied custom leaf value"),
            ))
        })
        .resolver("Report", move |info| {
            let reached = Arc::clone(&reached);
            async move {
                let count_query = common::Post::query().filter(common::Post::user_id.eq(1));
                reached.fetch_add(1, Ordering::SeqCst);
                let count_query = info.enhance_builder(count_query, &[])?;
                let total = count_query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows_query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let rows_query = info.enhance_builder(rows_query, &[])?;
                let rows = rows_query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;

    let response = app
        .graphql("{ report(where:{column:PUBLISHED,operator:CUSTOM,value:true}) { rows { id } total } }")
        .await;
    assert_eq!(
        entered.load(Ordering::SeqCst),
        1,
        "Report resolver must reach the first enhance_builder call before dispatch is assessed"
    );
    assert_eq!(
        operators.load(Ordering::SeqCst),
        2,
        "CUSTOM must dispatch once in each independent count/row enhance_builder call after Report reaches the helper"
    );
    response
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[{"id":"1"}],"total":1}));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_preserves_returned_boolean_trees_and_empty_constants() {
    use laravel_lighthouse::query::Condition;

    let operators = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&operators);
    let entered = Arc::new(AtomicUsize::new(0));
    let reached = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse(r#"where: _ @whereConditions(columns: ["id", "published"])"#)
        .where_operator("CUSTOM", move |column, value| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            assert_eq!(column, "id");
            Ok(match value.and_then(Value::as_str) {
                Some("nested") => Condition::All(vec![
                    Condition::Any(vec![
                        Condition::eq("id", 1),
                        Condition::eq("id", 2),
                        Condition::eq("id", 3),
                    ]),
                    Condition::eq("published", true),
                ]),
                Some("true") => Condition::All(Vec::new()),
                Some("false") => Condition::Any(Vec::new()),
                Some("true_in_or") => Condition::Any(vec![Condition::All(Vec::new()), Condition::eq("id", 999)]),
                Some("false_in_and") => {
                    Condition::All(vec![Condition::Any(Vec::new()), Condition::eq("published", true)])
                }
                _ => {
                    return Err(laravel_lighthouse::Error::internal(
                        "Unexpected Boolean-tree test mode.",
                    ));
                }
            })
        })
        .resolver("Report", move |info| {
            let reached = Arc::clone(&reached);
            async move {
                let count_query = common::Post::query().filter(common::Post::user_id.eq(1));
                reached.fetch_add(1, Ordering::SeqCst);
                let count_query = info.enhance_builder(count_query, &[])?;
                let total = count_query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows_query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let rows_query = info.enhance_builder(rows_query, &[])?;
                let rows = rows_query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;

    for (case, condition, expected_callbacks, expected_report) in [
        (
            "nested returned tree",
            r#"{column:ID,operator:CUSTOM,value:"nested"}"#,
            2,
            json!({"rows":[{"id":"1"}],"total":1}),
        ),
        (
            "root returned true",
            r#"{column:ID,operator:CUSTOM,value:"true"}"#,
            2,
            json!({"rows":[{"id":"1"},{"id":"2"}],"total":2}),
        ),
        (
            "root returned false",
            r#"{column:ID,operator:CUSTOM,value:"false"}"#,
            2,
            json!({"rows":[],"total":0}),
        ),
        (
            "returned true inside OR",
            r#"{column:ID,operator:CUSTOM,value:"true_in_or"}"#,
            2,
            json!({"rows":[{"id":"1"},{"id":"2"}],"total":2}),
        ),
        (
            "returned false inside AND",
            r#"{column:ID,operator:CUSTOM,value:"false_in_and"}"#,
            2,
            json!({"rows":[],"total":0}),
        ),
        (
            "empty input OR is absent",
            r#"{OR:[]}"#,
            0,
            json!({"rows":[{"id":"1"},{"id":"2"}],"total":2}),
        ),
        (
            "mixed empty input OR retains real alternative",
            r#"{OR:[{},{column:ID,value:1}]}"#,
            0,
            json!({"rows":[{"id":"1"}],"total":1}),
        ),
    ] {
        let entered_before = entered.load(Ordering::SeqCst);
        let operators_before = operators.load(Ordering::SeqCst);
        let reads_before = reads.load(Ordering::SeqCst);
        let response = app
            .graphql(&format!("{{ report(where:{condition}) {{ rows {{ id }} total }} }}"))
            .await;
        assert_eq!(
            entered.load(Ordering::SeqCst) - entered_before,
            1,
            "{case}: Report resolver must reach the first enhance_builder call before dispatch is assessed"
        );
        assert_eq!(
            operators.load(Ordering::SeqCst) - operators_before,
            expected_callbacks,
            "{case}: CUSTOM must dispatch once per supplied leaf in each independent count/row enhance_builder call"
        );
        response.assert_graphql_ok();
        assert_eq!(response.json()["data"]["report"], expected_report, "{case}");
        assert_eq!(
            reads.load(Ordering::SeqCst) - reads_before,
            2,
            "{case}: independent count and rows must each read once, including false predicates"
        );
    }
}

#[laravel::test]
async fn enhancement_validates_returned_scalar_leaf_families_in_boolean_trees() {
    use laravel_lighthouse::query::{Condition, DatePart, Operator, TextPosition};

    let member = |values, negate| Condition::In {
        column: "id".into(),
        values,
        negate,
    };
    let range = |low, high, negate| Condition::Between {
        column: "id".into(),
        low,
        high,
        negate,
    };
    let null = |negate| Condition::Null {
        column: "body".into(),
        negate,
    };
    let mut cases: Vec<(String, Condition, Option<Vec<&str>>)> = vec![
        ("ne", Condition::compare("id", Operator::Ne, 1), vec!["2"]),
        ("eq", Condition::eq("id", 1), vec!["1"]),
        ("lt", Condition::compare("id", Operator::Lt, 2), vec!["1"]),
        ("le", Condition::compare("id", Operator::Le, 1), vec!["1"]),
        ("gt", Condition::compare("id", Operator::Gt, 1), vec!["2"]),
        ("ge", Condition::compare("id", Operator::Ge, 2), vec!["2"]),
        ("like", Condition::compare("title", Operator::Like, "Rust%"), vec!["1"]),
        (
            "not like",
            Condition::compare("title", Operator::NotLike, "Rust%"),
            vec!["2"],
        ),
        ("eq null", Condition::eq("body", Value::Null), vec!["2"]),
        (
            "ne null",
            Condition::compare("body", Operator::Ne, Value::Null),
            vec!["1"],
        ),
        ("in", member(vec![json!(1), json!(3)], false), vec!["1"]),
        ("not in", member(vec![json!(1)], true), vec!["2"]),
        ("empty in", member(vec![], false), vec![]),
        ("empty not in", member(vec![], true), vec!["1", "2"]),
        ("null in list", member(vec![json!(1), Value::Null], false), vec!["1"]),
        ("null not in list", member(vec![json!(1), Value::Null], true), vec![]),
        ("between", range(json!(1), json!(2), false), vec!["1", "2"]),
        ("not between", range(json!(1), json!(1), true), vec!["2"]),
        ("null bounds", range(Value::Null, Value::Null, false), vec![]),
        ("negated null bounds", range(Value::Null, Value::Null, true), vec![]),
        ("is null", null(false), vec!["2"]),
        ("is not null", null(true), vec!["1"]),
    ]
    .into_iter()
    .map(|(name, leaf, ids)| {
        (
            name.into(),
            Condition::All(vec![
                Condition::Any(vec![leaf]),
                Condition::Any(vec![
                    Condition::eq("id", 1),
                    Condition::eq("id", 2),
                    Condition::eq("id", 3),
                ]),
            ]),
            Some(ids),
        )
    })
    .collect();
    for (name, invalid) in [
        (
            "text",
            Condition::Text {
                column: "title".into(),
                position: TextPosition::Contains,
                value: "Rust".into(),
            },
        ),
        (
            "date part",
            Condition::Compare {
                column: "id".into(),
                operator: Operator::Eq,
                value: json!(1),
                part: Some(DatePart::Year),
            },
        ),
        ("object comparison", Condition::eq("id", json!({"unexpected": 1}))),
        (
            "object membership",
            member(vec![json!(1), json!({"unexpected": 1})], false),
        ),
        ("array range bound", range(json!(1), json!([2]), false)),
        ("unknown comparison column", Condition::eq("missing_column", 1)),
        (
            "unknown membership column",
            Condition::In {
                column: "missing_column".into(),
                values: vec![json!(1)],
                negate: false,
            },
        ),
        (
            "unknown range column",
            Condition::Between {
                column: "missing_column".into(),
                low: json!(1),
                high: json!(2),
                negate: false,
            },
        ),
        (
            "unknown null column",
            Condition::Null {
                column: "missing_column".into(),
                negate: false,
            },
        ),
    ] {
        cases.push((
            format!("{name} after true OR"),
            Condition::Any(vec![Condition::All(Vec::new()), invalid.clone()]),
            None,
        ));
        cases.push((
            format!("{name} after false AND"),
            Condition::All(vec![Condition::Any(Vec::new()), invalid]),
            None,
        ));
    }
    let returned: Arc<Vec<_>> = Arc::new(cases.iter().map(|(_, condition, _)| condition.clone()).collect());
    let operators = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&operators);
    let entered = Arc::new(AtomicUsize::new(0));
    let reached = Arc::clone(&entered);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                report(where: _ @whereConditions(columns: ["id", "title", "body"])): Report! @field(resolver: "Report")
            }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
        )
        .where_operator("CUSTOM", move |column, value| {
            dispatched.fetch_add(1, Ordering::SeqCst);
            assert_eq!(column, "id");
            value
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| returned.get(index))
                .cloned()
                .ok_or_else(|| laravel_lighthouse::Error::internal("Unexpected scalar-family test mode."))
        })
        .resolver("Report", move |info| {
            let reached = Arc::clone(&reached);
            async move {
                let count = common::Post::query().filter(common::Post::user_id.eq(1));
                reached.fetch_add(1, Ordering::SeqCst);
                let count = info.enhance_builder(count, &[])?;
                let total = count.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let rows = info.enhance_builder(rows, &[])?;
                let rows = rows.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows": rows, "total": total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let reads = enhancement_read_counter(&app).await;

    for (index, (case, _, expected)) in cases.iter().enumerate() {
        let entered_before = entered.load(Ordering::SeqCst);
        let operators_before = operators.load(Ordering::SeqCst);
        let reads_before = reads.load(Ordering::SeqCst);
        let response = app
            .graphql(&format!(
                "{{ report(where:{{column:ID,operator:CUSTOM,value:{index}}}) {{ rows {{ id }} total }} }}"
            ))
            .await;
        assert_eq!(
            entered.load(Ordering::SeqCst) - entered_before,
            1,
            "{case}: Report must reach the first enhance_builder call"
        );
        assert_eq!(
            operators.load(Ordering::SeqCst) - operators_before,
            if expected.is_some() { 2 } else { 1 },
            "{case}: CUSTOM dispatch count must distinguish independent enhancements from rejected output"
        );
        let result = response.json();
        if let Some(ids) = expected {
            response.assert_graphql_ok();
            let rows: Vec<_> = ids.iter().map(|id| json!({"id": id})).collect();
            assert_eq!(
                result["data"]["report"],
                json!({"rows": rows, "total": ids.len()}),
                "{case}"
            );
        } else {
            assert_eq!(result["data"], Value::Null, "{case}: response: {result}");
            let errors = result["errors"]
                .as_array()
                .expect("rejected output must produce GraphQL errors");
            assert_eq!(
                errors.len(),
                1,
                "{case}: exactly one output-validation error; response: {result}"
            );
            assert_eq!(errors[0]["message"], "Internal server error", "{case}");
            assert_eq!(errors[0]["path"], json!(["report"]), "{case}");
            assert!(
                errors[0].get("extensions").is_none(),
                "{case}: no internal detail exposure; response: {result}; extensions: {:?}; reads: {}",
                errors[0].get("extensions"),
                reads.load(Ordering::SeqCst) - reads_before,
            );
        }
        assert_eq!(
            reads.load(Ordering::SeqCst) - reads_before,
            if expected.is_some() { 2 } else { 0 },
            "{case}: rejected descendants must fail before reads, even behind Boolean constants"
        );
    }
}

#[laravel::test]
async fn enhancement_passes_opaque_registered_values_without_weakening_builtin_inputs() {
    use laravel_lighthouse::query::Condition;

    let cases = Arc::new(vec![
        ("object", Some(json!({"id": 1})), "1"),
        ("list", Some(json!([2, 3])), "2"),
        ("empty object", Some(json!({})), "1"),
        ("empty list", Some(json!([])), "2"),
        (
            "opaque group keys",
            Some(json!({"AND": "opaque", "OR": [{"column": "not_a_column"}]})),
            "1",
        ),
        ("omitted value", None, "1"),
        ("explicit null", Some(Value::Null), "2"),
    ]);
    let expected = Arc::clone(&cases);
    let operators = Arc::new(AtomicUsize::new(0));
    let dispatched = Arc::clone(&operators);
    let entered = Arc::new(AtomicUsize::new(0));
    let reached = Arc::clone(&entered);
    let lighthouse = laravel_lighthouse::Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                report(where: _ @whereConditions(columns: ["id"])): Report! @field(resolver: "Report")
            }
            type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
        )
        .where_operator("CUSTOM", move |column, value| {
            let call = dispatched.fetch_add(1, Ordering::SeqCst);
            let (case, payload, id) = expected.get(call / 2).expect("unexpected opaque-value callback");
            assert_eq!(column, "id", "{case}: prepared column");
            assert_eq!(value, payload.as_ref(), "{case}: complete prepared payload");
            Ok(Condition::In {
                column: column.into(),
                values: vec![json!(if *id == "1" { 1 } else { 2 }), json!(3)],
                negate: false,
            })
        })
        .resolver("Report", move |info| {
            let reached = Arc::clone(&reached);
            async move {
                let count = common::Post::query().filter(common::Post::user_id.eq(1));
                reached.fetch_add(1, Ordering::SeqCst);
                let count = info.enhance_builder(count, &[])?;
                let total = count.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let rows = info.enhance_builder(rows, &[])?;
                let rows = rows.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows": rows, "total": total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", "false")).await;
    let reads = enhancement_read_counter(&app).await;

    for (case, value, id) in cases.iter() {
        let entered_before = entered.load(Ordering::SeqCst);
        let operators_before = operators.load(Ordering::SeqCst);
        let reads_before = reads.load(Ordering::SeqCst);
        let mut leaf = json!({"column": "ID", "operator": "CUSTOM"});
        if let Some(value) = value {
            leaf["value"] = value.clone();
        }
        let response = app
            .graphql_with(
                "query($where: QueryReportWhereWhereConditions) { report(where: $where) { rows { id } total } }",
                json!({"where": leaf}),
            )
            .await;
        let result = response.json();
        assert_eq!(
            entered.load(Ordering::SeqCst) - entered_before,
            1,
            "{case}: Report must reach the first enhance_builder call; response: {result}"
        );
        assert_eq!(
            operators.load(Ordering::SeqCst) - operators_before,
            2,
            "{case}: CUSTOM must dispatch for independent count and rows; response: {result}; reads: {}",
            reads.load(Ordering::SeqCst) - reads_before,
        );
        response.assert_graphql_ok();
        assert_eq!(
            result["data"]["report"],
            json!({"rows": [{"id": id}], "total": 1}),
            "{case}: preserve the predicate and caller fence"
        );
        assert_eq!(reads.load(Ordering::SeqCst) - reads_before, 2, "{case}");
    }

    for (case, leaf) in [
        (
            "builtin object EQ",
            json!({"column": "ID", "operator": "EQ", "value": {"id": 1}}),
        ),
        (
            "builtin object IN member",
            json!({"column": "ID", "operator": "IN", "value": [1, {"id": 2}]}),
        ),
        (
            "builtin object BETWEEN bound",
            json!({"column": "ID", "operator": "BETWEEN", "value": [1, {"id": 2}]}),
        ),
    ] {
        let entered_before = entered.load(Ordering::SeqCst);
        let operators_before = operators.load(Ordering::SeqCst);
        let reads_before = reads.load(Ordering::SeqCst);
        let response = app
            .graphql_with(
                "query($where: QueryReportWhereWhereConditions) { report(where: $where) { rows { id } total } }",
                json!({"where": leaf}),
            )
            .await;
        let result = response.json();
        assert_eq!(
            entered.load(Ordering::SeqCst) - entered_before,
            1,
            "{case}: Report must reach the first enhance_builder call; response: {result}"
        );
        assert_eq!(
            operators.load(Ordering::SeqCst) - operators_before,
            0,
            "{case}: response: {result}"
        );
        assert_eq!(result["data"], Value::Null, "{case}: response: {result}");
        let errors = result["errors"]
            .as_array()
            .expect("builtin rejection must produce GraphQL errors");
        assert_eq!(errors.len(), 1, "{case}: response: {result}");
        assert_eq!(
            errors[0]["message"], "Internal server error",
            "{case}: response: {result}"
        );
        assert_eq!(errors[0]["path"], json!(["report"]), "{case}: response: {result}");
        assert!(
            errors[0].get("extensions").is_none(),
            "{case}: no internal detail exposure; response: {result}; reads: {}",
            reads.load(Ordering::SeqCst) - reads_before,
        );
        assert_eq!(
            reads.load(Ordering::SeqCst) - reads_before,
            0,
            "{case}: response: {result}"
        );
    }
}

#[laravel::test]
async fn enhancement_preserves_registered_callback_errors_without_fallback_or_reads() {
    use laravel_lighthouse::Error;
    use laravel_lighthouse::query::Condition;
    use laravel_lighthouse::schema::{Directive, Kind, document::EnumValueDef};

    for debug in [false, true] {
        let entered = Arc::new(AtomicUsize::new(0));
        let reached = Arc::clone(&entered);
        let operators = Arc::new(AtomicUsize::new(0));
        let dispatched = Arc::clone(&operators);
        let later = Arc::new(AtomicUsize::new(0));
        let visited = Arc::clone(&later);
        let continued = Arc::new(AtomicUsize::new(0));
        let proceeded = Arc::clone(&continued);
        let scopes = Arc::new(AtomicUsize::new(0));
        let named = Arc::clone(&scopes);
        let global = Arc::clone(&scopes);
        let lighthouse = laravel_lighthouse::Lighthouse::new()
            .schema_sdl(
                r#"type Query {
                    report(where: _ @whereConditions(columns: ["id"])): Report! @field(resolver: "Report")
                }
                type Report { rows: [Post!]! total: Int! } type Post { id: ID! }"#,
            )
            .where_operator("FAIL", move |column, value| {
                dispatched.fetch_add(1, Ordering::SeqCst);
                assert_eq!(column, "id");
                Err(match value.and_then(Value::as_str) {
                    Some("client") => Error::client("Callback rejected input."),
                    Some("authorization message") => Error::Authorization(Some("Callback denied access.".into())),
                    Some("authorization default") => Error::Authorization(None),
                    Some("validation") => {
                        Error::validation([("where.value".into(), vec!["Invalid callback value.".into()])].into())
                    }
                    Some("internal") => Error::internal("Distinct callback failure."),
                    _ => panic!("unexpected callback-error test mode"),
                })
            })
            .where_operator("LATER", move |column, _| {
                visited.fetch_add(1, Ordering::SeqCst);
                Ok(Condition::eq(column, 1))
            })
            .manipulate_ast(|event| {
                let Kind::Enum { values } = &mut event.document.types.get_mut("SQLOperator").unwrap().kind else {
                    panic!("SQLOperator should be an enum");
                };
                values.push(EnumValueDef {
                    name: "UNKNOWN_TOKEN".into(),
                    description: None,
                    directives: vec![Directive::new("enum").arg("value", "UNREGISTERED_INTERNAL")],
                });
                Ok(())
            })
            .scope("Post", "tracked", move |_, _| {
                named.fetch_add(1, Ordering::SeqCst);
            })
            .global_scope("Post", "tracked", move |_| {
                global.fetch_add(1, Ordering::SeqCst);
            })
            .resolver("Report", move |info| {
                let reached = Arc::clone(&reached);
                let proceeded = Arc::clone(&proceeded);
                async move {
                    let query = common::Post::query().filter(common::Post::user_id.eq(1));
                    reached.fetch_add(1, Ordering::SeqCst);
                    let query = info.enhance_builder(query, &["tracked"])?;
                    proceeded.fetch_add(1, Ordering::SeqCst);
                    let total = query.clone().count().await.map_err(Error::internal)?;
                    let rows = query.order_by(common::Post::id).get().await.map_err(Error::internal)?;
                    Ok(json!({"rows": rows, "total": total}))
                }
            });
        let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
        let app = common::app_from(
            common::configure_with(provider).with_env("LIGHTHOUSE_DEBUG", if debug { "true" } else { "false" }),
        )
        .await;
        let reads = enhancement_read_counter(&app).await;
        let counters = [&entered, &operators, &continued, &later, &scopes, &reads];
        for (case, message, extensions) in [
            ("client", "Callback rejected input.", None),
            ("authorization message", "Callback denied access.", None),
            ("authorization default", "This action is unauthorized.", None),
            (
                "validation",
                "Validation failed for the field [out].",
                Some(json!({"validation": {"where.value": ["Invalid callback value."]}})),
            ),
            (
                "internal",
                "Internal server error",
                debug.then(|| json!({"debugMessage": "Distinct callback failure."})),
            ),
            ("unknown", "Internal server error", None),
        ] {
            if debug && case != "internal" {
                continue;
            }
            let before: Vec<_> = counters.iter().map(|counter| counter.load(Ordering::SeqCst)).collect();
            let operator = if case == "unknown" { "UNKNOWN_TOKEN" } else { "FAIL" };
            let response = app
                .graphql_with(
                    "query($where: QueryReportWhereWhereConditions) { out: report(where: $where) { rows { id } total } }",
                    json!({"where": {"AND": [
                        {"column": "ID", "operator": operator, "value": case},
                        {"column": "ID", "operator": "LATER", "value": 1}
                    ]}}),
                )
                .await;
            let result = response.json();
            let deltas: Vec<_> = counters
                .iter()
                .zip(before)
                .map(|(counter, before)| counter.load(Ordering::SeqCst) - before)
                .collect();
            assert_eq!(
                deltas,
                vec![1, usize::from(case != "unknown"), 0, 0, 0, 0],
                "{case}, debug={debug}: entered/callback/continued/later/scopes/reads; response: {result}"
            );
            assert_eq!(result["data"], Value::Null, "{case}, debug={debug}: {result}");
            let errors = result["errors"]
                .as_array()
                .expect("callback or unregistered operator must fail the field");
            assert_eq!(errors.len(), 1, "{case}, debug={debug}: {result}");
            assert_eq!(errors[0]["message"], message, "{case}, debug={debug}: {result}");
            assert_eq!(errors[0]["path"], json!(["out"]), "{case}, debug={debug}: {result}");
            assert_eq!(
                errors[0].get("extensions"),
                extensions.as_ref(),
                "{case}, debug={debug}: exact extensions, including absence; response: {result}"
            );
        }
    }
}

#[laravel::test]
async fn enhancement_dispatches_nested_registered_leaves_in_order_for_each_query() {
    use laravel_lighthouse::query::Condition;
    use std::sync::Mutex;

    let trace = Arc::new(Mutex::new(Vec::new()));
    let dispatched = Arc::clone(&trace);
    let entered = Arc::new(AtomicUsize::new(0));
    let reached = Arc::clone(&entered);
    let lighthouse = enhancement_lighthouse(r#"where: _ @whereConditions(columns: ["id", "published"])"#)
        .where_operator("CUSTOM", move |column, value| {
            dispatched
                .lock()
                .expect("callback trace lock")
                .push((column.to_owned(), value.cloned()));
            Ok(Condition::eq(
                column,
                value.cloned().expect("supplied nested leaf value"),
            ))
        })
        .resolver("Report", move |info| {
            let reached = Arc::clone(&reached);
            async move {
                let count_query = common::Post::query().filter(common::Post::user_id.eq(1));
                reached.fetch_add(1, Ordering::SeqCst);
                let count_query = info.enhance_builder(count_query, &[])?;
                let total = count_query.count().await.map_err(laravel_lighthouse::Error::internal)?;
                let rows_query = common::Post::query()
                    .filter(common::Post::user_id.eq(1))
                    .order_by(common::Post::id);
                let rows_query = info.enhance_builder(rows_query, &[])?;
                let rows = rows_query.get().await.map_err(laravel_lighthouse::Error::internal)?;
                Ok(json!({"rows":rows,"total":total}))
            }
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    let reads = enhancement_read_counter(&app).await;
    let response = app
        .graphql(
            r#"{ report(where: {AND: [
                {OR: [
                    {column: ID, operator: CUSTOM, value: 1},
                    {AND: [{column: ID, operator: CUSTOM, value: 3}]}
                ]},
                {column: PUBLISHED, operator: CUSTOM, value: true},
                {column: ID, operator: NEQ, value: 1}
            ]}) { rows { id } total } }"#,
        )
        .await;
    assert_eq!(entered.load(Ordering::SeqCst), 1, "Report must reach the helper");
    let trace = trace.lock().expect("callback trace lock").clone();
    assert_eq!(
        trace.len(),
        6,
        "Three registered leaves per independent count/rows query"
    );
    assert_eq!(
        trace,
        vec![
            ("id".to_owned(), Some(json!(1))),
            ("id".to_owned(), Some(json!(3))),
            ("published".to_owned(), Some(json!(true))),
            ("id".to_owned(), Some(json!(1))),
            ("id".to_owned(), Some(json!(3))),
            ("published".to_owned(), Some(json!(true))),
        ],
        "Nested input visitation repeats in order for count and rows without deduplication"
    );
    response
        .assert_graphql_ok()
        .assert_json_path("data.report", json!({"rows":[],"total":0}));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[laravel::test]
async fn enhancement_combines_registered_operators_with_scopes_and_a_caller_join() {
    use laravel::db::{self, col, values};
    use laravel_lighthouse::query::{Condition, Operator};
    use std::sync::Mutex;

    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = |name: &'static str| {
        let calls = Arc::clone(&calls);
        move || calls.lock().expect("call order lock").push(name)
    };
    let (leaf, scope, global) = (record("leaf"), record("scope"), record("global"));
    let lighthouse = enhancement_lighthouse(r#"where: _ @whereConditions(columns: ["id"])"#)
        .where_operator("ANY_ROW", move |_, _| {
            leaf();
            // The empty group is always true, so this OR must not narrow the result.
            Ok(Condition::Any(vec![Condition::eq("id", 1), Condition::All(Vec::new())]))
        })
        .scope("Post", "published", move |query, _| {
            scope();
            query.where_eq("published", true);
        })
        .global_scope("Post", "without_three", move |query| {
            global();
            query.filter(Condition::compare("id", Operator::Ne, 3));
        })
        .resolver("Report", |info| async move {
            let query = common::Post::query()
                .join("users", col("users.id").eq(col("posts.user_id")))
                .order_by(common::Post::id);
            let query = info.enhance_builder(query, &["published"])?;
            let total = query.count().await.map_err(laravel_lighthouse::Error::internal)?;
            let rows = query.get().await.map_err(laravel_lighthouse::Error::internal)?;
            Ok(json!({ "rows": rows, "total": total }))
        });
    let provider = laravel_lighthouse::LighthouseServiceProvider::new(lighthouse).model::<common::Post>();
    let app = common::app_from(common::configure_with(provider)).await;
    // A second visible row shows that the operator matches more than ID 1.
    app.scope(async || {
        db::table("posts")
            .insert(values! { user_id: 2, title: "Joined", votes: 30, published: true, status: "published" })
            .await
    })
    .await
    .unwrap();

    let filtered = app
        .graphql("{ report(where: {column: ID, operator: ANY_ROW, value: 1}) { rows { id } total } }")
        .await;
    filtered.assert_graphql_ok();
    let order = std::mem::take(&mut *calls.lock().expect("call order lock"));
    assert_eq!(order, ["leaf", "scope", "global"]);

    let all = app.graphql("{ report { rows { id } total } }").await;
    all.assert_graphql_ok().assert_json_path(
        "data.report",
        json!({ "rows": [{ "id": "1" }, { "id": "5" }], "total": 2 }),
    );
    assert_eq!(filtered.json()["data"], all.json()["data"]);
}
