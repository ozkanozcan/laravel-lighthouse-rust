# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project follows
[Semantic Versioning](https://semver.org/) (0.x releases may change the API between minor versions).

## [Unreleased]

### Added

- Ordered paginated relations can batch on MySQL 8.4 and MariaDB 11.4 in all three pagination modes.
  See [paginated relations](README.md#paginated-relations) for the supported keys, ordering and fallbacks.

### Changed

- SQLite can use an index for unfiltered `@hasManyThrough` paginator and connection pages ordered by
  the related integer primary key, avoiding a full ranking of every parent's matches.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for batched relation pages on MySQL and MariaDB
  ([#105](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/105)).

## [0.15.1] - 2026-12-26

### Fixed

- `@forceDelete` keeps `@trashed` values set in `@spread` object defaults, including nested defaults and
  omitted variables. With `options: Visibility = {trashed: ONLY} @spread`, omitting the input variable could
  permanently delete active rows.
- On `@delete`, `@restore` and `@forceDelete` without `@whereKey`, defaults of conditions and limits only narrow
  the rows that the client's own arguments select. This differs from PHP Lighthouse in two cases: a mutation called
  without a filter changes nothing even if a default could select rows, and a default filter no longer replaces a
  plain ID argument. A plain ID also restricts a mutation with `@whereAuth`, which used to ignore it.

### Added

- `Request` implements `Serialize` and `From<&String>`, and `Response`, `ResponseError`, `Location` and
  `PathSegment` implement `Deserialize`. These conversions existed before 0.15.0 through the engine types. A
  deserialized error needs a `message`; `data`, `locations` and `path` may be missing.

### Changed

- `GraphQL::execute_json` moves the response data into the JSON body instead of copying it.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for the request and response conversions
  ([#102](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/102)), the lighter `execute_json`
  ([#101](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/101)), and the `@forceDelete` visibility defaults
  ([#103](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/103)).
- [@AKurmaleev](https://github.com/AKurmaleev) for the subscription admission tests
  ([#99](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/99)).

## [0.15.0] - 2026-12-26

### Added

- On SQLite, paginated `@morphMany`, `@belongsToMany`, `@hasManyThrough`, `@morphToMany` and `@morphedByMany`
  fields can batch their pages and totals across parents, like `@hasMany`. A parent whose page cannot be batched
  safely is loaded separately. When parents each have thousands of matching rows, a batched `PAGINATOR` or
  `CONNECTION` page can be slower than the per-parent queries; `LIGHTHOUSE_BATCHLOAD_RELATIONS=false` turns
  batching off.
- `DataSource::select_partitioned_via` and `query::PartitionBatch` let a custom data source batch pivot and
  through relations. The default implementation returns `Ok(None)`, which keeps the per-parent queries.
- `ResolveInfo::enhance_builder` runs operators registered with `Lighthouse::where_operator` at non-relation
  `@whereConditions` leaves. Such a field used to fail with an internal error. The callback may return scalar
  comparisons and `All`/`Any` groups on model columns; `Not`, raw text and table-qualified columns are rejected.
- `Lighthouse::scalar_codec` converts a custom scalar in both directions: `ScalarCodec::new(parse, serialize)`
  parses arguments before validation and serializes values in the response. `Lighthouse::scalar_alias` lets
  several scalars share a codec. Schemas without a codec behave as before.

### Changed

- **Breaking:** the public API no longer contains async-graphql types (step 1 of #74). To migrate:
  - `Request`, `Response` and `Variables` are this crate's own types, still exported from the crate root.
    `Request::new(query).variables(...).operation_name(...)` and `Variables::from_json` work as before.
    `Response::data` is a `serde_json::Value`, `Response::extensions` a `serde_json::Map` and `Response::errors` a
    list of `ResponseError` with `message`, `locations`, `path` and `extensions`. The serialized JSON is unchanged.
  - Replace `async_graphql::value!` and `async_graphql::Value` on responses and in
    `lifecycle::ExtensionResponse::content` with `serde_json::json!` and `serde_json::Value`.
  - `schema::Directive::args`, `Directive::arg` and `InputValueDef::default` use `schema::Value`. It has the
    variants `Null`, `Number`, `String`, `Boolean`, `Enum`, `List` and `Object`; enum names are `String`s, and
    `Value::from_json` and `into_json` convert from and to JSON.
  - `schema::DirectiveDefinition::locations` uses `schema::DirectiveLocation`, with the same variant names.
  - `Request` no longer accepts a parsed query, request data, or the per-request introspection switches, and
    `Response` has no HTTP headers or cache control. `Error::to_graphql` is private.
- `serde_json` is built with `preserve_order`, also without the `laravel` feature, so response fields keep the
  order of the selection.
- A model `@aggregate(function: SUM)` with no matching rows returns `0`, as PHP Lighthouse does. An empty
  relation sum still returns `null`.
- With `first: 0`, a paginator or connection reports `lastPage: 0` and echoes the requested `currentPage`.
- An omitted variable with no default no longer calls a `@builder` method with `null`; the builder is skipped,
  as when the argument is left out. An explicit `null` still reaches the method.

### Fixed

- `@canFind` on a read now checks the policy for soft-deleted rows that the field's `@trashed` argument makes
  visible. With `findOrFail: false`, such a row was returned without a policy check. With `findOrFail: true`, a
  denied row now reports "This action is unauthorized." instead of "No query results for model".
- An omitted variable now takes the schema default on `@orderBy`, `@trashed`, `@search`, `@whereJsonContains`,
  `@builder`, `@whereConditions` and `@whereHasConditions` when the variable supplies the whole argument. A
  `@trashed` default of `WITH` or `ONLY` therefore applies to such a read.
- Argument rules on attribute fields without a resolver directive are now enforced, and `@rules` and input
  `@validator` now reach inputs in nested lists such as `[[Input]]`. Requests that passed before can now fail
  validation.
- `@forceDelete` keeps a `@trashed` argument's default when its variable is omitted, and keeps every `@trashed`
  restriction, also with `SoftDeletingScope` disabled. It could permanently delete rows the filter excluded.
- `@forceDelete` applies a `@trashed` default declared inside a `@spread` input, also in nested spreads and when
  the input or the field comes from an omitted variable. With `options: {}` and a `WITHOUT` default it permanently
  deleted the soft-deleted rows as well.
- Input field defaults now apply through `@spread` on model reads and custom root queries, so `filter: {}` no
  longer returns unfiltered rows. Explicit `null` is kept, and a supplied argument wins over a default with the
  same name.
- On SQLite, an indexed `SIMPLE` page of `@hasManyThrough`, `@belongsToMany` and the morph-to-many relations no
  longer fails with "too many SQL variables" when a parent has more related keys than one statement can bind
  (32,766). The keys are passed as one JSON value.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for batching the remaining paginated relations ([#80](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/80)), the
  schema defaults ([#79](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/79)), the empty sum ([#78](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/78)), 61 more PHP Lighthouse comparisons ([#81](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/81)), the `@forceDelete` filters ([#83](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/83)), the `@spread`
  defaults ([#84](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/84)) and the SQLite binding limit
  ([#97](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/97)).
- [@AKurmaleev](https://github.com/AKurmaleev) for registered operators in `enhance_builder` ([#77](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/77)), nested input
  validation ([#85](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/85)), scalar codecs ([#95](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/95)) and seven new test files ([#86](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/86), [#87](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/87), [#88](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/88),
  [#89](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/89), [#90](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/90), [#91](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/91), [#92](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/92)).

## [0.14.0] - 2026-12-25

### Added

- On SQLite, paginated `@hasMany` fields can batch their pages and totals across parents, for `PAGINATOR`, `SIMPLE`
  and `CONNECTION`. Queries that cannot be batched, including those whose filters have too many bound values for
  one statement, still load each parent separately.
- `DataSource::select_partitioned`, `query::Partition` and `query::PartitionPage` let a custom data source batch
  these pages. The default implementation returns `Ok(None)`, which keeps the per-parent queries.

### Changed

- An omitted variable with no default now skips `@scope`, and the `@eq`, `@neq` and `@where` filters of a custom
  resolver that enhances the builder, instead of passing or filtering by `null` (fixes
  [#70](https://github.com/ozkanozcan/laravel-lighthouse-rust/issues/70)). A query that returned nothing for an
  omitted variable can now return every row, the same as leaving the argument out. Do not rely on an optional
  `@scope` or `@eq` argument for access control.
- Simple scalar and enum attribute fields no longer allocate the full resolver.

### Fixed

- An omitted variable now takes the schema default on `@in`, `@notIn`, `@like`, `@limit`, `@whereNull`,
  `@whereNotNull`, `@whereBetween` and `@whereNotBetween`, and on a comparison filter that lifts a scope next to a
  `@whereKey` argument.
- Relation, count and aggregate fields inside an open transaction no longer fail with "transaction open in another
  task". They skip the request loader there. When field middleware replaces the data source, they now read from
  the replacement, not the original source.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for paginated relation batching ([#71](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/71)), the omitted variable
  fix ([#75](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/75)), the lighter attribute fields ([#73](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/73)) and more PHP Lighthouse compatibility cases
  ([#72](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/72), [#76](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/76)).

## [0.13.2] - 2026-12-25

### Changed

- Accept Laravel Rust 0.5 as well as 0.4 (`laravel-rust = ">=0.4, <0.6"`). No code changes; the package builds
  and its tests pass on 0.5.

## [0.13.1] - 2026-12-23

### Fixed

- `@eq`, `@neq` and `@where` on model reads skip the filter when their GraphQL variable is omitted and has no
  default. Before, an omitted variable filtered by `null`. An explicit `null` still filters by `null`.
- Relation fields now respect a fixed `@orderBy` when `@lazyLoad` has already loaded the relation.
- Relation fields now apply `@trashed`, `@withoutGlobalScopes`, relation `scopes` and a field `@builder` when
  `@lazyLoad` has already loaded the relation. Before, they returned the preloaded rows.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for the omitted variable fix ([#67](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/67)), the `@lazyLoad` ordering
  fix ([#64](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/64)) and the optional PHP Lighthouse compatibility suite ([#61](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/61), [#62](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/62),
  [#63](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/63), [#65](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/65)).

## [0.13.0] - 2026-12-22

### Fixed

- `HAS` filters treat a null parent key as zero matches and ignore null keys in related and pivot rows.
- Treat a single value passed to any list argument or input field as a one-item list, except in arguments with a
  custom `handler:`. Before, `@in` and `@notIn` ignored such a value and `@rules` on list items did not check it.
- **Breaking:** a failed non-null field now nulls its nearest nullable parent, or `data` if there is none, and its
  error has a `path`. A nullable field or list item whose value is rejected (for example an invalid `DateTimeTz`) is
  now `null`; before, the response left out the failed field.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for the `HAS` filter fix with null keys ([#49](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/49)).

## [0.12.0] - 2026-12-22

### Added

- `Context::with_source` lets you replace or wrap the data source before execution while keeping
  the signed-in user, IP address, uploads, spawner and injection values.

### Changed

- `GraphQL::execute` skips a copy of the request context when no lifecycle hooks are registered.
- `@cache` keys now hold a SHA-256 fingerprint of the projected `@inject` values instead of the raw values.
  Old entries for requests with projected values are no longer read after the upgrade.

### Fixed

- Failed nullable scalar, enum, object, interface and union fields now return `null` with only the
  original error, and child resolvers are not called.
- `ResolveInfo::enhance_builder` now rejects an `@orderBy` list entry with a blank column instead of
  ignoring it. Native `@orderBy` is unchanged.
- Treat a single object passed where `@orderBy`, `@whereConditions` or `@whereHasConditions` declares a list as a
  one-item list. Before, native queries silently ignored such a filter or order and returned unfiltered rows.
  Validators and resolvers now receive the list form.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for `Context::with_source` and the nullable field error fix
  ([#53](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/53), [#51](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/51)).
- [@AKurmaleev](https://github.com/AKurmaleev) for the single-object list fix, the blank order column check and
  the fingerprinted cache keys ([#48](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/48), [#50](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/50), [#52](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/52)).

## [0.11.0] - 2026-12-21

### Security

- `@delete`, `@forceDelete` and `@restore` could change rows outside the selected or authorized set, and
  `@canResolved` on a root mutation ran after the write was committed. Both are fixed in this release; see
  [GHSA-5vx7-q3q8-p939](https://github.com/ozkanozcan/laravel-lighthouse-rust/security/advisories/GHSA-5vx7-q3q8-p939).
  The entries below marked as breaking come from that fix.

### Changed

- **Breaking:** reject `@canResolved` and `@can(resolved: true)` on root mutation fields at schema build time.
  Check permissions before writing, for example with `@canFind` or `@canQuery` for existing models.
- Nested many-to-many mutations now avoid repeated scans of pivot IDs when checking which links to keep, add or remove.
- `@count` and `@aggregate` on many-to-many and through relations now compute results without copying
  the related row and its pivot data for every match.
- Relation and aggregate loaders now index batches with many distinct queries to avoid repeated scans
  when grouping keys.

### Fixed

- Intersect `@whereKey` filters on the model's primary key. Explicit `null` and empty lists match no rows.
  **Breaking:** `@delete`, `@forceDelete` and `@restore` with `@whereKey` require a key after defaults are applied and
  restrict the write to the authorized selection, including any limit.
- Apply the same selection and limit checks to deletes and restores without `@whereKey`.
  Ordering, a limit or an empty condition group alone cannot select rows to change.
- Reject bare enum `scopes` on `@with` and `@withCount` at schema build instead of silently ignoring them.
  Use a quoted string or a list; enum members inside lists remain accepted.

### Thanks

- [@paulfbusch](https://github.com/paulfbusch) for reporting the mutation issues privately and writing the fix, and
  for the pivot and batch loader work ([#44](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/44),
  [#46](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/46),
  [#47](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/47)).
- [@AKurmaleev](https://github.com/AKurmaleev) for rejecting bare enum eager scopes
  ([#43](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/43)).

## [0.10.0] - 2026-12-21

### Added

- `Lighthouse::before_transform` registers a schema hook that runs after parsing and before directive
  registration, admission and built-in transforms, while fields still have their original return types.
  ([#41](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/41))
- `DirectiveExtension::argument_builder` lets asynchronous argument directives filter and sort native model
  reads using the prepared value, request context and mutable query.
- `ResolveInfo::enhance_builder` accepts built-in AND/OR conditions and plain argument ordering while preserving
  caller constraints and sort precedence; custom operators, handlers and relation conditions remain unsupported.
  An over-deep condition tree makes only the helper call fail; `@can`, `@cache` and the resolver still see the
  full arguments.
- `@paginate(resolver:)` calls a registered resolver returning ready pagination JSON. The callback owns scoped
  data and metadata; native limits and zero-size normalization apply without automatic query enhancement.
- `@whereNull` and `@whereNotNull` accept a fixed `value` on model query fields.
- Laravel-feature `ResolveInfo::enhance_builder` adds supported `@eq` filters, registered scopes and soft-delete
  exclusion to canonical caller-owned model queries without executing or replacing them.
- `InjectionValues` supplies immutable server-owned `@inject` roots, attached once per request through
  `Context` or trusted HTTP request extensions.
  Every `@cache` key of a request with injection values includes all of them, so requests with different
  values never share a cached result.

### Changed

- Breaking: `@upsert` and `@upsertMany` now reject empty or duplicate `identifyingColumns` at schema build time.
  Omit `identifyingColumns` instead of passing `[]` to match by primary key.
- Breaking: `identifyingColumns` must list column names as strings. A bare enum list such as
  `identifyingColumns: [email]` now fails at schema build time; write `["email"]` instead.
- Share prepared enhancement inputs with eligible resolver callbacks instead of cloning an additional snapshot.
- `@morphToMany`, `@morphedByMany` and `@hasManyThrough` now respect the `PAGINATOR`, `SIMPLE` and `CONNECTION` pagination types.

### Fixed

- When a nullable list field fails, return `None` to the dynamic engine so clients receive the original
  error without a second type error caused by a scalar `NULL`.
- Invalid pagination types such as `type: true` now fail at schema build time instead of being ignored.
- Paginated `@belongsToMany` relations now preserve pivot attributes and count duplicate links correctly. Pivot loading also avoids repeated scans of pivot rows. ([#26](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/26))
- Run registered field `@validator` callbacks on attribute-resolved fields before returning their values. A
  validator on such a field was skipped before, so requests that used to pass can now be rejected.
- Reject malformed `scopes` literals on `@with` and `@withCount` at schema build instead of silently dropping them.
- Nested `@upsert` uses `identifyingColumns` declared on an argument or input field when matching related rows.
- `@upsert` and `@upsertMany` return an error when an input row lacks a configured identifying column or
  sets it to null. Such a row used to be inserted as a new row.
- Laravel upserts try the supplied primary key when no row matches the configured identifying columns.
- An upsert returns an error when a nested relation would change the value of a supplied identifying column.
- A nested `@upsert` below `@hasOne`, `@hasMany`, `@morphOne` or `@morphMany` only matches rows of that parent:
  the parent's foreign key, and for the morph relations its morph type, are part of the lookup. A row of another
  parent with the same identifying values stays unchanged and a new row is created for the current parent.
  An `id` that belongs to another parent returns an error instead of moving that row. The parent's foreign key
  counts as supplied, so `identifyingColumns: ["user_id", "title"]` works without sending `user_id`.
- `@with` and `@withCount` validate and apply each declaration's scopes to the related model before field
  resolution, including methods that return scalars.
- Preloaded relations and `@morphTo` now respect field filters such as `@eq`, `@where` and `@like`.
- Fail the GraphQL field on unsupported `@validator` callback rules or missing required rule parameters instead
  of silently dropping validation.
- `node` and `@globalId` preserve text keys such as `007` when decoding Relay IDs. The Laravel adapter binds
  integer-looking IDs as text for known string keys so that `7` and `007` select distinct rows on MySQL.

### Thanks

Most of this release came from contributors. Thank you:

- [@AKurmaleev](https://github.com/AKurmaleev) for custom `@paginate` resolvers
  ([#27](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/27)), shared enhancement inputs
  ([#30](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/30)), builder conditions and ordering
  ([#31](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/31)), validator rule errors
  ([#33](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/33)), eager scopes on the related model
  ([#34](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/34)), server context injection
  ([#35](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/35)), the enhancement scope test
  ([#38](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/38)), eager scope literal checks
  ([#39](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/39)) and validators on attribute fields
  ([#40](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/40)).
- [@paulfbusch](https://github.com/paulfbusch) for pivot data in paginated `@belongsToMany`
  ([#26](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/26)), pagination on `@morphToMany`,
  `@morphedByMany` and `@hasManyThrough` ([#32](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/32)),
  `@whereNull` and `@whereNotNull` on fields ([#36](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/36))
  and the upsert fixes for text IDs and identifying columns
  ([#37](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/37)).
- [@pasloc](https://github.com/pasloc) for the `before_transform` schema hook
  ([#41](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/41)) and async argument directives
  ([#42](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/42)).

## [0.9.0] - 2026-12-19

### Added

- `Lighthouse::where_operator` registers a custom operator for `@whereConditions` and `@whereHasConditions`. The
  callback turns the column and the value into a `Condition` or returns an error. A custom operator cannot be the
  operator of a `HAS` count.

## [0.8.0] - 2026-12-19

### Added

- Opt in to Laravel model hooks and events for create, update, upsert and delete mutations with
  `LighthouseServiceProvider::model_with_hooks` ([#18](https://github.com/ozkanozcan/laravel-lighthouse-rust/issues/18)).

### Changed

- Breaking: a dotted `@rename` attribute on an output field is now a path into nested objects, as in PHP
  Lighthouse: `@rename(attribute: "meta.value")` reads `value` inside `meta`. Before, it looked for one key named
  `meta.value`. A schema that relied on that reads the key with `@method` or a `@field` resolver instead.
  Attributes without a dot and `@rename` on arguments are unchanged. Array indexes and `*` are not supported.

## [0.7.0] - 2026-12-19

### Added

- `@morphMany` accepts `type: PAGINATOR`, `SIMPLE` or `CONNECTION` with `defaultCount` and `maxCount`, like
  `@hasMany`. Before, the argument was ignored and the field stayed a plain list. The page and its totals are
  limited to the parent's key and morph type. Any other `type` value is rejected when the schema is built.
  Without `type` the field is unchanged.

## [0.6.0] - 2026-12-18

### Changed

- Breaking: `@whereHasConditions` without `relation:` now infers the relation from the argument name the way PHP
  Lighthouse does: `hasCompany` selects `company` (the text after the first case-sensitive `has`, with its first
  character lowercased). Before, the argument name was used as it is. A schema that relied on that must set
  `relation:` explicitly, for example `relation: "hasCompany"`. An explicit `relation:` is unchanged.

## [0.5.0] - 2026-12-18

### Changed

- Requires Laravel Rust 0.4 (`laravel-rust = "0.4"`). Laravel Rust 0.4 passes `&mut Request` to
  `RequestGuard::user`, so `LighthouseServer::context` now takes `&mut Request`. Applications on Laravel Rust 0.3
  stay on laravel-lighthouse 0.4.

## [0.4.0] - 2026-12-18

### Added

- `@whereConditions(handler:)` through exact-name `Lighthouse::builder_method` registrations, replacing
  built-in condition handling on the current query for prepared non-null input. Unknown handlers fail schema construction.
- Typed schema AST hooks through `Lighthouse::manipulate_ast`, after built-in transforms and before final
  validation and field planning; generated pagination and Relay node fields remain visible to hooks.
- Operation-owned lifecycle callbacks for start, extension contributions, response mutation and end through
  `Lighthouse::lifecycle`. Ordinary errors preserve primary failures and attempt every end callback;
  cancellation drops state without asynchronous finalization or rollback guarantees.
- Native executable directive registrations (`DirectiveExtension::resolver` and `middleware`), explicit
  metadata-only annotations, global field middleware, and a consuming `Next` continuation. Directive callbacks
  receive the annotation as a shared `Arc<Directive>` with defaults applied.
- Retained directive definitions/descriptions/arguments/defaults/locations in the `#[non_exhaustive]`
  `DirectiveDefinition`, with build-time validation and fail-closed rejection of inert executable annotations. Registering a `DirectiveExtension`
  opts into strict parsing of duplicate arguments/declarations and unsupported schema annotations; applications
  without registrations retain the previous parsing behavior. Only explicit `@field` resolver replacement is supported
  for builtin overrides. Repeatability enforcement is deferred until the released parser preserves the keyword;
  `tests/upstream/` contains the failing 7.2.1 parser contract reproducer, without a handwritten SDL lexer.
- Registered directives validate final constants, defaults, locations and retained hidden usages after AST hooks,
  preserving registration authority even when hooks replace the document. Executable interface-field annotations
  fail closed; explicit metadata remains supported. Duplicate registration names are build errors, including identical SDL.
- Middleware runs after native guards/input processing/pre-authorization and preserves processed arguments.
  Changing terminal arguments returns a client-safe error before native continuation effects. Root/context forwarding
  remains trusted. Empty chains retain the borrowed native path; native CRUD and transaction ownership is unchanged.
  Errors/cancellation do not roll back completed input-stage, native or callback/external effects.
- Focused PHP-contract adaptations and native middleware, ownership, error, provider HTTP and parser regressions;
  the PHP-to-Rust mapping is recorded in `tests/PORTS.md`.

### Changed

- Breaking: `@whereConditions(handler:)` must name a registered `builder_method`; schemas with an unknown or
  malformed handler no longer build. Previously the handler was silently ignored. PHP Lighthouse's default handler
  name still selects the built-in handling.
- Breaking: `@whereHasConditions(handler:)` is rejected at schema build instead of being silently ignored.
- Breaking: `ResolveInfo::parent_type` and `ResolveInfo::field_name` are no longer public fields. Read them with
  `info.parent_type()` and `info.field_name()`. `ResolveInfo` can no longer be built with a struct literal outside
  the crate, so middleware cannot redirect resolution to another field.

### Fixed

- AST hooks cannot admit source-authored or forged private Relay resolver markers; admission requires
  an unchanged definition recorded by actual builtin generation outside the mutable schema document.
- Visibility transforms validate directives on fields/arguments before discarding them, preserving source
  errors without blocking hook repairs to surviving placeholders or missing references.
- Complexity admission uses the request's authoritative parsed operation and selected-operation variable
  defaults, including requests without lifecycle hooks, before resolver effects.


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
