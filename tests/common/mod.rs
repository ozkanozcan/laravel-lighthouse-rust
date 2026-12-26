//! A test application with users, posts and roles on in-memory SQLite, and the schema in `tests/graphql`.
#![allow(dead_code)]

use laravel::auth::{Authenticatable, RememberToken};
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, values};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::model::{self, model};
use laravel::search::Searchable;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_lighthouse::query::{Condition, Operator};
use laravel_lighthouse::{AssertsGraphQL, Lighthouse, LighthouseServiceProvider, MakesGraphQLRequests};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Count every successful database query notification, including transaction statements.
pub(crate) async fn query_event_counter(app: &Application) -> Arc<AtomicUsize> {
    count_query_events(app, |_| true).await
}

/// Count read-method notifications, even when the query runs on a writer connection.
pub(crate) async fn read_query_counter(app: &Application) -> Arc<AtomicUsize> {
    count_query_events(app, |info| info.read).await
}

async fn count_query_events(app: &Application, include: fn(&db::QueryInfo) -> bool) -> Arc<AtomicUsize> {
    app.graphql("{ __typename }").await.assert_graphql_ok();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&count);
    app.scope(async || {
        db::listen(move |info| {
            if include(info) {
                observed.fetch_add(1, Ordering::SeqCst);
            }
        });
        Ok::<_, laravel::Error>(())
    })
    .await
    .unwrap();
    count
}

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

#[model(searchable)]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    #[search]
    pub title: String,
    pub body: Option<String>,
    #[default]
    pub votes: i64,
    #[default]
    pub published: bool,
    #[default]
    pub status: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
}

impl Searchable for Post {}

/// How often the `Counter` resolver ran, per test application.
pub static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The results the `PostCreated` listener saw.
pub static EVENTS: std::sync::Mutex<Vec<serde_json::Value>> = std::sync::Mutex::new(Vec::new());

