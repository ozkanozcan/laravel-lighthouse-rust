//! Public relation-name lookup and explicitly independent visibility/count contracts.

use laravel_lighthouse::{GraphQL, Lighthouse, SchemaError};
use serde_json::Value;
#[cfg(all(feature = "laravel", feature = "search"))]
use serde_json::json;

#[cfg(all(feature = "laravel", feature = "search"))]
mod common;

const DEPENDENCIES: [&str; 5] = ["count", "aggregate", "with", "withCount", "lazyLoad"];

fn dependency_schema(directive: &str, target: &str) -> Lighthouse {
    let mut lazy = String::new();
    let probe = match directive {
        "count" => format!(r#"probe: Int! @count(relation: "{target}")"#),
        "aggregate" => format!(r#"probe: Int @aggregate(relation: "{target}", column: "votes", function: SUM)"#),
        "with" => format!(r#"probe: [Post!]! @with(relation: "{target}") @method(name: "probe")"#),
        "withCount" => format!(r#"probe: Int! @withCount(relation: "{target}") @method(name: "probe")"#),
        "lazyLoad" => {
            lazy = format!(r#"@lazyLoad(relations: ["{target}"])"#);
            String::new()
        }
        _ => panic!("unsupported test directive: {directive}"),
    };
    Lighthouse::new()
        .schema_sdl(format!(
            r#"type Query {{ owner: User @first {lazy} other: Other @first }}
            type User {{
                id: ID!
                eligible_clients: [Post!]! @hasMany(relation: "eligibleClients", foreignKey: "user_id", localKey: "id")
                {probe}
            }}
            type Other {{
                id: ID!
                other_clients: [Post!]! @hasMany(foreignKey: "user_id", localKey: "id")
            }}
            type Post {{ id: ID! }}"#
        ))
        .method("User", "probe", |_, _| Ok(Value::Null))
}

fn expected_lookup_error(directive: &str, target: &str) -> String {
    match directive {
        "count" | "aggregate" => format!(
            "[User.probe]: @{directive} needs a relation field [{target}] with a relation directive on the same type."
        ),
        "with" | "withCount" => {
            format!("[User.probe]: @{directive} needs a relation field [{target}] with a relation directive on [User].")
        }
        "lazyLoad" => {
            format!("[Query.owner]: @lazyLoad needs a relation field [{target}] with a relation directive on [User].")
        }
        _ => panic!("unsupported test directive: {directive}"),
    }
}

fn assert_lookup_error(directive: &str, target: &str) {
    match GraphQL::build(dependency_schema(directive, target)) {
        Err(SchemaError::Definition(message)) => {
            assert_eq!(message, expected_lookup_error(directive, target));
        }
        other => panic!("@{directive} target {target:?} must fail schema definition, got {other:?}"),
    }
}

#[test]
fn relation_dependencies_accept_public_underscore_fields_without_private_sdl() {
    for directive in DEPENDENCIES {
        let graph = GraphQL::build(dependency_schema(directive, "eligible_clients"))
            .unwrap_or_else(|error| panic!("@{directive} must accept the public relation name: {error}"));
        let sdl = graph.sdl();
        assert!(sdl.contains("eligible_clients: [Post!]!"), "{directive}: {sdl}");
        assert!(
            !sdl.contains("eligibleClients"),
            "private model spelling must not become a public field: {sdl}"
        );
    }
}

#[test]
fn relation_dependencies_reject_private_dotted_and_non_relation_targets_exactly() {
    for directive in DEPENDENCIES {
        for target in ["eligibleClients", "eligible_clients.child", "missing", "id"] {
            assert_lookup_error(directive, target);
        }
    }
}

#[test]
fn relation_dependencies_do_not_resolve_a_matching_field_on_another_type() {
    // Other.other_clients is declared and reachable; User has no such relation.
    for directive in DEPENDENCIES {
        assert_lookup_error(directive, "other_clients");
    }
}

#[cfg(all(feature = "laravel", feature = "search"))]
#[laravel::test]
async fn public_underscore_relations_keep_scoped_rows_and_independent_aggregates() {
    use laravel_lighthouse::{AssertsGraphQL, LighthouseServiceProvider, MakesGraphQLRequests};

    let lighthouse = Lighthouse::new()
        .schema_sdl(
            r#"type Query {
                owners: [User!]! @all @orderBy(column: "id")
                lazyOwners: [User!]! @all @orderBy(column: "id") @lazyLoad(relations: ["eligible_clients"])
            }
            type User {
                id: ID!
                eligible_clients(key: ID @whereKey): [Post!]!
                    @hasMany(relation: "eligibleClients", foreignKey: "user_id", localKey: "id", scopes: ["visible"])
                    @orderBy(column: "id")
                totalCount: Int! @count(relation: "eligible_clients")
                visibleCount: Int! @count(relation: "eligible_clients", scopes: ["visible"])
                totalVotes: Int @aggregate(relation: "eligible_clients", column: "votes", function: SUM)
                visibleVotes: Int @aggregate(relation: "eligible_clients", column: "votes", function: SUM, scopes: ["visible"])
                eagerIds: [ID!]! @with(relation: "eligible_clients", scopes: ["visible"]) @method(name: "loadedIds")
                eagerTotal: Int! @withCount(relation: "eligible_clients") @method(name: "loadedCount")
                eagerVisible: Int! @withCount(relation: "eligible_clients", scopes: ["visible"]) @method(name: "loadedCount")
                lazyIds: [ID!]! @method(name: "loadedIds")
            }
            type Post { id: ID! }"#,
        )
        .scope("Post", "visible", |query, _| {
            query.where_eq("published", true);
        })
        .method("User", "loadedIds", |row, _| {
            let mut ids = row["eligible_clients"]
                .as_array()
                .expect("eager/lazy relation must be attached under its public name")
                .iter()
                .map(|post| post["id"].as_i64().expect("fixture post id"))
                .collect::<Vec<_>>();
            // Eager/lazy attachment has no field-level ordering contract.
            ids.sort_unstable();
            Ok(json!(ids))
        })
        .method("User", "loadedCount", |row, _| {
            Ok(row.get("eligible_clients_count").expect("public underscore count key").clone())
        });
    let graph = GraphQL::build(lighthouse.clone()).expect("public-name adaptation must build");
    let sdl = graph.sdl();
    assert!(sdl.contains("eligible_clients("), "{sdl}");
    assert!(
        !sdl.contains("eligibleClients"),
        "private relation spelling must remain absent: {sdl}"
    );

    let provider = LighthouseServiceProvider::new(lighthouse)
        .model::<common::User>()
        .model::<common::Post>();
    for batching in ["true", "false"] {
        let app = common::app_from(
            common::configure_with(provider.clone())
                .with_env("LIGHTHOUSE_BATCHLOAD_RELATIONS", batching)
                .with_env("LIGHTHOUSE_DEBUG", "false"),
        )
        .await;
        app.graphql(
            r#"{ owners {
                id
                visible: eligible_clients { id }
                firstParentOnly: eligible_clients(key: 1) { id }
                hidden: eligible_clients(key: 2) { id }
                totalCount visibleCount totalVotes visibleVotes eagerIds eagerTotal eagerVisible
            } }"#,
        )
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data",
            json!({"owners": [
                {"id":"1", "visible":[{"id":"1"}], "firstParentOnly":[{"id":"1"}], "hidden":[],
                    "totalCount":2, "visibleCount":1, "totalVotes":15, "visibleVotes":10,
                    "eagerIds":["1"], "eagerTotal":2, "eagerVisible":1},
                {"id":"2", "visible":[{"id":"3"}], "firstParentOnly":[], "hidden":[],
                    "totalCount":2, "visibleCount":1, "totalVotes":21, "visibleVotes":20,
                    "eagerIds":["3"], "eagerTotal":2, "eagerVisible":1},
                {"id":"3", "visible":[], "firstParentOnly":[], "hidden":[],
                    "totalCount":0, "visibleCount":0, "totalVotes":null, "visibleVotes":null,
                    "eagerIds":[], "eagerTotal":0, "eagerVisible":0}
            ]}),
        );
        // Lazy loading names the public field too; its unscoped attachment must not redefine visible/count fields.
        app.graphql(
            "{ lazyOwners { id lazyIds visible: eligible_clients { id } totalCount visibleCount totalVotes visibleVotes } }",
        )
        .await
        .assert_graphql_ok()
        .assert_json_path(
            "data",
            json!({"lazyOwners": [
                {"id":"1", "lazyIds":["1","2"], "visible":[{"id":"1"}],
                    "totalCount":2, "visibleCount":1, "totalVotes":15, "visibleVotes":10},
                {"id":"2", "lazyIds":["3","4"], "visible":[{"id":"3"}],
                    "totalCount":2, "visibleCount":1, "totalVotes":21, "visibleVotes":20},
                {"id":"3", "lazyIds":[], "visible":[],
                    "totalCount":0, "visibleCount":0, "totalVotes":null, "visibleVotes":null}
            ]}),
        );
    }
}
