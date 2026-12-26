# Directive coverage

The [SQLite suite](README.md) compares Rust with PHP Lighthouse 6.79.0.
Its requests reach **41 of 92 directive names (44.6%)** in Rust's
[`SUPPORTED` registry](../src/schema/directives.rs). Name coverage alone
cannot establish parity. For example, the suite exercises `@aggregate` only
with model-level `SUM`.

To update the table, follow aliases and pagination wrappers in the comparison
requests back to the [schema](schema.graphql). Count each directive on a selected
field or a referenced argument once across the suite, even if a request omits
the variable value or has different expected results for PHP and Rust.

| Area | In comparison requests | Absent from comparison requests |
| --- | --- | --- |
| Model reads and pagination | `@all`, `@find`, `@first`, `@paginate`, `@count`, `@aggregate` | — |
| Filters | `@eq`, `@neq`, `@in`, `@notIn`, `@where`, `@whereBetween`, `@whereNotBetween`, `@whereNull`, `@whereNotNull`, `@whereKey`, `@whereJsonContains`, `@like`, `@whereConditions`, `@whereHasConditions` | — |
| Search, ordering and limits | `@search`, `@orderBy`, `@limit` | — |
| Scopes and builders | `@scope`, `@softDeletes`, `@trashed`, `@withoutGlobalScopes`, `@builder` | — |
| Relations | `@hasMany`, `@belongsToMany`, `@hasManyThrough`, `@morphMany`, `@morphToMany`, `@morphedByMany` | `@belongsTo`, `@hasOne`, `@hasOneThrough`, `@morphOne`, `@morphTo` |
| Loading and counts | `@lazyLoad` | `@with`, `@withCount` |
| Mutations | `@delete`, `@forceDelete`, `@restore` | `@create`, `@createMany`, `@update`, `@updateMany`, `@upsert`, `@upsertMany`, `@nest` |
| Field resolution | `@field`, `@rename` | `@method` |
| Inputs and validation | `@spread` | `@rulesForArray`, `@validator`, `@inject`, `@drop`, `@trim`, `@convertEmptyStringsToNull`, `@hash`, `@rules` |
| Authentication and access | — | `@auth`, `@guard`, `@can`, `@canFind`, `@canModel`, `@canQuery`, `@canResolved`, `@canRoot`, `@whereAuth`, `@throttle` |
| Schema, types and global IDs | — | `@model`, `@enum`, `@scalar`, `@deprecated`, `@show`, `@hide`, `@interface`, `@union`, `@node`, `@globalId`, `@namespaced` |
| Caching and query cost | — | `@complexity`, `@cache`, `@cacheKey`, `@clearCache`, `@cacheControl` |
| Uploads and events | — | `@upload`, `@event` |

## Comparison cases

Each named case from the [data providers](tests/NoteCompatibilityTest.php)
counts as one comparison. Of **327 comparisons**, 313 use the same expectations
for PHP and Rust. The other 14 track [known differences](README.md#what-the-tests-check)
in six limited writes, two mutations with omitted IDs, four `@spread` defaults
and two filters with explicit `null`.

The [22 assertion helper tests](tests/NoteAssertionsTest.php) are excluded
from the comparison count.
