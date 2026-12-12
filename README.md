# laravel-lighthouse

> Part of **OzSuite**, open-source packages for Laravel Rust by Özkan Özcan. A community package, not an official Laravel package. See [all OzSuite packages](https://github.com/ozkanozcan/laravel-rust-packages).

An SDL-first GraphQL server for [Laravel Rust](https://laravel.com/rust): write `graphql/schema.graphql`, add
directives such as `@paginate`, `@create` or `@belongsTo`, and the crate serves it at `/graphql` against your
database.

This is the Laravel Rust counterpart of [nuwave/lighthouse](https://github.com/nuwave/lighthouse) (created by
Christopher Moore and Benedikt Franke, MIT licensed). It keeps Lighthouse's directive names, arguments, generated
types, config keys and error format where supported; review [Differences](#differences-from-lighthouse) before
reusing a PHP schema or its extension implementations. Execution runs on
[async-graphql](https://github.com/async-graphql/async-graphql) (MIT OR Apache-2.0) with its dynamic schema.

> **Beta notice.** Laravel Rust (`laravel-rust` 0.3.x) is in beta and its API may change before 1.0. All framework
> code in this crate lives in the `integration` module behind the `laravel` feature, so a framework change only
> touches that layer. The schema loader and the directive engine do not depend on the framework.

> **Unreleased native-capability work — temporary fork dependency.** This source tree implements lifecycle hooks,
> executable extensions/scalar codecs, document caches and HTTP/Echo-style subscriptions. `Cargo.toml` now declares
> async-graphql **7.2.1** from the public fork at immutable revision
> [`092793e3e3cb3d77054d1ade339e1598c8e31358`](https://github.com/AKurmaleev/async-graphql/tree/092793e3e3cb3d77054d1ade339e1598c8e31358).
> Engine/parser/value/derive resolve together to that Git revision **without source overrides**.
> Equivalent rebuilt-schema proof reuse and live native Reverb/Pusher delivery are qualified below.
> Ordinary crates.io 7.2.1 lacks the required APIs/fixes. Crates.io publication is blocked until the engine APIs
> are released or an approved registry-publication solution exists. See [dependency status](#temporary-engine-fork)
> and [test provenance](tests/PORTS.md). The installation commands below select published packages, not this work.

The source declares 94 of Lighthouse's 97 applicable directive names; this is a surface inventory, not semantic
parity or measured code coverage. See [Coverage](#coverage).

## Installation

```shell
cargo add laravel-lighthouse
```

Use only the engine, without Laravel Rust:

```shell
cargo add laravel-lighthouse --no-default-features
```

## Temporary engine fork

The [declared dependency](Cargo.toml) is `async-graphql = 7.2.1` with exact version constraint `=7.2.1` and Git
`rev = "092793e3e3cb3d77054d1ade339e1598c8e31358"` from
[`AKurmaleev/async-graphql`](https://github.com/AKurmaleev/async-graphql), compatibility branch
`fix/7.2-native-capabilities`. The immutable revision, not the moving branch name, determines the source.
This revision retains safe equivalent-schema rebuild reuse and the accepted completion contracts. Separate
prerequisite commits check infallible String formatting, document cancelled batch replies, and align the
7.x SQLx examples to released 0.8.6, and check disconnected WebSocket close/forwarding outcomes without retry.
Public forwarding characterizations cover normal acknowledgement and terminal transport failure.
Rejected or cancelled delayed DataLoader tasks now drain only their own queued batch and wake every queued
caller through the documented panic boundary; later same-loader/same-key calls can retry. Detached accepted
batches and newer queues retain their owners. Public rejection/retry and concurrent-batch controls cover both lines.
No feature gate or error-discard lint was disabled.
Earlier formatter-only and behavioral acceptance pins remain historical evidence, not current source identities. Its workspace dependencies keep parser/value/derive
at the same Git source/revision; the graph has no
mixed registry/8.x engine identities, local engine paths or command-scoped source overrides.

Supporting upstream **draft** [PR #1854](https://github.com/async-graphql/async-graphql/pull/1854) targets upstream
`master` on the **8.0.0-rc.5** line. Its observed head is `50aedfd8fc7c64f4968dad79b08c10bb7e169c83`,
**not the package's 7.2.1 pin**. Recorded CI at that head is `action_required`, with zero jobs/check runs;
maintainer workflow approval is needed. This is not CI green, upstream approval, a merge or a release.

Git consumers can resolve the declared fork dependency. Crates.io normalizes away Git linkage, so the `=7.2.1`
version requirement alone would select a registry implementation missing these APIs. Do not publish this package
to crates.io until a released coordinated engine dependency or another explicitly approved release solution is
available and verified. The package version remains unchanged; downstream dependency adoption requires review.

## Contributor verification

[CI verification and the reviewed lock fixture](.github/ci/README.md) define the core/default
Rust `1.99.0` and stable matrix, formatting, mandatory error-discard Clippy gates and alternate-driver
compilation checks. The ignored root lockfile convention remains unchanged. A defined workflow is not a
passing run: inspect results for the exact PR revision; fork approval or pending MSRV remains a blocker.

Previous source `29c64c3b7637cb9e69e43ae3d8e4fb74f9e1f3ed` passed [all six fork jobs](https://github.com/AKurmaleev/laravel-lighthouse-rust/actions/runs/48999111242):
Rust 1.99.0/stable core and default, both alternate-driver builds, and the explicit stable/default live Reverb step.
An independent tiny project consumed that normal Git dependency without path/command patches and passed equivalent
rebuilt-schema execution. This is not registry availability: `cargo package --locked` archive verification fails
against normalized registry 7.2.1 because the required APIs are absent. Engine owners must accept/backport the required APIs onto compatible 7.x and publish a new coordinated
engine/parser/value/derive release. The package can then select that actual released version, refresh its lock
through Cargo, and rerun its matrix and normal package verification. An 8.x release alone is not a compatible
7.x dependency replacement. No merge or crate publication is performed by this contribution.

## Registering the provider

```rust
use laravel_lighthouse::{Lighthouse, LighthouseServiceProvider};

Application::configure().with_providers(|providers| {
    providers.add(
        LighthouseServiceProvider::new(Lighthouse::new())
            .auth::<User>()          // @auth, @guard, @can, @inject(context: "user.id")
            .model::<User>()         // table, key and timestamps of the `User` type
            .model::<Post>(),
    );
})
```

The provider registers the `lighthouse` config section, the `LighthouseServer` singleton, the route,
`lighthouse:print-schema` and `lighthouse:validate-schema`. Then write `graphql/schema.graphql`; the crate ships
Lighthouse's default schema in [`graphql/schema.graphql`](graphql/schema.graphql) as a starting point.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `LIGHTHOUSE_ROUTE_URI` | `/graphql` | The endpoint, for `GET` and `POST` |
| `LIGHTHOUSE_ROUTE_ENABLED` | `true` | Register the route; turn it off to mount `laravel_lighthouse::graphql` yourself |
| `LIGHTHOUSE_ROUTE_GROUP` | `none` | `none` (no session, no CSRF), `api` (adds `/api`) or `web` (session) |
| `LIGHTHOUSE_SCHEMA_PATH` | `graphql/schema.graphql` | Schema file, relative to the base path |
| `LIGHTHOUSE_SECURITY_DISABLE_INTROSPECTION` | `false` | Reject introspection |
| `LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY` | `0` (off) | Maximum query complexity |
| `LIGHTHOUSE_SECURITY_MAX_QUERY_DEPTH` | `0` (off) | Maximum query depth |
| `LIGHTHOUSE_PAGINATION_DEFAULT_COUNT` | `0` (none) | Page size when `first` is not sent |
| `LIGHTHOUSE_PAGINATION_MAX_COUNT` | `0` (off) | Largest page clients may request |
| `LIGHTHOUSE_DEBUG` | `APP_DEBUG` | Add `extensions.debugMessage` to internal errors |
| `LIGHTHOUSE_TRANSACTIONAL_MUTATIONS` | `true` | Run each mutation field in a transaction |
| `LIGHTHOUSE_TRIM_STRINGS` | `true` | Trim every string argument |
| `LIGHTHOUSE_CONVERT_EMPTY_STRINGS_TO_NULL` | `true` | Turn `""` arguments into `null` |
| `LIGHTHOUSE_BATCHLOAD_RELATIONS` | `true` | Batch relation queries (dataloader) |
| `LIGHTHOUSE_VALIDATE_ON_BOOT` | `false` | Build the schema at boot so an invalid schema stops the deploy |
| `LIGHTHOUSE_QUERY_CACHE_ENABLED` | `true` | Automatically reuse parsed documents in core execution and HTTP GET/POST/batches |
| `LIGHTHOUSE_VALIDATION_CACHE_ENABLED` | `false` | Reuse engine-issued structural validation proofs; request-dependent enforcement stays live |
| `LIGHTHOUSE_DOCUMENT_CACHE_STORE` | `memory` | Built-in typed memory store or exact registered document-store name |
| `LIGHTHOUSE_DOCUMENT_CACHE_CAPACITY` | `256` | Combined built-in document-entry bound; zero disables retention |
| `LIGHTHOUSE_DOCUMENT_CACHE_MAX_BYTES` | `65536` | Source admission; AST representation must also fit 16 times this budget |
| `LIGHTHOUSE_DOCUMENT_CACHE_TTL_SECONDS` | `300` | Document-entry retention; zero disables retention |
| `LIGHTHOUSE_DOCUMENT_CACHE_NAMESPACE` | empty | Invalidation namespace; rebuild the schema after changing it |
| `LIGHTHOUSE_SUBSCRIPTION_STORE` | empty | Native subscriber cache store; empty selects the framework default |
| `LIGHTHOUSE_SUBSCRIPTION_NAMESPACE` | `default` | Private subscriber ledger namespace; version with incompatible schemas |
| `LIGHTHOUSE_SUBSCRIPTION_CAPACITY` | `256` | Live subscribers per namespace, capped at 256; no silent live eviction |
| `LIGHTHOUSE_SUBSCRIPTION_TTL_SECONDS` | `300` | Subscriber retention, 1..86400 seconds |
| `LIGHTHOUSE_SUBSCRIPTION_QUEUE_BROADCASTS` | unset | Override builder queue default; explicit per-field `shouldQueue` wins |

For example, enable both document caches while explicitly keeping publication synchronous:

```dotenv
LIGHTHOUSE_QUERY_CACHE_ENABLED=true
LIGHTHOUSE_VALIDATION_CACHE_ENABLED=true
LIGHTHOUSE_DOCUMENT_CACHE_STORE=memory
LIGHTHOUSE_DOCUMENT_CACHE_TTL_SECONDS=300
LIGHTHOUSE_SUBSCRIPTION_QUEUE_BROADCASTS=false
LIGHTHOUSE_SUBSCRIPTION_NAMESPACE=schema-v1
```

Document stores and subscriber stores are different contracts: the former retain opaque process-local typed
payloads; the latter use a private retaining native cache ledger. Do not point either at incompatible PHP records.
The provider applies `LighthouseConfig` to core `Settings`; configure framework behavior through that typed section.
New public config fields require updates to downstream exhaustive struct literals.

## Writing a schema

```graphql
#import types/*.graphql

scalar DateTime @scalar(class: "Nuwave\\Lighthouse\\Schema\\Types\\Scalars\\DateTime")

type Query {
    users(name: String @where(operator: "like"), orderBy: _ @orderBy(columns: ["created_at"])): [User!]!
        @paginate(defaultCount: 10)
    user(id: ID! @eq): User @find
    me: User @auth
}

type Mutation {
    createPost(input: CreatePostInput! @spread): Post! @guard @inject(context: "user.id", name: "user_id") @create
    updatePost(id: ID!, title: String): Post @update @canFind(ability: "update", find: "id")
    deletePost(id: ID! @whereKey): Post @delete
}

input CreatePostInput {
    title: String! @rules(apply: ["required", "max:255"])
    body: String
}

type User {
    id: ID!
    name: String!
    posts(first: Int @limit): [Post!]! @hasMany
    postsCount: Int! @count(relation: "posts")
}

type Post {
    id: ID!
    title: String!
    author: User! @belongsTo(relation: "user")
    created_at: DateTime!
}
```

Models follow Eloquent's conventions: the type `BlogPost` lives in `blog_posts` with the key `id`; `@belongsTo` on
`author` reads `author_id`; `@hasMany` on `User.posts` matches `posts.user_id`; `@belongsToMany` on `User.roles` uses
the pivot `role_user`. Register a model with `.model::<M>()` to use its table and key, or name a table with
`@model(table: "...")`. Relation directives also take `foreignKey`, `ownerKey`, `localKey`, `table`,
`foreignPivotKey` and `relatedPivotKey` for other layouts.

## Rust code that directives call

Lighthouse points directives at PHP classes. Here you register Rust functions by name on `Lighthouse`:

```rust
use laravel_lighthouse::Lighthouse;
use laravel_lighthouse::query::{Condition, Operator};
use serde_json::json;

let lighthouse = Lighthouse::new()
    // @field(resolver: "Greeting") or the PHP-style "App\\GraphQL\\Queries\\Greeting"
    .resolver("Greeting", |info| async move {
        Ok(json!(format!("Hello, {}!", info.args["name"].as_str().unwrap_or("world"))))
    })
    // @method(name: "shout") on User
    .method("User", "shout", |row, _args| Ok(json!(row["name"].as_str().unwrap_or_default().to_uppercase())))
    // @scope(name: "popular") and @all(scopes: ["popular"])
    .scope("Post", "popular", |query, _value| {
        query.filter(Condition::compare("votes", Operator::Ge, 100));
    })
    // @all(builder: "Recent")
    .builder("Recent", |query, _args| {
        query.order_by("created_at", true);
    })
    // @scalar(class: "Email")
    .scalar("Email", |value| value.as_str().is_some_and(|text| text.contains('@')));
```

Policies and gates for `@can` and the `@can*` directives use your typed models and user:

```rust
LighthouseServiceProvider::new(lighthouse)
    .auth::<User>()
    .model::<Post>()
    .policy::<User, Post>("update", |user, post| match (user, post) {
        (Some(user), Some(post)) => user.id == post.user_id,
        _ => false,
    })
    .gate::<User, _, _>("viewDashboard", |user, _check| async move { Ok(user.is_some_and(|user| user.is_admin)) })
    .searchable(Post::search); // @search, through #[model(searchable)]
```

For token APIs, use `.auth_via::<ApiTokens>()` with your `RequestGuard`; guests are not rejected, `@guard` does that
per field.

`@rules` takes Laravel rule strings (`required`, `email`, `max:255`, `unique:users,email`, `in:a,b`,
`required_without:email` and most others) and validates them with the framework's validation, so messages match the
rest of your application. Failures look like Lighthouse's:

```json
{
  "errors": [{
    "message": "Validation failed for the field [user].",
    "extensions": { "validation": { "email": ["The email field must be a valid email address."] } }
  }]
}
```

## Testing

```rust
use laravel_lighthouse::{AssertsGraphQL, MakesGraphQLRequests};

#[laravel::test]
async fn lists_users(app: Application) {
    app.graphql("{ users(first: 10) { data { name } } }")
        .await
        .assert_graphql_ok()
        .assert_json_path("data.users.data.0.name", "Taylor");

    app.graphql_with("query ($id: ID!) { user(id: $id) { name } }", json!({ "id": 1 }))
        .acting_as(&user)
        .await
        .assert_json_path("data.user.name", "Taylor");

    app.graphql(r#"mutation { createPost(input: { title: "" }) { id } }"#)
        .acting_as(&user)
        .await
        .assert_graphql_validation_keys(&["input.title"]);
}
```

## Console commands

```shell
laravel lighthouse:print-schema            # the client schema with generated types
laravel lighthouse:print-schema --sort     # sorted fields, arguments and enum values
laravel lighthouse:print-schema --json     # the introspection result
laravel lighthouse:print-schema --write    # to storage/app/lighthouse-schema.graphql
laravel lighthouse:validate-schema
```

## Without Laravel Rust

The core builds and runs schemas over any store that implements `DataSource`:

```rust
use std::sync::Arc;
use laravel_lighthouse::{Context, GraphQL, Lighthouse};

let graphql = GraphQL::build(Lighthouse::new().schema_path("graphql/schema.graphql"))?;
let response = graphql.execute_json("{ users { id } }", Context::new(Arc::new(MyStore))).await;
```

See [`examples/plain.rs`](examples/plain.rs).

## Feature flags

| Feature | Default | Adds |
| --- | --- | --- |
| `laravel` | yes | The integration: provider, route, data source, auth, validation, commands, test helpers |
| `sqlite` | yes | SQLite backend on `laravel-rust` |
| `postgres` | no | PostgreSQL backend |
| `mysql` | no | MySQL backend |
| `search` | yes | `@search` through the framework's model search |

`default-features = false, features = ["postgres"]` builds for PostgreSQL only.

## Soft deletes, polymorphism and nested mutations

```graphql
type Query {
    posts: [Post!]! @all @softDeletes            # adds trashed: Trashed (ONLY, WITH, WITHOUT)
    everything(all: Boolean @withoutGlobalScopes(names: ["SoftDeletingScope"])): [Post!]! @all
}

type Mutation {
    deletePost(id: ID! @whereKey): Post @delete        # soft deletes when the table has deleted_at
    restorePost(id: ID! @whereKey): Post @restore
    destroyPost(id: ID! @whereKey): Post @forceDelete
    createPost(input: CreatePostInput! @spread): Post! @create
}

input CreatePostInput {
    title: String!
    author: CreateUserBelongsTo                       # named like the relation field on Post
    tags: PostTagsMorphToMany
}

input CreateUserBelongsTo { connect: ID, create: CreateUserInput }
input PostTagsMorphToMany { connect: [ID!], sync: [ID!], create: [CreateTagInput!] }

type Post {
    comments: [Comment!]! @morphMany                  # comments.commentable_id / commentable_type
    tags: [Tag!]! @morphToMany(morphName: "taggable") # pivot table taggables
}

type Comment { commentable: Commentable @morphTo }
union Commentable = Post | Video

type Country { posts: [Post!]! @hasManyThrough(through: "User") }
```

A soft-deleting table is one with a `deleted_at` column (or a registered model with a `deleted_at` field). Morph
type columns hold each model's morph value: `Model::META.morph` for registered models (`post`), the snake case model
name otherwise, or what `Lighthouse::morph_map` sets. The morph name defaults to the singular field name plus `able`
(`comments` to `commentable`); pass `morphName` when it differs, as with `taggable`. Nested operations follow
Lighthouse: `connect`, `create`, `update`, `upsert`, `disconnect` and `delete` on `belongsTo`; `create`, `update`,
`upsert`, `delete`, `connect` and `disconnect` on `hasOne`, `hasMany` and the morph relations; and `connect`, `sync`,
`syncWithoutDetaching`, `disconnect`, `create`, `update`, `upsert` and `delete` on the many-to-many relations.

## More hooks

| Directive | Register with |
| --- | --- |
| `@interface(resolveType: "X")`, `@union(resolveType: "X")` | `Lighthouse::type_resolver("X", \|row\| Some("Post".into()))` |
| `@event(dispatch: "X")` | `Lighthouse::event("X", \|result, context\| async { ... })`; dispatch your framework event there |
| `@builder(method: "X")` | `Lighthouse::builder_method("X", \|query, value\| ...)` |
| `@validator(class: "X")` | `Lighthouse::validator("X", \|input\| vec![("email".into(), vec!["email".into()])])` |
| `@complexity(resolver: "X")` | `Lighthouse::complexity("X", \|children, args\| children * 2)` |
| global scopes for `@withoutGlobalScopes` | `Lighthouse::global_scope("Post", "published", \|query\| ...)` |

`@cache`, `@cacheKey` and `@clearCache` use the application cache; `@cacheControl` sets the `Cache-Control`
header. `@node` adds the Relay `Node` interface and `Query.node(id:)`, and `@globalId` encodes and decodes
`base64("Type:id")` IDs. Uploads follow the GraphQL multipart request specification: declare
`scalar Upload @scalar(class: "...\\Upload")` and store files with `@upload(disk: "local", path: "avatars")`.

## Executable extensions and scalar codecs

Register behavior, not just an SDL name:

```rust
use laravel_lighthouse::{DirectiveExtension, GraphQL, Lighthouse};
use serde_json::json;

let graphql = GraphQL::build(Lighthouse::new()
    .schema_sdl("type Query { answer: Int @answer }")
    .directive(DirectiveExtension::resolver(
        "directive @answer on FIELD_DEFINITION",
        |_, _| async { Ok(json!(42)) },
    ))
    .field_middleware(|info, next| Box::pin(async move { next.run(info).await })))?;
```

- `DirectiveExtension::middleware(definition, callback)` receives `(Directive, ResolveInfo, Next)`;
  `.resolver(definition, callback)` receives `(Directive, ResolveInfo)`. Callbacks are shared `Send + Sync`;
  async results are `Send`. `Next::run(self, info)` consumes the continuation, so it cannot run twice.
- Native guards/throttling, input processing and pre-resolution authorization run first. Global middleware enters
  in registration order, then custom field middleware in SDL order; results unwind in reverse. Built-in resolvers,
  attribute reads and field-result cache hits remain inside wrappers. Modified inputs are not revalidated or
  reauthorized by `Next`; trusted callback authors own those checks and any prior effects.
- Registration retains descriptions, arguments/defaults, locations and repeatability. Definitions must match
  exactly, including argument order/descriptions. Later same-name callbacks win only with matching definitions.
  Executable callbacks support `FIELD_DEFINITION` only. `.override_builtin()` permits explicit **`@field` resolver**
  replacement, not arbitrary built-in replacement.
- `DirectiveExtension::metadata(definition)` explicitly admits non-executable retained type-system annotations.
  Query/executable locations and SCHEMA metadata are rejected. Invalid args/defaults/types/locations, duplicate
  use arguments, nonrepeatable duplicates and annotated schema definitions/extensions fail closed. A declaration
  without registration never silently becomes executable.

`ScalarCodec::new(parse, serialize)` converts GraphQL wire `&async_graphql::Value` to
`Result<serde_json::Value>`, and domain `&serde_json::Value` to `Result<async_graphql::Value>`. Both callbacks are
`Fn + Send + Sync + 'static`. Register with `Lighthouse::scalar_codec(name, codec)`; optional
`.scalar_alias(sdl_name, codec_name)` takes precedence over exact/basename `@scalar(class:)` binding and SDL-name
binding. Aliases target codecs, not aliases; missing targets fail build. Only declared custom scalar leaves bind.

```rust
use async_graphql::Value;
use laravel_lighthouse::{Error, Lighthouse, ScalarCodec};
use serde_json::json;

let codec = ScalarCodec::new(
    |wire| match wire {
        Value::String(text) => text.parse::<i64>().map(|n| json!(n))
            .map_err(|_| Error::client("Expected an integer string")),
        _ => Err(Error::client("Expected an integer string")),
    },
    |domain| domain.as_i64().map(|n| Value::String(n.to_string()))
        .ok_or_else(|| Error::internal("Invalid scalar domain")),
);
let lighthouse = Lighthouse::new().scalar_codec("NumberText", codec);
```

Existing `.scalar(name, predicate)` remains supported; a bound codec supersedes its predicate. Parsing occurs
once per non-null affected field-argument leaf, including literals, variables, nested lists/objects and defaults,
before that field's middleware/resolver. This is **field-local**, not operation-wide transactional pre-coercion:
sibling effects are not rolled back. Null bypasses codecs. Output conversion runs at native scalar leaves;
item errors retain actual alias/index paths and null bubbling through the supporting engine fix. Input-default
cycles are rejected before execution; omitted defaults still obey live legacy predicates on warm requests.

Authoritative signatures and compiled-example sources: [`src/schema/extensions.rs`](src/schema/extensions.rs),
[`src/registry.rs`](src/registry.rs); executable contracts:
[`tests/extensions.rs`](tests/extensions.rs), [`tests/scalars.rs`](tests/scalars.rs),
[`tests/review_regressions.rs`](tests/review_regressions.rs).

## Lifecycle hooks

`Lighthouse::manipulate_ast` accepts a synchronous fallible callback over mutable `ManipulateAST.document`.
It runs after built-in transformation, before final reference/directive/default checks and planning. Hooks may
repair missing references; newly inserted built-in annotations are not automatically transformed again.
`Lighthouse::lifecycle` accepts a shared factory returning fresh `lifecycle::ExecutionHooks` per parsed operation,
including each valid batch member; request state belongs in those callbacks, not singleton captures.

The five supported stages are schema `ManipulateAST`, then operation `StartExecution → BuildExtensionsResponse →
ManipulateResult → EndExecution`. Use `.start_execution`, `.build_extensions_response`, `.manipulate_result` and
`.end_execution` on `ExecutionHooks`; async callbacks return boxed `Send` futures borrowing their event payload.
`ExtensionResponse { key, content }` contributes an extension; `None` is ignored, later duplicate keys win.

Syntax rejection creates no operation hooks. Ordinary validation/resolver errors still finalize; a non-final hook
error stops later non-final callbacks, then every end callback is attempted once. Existing errors and partial
response effects remain, followed by hook/end errors. Panics propagate; cancellation drops state without awaiting
end hooks or spawning background finalizers. Subscription persistence/receipt follows successful lifecycle
completion, so hooks never see an uncommitted channel receipt. See [`src/lifecycle.rs`](src/lifecycle.rs) for a
minimal usage example and [`tests/lifecycle.rs`](tests/lifecycle.rs) for order/failure/batch/concurrency contracts.

## Document caches

`Lighthouse::document_cache(DocumentCacheConfig { validation_enabled: true, ..Default::default() })` enables both
caches in the core; query caching is already on by default. Normal `GraphQL::execute` / `execute_json` and native
HTTP routes use it automatically. `GraphQL::cached_request(&str).await` remains an explicit preparation helper.
A supplied parsed AST is authoritative even when query text differs: parsed-cache I/O/replacement is bypassed,
not validation or actual-document limits. Complexity follows that AST even with both caches off and no lifecycle
hooks, including restored subscription delivery whose source text is empty; cache switches never select security authority.

Register an injected typed store with `Lighthouse::document_cache_store(name, Arc<dyn DocumentCacheStorage>)`.
Unknown enabled names fail build. The trait provides fallible boxed-future `get(key)` and `insert(key, entry, ttl)`;
entries are opaque, cloneable and **process/parser-version-local**, not a serialized Redis/framework-store format.
Equivalent schema builds can reuse successful proofs through the same injected store and namespace.
The package versions its fixed structural-extension contract; the engine compares typed registry inputs,
validation mode/limits and the actual parsed AST. Changed schemas/configuration invalidate incompatible
proofs. Scalar/default predicates, variables, coercion, costs, operation selection, middleware and authorization
remain live—even when new callbacks capture different state. Hashes/SDL alone never authorize a hit.
Without shared injected storage a newly built default memory store is empty. No cross-process proof format is promised.

Built-in FIFO memory storage bounds combined entry count and monotonic TTL. Zero TTL/capacity or oversized
source/AST executes cold. Injected stores own capacity, TTL, I/O deadlines and cancellation/partial-write semantics.
Keys use opaque selectors; exact private source and engine proof identity remain authority. Store failures count
as cold misses, never fabricated validation success. Warm requests rerun operation selection, variable coercion,
literal/default predicates, limits, authorization, middleware and resolvers; no responses/auth decisions are cached.

`GraphQL::document_cache_stats()` returns `parse_calls`, `structural_validation_calls`, `storage_errors`, measuring
actual package work, not latency. Disabled-mode engine parsing is not included in `parse_calls`; synchronous
`cache_control` remains uncached, while successful HTTP header analysis shares the request AST. Admission bounds
are not request-body/allocator/RSS ceilings. Warm cloning/identity checks still do document-linear work; no
single-flight, distributed parity or measured speedup is promised. See
[`src/execution/document_cache.rs`](src/execution/document_cache.rs), [`tests/document_cache.rs`](tests/document_cache.rs).

## Subscriptions and broadcasting

This is Lighthouse-style **HTTP registration plus later delivery**, not a new GraphQL WebSocket transport.
Build a native Subscription root and register `Lighthouse::subscription(name, SubscriptionHandler)`; exact field
names, Studly convention names or explicit `@subscription(class: "Name")` registrations select callbacks without
PHP class discovery. `SubscriptionHandler::new()` accepts callbacks through `.can(callback)`,
`.authorize(callback)`, `.filter(callback)` and `.resolve(callback)`. Their arguments are respectively
`ResolveInfo`, `(Subscriber, Context)`, `(Subscriber, payload)` and `(payload, ResolveInfo)`; the first three
return futures yielding `Result<bool>`, and resolve yields `Result<serde_json::Value>`.

Setup returns `data.<selected alias>: null` and `extensions.lighthouse_subscriptions.channel` only after the real
field pipeline, lifecycle completion and storage insertion succeed. Rejected/replaced results or end-hook errors
persist nothing before that insertion. A completed external write may survive insertion error/cancellation without
a receipt; no rollback promise. Missing channel authorizer denies grants. Unknown/expired/deleted channels deny;
a denied known channel is deleted. `@canResolved` and `@can(resolved: true)` are deliberately rejected on the
Subscription setup root (it has no resolved payload); use registration `.can()` and guarded payload fields.

Core adapter setters are `.subscription_storage`, `.subscription_broadcaster`, `.subscription_context` and
`.subscription_queue`, accepting `Arc<dyn ...>` contracts. Core build supplies bounded `MemorySubscriptionStorage`
when subscriptions exist and no store was injected; it does not supply a broadcaster or queue. Authenticated setup requires an explicit
`SubscriptionContext`; `AllowlistedContext` saves selected attributes, not a PHP/Rust user object or publisher
session. Delivery restores each subscriber's own context. Allowlist published data; channel entropy is not auth.

`GraphQL::broadcast(&str, payload, Option<bool>, Context).await` returns `BroadcastOutcome`:
`Queued { job_id }` means dispatch accepted, not worker completion; `Delivered { count }` counts adapter acceptance,
not browser acknowledgment. `.queue_subscriptions(bool)` defaults false; `@broadcast(subscription:, shouldQueue:)`
on a Mutation field or programmatic `Some(false/true)` overrides it. Omitted/null `shouldQueue` / `None` uses the
global setting. Publication errors can follow completed mutation effects; partial sends/retries may duplicate.

With `laravel`, the provider supplies native `CacheSubscriptionStorage` and `EchoBroadcaster` unless overridden:

- Subscriber storage needs one **retaining, non-failover** native store. Memory is supported but process-local;
  built-in discard and all failover configurations are rejected. Custom drivers must honor retention/locking.
  Private versioned ledger: at most 256 live records, 64 KiB record/payload, 8 KiB context, TTL 1..86400 seconds;
  five-second native cache deadline under a thirty-second scoped lock. These are not a hostile-cache allocation
  sandbox or a durability guarantee. Raw cache failures are reduced to safe package categories even in debug;
  framework-owned telemetry remains outside that package guarantee.
- Default routes are `/graphql/subscriptions/auth` (legacy `channel_data` grant, leading `presence-` compatibility
  only; `user_id` is the channel, not PHP's MD5) and `/graphql/subscriptions/native-auth` (native Channels private
  signer with socket/channel authorization). Route URI/group configuration applies to both.
- Echo event is `lighthouse-subscription`, payload `{data: GraphQLResponse}`; exact private channel names are
  preserved rather than prefixed twice. Configure a real native broadcaster; log/discard acceptance is not delivery.
- Queueing requires explicit `integration::NativeSubscriptionQueue::new()`, builder registration, then
  `.attach(&Arc<Application>)` after app creation; retain the application. The adapter holds a weak reference and
  dispatches in a fresh application scope, excluding logged/hidden publisher context. Stable job
  `lighthouse.broadcast.v1`, queue `lighthouse-subscriptions`, payload `{version:1, field, payload}`, one attempt,
  60-second timeout. Configure the native queue/tables/worker separately. No implicit outbox, caller transaction,
  cross-process durability or exactly-once promise; see the concrete adapter rustdoc example.

Native tests cover cache → HTTP mutation → serialized database job → actual worker → native HTTP broadcaster,
exact signed grant vectors and transport refusal/retry, using in-memory SQLite and real loopback receivers.
The separate finite `python3 .github/ci/reverb-interop.py` qualification now starts the real framework
Reverb server on an exclusive loopback port: native HTTP registration and signed channel auth → real Pusher
WebSocket join → serialized SQLite job → actual worker → exact `lighthouse-subscription` payload, followed
by unsubscribe/no-delivery and denied reauthorization. CI's stable/default job runs it explicitly. Its one
opt-in test is ignored by ordinary suites, never silently replaced by a synthetic receiver. The runner owns
and stops/waits the server and removes its isolated application directory on success/failure.
The qualification supervisor is Linux-only and fails before launch on Windows/unsupported platforms;
Cargo commands use bounded owned-process-group cleanup, including stdout-holding descendants on
timeout/interruption. See the [CI lifecycle contract](.github/ci/README.md).
This is native Reverb/Pusher wire interoperability, not a browser Echo SDK, distributed durability or production certification. A separate public-package
characterization preserves an aliased scalar list item's single indexed error, then delivers a clean next
publication without inherited errors/receipts. The engine fix owns true continuing-stream error isolation;
recording that package transport is not another live-adapter or PHP-port claim. Subscriber storage/queue
limits are native library contracts, not custom lease/receipt/liveness workflows. Cancellation is cooperative;
previously accepted writes/sends remain. See [`src/subscriptions`](src/subscriptions),
[`src/integration/subscription_queue.rs`](src/integration/subscription_queue.rs),
[`tests/subscriptions.rs`](tests/subscriptions.rs), [`tests/subscriptions_native.rs`](tests/subscriptions_native.rs),
[`tests/subscription_queue.rs`](tests/subscription_queue.rs),
[`tests/subscription_storage_review.rs`](tests/subscription_storage_review.rs) and
[`tests/subscription_completion.rs`](tests/subscription_completion.rs).

## Differences from Lighthouse

- Resolvers, scopes, builders, gates, scalars, validators, type resolvers, events and searches are Rust functions
  registered by name, not PHP classes.
- Records are JSON rows from the query builder; relations follow Eloquent's key conventions (or directive arguments)
  instead of model relation methods. `@count(relation:)`, `@aggregate(relation:)`, `@with`, `@withCount`,
  `@lazyLoad`, `@whereAuth`, `HAS` conditions and nested mutations name a relation field of the type.
- `@hasOneThrough` and `@hasManyThrough` need the `through` model; irregular morph names need `morphName`.
- `@find` needs at least one argument with a query directive (`@eq`, `@whereKey`, ...).
- Paginated relations run one query per parent; plain relations are batched.
- `@guard` checks the one user type you register; the `with` guard names are reported, not selected.
- `@throttle(name:)` (named limiters) is not supported. `@upload` ignores `public`, and a multipart request carries at
  most ten files, named `0` to `9`. Nested mutations do not create through relations or `@morphTo` targets.
- `@cache` retires entries by version counters instead of cache tags, so it works with every cache store.
- Native callbacks replace PHP directive/container/class hydration. Executable extensions are field-definition
  callbacks; metadata-only annotations must be registered explicitly. Only explicit `@field` resolver replacement
  is supported; annotated schema definitions/extensions and unsupported locations fail closed.
- Scalar conversion is per affected field argument, not operation-wide PHP coercion/transactional behavior.
  Carbon/date-provider/class identity and PHP serializer formats are not emulated.
- Document caches are typed process-local caches, including equivalent rebuilt-schema reuse in a shared injected store, not PHP OPcache/hybrid modes,
  shared serialized stores or cross-process proof reuse. Same SDL alone is insufficient authority.
  Native TTL defaults to 300 seconds, not PHP's 86400.
- Only the five documented lifecycle stages are implemented; cancelled futures do not await PHP-style finalizers.
- HTTP subscription registration, legacy/native authorization and native publication are supported with the
  documented adapters, not a built-in GraphQL WebSocket server or PHP serialized subscriber interchange.
  Subscription-root resolved-object authorization is rejected. Real native Reverb/Pusher wire delivery is
  qualified separately; browser Echo SDK and distributed storage/durability remain unclaimed.
- Correct non-null/alias/list errors, nullable-object/root-fragment subscription completion and per-event error
  isolation depend on the **temporary pinned 7.2.1 fork**. Current local acceptance uses the declared immutable
  remote graph without overrides; ordinary crates.io 7.2.1 and the separate 8.x draft PR are not substitutes.

## Coverage

The existing Lighthouse inventory lists 98 directives (93 plus the five `@can*` variants); `@namespace` does not
apply to Rust. This source declares **94 of the remaining 97**, adding `@subscription` and `@broadcast`.
`@async`, `@bind` and `@feature` remain unsupported and fail schema construction. These counts inventory names,
not full argument/behavior parity, branch coverage or release availability; the contracts and limits above apply.

| Feature | Status |
| --- | --- |
| SDL schema, `#import`, `extend type` | done |
| Route, GET/POST, batched queries, route group | done |
| Introspection toggle, depth limit, complexity limit with `@complexity` | done |
| Pagination config and the three paginator styles | done |
| Error formatting (validation, authentication, authorization, rate limit, debug) | done |
| Transactional mutations, nested mutations | done |
| N+1 batching of relations and aggregates | done |
| Soft deletes, global scopes | done |
| Polymorphic and through relations | done |
| Relay global IDs and `Query.node` | done |
| Field cache and `Cache-Control` | done |
| File uploads (multipart) | done |
| `lighthouse:print-schema`, `lighthouse:validate-schema` | done |
| `MakesGraphQLRequests` test helper | done |
| Subscriptions and broadcasting | implemented locally: HTTP registration, native storage/Echo grants, sync/queued publication; limits above |
| Executable extensions and scalar codecs | implemented locally: native callbacks, explicit metadata/override, directional leaf conversion |
| Parsed-query cache | implemented locally: automatic core/native HTTP, query default on |
| Structural validation cache | implemented locally: opt-in engine proofs; request-dependent checks stay live |
| Five lifecycle stages | implemented locally: AST, start, extensions, result, end; not all PHP event families |
| Non-null/indexed and subscription-event error completion | locally verified on declared immutable 7.2.1 fork; registry publication/CI/MSRV pending |
| Apollo federation, persisted queries | not implemented |
| `@defer`, Apollo tracing | not implemented |
| PHP custom directive classes, code generators, IDE helper | not implemented; native executable callback API is separate |
| Schema cache | built once per process; document/proof reuse does not span rebuilt schemas |

Final implementation-owner evidence records **194 runtime + 8 doctests** passing with default features (3 existing
ignored doctests), **113 runtime + 7 doctests** without default features, and **38 focused subscription tests**.
These runs use the declared immutable remote 7.2.1 graph without source overrides; default/core all-target checks,
mandatory error-discard Clippy gates and formatting also passed. They supersede earlier local-patch counts, not
exact pushed-head CI/MSRV, crates.io availability or complete PHP-suite parity.
Original methods, dataset adaptations, extra native controls and remaining assertions are in
[`tests/PORTS.md`](tests/PORTS.md); no aggregate feature-percentage parity claim is made.

## OzSuite packages

OzSuite is a family of open-source packages for Laravel Rust, maintained by Özkan Özcan. The full, up-to-date list lives at [ozkanozcan/laravel-rust-packages](https://github.com/ozkanozcan/laravel-rust-packages).

## Support and custom work

This package is built and maintained by [Özkan Özcan](https://ozkanozcan.com). See it running in the
[live demo](https://rustdemo.ozkanozcan.com).

Need a fix sooner, a custom feature, a port of another Laravel package, or a project moved to Laravel Rust?
[Hire me](https://ozkanozcan.com/laravel-rust/?utm_source=github&utm_medium=readme&utm_campaign=laravel-lighthouse-rust): I reply within one working day.

## License

MIT. See [LICENSE](LICENSE) and, for the original Lighthouse license, [NOTICE](NOTICE).
