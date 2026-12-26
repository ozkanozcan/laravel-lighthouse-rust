# Lighthouse compatibility tests

Compare this checkout with `nuwave/lighthouse` 6.79.0. The suite is optional and runs
independently of `cargo test`, CI and the published crate.

Use Rust 1.99+, Composer 2.2+ and PHP 8.3+ with PDO SQLite, native mbstring
and the XML extensions required by PHPUnit. Start in the repository root.

```sh
cd compatibility
composer install
cargo build --locked
composer test
```

After setup, repeat `composer test`. Use `composer test -- --filter test_filter`
for filters or `composer test -- --filter restore` for restores. PHPUnit runs
the Rust adapter once for the full batch even when filtering the report.
Cargo rebuilds changed code.

Each case boots a fresh Laravel app on each side with its own in-memory SQLite
database. Both use [the same schema](schema.graphql), [initial rows](notes.sql)
and GraphQL request.

See [directive coverage](COVERAGE.md) for the list of directives these requests reach or miss.

## What the tests check

All reads check that every note stays unchanged, even when a query returns an error.
Run `composer test -- --filter test_model_read` for the following groups.

- [Model queries](tests/ModelReadCases.php) compare `@find`, `@first`, `@count` and
  `@aggregate` with zero, one and two matches. With two matches, `@find` returns
  `null` and an error while `@first` returns the note with the higher ID.
  When no rows match or only soft-deleted notes match, the model's `SUM`
  returns `0` in both PHP and Rust.
- [Pagination](tests/PaginationCases.php) checks descending IDs and page metadata
  for `PAGINATOR`, `SIMPLE` and `CONNECTION` on the first and next pages and with
  filters matching one or no notes. The connection cases also check cursors.
  With `first: 0`, paginators and connections keep the total and return
  `lastPage: 0`. A positive page size with no matches still gives `lastPage: 1`.
  Zero-sized paginators also keep the requested page, even below page one.
- [Paginated relations](tests/RelationPaginationCases.php) check the first page,
  second page and a page past the end for all six relation directives in
  `PAGINATOR`, `SIMPLE` and `CONNECTION` mode. Each of these queries includes a parent
  with no matches. Additional cases check filters and ordering across comments,
  aliases, zero-sized pages, pivot captions and nested inverse relations.
  With `first: -1`, a nullable parent becomes `null`. The test checks the
  full `errorPath` to the relation. An empty parent list never resolves it.
  With several parents PHP reports the error once, at the first parent, and
  omits `data`. Rust reports it at every parent's path. This difference is
  kept on purpose, so the comparison uses one parent; the Rust test
  `negative_relation_page_size_reports_an_error_for_every_parent` covers several.
  The fixtures use `note` as the morph type and include a different type with
  the same ID and a soft-deleted note. Run `composer test -- --filter Many`
  for these comparisons. Rust integration tests measure SQL reads separately.

The [filter queries](tests/FilterCases.php) compare ordered IDs and labels.
They check that `@orderBy` sorts each note's comments by descending ID with
and without `@lazyLoad`. A separate `@rename` field exposes the preloaded
comments so the test can check their parent IDs without relying on their order.

The filter cases cover omitted variables, explicit nulls,
defaults, combined filters and single values passed to list arguments.
By default, `notesWithLabel` returns both active labeled notes. Passing `null`
or `[]` for `ids` returns none. The `@softDeletes` cases also check how
`trashed: ONLY` and `trashed: WITH` interact with ID and label filters.