pub fn lighthouse() -> Lighthouse {
    Lighthouse::new()
        .resolver("Secret", |_| async { Ok(json!("s3cret")) })
        .resolver("App\\GraphQL\\Queries\\Hello", |info| async move {
            Ok(json!(format!(
                "Hello, {}!",
                info.args["name"].as_str().unwrap_or("world")
            )))
        })
        .resolver("Ping", |_| async { Ok(json!("pong")) })
        .scalar("Email", |value| value.as_str().is_some_and(|text| text.contains('@')))
        .resolver("Counter", |_| async {
            Ok(json!(COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1))
        })
        .resolver("EchoFile", |info| async move { Ok(info.args["file"].clone()) })
        .resolver("AllNamed", |_| async {
            Ok(json!([{ "id": 1, "name": "Turkey" }, { "id": 1, "name": "rust", "tag": true }]))
        })
        .resolver("SearchAll", |_| async {
            Ok(json!([{ "id": 9, "title": "Found post" }, { "id": 8, "name": "Found user", "email": "f@example.com" }]))
        })
        .type_resolver("NamedResolver", |row| {
            Some(if row.contains_key("tag") { "Tag" } else { "Country" }.to_owned())
        })
        .type_resolver("SearchResultType", |row| {
            Some(if row.contains_key("title") { "Post" } else { "User" }.to_owned())
        })
        .complexity("Ten", |_, _| 10)
        .builder_method("minVotes", |query, value| {
            if let Some(min) = value.as_i64() {
                query.filter(Condition::compare("votes", Operator::Ge, min));
            }
        })
        .builder_method("orderById", |query, _| {
            query.order_by("id", false);
        })
        .validator("ValidatedInputValidator", |_| {
            vec![("email".to_owned(), vec!["required".to_owned(), "email".to_owned()])]
        })
        .validator("FieldValidator", |_| {
            vec![("email".to_owned(), vec!["required".to_owned()])]
        })
        .event("PostCreated", |post, _| async move {
            if let Ok(mut events) = EVENTS.lock() {
                events.push(post);
            }
            Ok(())
        })
        .global_scope("Tag", "visible", |query| {
            query.filter(Condition::compare("name", Operator::Ne, "hidden"));
        })
        .method("User", "postTitles", |row, _| {
            let titles: Vec<String> = row
                .get("posts")
                .and_then(|posts| posts.as_array())
                .map(|posts| {
                    posts
                        .iter()
                        .filter_map(|post| post["title"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!(titles.join(", ")))
        })
        .method("User", "postsTotal", |row, _| {
            Ok(row.get("posts_count").cloned().unwrap_or(json!(0)))
        })
        .method("User", "shout", |row, _| {
            Ok(json!(
                row.get("name")
                    .and_then(|name| name.as_str())
                    .unwrap_or_default()
                    .to_uppercase()
            ))
        })
        .scope("Post", "published", |query, _| {
            query.where_eq("published", true);
        })
        .scope("Post", "status", |query, value| {
            query.where_eq("status", value.clone());
        })
        .builder("MinVotes", |query, args| {
            if let Some(min) = args.get("minVotes").and_then(|value| value.as_i64()) {
                query.filter(Condition::compare("votes", Operator::Ge, min));
            }
            query.order_by("id", false);
        })
}

pub fn provider() -> LighthouseServiceProvider {
    LighthouseServiceProvider::new(lighthouse())
        .auth::<User>()
        .model::<User>()
        .model::<Post>()
        .policy::<User, Post>("update", |user, post| match (user, post) {
            (Some(user), Some(post)) => user.id == post.user_id,
            _ => false,
        })
        .policy::<User, Post>("view", |_, post| post.is_some_and(|post| post.published))
        .gate::<User, _, _>("admin", |user, _| async move {
            Ok(user.is_some_and(|user| user.name == "Admin"))
        })
        .searchable(Post::search)
}

pub fn configure() -> ApplicationBuilder {
    configure_with(provider())
}

pub fn configure_with(provider: LighthouseServiceProvider) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(move |providers| {
            providers.add(provider);
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_config(|config, _| {
            let mut connection = ConnectionConfig::new("sqlite::memory:");
            connection.max_connections = 1;
            config.database.default = "app".into();
            config.database.add_connection("app", connection);
        })
        .with_env("LIGHTHOUSE_SCHEMA_PATH", "tests/graphql/schema.graphql")
}

async fn tables() -> laravel::Result<()> {
    let connection = db::default_connection()?;

    connection
        .schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email").unique();
            table.string("password");
            table.string("remember_token").nullable();
            table.big_integer("country_id").nullable();
            table.timestamps();
        })
        .await?;
    connection
        .schema()
        .create("posts", |table| {
            table.id();
            table.big_integer("user_id");
            table.string("title");
            table.text("body").nullable();
            table.big_integer("votes").default(0);
            table.boolean("published").default(false);
            table.string("status").default("draft");
            table.json("tags").nullable();
            table.timestamps();
            table.timestamp("deleted_at").nullable();
        })
        .await?;
    connection
        .schema()
        .create("roles", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("countries", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("comments", |table| {
            table.id();
            table.string("body");
            table.big_integer("commentable_id").nullable();
            table.string("commentable_type").nullable();
            table.timestamps();
        })
        .await?;
    connection
        .schema()
        .create("images", |table| {
            table.id();
            table.string("url");
            table.big_integer("imageable_id");
            table.string("imageable_type");
        })
        .await?;
    connection
        .schema()
        .create("tags", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    connection
        .schema()
        .create("taggables", |table| {
            table.big_integer("tag_id");
            table.big_integer("taggable_id");
            table.string("taggable_type");
        })
        .await?;
    connection
        .schema()
        .create("role_user", |table| {
            table.big_integer("user_id");
            table.big_integer("role_id");
        })
        .await?;

    Ok(())
}

/// Users 1 (Taylor), 2 (Abigail), 3 (Admin); posts 1-4; roles on users 1 and 2.
async fn seed() -> laravel::Result<()> {
    db::table("users")
        .insert([
            values! { name: "Taylor", email: "taylor@example.com", password: "x", country_id: 1, created_at: "2025-01-02 03:04:05", updated_at: "2025-01-02 03:04:05" },
            values! { name: "Abigail", email: "abigail@example.com", password: "x", country_id: 1, created_at: "2025-01-02 03:04:05", updated_at: "2025-01-02 03:04:05" },
            values! { name: "Admin", email: "admin@example.com", password: "x", country_id: None::<i64>, created_at: "2025-01-02 03:04:05", updated_at: "2025-01-02 03:04:05" },
        ])
        .await?;
    db::table("posts")
        .insert([
            values! { user_id: 1, title: "Rust tips", body: "Borrow wisely", votes: 10, published: true, status: "published", tags: r#"["rust","tips"]"#, created_at: "2025-03-01 10:00:00", updated_at: "2025-03-01 10:00:00" },
            values! { user_id: 1, title: "Laravel news", body: None::<String>, votes: 5, published: false, status: "draft", tags: None::<String>, created_at: "2025-04-01 10:00:00", updated_at: "2025-04-01 10:00:00" },
            values! { user_id: 2, title: "GraphQL 101", body: "Schemas", votes: 20, published: true, status: "published", tags: r#"["graphql"]"#, created_at: "2026-01-01 10:00:00", updated_at: "2026-01-01 10:00:00" },
            values! { user_id: 2, title: "  Spaced  ", body: "Trim me", votes: 1, published: false, status: "draft", tags: None::<String>, created_at: "2026-02-01 10:00:00", updated_at: "2026-02-01 10:00:00" },
        ])
        .await?;
    db::table("roles")
        .insert([values! { name: "editor" }, values! { name: "author" }])
        .await?;
    db::table("countries").insert(values! { name: "Turkey" }).await?;
    db::table("comments")
        .insert([
            values! { body: "Nice post", commentable_id: 1, commentable_type: "post" },
            values! { body: "Hello user", commentable_id: 2, commentable_type: "user" },
        ])
        .await?;
    db::table("images")
        .insert(values! { url: "cover.png", imageable_id: 1, imageable_type: "post" })
        .await?;
    db::table("tags")
        .insert([
            values! { name: "rust" },
            values! { name: "graphql" },
            values! { name: "hidden" },
        ])
        .await?;
    db::table("taggables")
        .insert([
            values! { tag_id: 1, taggable_id: 1, taggable_type: "post" },
            values! { tag_id: 2, taggable_id: 3, taggable_type: "post" },
            values! { tag_id: 1, taggable_id: 3, taggable_type: "post" },
        ])
        .await?;
    db::table("role_user")
        .insert([
            values! { user_id: 1, role_id: 1 },
            values! { user_id: 1, role_id: 2 },
            values! { user_id: 2, role_id: 2 },
        ])
        .await?;

    Ok(())
}

/// A booted application with the tables and seed rows.
pub async fn app() -> Application {
    app_from(configure()).await
}

pub async fn app_from(builder: ApplicationBuilder) -> Application {
    let app = builder.create();

    app.scope(async || {
        tables().await?;
        seed().await
    })
    .await
    .expect("the test database should be created");

    app
}

pub async fn user(app: &Application, id: i64) -> User {
    app.scope(async || Ok::<_, laravel::Error>(User::find(id).await?))
        .await
        .expect("the user query should run")
        .expect("the user should exist")
}
