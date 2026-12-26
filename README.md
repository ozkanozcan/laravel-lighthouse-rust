# laravel-lighthouse

> Part of **OzSuite**, open-source packages for Laravel Rust by Özkan Özcan. A community package, not an official Laravel package. See [all OzSuite packages](https://github.com/ozkanozcan/laravel-rust-packages).

An SDL-first GraphQL server for [Laravel Rust](https://laravel.com/rust): write `graphql/schema.graphql`, add
directives such as `@paginate`, `@create` or `@belongsTo`, and the crate serves it at `/graphql` against your
database.

This is the Laravel Rust counterpart of [nuwave/lighthouse](https://github.com/nuwave/lighthouse) (created by
Christopher Moore and Benedikt Franke, MIT licensed). It keeps Lighthouse's directive names, arguments, generated
types, config keys and error format, so a Lighthouse schema usually works unchanged. Execution runs on
[async-graphql](https://github.com/async-graphql/async-graphql) (MIT OR Apache-2.0) with its dynamic schema.

> **Beta notice.** Laravel Rust (`laravel-rust` 0.4.x and 0.5.x) is in beta and its API may change before 1.0. All framework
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

`Lighthouse::before_transform` receives the merged `schema::Document` after parsing and before directive
registration, admission and built-in transforms. Use it to generate input types, replace placeholders or
translate application annotations while fields still have their original return types (before `@paginate`).
Hooks run synchronously once per build in registration order. A hook error stops the build. Reserved
resolver markers are checked on the original source and the resulting document follows the normal build path.

A hook is trusted code. It can remove or rewrite any directive, including `@guard`, `@can`, `@rules` and
`@validator`, and a directive it removes is never planned or enforced. The same holds for `manipulate_ast`.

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
the parsed query document, the selected operation name and variable defaults.

Start/extension/result errors stop later non-final callbacks. All constructed end callbacks are attempted once;
errors append after existing primary errors, followed by end errors in order. Successful contributions and prior
mutations remain. Internal errors follow the existing debug/privacy policy without fabricated query locations.
Panics propagate. Cancellation/drop does **not** await end callbacks or spawn a background finalizer. Completed
resolver/callback effects are not rolled back; callers own deadlines, idempotency and recovery.

See [`lifecycle` rustdoc](https://docs.rs/laravel-lighthouse/latest/laravel_lighthouse/lifecycle/) for event types
and [`tests/PORTS.md`](tests/PORTS.md) for test provenance. Executable custom directives use the separate
[registration API](#executable-directives-and-field-middleware). Hooks add no [scalar codecs](#scalar-codecs),
automatic document cache or subscription support. Existing field-result `@cache`,
authorization and native mutation transaction ownership remain unchanged; Subscription roots are still rejected.

## Scalar codecs

A scalar codec converts a custom scalar between its GraphQL form and the value your code works with. `parse` runs on
input, `serialize` runs on output. Use [`Lighthouse::scalar`](https://docs.rs/laravel-lighthouse/latest/laravel_lighthouse/struct.Lighthouse.html#method.scalar)
when you only need to accept or reject input.

This codec takes and returns amounts such as `"12.50"`, while resolvers and the database see the integer `1250`:

```rust
use laravel_lighthouse::schema::Value;
use laravel_lighthouse::{Error, Lighthouse, ScalarCodec};
use serde_json::json;

fn parse_money(value: &Value) -> Option<u64> {
    let Value::String(text) = value else { return None };
    let (units, cents) = text.split_once('.')?;
    (cents.len() == 2).then(|| format!("{units}{cents}").parse().ok())?
}

let money = ScalarCodec::new(
    |value| {
        parse_money(value)
            .map(|cents| json!(cents))
            .ok_or_else(|| Error::client("Expected an amount like 12.50."))
    },
    |stored| {
        let cents = stored.as_u64().ok_or_else(|| Error::internal("The amount is not an integer."))?;
        Ok(Value::String(format!("{}.{:02}", cents / 100, cents % 100)))
    },
);

let lighthouse = Lighthouse::new()
    .schema_sdl("scalar Money type Product { id: ID! price: Money! } type Query { products: [Product!]! @all }")
    .scalar_codec("Money", money);
```

The name is the scalar's name, or the class in `@scalar(class: "...")` with or without its namespace. To share one
codec between scalars, add `.scalar_alias("Price", "Money")` for each of them. A codec replaces the `scalar` check and
the built-in date format of its scalar. `Int`, `Float`, `String`, `Boolean` and `ID` cannot have a codec.

**Input.** `parse` runs once for each value of the scalar in a field's arguments, also inside lists and input objects.
It runs after `@guard` and `@throttle` and before validation, `@can*` and the resolver. Enum values and strings
arrive as different `Value` variants. `@trim`, `@convertEmptyStringsToNull` and the matching settings run after
`parse`, so they still change a string that `parse` returns.

**Defaults.** A codec does not change which defaults apply. A default that applies without a codec is parsed like a
value the client sent. A default that does not apply, such as an omitted input field in an `@update`, stays absent.

**Output.** `serialize` runs for each value of the scalar in the response, whether it comes from a resolver or a
database column.

**Null.** Neither function is called for `null`.

**Errors.** When `parse` fails, the field's resolver does not run and the field returns the error. When `serialize`
fails, that value becomes `null` and the error has its path, including the list index. If the value is non-null, the
nearest nullable parent becomes `null`. Clients see the message of `Error::client` and the messages of
`Error::validation`. They see `Error::internal` as "Internal server error" unless `LIGHTHOUSE_DEBUG` is on.

Both functions are synchronous and can run for several requests at once, so they must not block. See
[`ScalarCodec`](https://docs.rs/laravel-lighthouse/latest/laravel_lighthouse/struct.ScalarCodec.html) for the full
contract.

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

The schema rejects `@canResolved` and `@can(resolved: true)` on root mutation fields, including custom resolvers.
These checks run after the resolver, when a write may already be committed. Use `@canFind` for a known ID as in
`updatePost` above, `@canQuery` for a filtered selection or `@canModel` for a check without a model instance.

Models follow Eloquent's conventions: the type `BlogPost` lives in `blog_posts` with the key `id`; `@belongsTo` on
`author` reads `author_id`; `@hasMany` on `User.posts` matches `posts.user_id`; `@belongsToMany` on `User.roles` uses
the pivot `role_user`. Register a model with `.model::<M>()` to use its table and key, or name a table with
`@model(table: "...")`. Relation directives also take `foreignKey`, `ownerKey`, `localKey`, `table`,
`foreignPivotKey` and `relatedPivotKey` for other layouts.

When a relation field has a filter, a scope or a fixed `@orderBy`, it can run a separate query even after
`@lazyLoad`. Other fields still see the original preloaded rows. If a custom resolver supplies the parent,
include the relation's parent key (for example, `User.id` for `User.posts`) so Lighthouse can run that query.

### Filter by null values

Define a fixed filter on a built-in model query with `@whereNull` or `@whereNotNull`.
Clients can then request `drafts` without passing a filter.

```graphql
type Query {
    drafts: [Post!]! @all @whereNull(key: "published_at", value: true)
    publishedPosts: [Post!]! @all @whereNotNull(key: "published_at", value: true)
}

type Post {
    id: ID!
    published_at: String
}
```

On fields, `value` must be a Boolean. With `true`, `@whereNull` checks `IS NULL` and `@whereNotNull` checks
`IS NOT NULL`. Use `false` to reverse the check. The column `key` defaults to the field name.
On `@morphTo`, the column must exist on every target table.

On arguments and input fields, omit the directive's `value`. The client supplies the Boolean.
An omitted nullable input without a default or an explicit `null` adds no filter.

### Custom pagination resolvers

`@paginate(resolver: "Page")` calls a registered `Lighthouse::resolver` returning ready JSON:
`data`/`paginatorInfo` for `PAGINATOR` or `SIMPLE`, `edges`/`pageInfo` for `CONNECTION`.
For positive sizes, the callback owns scoped reads, paging and consistent data/metadata; Lighthouse does not
enhance a query or repage the result. An empty SIMPLE page:

```rust
use laravel_lighthouse::Lighthouse;
use serde_json::{Value, json};

let lighthouse = Lighthouse::new()
    .schema_sdl(r#"
        type Query { users: [User!]! @paginate(type: SIMPLE, resolver: "Empty", defaultCount: 1) }
        type User { id: ID! }
    "#)
    .resolver("Empty", |info| async move {
        Ok(json!({"data": [], "paginatorInfo": {
            "count": 0, "currentPage": info.args.get("page").and_then(Value::as_i64).unwrap_or(1).max(1),
            "firstItem": null, "lastItem": null, "perPage": info.args["first"], "hasMorePages": false
        }}))
    });
```

Unknown resolvers, `model`/`builder`, another resolver directive, scopes and query constraints such as `@eq`,
`@whereConditions`, `@where`, `@orderBy`, `@builder` or `@whereAuth` are rejected at schema build.
Native defaults and limits apply before invocation. With `first: 0`, the callback runs before empty-envelope
normalization; PAGINATOR/CONNECTION require a readable nonnegative `paginatorInfo.total`/`pageInfo.total`
even when unselected, while SIMPLE needs no total.

### Output attribute paths

A dotted `@rename` attribute is a path into nested objects, as in PHP Lighthouse:
`basis: String @rename(attribute: "response_metadata.payment_basis")` reads `payment_basis` inside
`response_metadata`. The field is null when a key on the path is missing or is not an object. Array indexes
and `*` are not supported. A key that has a dot in its own name is no longer matched; read it with `@method`:

```rust
use laravel_lighthouse::Lighthouse;

let lighthouse = Lighthouse::new().method("Payload", "literalBasis", |row, _| {
    Ok(row.get("response_metadata.payment_basis").cloned().unwrap_or(serde_json::Value::Null))
});
```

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

### Model hooks for mutations

By default, `.model::<Note>()` registers table metadata and mutations use the query builder.
To run Laravel's model hooks and dispatch model events, opt in per table. Supply a typed input
for the values your schema allows clients to write.

```rust
use laravel::model::Fill;
use serde::Deserialize;

#[derive(Deserialize, Fill)]
#[serde(deny_unknown_fields)]
#[fills(Note)]
struct NoteInput {
    title: String,
}

let provider = LighthouseServiceProvider::new(lighthouse)
    .model_with_hooks::<Note, NoteInput>();
```

With a `#[model(hooks)]` model, `@create` runs `creating`, `@update` runs `updating`, and `@upsert`
uses the corresponding path. `@delete` runs `deleting` for each selected row. Laravel dispatches
`Created`, `Updated` and `Deleted` with its usual transaction semantics. Keep transactional mutations
enabled so a failing hook rolls back the field, including earlier writes in a batch.

All types sharing a table use the same registration. The input receives the prepared column
values after argument directives, excluding the lookup key on updates. Account for omitted
fields in partial updates. Deserialization errors fail the mutation. Use this with default-connection
models without soft deletes. Pivot inserts and bulk relationship updates still use the query builder.
See [the SQLite example](tests/model_hooks.rs) for hook and event registration.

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

## Server-projected injection values

Attach trusted `InjectionValues` once to a fresh `Context` per request, even for the same user;
`@inject(context: "client.id", name: "scope_id")` overwrites caller input and missing paths inject null
(`user`/`request` are reserved). For HTTP, trusted middleware/authentication inserts the same type into
`Request::extensions_mut()`; capture occurs after authentication, clones/batches share frozen values,
and client JSON extensions are ignored.

```rust
use laravel_lighthouse::{Context, InjectionValues, Result};
use serde_json::json;

fn project(context: Context) -> Result<Context> {
    let values = InjectionValues::try_new(
        json!({ "client": { "id": "server-a" } }).as_object().unwrap().clone(),
    )?;
    context.with_injection_values(values)
}
```

When a context has injection values, every `@cache` key of that request includes a SHA-256 fingerprint of
them in place of the raw values. A value injected into a cached field's own arguments still appears raw in the
key. After upgrading, requests with injection values miss their old cache entries once.

`@rules` and `@validator` run before injection. They validate the value the client sent, not the injected one.

## Executable directives and field middleware

Register a directive with its SDL definition and a callback. A `directive @name` declaration in the schema alone
does not make an annotation executable. The APIs work in the framework-independent core and through
`LighthouseServiceProvider::new(lighthouse)`.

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

There are four kinds of registration:

- `DirectiveExtension::resolver` resolves the field. Only `@field` can replace a built-in directive, with
  `.override_builtin()`.
- `DirectiveExtension::middleware` wraps field resolution. `Lighthouse::field_middleware` wraps every field.
- `DirectiveExtension::argument_builder` applies a fallible async callback to a native model read query.
- `DirectiveExtension::metadata` accepts a purely declarative annotation, for example for a tool that reads
  `GraphQL::document()`. Client SDL does not include server annotations.

Resolver and middleware callbacks work on object `FIELD_DEFINITION` locations. On interface fields they fail
schema construction instead of doing nothing; metadata is allowed there. Callbacks receive the annotation as an
`Arc<Directive>` with declared defaults filled in, built once per field.

### Argument builders

Register a directive on `ARGUMENT_DEFINITION` to filter or order native model reads, including relations,
pagination and aggregates. The builder receives the prepared value before renaming or spreading, the final
resolver arguments, field coordinates, directive defaults and the current request context. Omitted arguments
without a default skip the callback. Explicit null is a value. Interface fields, writes and custom resolvers
are rejected at build time.

```rust
use laravel_lighthouse::{DirectiveExtension, Lighthouse, query::Condition};

let lighthouse = Lighthouse::new().directive(DirectiveExtension::argument_builder(
    "directive @byName on ARGUMENT_DEFINITION",
    |info, query| Box::pin(async move {
        query.filter(Condition::eq("name", info.value.clone()));
        Ok(())
    }),
));
```

Callbacks run in schema argument and directive order each time Lighthouse constructs a query. On a
relation field this means once per parent row, even when the data source batches relation loads.
A separate `@can(query: true)` check can also invoke the callback. Avoid per-row I/O and side effects.
Returning an error stops the query before it reaches the data source.

Argument builders are trusted code. They receive `&mut QuerySpec` and can remove filters already applied
by `@eq`, `@whereKey` or `@whereAuth`. Preserve existing conditions when adding filters to avoid exposing
rows that earlier directives excluded.

### Middleware order

Native guards, throttling, input validation and transforms and pre-resolution `@can` checks run first. Then
global middleware runs in registration order, followed by directive middleware in SDL order. Results come back
in reverse. `next` holds the rest of the work: built-in resolution, the `@cache` lookup, mutation transactions,
`@can(resolved: true)`, result transforms and events. A middleware calls `next.run(info)` once, or returns
without calling it to short-circuit the field.

During query construction, argument builders run after `@builder` methods and before `@whereConditions`,
global scopes and the soft-delete scope.

`info.args` holds the processed arguments and must not change: passing changed arguments to `next` returns the
error `Field middleware cannot change processed arguments.` `info.parent_type()` and `info.field_name()` are
read-only, and resolution always continues with the planned field. A middleware may pass a different `root` or
`context`. Callbacks are trusted application code; they are not a sandbox. Fields with no middleware skip this
machinery entirely.

An error or cancellation later in the chain does not roll back work already done, such as a committed mutation
transaction or a callback's external call. Retries and idempotency are up to the application.

### Schema validation

Registering at least one `DirectiveExtension` turns on stricter checks for the whole schema. A build then fails on:

- unknown annotations, wrong locations and executable annotations without a registration;
- duplicate directive declarations, duplicate arguments and invalid argument defaults;
- annotations on the `schema` definition, such as `schema @link(...)`;
- a second registration with the same name, even with identical SDL;
- a registration whose definition differs from the schema's own `directive @name` declaration in description,
  arguments or locations. The order of locations does not matter.

Without registrations, schemas build as they did in 0.3, and global middleware alone does not change that.
The checks run on the final schema, after `manipulate_ast` hooks. Hooks may repair annotations but cannot remove
a registered definition. `DirectiveDefinition` is `#[non_exhaustive]`: hooks can read and edit it but not build one.

Repeated annotations keep their SDL order, but the `repeatable` keyword is not enforced, because
`async-graphql-parser` reports every directive as repeatable
([async-graphql#1858](https://github.com/async-graphql/async-graphql/issues/1858)).

[tests/PORTS.md](tests/PORTS.md) lists the PHP Lighthouse tests these features were checked against.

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
| `mysql` | no | MySQL and MariaDB backend |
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

Each `@whereKey` argument or input field limits the model's primary key. For example, `[1, 2]` and `[2, 3]`
together select only `2`. An empty list or explicit `null` selects nothing. On reads, omitting an optional
key leaves the other filters in effect.

On `@delete`, `@forceDelete` and `@restore` fields that declare `@whereKey`, supply at least one key
filter or give it a default. Without one, the operation returns an error even if the field has other filters.
Use `ids: [ID!]! @whereKey` to require the argument in the schema.

Deletes and restores also support a plain ID argument or a filtered selection without `@whereKey`.
An order, a limit or an empty condition group alone cannot identify the rows to change. If a limit
is supplied, it caps the write itself. Row-level authorization and the write use the same selection.
Only arguments that the client sends, or that `@inject` sets, select rows. Defaults of filters and limits
narrow that selection.

A soft-deleting table is one with a `deleted_at` column (or a registered model with a `deleted_at` field). Morph
type columns hold each model's morph value: `Model::META.morph` for registered models (`post`), the snake case model
name otherwise, or what `Lighthouse::morph_map` sets. The morph name defaults to the singular field name plus `able`
(`comments` to `commentable`); pass `morphName` when it differs, as with `taggable`. Nested operations follow
Lighthouse: `connect`, `create`, `update`, `upsert`, `disconnect` and `delete` on `belongsTo`; `create`, `update`,
`upsert`, `delete`, `connect` and `disconnect` on `hasOne`, `hasMany` and the morph relations; and `connect`, `sync`,
`syncWithoutDetaching`, `disconnect`, `create`, `update`, `upsert` and `delete` on the many-to-many relations.

`@upsert` and `@upsertMany` match by primary key by default. To match by other columns, use a non-empty
list of distinct columns such as `@upsert(identifyingColumns: ["code", "issue"])`. After argument renaming,
each input row must supply a non-null value for every configured column. On a nested `@hasOne`, `@hasMany`,
`@morphOne` or `@morphMany` relation the columns that link the row to its parent count as supplied.
If a relation would change a supplied identifying value, the mutation returns an error.
If those columns match no row, the Laravel integration tries the supplied primary key before inserting.

A nested upsert below `@hasOne`, `@hasMany`, `@morphOne` or `@morphMany` only matches the parent's own rows.
In the example below, a user can update the body of one of their posts by its title without its ID. A post
with the same title that belongs to another user is not changed; the user gets a new post instead. An `id`
that belongs to another user's post returns an error.

```graphql
type Mutation { editUser(input: UserInput! @spread): User! @update }
input UserInput {
    id: ID!
    posts: [PostInput!]! @upsert(identifyingColumns: ["title"])
}
input PostInput { title: String!, body: String! }
```

### Paginated relations

`@hasMany`, `@belongsToMany`, `@hasManyThrough`, `@morphMany`, `@morphToMany` and `@morphedByMany` accept
`type: PAGINATOR`, `SIMPLE` or `CONNECTION` with optional `defaultCount` and `maxCount`.
For example, `comments: [Comment!]! @morphMany(type: PAGINATOR)` returns a `CommentPaginator`, `SIMPLE` a
`CommentSimplePaginator` and `CONNECTION` a `CommentConnection`. Omitting `type` keeps the plain list.
Unknown pagination types fail at schema build time.

All six directives can batch up to 1,000 parent keys with the same filters, ordering and page on
SQLite, MySQL 8.4 and MariaDB 11.4. Other server versions keep the per-parent queries.
Each parent gets its own slice. A page past the end still reports the parent's total. `SIMPLE` uses
one extra row to detect the next page. Small groups and requests inside a Laravel transaction keep
the per-parent queries. Transactional reads stay in the calling task.
Set `LIGHTHOUSE_BATCHLOAD_RELATIONS=false` to load each parent separately.

#### MySQL and MariaDB

Use the `mysql` feature and the matching connection URL (`mysql://` or `mariadb://`). Order the
relation explicitly by the related table's single integer primary key, ascending or descending.
This example uses `posts.id` as the primary key and an integer `posts.user_id`.

```graphql
type User {
    id: ID!
    posts: [Post!]! @hasMany(type: PAGINATOR) @orderBy(column: "id", direction: DESC)
}
```

For `@hasMany` and `@morphMany`, an index starting with the foreign key lets the adapter combine
limited per-parent lookups with `UNION ALL`. It can split a large group across up to four pooled
connections. `SIMPLE` skips the counts. Without that index, the adapter ranks the matching keys
with a window function before fetching the visible models.

For pivot and through relations, the adapter ranks matching links. Repeated links count separately.
If their order affects a page, the original queries recover that parent's pivot attributes.
For an indexed through key, a bounded probe keeps the original queries when the group averages
more than 100 matches per parent. In that case ranking all matches can cost more than the saved reads.

Each group needs a metadata read. Batching requires base tables and integer lookup and join columns.
Scopes, soft deletes and simple scalar comparisons, `IN` and null checks apply before paging.
Unordered requests, other sort orders, JSON filters, text keys, separate read/write endpoints and
unsupported layouts keep the original queries. A zero page size also keeps the original behavior.

#### SQLite

For `@hasMany` and `@morphMany`, index the foreign key followed by the sort columns. The adapter
checks the current table and indexes once per batch. Indexed lookups can use up to eight page queries,
limited by the connection pool. Without a foreign-key index, the adapter can group matching row IDs in
SQLite for a paginator or connection. `SIMPLE` keeps the limited per-parent queries unless an index
supports the ordered lookup. With `first: 0`, a paginator or connection only counts matches. `SIMPLE`
returns an empty page without reading matches.

For predictable pages, end the sort order with a unique column such as `id`. If a tie affects a visible
row, SQLite can return different rows for an individual parent. The same can happen without an explicit
order when a table has an index. For these two direct relations, the adapter repeats the affected
parent's row query and keeps the total from the batch. A tie confined to the extra row fetched by
`SIMPLE` needs no extra query. If a foreign-key index cannot serve the requested order and the order
omits the primary key, the adapter keeps the original queries to avoid sorting twice.

For `@belongsToMany`, `@hasManyThrough`, `@morphToMany` and `@morphedByMany`, SQLite filters both
tables before paging the matching links. Two links to the same record count twice and keep their
own `pivot` attributes. A tie affecting a visible row or a join key that SQLite matches differently
from the loader triggers the original queries only for that parent. If the table layout itself is
unsuitable, the whole group uses the original queries. `SIMPLE` keeps the original queries when an
index on the join key can serve them.

For an unfiltered `@hasManyThrough` paginator or connection, SQLite can count matches and pick page
IDs in one batch without ranking every match. For example, for countries with posts through users,
index `posts(user_id)` and order by `posts.id` alone. This requires integer keys, with `users.id` and
`posts.id` declared as `INTEGER PRIMARY KEY`, and neither table using soft deletes. Other pivot and
through batches rank all matching links before paging, which can be slower than the original
queries for parents with thousands of matches.

Views, tables without an accessible rowid and tables with virtual generated columns also use the
original queries. Fewer queries do not always mean lower latency.

#### Custom data sources

Custom data sources can implement `DataSource::select_partitioned` for direct relations and
`DataSource::select_partitioned_via` for pivot or through relations independently. Both default to
`Ok(None)`, which keeps the per-parent queries. For a partially supported pivot batch, return the
resolved pages in `PartitionBatch::pages` and the keys to load separately in `PartitionBatch::retry`.
Keys omitted from both lists have no matches.
Outside a Tokio runtime, provide a spawner with `Context::with_spawner` to enable batching.

## Custom where conditions

A single value passed where an argument or input field declares a list is treated as a one-item list at every
nesting level, so `posts(ids: 2)` equals `posts(ids: [2])`. Arguments with a custom `handler:` keep the shape the
client sent.

Without `relation:`, `@whereHasConditions` infers `company` from an argument named `hasCompany`.
It takes the text after the first case-sensitive `has` anywhere in the argument name, then lowercases
its first character; without `has`, it lowercases the argument's first character. Explicit `relation:`
overrides inference. Schemas relying on the previous literal argument name must set `relation:` explicitly
(for example, `relation: "hasCompany"` to retain that literal relation).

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

### Custom where operators

`Lighthouse::where_operator` adds an operator to `SQLOperator`. The callback gets the column and the value and returns
the condition to apply, or an error. The value is `None` when the client left it out and `Some(Value::Null)` for an
explicit null. With the registration below, `{ column: ID, operator: DOUBLE_EQ, value: 2 }` compares `id` to `4`.

The operator also works inside `AND`, `OR`, `HAS` conditions and `@whereHasConditions`. It cannot be the operator of a
`HAS` count, and a `handler` on `@whereConditions` still replaces the whole tree. A name that is not a valid enum
name, is registered twice or matches a built-in operator fails schema construction.

```rust
use laravel_lighthouse::{Error, Lighthouse};
use laravel_lighthouse::query::Condition;
use serde_json::Value;

let lighthouse = Lighthouse::new()
    .schema_sdl(r#"
        type User { id: ID! }
        type Query {
            users(where: _ @whereConditions(columns: ["id"])): [User!]! @all
        }
    "#)
    .where_operator("DOUBLE_EQ", |column, value| {
        let value = value
            .and_then(Value::as_i64)
            .and_then(|value| value.checked_mul(2))
            .ok_or_else(|| Error::client("DOUBLE_EQ requires a doubling-safe integer."))?;
        Ok(Condition::eq(column, value))
    });
```

### Enhancing a caller-owned query

With the `laravel` feature, `ResolveInfo::enhance_builder` supports root `Query` `@field` resolvers with
flat `@eq`, grouped `@whereConditions` with built-in or registered non-relation leaf operators, and plain
argument `@orderBy` (also through `@spread`), explicit registered scopes, global scopes and default soft-delete exclusion.
Register `M` with `LighthouseServiceProvider::model::<M>()` and pass a canonical `M::query()` without aliases,
replacement/derived or relation sources, unions or prior enhancement; caller joins, filters, ordering and pagination
remain, with appended comparisons qualified to the canonical table, but arbitrary source changes and prior enhancement
cannot be detected.
Explicit scopes receive finalized arguments as a JSON object and may append only flat comparisons.
Registered leaf operators dispatch for each helper call, receiving the optional input value unchanged, including
opaque JSON data. Their scalar comparisons or nested `All`/`Any` output must use known model columns and supported
non-relation operations. Callback errors propagate before scopes or reads; earlier callback effects are not rolled
back, and registration does not establish authorization. Custom whole-tree handlers, HAS/relation or JSON-specific
conditions, field constraints, search/paging directives and non-additive scope operations remain unsupported
and return an internal error rather than executing a query.

```rust
use laravel::{db::Builder, model::Model};
use laravel_lighthouse::{ResolveInfo, Result};

fn filtered<M: Model>(info: &ResolveInfo, query: Builder<M>) -> Result<Builder<M>> {
    info.enhance_builder(query, &[])
}
```

Groups support AND/OR with scalar comparisons, IN/NOT_IN, two-bound BETWEEN/NOT_BETWEEN and null checks;
an omitted or null operator defaults to EQ, while a missing comparison value differs from explicit null.
Empty groups contribute no predicate; mixed nodes combine their own comparison and groups with AND, unlike
the inherited PHP boolean inside OR. Client order terms append after caller orders without deduplication.
LIKE/NOT_LIKE retain native Rust case-insensitive matching, not PostgreSQL PHP LIKE semantics; null/pattern
and driver/type behavior are not full PHP parity. A helper-only guard checks only supplied built-in
`@whereConditions` payloads: 16 condition-object levels and value depth 32 from the grouped root
(equivalently 33 including its containing argument-map wrapper). Excess grouped depth makes the helper call
return a client error before helper scopes or reads; the field's arguments stay unchanged for `@can`, `@cache`
and the resolver. Unrelated opaque scope arguments and existing flat `@eq` values are not walked
or restricted by this guard. Flat width, callback output, total work and earlier engine processing are not bounded.

If an `@orderBy` list entry has a blank column, or input trimming turned its column into null, the helper
returns an error before any scope or database read runs.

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
`base64("Type:id")` IDs. Keys such as `007` keep their exact spelling. The Laravel adapter recognizes
`String` keys on registered models and character or text keys on tables it inspects.

Uploads follow the GraphQL multipart request specification: declare
`scalar Upload @scalar(class: "...\\Upload")` and store files with `@upload(disk: "local", path: "avatars")`.

## Differences from Lighthouse

- Resolvers, scopes, builders, gates, scalars, validators, type resolvers, events and searches are Rust functions
  registered by name, not PHP classes.
- Records are JSON rows from the query builder (see [model hooks](#model-hooks-for-mutations) for opt-in writes); relations follow Eloquent's key conventions (or directive arguments)
  instead of model relation methods. `@count(relation:)`, `@aggregate(relation:)`, `@with`, `@withCount`,
  `@lazyLoad`, `@whereAuth`, `HAS` conditions and nested mutations name a relation field of the type.
- `@with` and `@withCount` reject malformed `scopes` at schema build. Omission, `null` and `[]` add no scopes;
  a single quoted string and lists of string/enum names remain accepted. A bare enum such as `scopes: visible`
  is rejected instead of silently ignored; use `scopes: "visible"` or `scopes: [visible]`. Non-string list elements
  are errors. This native admission behavior is not PHP error-timing parity.
- `@create`, `@update`, `@upsert`, `@delete` and the nested mutations write through the query builder by default, so
  they do not run the hooks of a registered model (`creating`, `deleting` and the others). `.model::<M>()` takes only
  the table, key and timestamp columns from the model. `.model_with_hooks::<M, I>()` sends the writes of that table
  through the model, see [model hooks](#model-hooks-for-mutations). Without it, a mutation that needs the hooks calls
  the model in a `@field` resolver, as in `createNote(title: String!): Note! @field(resolver: "CreateNote")` with
  `.resolver("CreateNote", |info| async move { ... Note::create().title(title).await ... })`.
- `@hasOneThrough` and `@hasManyThrough` need the `through` model; irregular morph names need `morphName`.
- On `@delete`, `@restore` and `@forceDelete` without `@whereKey`, a default never selects rows. Lighthouse deletes
  the rows that match a default filter when the client sends no arguments, and ignores a plain ID next to such a filter.
- `@find` needs at least one argument with a query directive (`@eq`, `@whereKey`, ...).
- Plain relations are batched by default. The framework can batch [paginated relations](#paginated-relations)
  on SQLite, MySQL 8.4 and MariaDB 11.4 and loads unsupported queries separately for each parent.
- A negative page size on a paginated relation is reported for every parent, at that parent's path. Lighthouse
  reports it once, at the first parent.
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
additional stable jobs compile the PostgreSQL and MySQL adapters. Two service jobs compare paginated
relations with batching on and off against MySQL 8.4 and MariaDB 11.4 and check the number of reads.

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

To run the optional database tests, start with a fresh disposable database named `lighthouse_test`.
The tests create and alter fixture tables. Set `LIGHTHOUSE_MYSQL_TEST_URL` to the test connection,
using `mysql://` for MySQL or `mariadb://` for MariaDB. Run once per server.

```sh
cargo test --locked --no-default-features --features mysql --test mysql_pagination -- --ignored --test-threads=1
```

## OzSuite packages

OzSuite is a family of open-source packages for Laravel Rust, maintained by Özkan Özcan. The full, up-to-date list lives at [ozkanozcan/laravel-rust-packages](https://github.com/ozkanozcan/laravel-rust-packages).

## Support and custom work

This package is built and maintained by [Özkan Özcan](https://ozkanozcan.com). See it running in the
[live demo](https://rustdemo.ozkanozcan.com).

Need a fix sooner, a custom feature, a port of another Laravel package, or a project moved to Laravel Rust?
[Hire me](https://ozkanozcan.com/laravel-rust/?utm_source=github&utm_medium=readme&utm_campaign=laravel-lighthouse-rust): I reply within one working day.

## License

MIT. See [LICENSE](LICENSE) and, for the original Lighthouse license, [NOTICE](NOTICE).