The [omitted variable cases](https://github.com/ozkanozcan/laravel-lighthouse-rust/issues/70)
compare an absent argument, a declared variable omitted from the request
(`variables: {}`), explicit `null` and a supplied value. For an omitted
variable, both implementations skip `@scope` and the custom resolver's `@eq`
filter. They keep the schema defaults for `@in`, `@like`, `@whereNull`, `@limit`,
`@orderBy`, `@trashed`, `@search`, `@whereJsonContains`, `@builder` and `@whereConditions`.
The search cases use Laravel Scout and Laravel Rust's database search on SQLite.
Run
`composer test -- --filter 'with an omitted variable'` to see them.

For `notesByFilter`, an absent or null `@spread` filter leaves the query
unfiltered. An empty object applies both the `@eq` and `@whereJsonContains`
field defaults. An omitted field variable keeps its default, while an explicit
`null` overrides it. The custom resolver `filteredNoteReport` uses `enhanceBuilder`
and defaults its argument to `{}`, so omitting the input variable also applies
the field default. Run `composer test -- --filter spread` to compare them.

A direct argument takes priority over a spread default with the same name.
When two spreads or a rename target the same argument, Rust keeps explicitly
supplied filters. PHP can prefer the first spread or overwrite a value during
renaming. The comparisons above avoid those ambiguous schemas.

Two filters differ with explicit `null`. For `@orderBy`, PHP returns a field error
and Rust uses the field's fixed order. For `@whereJsonContains`, PHP matches no
notes in this fixture and Rust skips the filter. These cases use `phpError`
and `rustNotes`, respectively, to check both responses.

The [mutation cases](tests/MutationCases.php) check the response and every row
after `@delete`, `@restore` and `@forceDelete` with `@whereKey`. By default,
PHP applies `@limit` to the response. Rust also limits the write. With `take: 0`,
both return an empty list, but PHP changes both matching rows and Rust changes
none. For `@forceDelete`, the tests check exactly which rows disappeared and
that every remaining row stayed unchanged.

When a variable supplying `@trashed` is omitted, `@forceDelete` keeps the
argument default. The `@whereKey` case uses `WITHOUT` to remove only the active
note. The label filter uses `ONLY` to remove only the soft-deleted note.
Explicit `null` on the keyed field removes both matching notes, as does `WITH`.
Disabling `SoftDeletingScope` leaves both default and explicit `WITHOUT` in effect.
With two `@trashed` filters, `WITH` leaves `ONLY` in effect and `WITHOUT`
combined with `ONLY` matches nothing.

The `@forceDelete` cases for [spread defaults](https://github.com/ozkanozcan/laravel-lighthouse-rust/pull/93)
select the same blue notes by ID or label. Note 22 is active and 33 is soft-deleted.
For `forceDeleteArchivedNotes`, an omitted input variable takes the argument
default `{ trashed: ONLY }` and removes 33. A supplied `{}` takes the input field
default `WITHOUT` and removes 22. Explicit `null` skips both defaults and removes
both notes. The cases also cover nested spreads and operation variable defaults.
For `forceDeleteNotesInSelection`, the ID list includes two more soft-deleted
notes. The default blue label excludes 55 (no label) and 66 (green), even
when the visibility default selects only soft-deleted notes.
Run `composer test -- --filter 'test_force_delete.*spread'` to compare them.

Without `@whereKey`, a default never selects rows in Rust. It can only narrow the
rows that the client's own arguments select. Two results differ from PHP, and the
case names say so:

- `forceDeleteNotesInSelection` and `forceDeleteGreenNotes` without arguments.
  PHP removes the notes that match the default label. Rust removes none.
- `forceDeleteGreenNotes(id: 22)`. PHP ignores the unannotated ID and removes the
  green note 44. Rust treats `id` as the key, and the default label excludes note 22.

Run `composer test -- --filter 'Rust removes none'` to compare them.

When clients omit `ids` on `deleteNotesByTitle` or `restoreNotesByTitle`,
PHP selects rows by title alone. Rust rejects the mutation and leaves every row
unchanged. Passing `null` or `[]` selects no rows on either side.
Run `composer test -- --filter 'by title'` to compare these cases.

Give each case a unique name across all providers. Specify the request and the
expected `notes` for a filter or `data` for a model read. Use `error` for an
expected GraphQL error.
For a mutation, list the ordered response IDs as strings. Use `deleted`
for all IDs that should be soft-deleted afterwards,
including previously deleted rows, or `removed` for IDs physically removed by
`@forceDelete`. Use `rustDeleted`, `rustRemoved`, `rustIds` or `rustError` for a known
mutation difference and explain it in the case name. Remove the separate
expectation when Rust matches PHP.

Keep both lockfiles in this directory under version control. When changing the PHP
reference, update its exact version in `composer.json`, run `composer update nuwave/lighthouse`
and review the results. After a Rust package version change, rebuild here with
`cargo build` and review the local `Cargo.lock` diff.
