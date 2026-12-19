#![cfg(all(feature = "laravel", feature = "sqlite"))]

use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;
use laravel::event::Event;
use laravel::model::{Changes, Created, Deleted, Draft, Fill, Hooks, Updated, model};
use laravel_lighthouse::{AssertsGraphQL, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
use serde::Deserialize;
use serde_json::json;

#[model(table = "notes", hooks)]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub slug: Option<String>,
}

#[derive(Deserialize, Fill)]
#[serde(deny_unknown_fields)]
#[fills(Note)]
struct NoteInput {
    title: String,
}

async fn record(action: &str) -> laravel::Result<()> {
    db::table("audit")
        .insert(db::Values::new().set("action", action.to_owned()))
        .await?;
    Ok(())
}

impl Hooks for Note {
    async fn creating(note: &mut Draft<Self>) -> laravel::Result<()> {
        record("creating").await?;
        let slug = note.get(Note::title).map(|title| title.to_lowercase());
        note.set(Note::slug, slug);
        Ok(())
    }

    async fn updating(&mut self, _: &Changes<Self>) -> laravel::Result<()> {
        record("updating").await?;
        self.slug = Some(self.title.to_lowercase());
        Ok(())
    }

    async fn deleting(&self) -> laravel::Result<()> {
        record("deleting").await?;
        if self.title == "Protected" {
            return Err(laravel::Error::msg("Deletion denied"));
        }
        Ok(())
    }
}

const SDL: &str = r#"
type Note { id: ID!, title: String!, slug: String }
type Query { notes: [Note!]! @all }
type Mutation {
    createNote(title: String!, slug: String): Note! @create
    updateNote(id: ID!, title: String!): Note! @update
    upsertNote(id: ID, title: String!): Note! @upsert
    deleteNotes(ids: [ID!]!): [Note!]! @delete
    deleteNote(id: ID! @whereKey): Note @delete
}
"#;

async fn app(hooks: bool) -> Application {
    let provider = LighthouseServiceProvider::new(Lighthouse::new().schema_sdl(SDL));
    let provider = if hooks {
        provider.model_with_hooks::<Note, NoteInput>()
    } else {
        provider.model::<Note>()
    };
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .with_events(|events, _| {
            events.listen(|_: Event<Created<Note>>| record("created"));
            events.listen(|_: Event<Updated<Note>>| record("updated"));
            events.listen(|_: Event<Deleted<Note>>| record("deleted"));
        })
        .with_config(|config, _| {
            config.database.default = "app".into();
            config
                .database
                .add_connection("app", ConnectionConfig::new("sqlite::memory:").max_connections(1));
        })
        .create();
    app.scope(async || {
        for sql in [
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL, slug TEXT)",
            "CREATE TABLE audit (action TEXT NOT NULL)",
        ] {
            db::default_connection().unwrap().query(sql).statement().await.unwrap();
        }
    })
    .await;
    app
}

async fn audit(app: &Application) -> Vec<String> {
    app.scope(async || {
        db::table("audit")
            .order_by("rowid")
            .pluck::<String>("action")
            .await
            .unwrap()
    })
    .await
}

#[tokio::test]
async fn registered_model_runs_each_hook_once_and_returns_the_persisted_values() {
    let app = app(true).await;
    for (mutation, slug) in [
        (r#"createNote(title: "Hello")"#, "hello"),
        (r#"updateNote(id: 1, title: "World")"#, "world"),
        (r#"upsertNote(id: 1, title: "Updated")"#, "updated"),
        (r#"upsertNote(id: null, title: "New")"#, "new"),
        ("deleteNote(id: 1)", "updated"),
    ] {
        app.graphql(&format!("mutation {{ result: {mutation} {{ slug }} }}"))
            .await
            .assert_graphql_ok()
            .assert_json_path("data.result.slug", json!(slug));
    }
    app.graphql("{ notes { slug } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.notes", json!([{"slug":"new"}]));
    assert_eq!(
        audit(&app).await,
        [
            "creating", "created", "updating", "updated", "updating", "updated", "creating", "created", "deleting",
            "deleted"
        ]
    );
}

#[tokio::test]
async fn rejected_delete_rolls_back_hook_writes_and_keeps_the_model() {
    let app = app(true).await;
    app.graphql(r#"mutation { createNote(title: "Protected") { id } }"#)
        .await
        .assert_graphql_ok();
    app.graphql("mutation { deleteNote(id: 1) { id } }")
        .await
        .assert_graphql_error_message("Internal server error");
    app.graphql("{ notes { title } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.notes", json!([{"title":"Protected"}]));
    assert_eq!(audit(&app).await, ["creating", "created"]);
}

#[tokio::test]
async fn metadata_registration_keeps_query_builder_behavior() {
    let app = app(false).await;
    app.graphql(r#"mutation { createNote(title: "Hello") { slug } }"#)
        .await
        .assert_graphql_ok()
        .assert_json_path("data.createNote.slug", json!(null));
    app.graphql("mutation { deleteNote(id: 1) { id } }")
        .await
        .assert_graphql_ok();
    assert!(audit(&app).await.is_empty());
}

#[tokio::test]
async fn failed_batch_restores_earlier_deletes_and_skips_after_commit_events() {
    let app = app(true).await;
    app.graphql(
        r#"mutation { first: createNote(title: "First") { id } second: createNote(title: "Protected") { id } }"#,
    )
    .await
    .assert_graphql_ok();
    app.graphql("mutation { deleteNotes(ids: [1, 2]) { id } }")
        .await
        .assert_graphql_error_message("Internal server error");
    app.graphql("{ notes { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.notes", json!([{"id":"1"},{"id":"2"}]));
    assert_eq!(audit(&app).await, ["creating", "created", "creating", "created"]);
}

#[tokio::test]
async fn rejected_input_never_falls_back_to_a_raw_insert() {
    let app = app(true).await;
    app.graphql(r#"mutation { createNote(title: "Test", slug: "injected") { id } }"#)
        .await
        .assert_graphql_error_message("Internal server error");
    app.graphql("{ notes { id } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.notes", json!([]));
    assert!(audit(&app).await.is_empty());
}
