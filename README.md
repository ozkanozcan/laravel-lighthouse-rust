# laravel-lighthouse

> Part of **OzSuite**, open-source packages for Laravel Rust by Özkan Özcan. A community package, not an official Laravel package. See [all OzSuite packages](https://github.com/ozkanozcan/laravel-rust-packages).

An SDL-first GraphQL server for [Laravel Rust](https://laravel.com/rust): write `graphql/schema.graphql`, add
directives such as `@paginate`, `@create` or `@belongsTo`, and the crate serves it at `/graphql` against your
database.

This is the Laravel Rust counterpart of [nuwave/lighthouse](https://github.com/nuwave/lighthouse) (created by
Christopher Moore and Benedikt Franke, MIT licensed). It keeps Lighthouse's directive names, arguments, generated
types, config keys and error format, so a Lighthouse schema usually works unchanged. Execution runs on
[async-graphql](https://github.com/async-graphql/async-graphql) (MIT OR Apache-2.0) with its dynamic schema.

> **Beta notice.** Laravel Rust (`laravel-rust` 0.3.x) is in beta and its API may change before 1.0. All framework
> code in this crate lives in the `integration` module behind the `laravel` feature, so a framework change only
> touches that layer. The schema loader and the directive engine do not depend on the framework.

It covers 92 of Lighthouse's 97 applicable directives; see [Coverage](#coverage) for what is missing.

## Installation

```shell
cargo add laravel-lighthouse
```

Use only the engine, without Laravel Rust:

```shell
cargo add laravel-lighthouse --no-default-features
```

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

## Schema and operation lifecycle hooks

`Lighthouse::manipulate_ast` receives a mutable `schema::Document` once per build, after built-in transforms
and before final reference/directive/type-hook checks and field planning. Hooks run in registration order,
can repair missing references, and must not block or perform I/O. Syntax and built-in transform errors still
reject the build. Source checks also run before builtins discard hidden fields and their arguments, so a
no-op hook cannot hide invalid directives. Surviving placeholders and missing references remain repairable.
Private resolver markers cannot be authored in SDL or forged by hooks: final validation requires an unchanged
definition recorded by actual builtin generation outside the mutable AST. Without hooks, existing source
checks and diagnostics are unchanged.

`Lighthouse::lifecycle` registers a shared `Send + Sync` factory; every parsed operation, including each valid
HTTP batch member, gets fresh `lifecycle::ExecutionHooks`. Keep user/request state in these operation-owned
callbacks, not the factory. Callbacks require `Send`, not `Sync`; their boxed futures may borrow event payloads.

The four operation-hook registration methods intentionally take `Box::pin(async move { ... })`.
On the supported stable toolchains, `AsyncFnMut + Send` does not guarantee a `Send` returned future;
expressing that bound on its borrowed future requires the unstable
[`CallRefFuture`](https://doc.rust-lang.org/std/ops/trait.AsyncFnMut.html#associatedtype.CallRefFuture) API.
Unlike `resolver`, a single `Fut: Send` type would lose lifetime-varying event borrowing. Clone captured
handles before constructing the async block when needed; futures cannot borrow callback captures.

```rust
use laravel_lighthouse::{GraphQL, Lighthouse, SchemaError};
use laravel_lighthouse::lifecycle::ExecutionHooks;
use serde_json::json;

let graphql = GraphQL::build(
    Lighthouse::new()
        .schema_sdl(r#"type Query { foo: Int @field(resolver: "Foo") }"#)
        .resolver("Foo", |_| async { Ok(json!(42)) })
        .lifecycle(|| ExecutionHooks::new().manipulate_result(|event| Box::pin(async move {
            event.response.extensions.insert("processed".into(), true.into());
            Ok(())
        }))),
)?;
# let _ = graphql;
# Ok::<(), SchemaError>(())
```

Stage order is start → complexity/engine validation and execution → extension contributions → result mutation →
end. Within a stage, factory order then callback registration order applies. Later duplicate extension keys win;
`None` contributes nothing, while explicit null is retained. Parse rejection creates no hooks. Complexity uses
`Request::parsed_query`, selected operation name and variable defaults, not potentially mismatching source text.

Start/extension/result errors stop later non-final callbacks. All constructed end callbacks are attempted once;
errors append after existing primary errors, followed by end errors in order. Successful contributions and prior
mutations remain. Internal errors follow the existing debug/privacy policy without fabricated query locations.
Panics propagate. Cancellation/drop does **not** await end callbacks or spawn a background finalizer. Completed
resolver/callback effects are not rolled back; callers own deadlines, idempotency and recovery.

See [`lifecycle` rustdoc](https://docs.rs/laravel-lighthouse/latest/laravel_lighthouse/lifecycle/) for event types
and [`tests/PORTS.md`](tests/PORTS.md) for test provenance. Executable custom directives use the separate
[registration API](#executable-directives-and-field-middleware). Hooks add no directional scalar codecs,
automatic document cache or subscription support. Existing field-result `@cache`,
authorization and native mutation transaction ownership remain unchanged; Subscription roots are still rejected.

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

## Executable directives and field middleware

Register callbacks alongside an SDL directive definition; a declaration alone does not make an annotation executable.
These APIs work both in the framework-independent core and through `LighthouseServiceProvider::new(lighthouse)`.

```rust
use laravel_lighthouse::{DirectiveExtension, GraphQL, Lighthouse};
use serde_json::json;

let graphql = GraphQL::build(Lighthouse::new()
    .schema_sdl("type Query { answer: Int @answer(value: 42) @trace }")
    .directive(DirectiveExtension::resolver(
        "directive @answer(value: Int! = 0) on FIELD_DEFINITION",
        |directive, _| async move { Ok(json!(directive.args["value"])) },
    ))
    .directive(DirectiveExtension::middleware(
        "directive @trace on FIELD_DEFINITION",
        |_, info, next| Box::pin(async move {
            let field = format!("{}.{}", info.parent_type(), info.field_name());
            let result = next.run(info).await;
            println!("resolved {field}");
            result
        }),
    ))
    .field_middleware(|info, next| Box::pin(async move { next.run(info).await })))?;
# Ok::<(), laravel_lighthouse::SchemaError>(())
```

Directive callbacks receive the annotation as an `Arc<Directive>`, with declared defaults filled in. It is
built once per field when the schema is built and shared by every call, so a callback can move it into its
future without copying the arguments.

Global wrappers enter in registration order, then field wrappers in SDL order; results unwind in reverse.
Native guards, throttling, input coercion/validation/transforms and pre-resolution authorization run first.
The continuation includes builtin resolution, attribute reads, field-result cache lookup, native mutation
transactions, resolved authorization, result transforms and events. It can be consumed at most once, or dropped
to short-circuit. Arguments are processed inputs: spread/rename/drop and nested-operation extraction have already
run. Keep `info.args` unchanged. Changed terminal arguments return
`Field middleware cannot change processed arguments.` before native cache/resolver/query/transaction effects.
The field identity is read-only: `info.parent_type()` and `info.field_name()` are accessors, and resolution
always continues with the planned field, even when a callback forwards a `ResolveInfo` taken from another field.
Trusted callbacks may forward a different root or context and own any additional checks; they are not a security
sandbox. No synchronous lock is held by this chain across a callback.

`DirectiveExtension::metadata` explicitly admits declarative-only annotations at retained type-system locations.
Definitions must agree in descriptions, argument order/types/defaults and locations.
Registration names must be unique, even with identical SDL. One matching source declaration plus one registration
is valid; conflicting definitions fail. With directive registrations,
invalid or unknown annotations, duplicate arguments/declarations, invalid defaults, wrong locations and unregistered
executable annotations fail schema construction. Executable callbacks support only object `FIELD_DEFINITION` locations: resolver and middleware
annotations on interface fields fail closed instead of silently doing nothing; explicit metadata remains supported there.
Only a resolver for `@field` can explicitly opt into `.override_builtin()`. When a `DirectiveExtension` is registered,
strict parsing rejects duplicate declarations/arguments and unsupported schema-definition/extension annotations.
Without a directive registration, schema construction preserves legacy declared-annotation behavior, including
accepting `schema @link(...)`, duplicate declarations, missing directive-argument types and repeated locations.
Global middleware alone does not enable strictness. Ordinary type references, undeclared unknown annotations
and private generated Relay markers remain checked.
With registrations, directive-declaration arguments follow normal argument rules. Final constants/defaults and
locations validate after AST hooks, including generated inputs and builtin-hidden usages. Hooks may repair usages
but cannot remove registered definitions or erase registered-name authority. Private Relay markers still require
unchanged builtin-generation provenance.
`GraphQL::document()` retains server annotations; exported client SDL intentionally omits them.
`DirectiveDefinition` is `#[non_exhaustive]`: read and edit its fields in AST hooks, but do not construct it.
Repeatability is not enforced and not exposed: released async-graphql-parser 7.2.1 reports `is_repeatable = true`
even without the keyword. No second lexer is used; see the
[standalone upstream contract reproducer](tests/upstream/README.md). Repeated annotations retain their SDL order.
Fields with no planned middleware use the native borrowed-input path without constructing a middleware `ResolveInfo`
or boxing a `Next`; custom resolver callbacks still receive their usual owned `ResolveInfo`.

Callbacks run only when their futures are polled and are awaited in the operation. Panics propagate; cancellation
drops owned work rather than running an asynchronous finalizer. A later callback error or cancellation does not
roll back completed input-stage, native transaction or callback/external effects. Argument rejection prevents
only downstream continuation effects, not effects already performed. Retry/idempotency and recovery belong to the host.
Directives compose with the lifecycle hooks (`Lighthouse::lifecycle`). This API does not add a scalar codec,
document cache, subscription or transport. Existing `@cache` is field-result caching, not query-document or
validation caching. See [tests/PORTS.md](tests/PORTS.md) for focused
PHP-to-Rust test mapping.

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

## Custom where conditions

Use `@whereConditions(handler:)` to replace the built-in condition-tree handling with a registered
`builder_method`. Names share the `@builder(method:)` registry and match its exact, case-sensitive keys;
there is no PHP class lookup. PHP Lighthouse's default handler name
(`\\Nuwave\\Lighthouse\\WhereConditions\\WhereConditionsHandler`) means the built-in handling. Any other
`@whereHasConditions(handler:)` is not supported and fails schema construction.

```rust
use laravel_lighthouse::Lighthouse;

let lighthouse = Lighthouse::new()
    .schema_sdl(r#"
        type User { id: ID! }
        type Query {
            users(where: _ @whereConditions(columns: ["name"], handler: "NameEquals")): [User!]! @all
        }
    "#)
    .builder_method("NameEquals", |query, conditions| {
        query.where_eq("name", conditions["value"].clone());
    });
```

For `{ users(where: { column: NAME, value: "Ada" }) { id } }`, this handler adds `name = "Ada"`.
This simple example fixes the column, ignores the operator, and intentionally passes JSON null to `where_eq`
when `value` is omitted or explicitly null. Custom handlers own payload validation and condition semantics.

The synchronous callback has signature `Fn(&mut QuerySpec, &serde_json::Value)`; its unit return cannot report
GraphQL errors. For each handled argument, it runs once per query construction, not once per request, with
prepared non-null input (including column enum values mapped to column names). It mutates the current
`QuerySpec` at the conditions step instead of applying the built-in tree. Existing constraints remain;
global scopes and later query processing still apply.

Without `handler`, built-in handling is unchanged. Omitted input without a default and explicit `null` skip
handling. A non-null default can invoke the handler when input is omitted; explicit `null` overrides an argument
default, while variable defaults follow GraphQL coercion. An unknown handler fails schema construction with
`SchemaError::Definition`; an explicit handler must be a non-empty string.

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
- Errors on non-null fields have no `path` (an async-graphql limitation); nullable fields resolve to `null` with a
  path, as in Lighthouse.

## Coverage

Lighthouse's directive reference lists 98 directives (93 plus the five `@can*` variants). `@namespace` does not
apply to Rust. Of the other 97, 92 are implemented (95%). Not implemented: `@async`, `@bind`, `@broadcast`,
`@feature` and `@subscription`; a schema that uses one fails to build with a message naming it.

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
| Subscriptions and broadcasting | not done: needs a WebSocket subscription transport |
| Apollo federation | not done |
| Query cache, validation cache, persisted queries | not done |
| `@defer`, tracing | not done |
| Lifecycle events (`StartRequest`, `ManipulateAST`, ...) | not done |
| Native executable directives/global field middleware/explicit metadata | supported; see contract above |
| PHP directive classes, code generators, IDE helper | not implemented |
| Schema cache | not applicable: the schema is built once per process |

Counting directives and the features above together, about 91% of Lighthouse's applicable surface is covered (106 of 117 items).

These inherited inventory counts are not a fresh measurement of this extension API or PHP-suite parity.
Selected PHP-to-Rust adaptations are listed in `tests/PORTS.md`.

## Continuous integration

[CI](.github/workflows/ci.yml) runs on pull requests, pushes to `main` and manual dispatches.
Four Ubuntu jobs check, lint and test the core (`--no-default-features`) and default features on Rust
1.99.0 (MSRV) and stable. Stable also checks formatting and runs normal package verification. Two
additional stable jobs compile the PostgreSQL and MySQL adapters; they do not run those databases.

The repository tracks Cargo-generated `Cargo.lock` for reproducible contributor and CI builds.
Update it with dependency changes and review the resulting graph; it does not pin downstream users.
To repeat CI locally, select Rust 1.99.0 or stable and run from the repository root:

```sh
cargo fmt --all --check
cargo check --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets -- -D warnings -D clippy::let_underscore_must_use -D clippy::unused_result_ok
cargo test --locked --workspace --no-fail-fast
```

Repeat check, Clippy and tests with `--no-default-features`. Clippy denies all warnings and explicitly
enables the two opt-in error-discard checks. Tests use the default parallel harness. On stable, also run:

```sh
cargo check --locked --no-default-features --features laravel,postgres --lib
cargo check --locked --no-default-features --features laravel,mysql --lib
cargo package --locked
```

Packaging includes Cargo's pristine-source build verification; it does not publish the crate. CI uses
read-only repository contents access, no persisted checkout credentials, and each hosted job's default
target directory. GitHub owns hosted-runner disposal.

## OzSuite packages

OzSuite is a family of open-source packages for Laravel Rust, maintained by Özkan Özcan. The full, up-to-date list lives at [ozkanozcan/laravel-rust-packages](https://github.com/ozkanozcan/laravel-rust-packages).

## Support and custom work

This package is built and maintained by [Özkan Özcan](https://ozkanozcan.com). See it running in the
[live demo](https://rustdemo.ozkanozcan.com).

Need a fix sooner, a custom feature, a port of another Laravel package, or a project moved to Laravel Rust?
[Hire me](https://ozkanozcan.com/laravel-rust/?utm_source=github&utm_medium=readme&utm_campaign=laravel-lighthouse-rust): I reply within one working day.

## License

MIT. See [LICENSE](LICENSE) and, for the original Lighthouse license, [NOTICE](NOTICE).
