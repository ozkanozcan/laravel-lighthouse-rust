# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project follows
[Semantic Versioning](https://semver.org/) (0.x releases may change the API between minor versions).

## [Unreleased]

**Unreleased draft on the declared immutable remote graph.** Current-revision CI results must be inspected before readiness; upstream review and registry release remain separate gates. The temporary
[async-graphql fork](https://github.com/AKurmaleev/async-graphql/tree/092793e3e3cb3d77054d1ade339e1598c8e31358)
is pinned to `092793e3e3cb3d77054d1ade339e1598c8e31358`, version `=7.2.1`; engine/parser/value/derive share
that Git revision. Separate prerequisite commits check formatting/batch results and align released SQLx example
drivers and handle disconnected WebSocket close/forwarding outcomes without retry, while retaining safe equivalent-schema
rebuild reuse and all accepted native contracts. Cargo's reviewed
recovery lock refresh changes four Git identities and eight Windows-only edges versus preceding package
`b83c48080b34c9f472a86cad3053cf8946a09d68`, within reviewed dependency ranges;
crate versions/checksums are unchanged. Linux CI is not Windows runtime qualification. Earlier pin
`d1936e160954249d4e25793bace2508671534a5c` remains historical acceptance evidence. Final acceptance used the declared graph without source overrides, not an uncommitted local
engine patch. Required APIs are not released on crates.io; registry publication remains blocked until released
engine APIs or an approved publication solution exists.

Supporting upstream [draft PR #1854](https://github.com/async-graphql/async-graphql/pull/1854) is an **8.x**
master adaptation at observed head `50aedfd8fc7c64f4968dad79b08c10bb7e169c83`, not this package's dependency.
Its recorded CI is `action_required` with zero jobs/check runs, not green. No package version bump, upstream merge
or release is implied. See [README](README.md) and [test provenance](tests/PORTS.md).

### Added

- Five native lifecycle contracts: schema `ManipulateAST`, operation `StartExecution`, `BuildExtensionsResponse`,
  `ManipulateResult`, `EndExecution`; fresh per-operation callback state, explicit ordinary-error finalization and
  cancellation limits.
- Executable field directives/global middleware with consuming continuations, retained definitions/defaults,
  repeatability, explicit metadata-only registration and opt-in `@field` resolver replacement.
- Directional `ScalarCodec` parsing/serialization and explicit scalar aliases, preserving legacy predicate-only
  bindings. Conversion remains per affected field argument, not operation-wide transactional coercion.
- Automatic parsed-query cache (enabled by default) and opt-in structural-validation reuse, independent controls,
  named typed stores, bounded memory/TTL/admission and actual-work counters. Opaque entries are process-local and
  reused across equivalent builds through the same injected store/namespace, with engine-owned typed registry,
  rule/extension and configuration authority. Mutable predicates/coercion/limits/auth remain live; outages execute cold.
- Lighthouse-style HTTP Subscription registration/receipts and `@subscription`/`@broadcast`, native registration,
  channel authorization/filter/resolve callbacks, explicit context restoration, bounded storage and sync/queued
  publication. Native retaining-cache, legacy/native signed authorization, Echo event and explicit native queue
  adapters. A finite isolated real native Reverb/Pusher WebSocket test now covers signed join, queued worker
  delivery, exact payload, unsubscribe and denial; not browser Echo SDK or distributed durability certification.
- Literal nullable ErrorTest fixture plus DateTest's concrete valid/canonical strings and all four invalid-value
  provider entries through literal/variable/output execution, preserving native GraphQL null bypass and Carbon adaptation.
- Pinned original Lighthouse test adaptations and full MIT provenance, separate from added Rust safety/concurrency,
  queue/transport and engine-completion controls.

### Changed

- Replaced validation-only engine path overrides with the declared temporary immutable 7.2.1 Git fork dependency;
  coordinated parser/value/derive identities are verified at the same source revision. This enables Git consumers,
  not safe crates.io publication against ordinary registry 7.2.1.
- Schema registration now rejects inert/unregistered executable annotations, incompatible definitions/locations,
  invalid or duplicate directive-use arguments, unsupported schema annotations and recursive omitted-default
  expansion cycles. Custom metadata cannot silently select native model/table/scope behavior.
- Subscription registration is committed only after successful field wrappers and lifecycle completion; no receipt
  precedes successful storage. Subscription-root `@canResolved` / `@can(resolved: true)` is deliberately unsupported.
- Native subscriber storage rejects built-in discard and all failover configurations; memory remains supported but
  process-local. Native cache/transport/queue failures use safe package categories, including debug/log paths.
- Public `Settings` and `LighthouseConfig` gained cache/subscription controls; downstream exhaustive struct literals
  need updates. Query caching now defaults on, validation reuse defaults off; native document TTL is 300 seconds.

### Fixed

- Engine prerequisite: rejected or cancelled delayed DataLoader tasks release their exact queue generation,
  wake all queued callers through the documented panic boundary and allow same-loader retries without
  draining detached accepted batches or newer queues. No generic loader error value is fabricated.

- Linux-native Reverb verification owns Cargo process groups through timeout/interruption and root exit,
  bounds capture without pipe EOF waits, and rejects unsupported platforms before launch. Real synchronized
  descendant fixtures verify tree termination and subsequent server/directory cleanup.
- Native Reverb verification supervisor attempts remaining cleanup after wait, reader or pipe failures;
  failure-injection tests preserve original error context and reject cleanup failure as success.
- Alias/non-null bubbling and scalar list-item error completion, including indexed paths and nullable boundaries,
  through supporting engine completion fixes rather than response rewriting or nullability changes.
- Nullable object subscription events, root-fragment selection and event-local error accumulation through the
  supporting engine fix; indexed scalar errors survive publication without contaminating the next clean event.
- Materialized defaults obey live legacy scalar predicates on warm requests; scalar parsers are not run twice to
  validate defaults. Complexity now follows the actual supplied AST with both caches off and no lifecycle hooks,
  including empty-source restored subscription delivery; rejected requests do not run affected resolvers.

## [0.3.0] - 2026-12-09

### Changed

- Requires Laravel Rust 0.3 (`laravel-rust = "0.3"`), which replaced sqlx with its own database drivers. The
  integration uses the renamed `laravel::db` types (`Transaction`, `Connection`, `Row`). Applications on Laravel
  Rust 0.2 or older stay on the previous release of this package.

## [0.2.1] - 2026-12-05

### Changed

- The `laravel` feature now accepts Laravel Rust 0.2 as well as 0.1 (`laravel-rust = ">=0.1, <0.3"`). No code
  changes; the package builds and its tests pass on both lines.

## [0.2.0] - 2026-12-04

### Added

- Soft deletes: `@softDeletes` (adds the `trashed: Trashed` argument), `@trashed`, `@forceDelete` and `@restore`.
  `@delete` soft deletes rows of tables with a `deleted_at` column, and every query hides soft-deleted rows.
- Global scopes with `Lighthouse::global_scope` and `@withoutGlobalScopes(names: [...])`, which also turns off the
  soft delete scope (`SoftDeletingScope`).
- Relations: `@hasOneThrough` and `@hasManyThrough` (with the `through` model), `@morphTo`, `@morphOne`,
  `@morphMany`, `@morphToMany` and `@morphedByMany`, all batched. `Lighthouse::morph_map` and registered models set
  the morph type values.
- Eager loading: `@with`, `@withCount` and `@lazyLoad`.
- Condition trees: `@whereConditions` and `@whereHasConditions` with the generated inputs, `SQLOperator` and `Mixed`,
  including `AND`, `OR`, `HAS` with amounts and the JSON operators.
- Nested mutations: `create`, `connect`, `update`, `upsert`, `delete`, `disconnect`, `sync` and
  `syncWithoutDetaching` on `belongsTo`, `hasOne`, `hasMany`, `belongsToMany` and the morph relations, `@nest`, and
  `@create`, `@update`, `@upsert` and `@delete` as argument resolvers. Each mutation field runs in one transaction.
- Abstract types: `@interface(resolveType:)` and `@union(resolveType:)` with `Lighthouse::type_resolver`, and member
  types resolved from the model of a record.
- Relay: `@node`, the `Node` interface, `Query.node(id:)` and `@globalId` on fields and arguments.
- `@event` with `Lighthouse::event`, `@builder` with `Lighthouse::builder_method`, `@rulesForArray`, `@validator`
  with `Lighthouse::validator`, `@namespaced` and `@complexity` with `Lighthouse::complexity`.
- Caching: `@cache`, `@cacheKey` and `@clearCache` on the application cache, and `@cacheControl` for the
  `Cache-Control` header.
- File uploads: the GraphQL multipart request specification, the `Upload` scalar and `@upload`.

### Changed

- `LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY` uses Lighthouse's complexity (paginated fields count their children
  times `first`) and message: `Max query complexity should be N but got M.`
- `@rules` on a list argument checks each item, as in Lighthouse; use `@rulesForArray` for the list itself.
- The `DataSource` trait gains `transaction`, `prepare`, cache, upload and soft delete support (with defaults), and
  `Mutation` gains `Restore`, `Insert` and `UpdateWhere`.

## [0.1.0] - 2026-12-03

### Added

- SDL-first schemas: `graphql/schema.graphql` (configurable) with `#import` lines and globs, `extend type`, and an
  executable [async-graphql](https://docs.rs/async-graphql) dynamic schema built from it.
- Query directives: `@all`, `@find`, `@first`, `@paginate` (`PAGINATOR`, `SIMPLE`, `CONNECTION` with the generated
  `PaginatorInfo`, `SimplePaginatorInfo`, `PageInfo`, paginator, connection and edge types), `@count`, `@aggregate`.
- Relation directives with N+1 batching: `@belongsTo`, `@hasOne`, `@hasMany`, `@belongsToMany` (the last two also
  paginated).
- Mutation directives: `@create`, `@createMany`, `@update`, `@updateMany`, `@upsert`, `@upsertMany`, `@delete`, each
  in a database transaction.
- Argument directives: `@eq`, `@neq`, `@in`, `@notIn`, `@where` (operators and date clauses), `@whereBetween`,
  `@whereNotBetween`, `@whereNull`, `@whereNotNull`, `@whereKey`, `@whereJsonContains`, `@like`, `@limit`,
  `@orderBy` (with generated column enums and clause inputs), `@scope`, `@search`, `@spread`, `@rename`, `@drop`,
  `@trim`, `@convertEmptyStringsToNull`, `@hash`, `@rules`.
- Field directives: `@field`, `@method`, `@rename`, `@inject`, `@auth`, `@guard`, `@can` and `@canFind`,
  `@canModel`, `@canQuery`, `@canResolved`, `@canRoot`, `@throttle`, `@deprecated`, `@show`, `@hide`.
- Type directives: `@model`, `@enum`, `@scalar`, and the `DateTime`, `Date`, `DateTimeTz` and `DateTimeUtc` scalars.
- Lighthouse error format: validation messages in `extensions.validation`, `Unauthenticated.`,
  `This action is unauthorized.`, rate limit messages, and `Internal server error` with `debugMessage` in debug.
- The `lighthouse` config section, `LighthouseServiceProvider`, the `GET`/`POST` route, batched requests,
  introspection toggle, query complexity and depth limits, `lighthouse:print-schema` and
  `lighthouse:validate-schema`.
- `MakesGraphQLRequests` and `AssertsGraphQL` test helpers.
- The `DataSource` trait, so the framework-independent core can serve a schema from any store.
