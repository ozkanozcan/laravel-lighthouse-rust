# PHP-to-Rust test mapping

Unless noted otherwise, oracle: **nuwave/lighthouse v6.72.5**, commit **`574cdcfe20331cb8bb8c3a82288a3d78f9656561`**.
PHP sources were consulted, not executed; these are selected contract adaptations, not full-suite parity.
Original copyright and MIT notices remain in adapted test files and [NOTICE](../NOTICE).

The where-conditions handler adaptation uses **nuwave/lighthouse v6.77.1**, commit
**`66fcd2d85abd64891ffed227ab884c2ce174ed7f`**.

| PHP source and method | Rust destination | Adaptation |
|---|---|---|
| v6.77.1 `tests/Integration/WhereConditions/WhereConditionsDirectiveTest.php::testHandler` and `valueTwiceHandler` | `core.rs::where_conditions_handler_doubles_the_prepared_value` | Exact-name `builder_method` callback replaces PHP handler resolution; prepared column `NAME` becomes `name`, value `foo` is doubled, and only the `foofoo` row is returned. No PHP class resolution or error-equivalence claim. |
| `tests/Unit/Events/ManipulateASTTest.php::testManipulateTheAST` | `lifecycle.rs::test_manipulate_the_ast` | Mutable native Document and explicit resolver replace PHP event/class registration; replacement returns 42. |
| `tests/Unit/Events/ManipulateResultTest.php::testManipulateTheResult` | `lifecycle.rs::test_manipulate_the_result` | Lending callback changes 42 to 43. |
| `tests/Integration/LifecycleEventsTest.php::testDispatchesProperLifecycleEvents` | `lifecycle.rs::test_dispatches_proper_lifecycle_events` | AST/start/extensions/result/end projection; excludes PHP request/schema-string/namespace event families. |
| `tests/Integration/ErrorTest.php::testSplitsErrorsForMultipleOperations` | `lifecycle.rs::http::test_splits_errors_for_multiple_operations` | Real provider HTTP seam and in-memory SQLite; independent safe Foo/Bar errors and debug extensions. Returned errors replace exceptions; explicit null replaces omitted data. |
| `tests/Integration/ErrorTest.php::testReturnsPartialDataIfNullableFieldFails` | `core.rs::nullable_field_failure_preserves_original_success_fixture` | Shared nullable Int fixture counted once: success 1, fail null, one safe internal error, debug-only diagnostic and exact fail path. |
| `tests/Unit/Schema/DirectiveLocatorTest.php::testCreateSingleDirective` | `extensions.rs::test_create_single_directive` | Named callback binds answer/Query/foo and returns 42; replaces PHP FieldResolver instance inspection. |
| `tests/Integration/FieldMiddlewareTest.php::testTransformsArgsBeforeCustomFieldMiddleware` | `extensions.rs::test_transforms_args_before_custom_field_middleware` | Padded input becomes foo before middleware observes it; native callback replaces class discovery. |
| `tests/Integration/FieldMiddlewareTest.php::testFieldMiddlewareResolveInDefinitionOrder` | `extensions.rs::test_field_middleware_resolve_in_definition_order` | Guard denies before gate/custom callback with Unauthenticated; not complete PHP internal ordering. |
| `tests/Integration/FieldMiddlewareTest.php::testHydratesGlobalFieldMiddleware` | `extensions.rs::test_hydrates_global_field_middleware` | Global callback sees Query/foo/empty args; ResolveInfo replaces definition-node/container identity. |
| `tests/Unit/Schema/Factories/DirectiveFactoryTest.php::testConvertDirectiveFromNodeToExecutable` | `extensions.rs::test_convert_directive_from_node_to_executable` | Names/descriptions/Int argument/OBJECT location and raw parser repeatability metadata; no absent-keyword discrimination or PHP object identity claim. |
| `tests/Unit/Schema/DirectiveLocatorTest.php::testResolvesExplicitlySetClassInsteadOfScannedNamespaces` | `extensions.rs::test_resolves_explicitly_set_callback_instead_of_builtin` | One explicit builtin field override returns 42; no PHP namespace discovery or last-registration-wins behavior. |
| `tests/Unit/Schema/DirectiveLocatorTest.php::testThrowsIfDirectiveNameCanNotBeResolved` | `extensions.rs::test_throws_if_directive_name_cannot_be_resolved` | Unknown foobar yields native SchemaError, not PHP exception identity. |
| `tests/Unit/Schema/DirectiveLocatorTest.php::testThrowsExceptionWhenMultipleFieldResolverDirectives` | `extensions.rs::test_throws_when_multiple_field_resolver_directives` | Rejects custom/custom and custom/builtin resolver combinations; PHP fixture uses hasMany/belongsTo. |

## Implicit where-has relation naming

Oracle: **nuwave/lighthouse v6.77.1**, commit **`66fcd2d85abd64891ffed227ab884c2ce174ed7f`**.
`src/WhereConditions/WhereHasConditionsDirective.php::relationName` uses
`lcfirst(Str::after(nodeName, 'has'))`: the first case-sensitive occurrence anywhere, not just a prefix.
`tests/Integration/WhereConditions/WhereHasConditionsDirectiveTest.php::testWithoutRelationName` is partially
adapted to `advanced.rs::where_has_conditions_infers_relation_from_has_argument`: public GraphQL/SQLite
filtering maps `hasCompany` to `company`, with native table/key mapping and nonmatching parent fixtures.
This test does not cover every naming edge case or establish full PHP parity. Existing explicit-relation
coverage remains separate. PHP was consulted, not executed; [NOTICE](../NOTICE) preserves MIT attribution.

## Explicit morph-many paginator

Public PHP oracle: **nuwave/lighthouse v6.77.1**, commit **`66fcd2d85abd64891ffed227ab884c2ce174ed7f`**,
[`tests/Integration/Schema/Directives/MorphManyDirectiveTest.php::testQueryMorphManyPaginator`](https://github.com/nuwave/lighthouse/blob/66fcd2d85abd64891ffed227ab884c2ce174ed7f/tests/Integration/Schema/Directives/MorphManyDirectiveTest.php).
Partial adaptation: `relations.rs::explicit_morph_many_paginator_keeps_parent_and_type_scope` exercises the
public GraphQL HTTP seam with SQLite and registered models. It adapts only the PAGINATOR envelope, adding
ordered second-page data/total assertions and same-key/different-type plus unrelated-parent fixtures.
The PHP method's SIMPLE branch is not ported. PHP was consulted, not executed.
`relations.rs::morph_many_simple_and_connection_pagination_keep_parent_and_type_scope` is a native test of the
SIMPLE and CONNECTION envelopes with the same fixtures.
Partial native controls in `relations.rs::morph_many_paginator_defaults_and_limits_follow_directive_then_config`
cover directive/config defaults and limits, null fallback, negative amounts and the named `Comment.visible`
scope on data and totals. These are Rust controls, not PHP ports or full PHP parity; `first: 0` is not
covered by this durable test. See [NOTICE](../NOTICE) for the preserved upstream copyright and MIT license.

## Native output rename characterization (not PHP ports)

Implementation references consulted, not executed: nuwave/lighthouse v6.77.1
[`RenameDirective::resolveField`](https://github.com/nuwave/lighthouse/blob/66fcd2d85abd64891ffed227ab884c2ce174ed7f/src/Schema/Directives/RenameDirective.php)
and Laravel [`data_get`](https://github.com/laravel/framework/blob/7129f8a374a0fa604800440050edb827a3d9113e/src/Illuminate/Collections/helpers.php).
No PHP code was copied. These native GraphQL HTTP tests are not upstream test ports or full `data_get` parity:

- `queries.rs::rename_reads_nested_object_instead_of_dotted_literal_key`: nested value wins a literal-key collision.
- `queries.rs::rename_reads_nested_object_through_field_middleware`: the same lookup through observed middleware.
- `queries.rs::rename_object_path_controls_with_and_without_middleware`: deeper paths, missing/literal-only keys,
  null/scalar intermediates and null leaves, plus ordinary renaming and a response alias on both paths.

Traversal is JSON object-only; array indexing and PHP special path tokens are outside this contract.

## Native custom where operators (not PHP ports)

Native design informed by nuwave/lighthouse v6.77.1, commit **`66fcd2d85abd64891ffed227ab884c2ce174ed7f`**,
[`Operator.php`](https://github.com/nuwave/lighthouse/blob/66fcd2d85abd64891ffed227ab884c2ce174ed7f/src/WhereConditions/Operator.php)
and [`SQLOperator.php`](https://github.com/nuwave/lighthouse/blob/66fcd2d85abd64891ffed227ab884c2ce174ed7f/src/WhereConditions/SQLOperator.php).
Implementation sources were consulted, not executed or copied; these tests are not upstream test ports.

- `core.rs::registered_where_operator_translates_leaf_value` and
  `registered_where_operator_supplies_generated_enum`: typed translation and generated exposure.
- `core.rs::registered_where_operators_reject_*`: invalid/reserved/duplicate names, native conflicts and final-AST validation.
- `core.rs::registered_where_operator_alias_and_default_controls`,
  `registered_where_operator_runtime_value_and_error_controls` and
  `registered_where_operator_instance_and_handler_controls`: aliases/defaults, missing/null, errors and handler precedence.
- `core.rs::registered_where_operator_source_enum_and_registration_scope_controls` and
  `registered_where_operator_does_not_activate_unused_schemas`: source enums and registration scope.
- `advanced.rs::registered_where_operator_preserves_nested_related_and_paginated_constraints`: SQLite nested/related
  conditions, scopes, ordering, filtered pagination, callback errors and HAS-count rejection; not PostgreSQL or full PHP parity.

## Native pagination resolvers (not PHP ports)

Implementation reference: nuwave/lighthouse v6.77.1, commit **`66fcd2d85abd64891ffed227ab884c2ce174ed7f`**,
[`PaginateDirective::resolveField` and directive definition](https://github.com/nuwave/lighthouse/blob/66fcd2d85abd64891ffed227ab884c2ce174ed7f/src/Pagination/PaginateDirective.php).
PHP was consulted, not executed or copied. Rust callbacks return ready JSON envelopes, not PHP paginator objects;
these native `queries.rs` tests are not upstream test ports or PHP parity claims:

- `paginate_resolver_returns_its_envelope_without_model_queries` and
  `paginate_resolver_preserves_already_paged_styles_and_totals_without_reads`: ready envelopes and no automatic
  pagination reads across the three styles; query counters exclude callback-owned I/O and setup.
- `paginate_resolver_lookup_is_checked_at_build_time`, `paginate_resolver_rejects_model_and_builder_conflicts`,
  `paginate_resolver_rejects_ignored_query_constraints` and `paginate_resolver_style_admission_does_not_silently_fallback`:
  lookup, incompatible combinations and style admission.
- `paginate_resolver_checks_limits_before_invocation`, `paginate_resolver_zero_invokes_then_normalizes_existing_styles`
  and `paginate_resolver_inherits_native_defaults_and_forwards_page_arguments`: native limits/defaults and zero handling;
  the callback runs before empty normalization, with a readable nonnegative total required for PAGINATOR/CONNECTION
  even when unselected, not for SIMPLE.
- `paginate_resolver_preserves_forwarding_guards_middleware_and_errors` and
  `paginate_resolver_invalid_results_fail_instead_of_falling_back`: callback context, guards, middleware and errors.
- `paginate_resolver_isolates_overlapping_users_arguments_and_aliases`: two barrier-overlapped authenticated
  requests retain distinct users, arguments, response aliases and caller-supplied data/metadata; callback field identity stays `Query.users`.

## Native caller-owned builder enhancement (not PHP ports)

Reference: nuwave/lighthouse v6.79.0, commit **`0f93c06315d3f3fc264c2076721ef194e270b572`**,
[`ResolveInfo::enhanceBuilder`](https://github.com/nuwave/lighthouse/blob/0f93c06315d3f3fc264c2076721ef194e270b572/src/Execution/ResolveInfo.php)
and [`ResolveInfoTest::testApplyArgBuilderDirectives`](https://github.com/nuwave/lighthouse/blob/0f93c06315d3f3fc264c2076721ef194e270b572/tests/Unit/Execution/ResolveInfoTest.php).
PHP source/tests were consulted, not executed or copied. These native `builder_enhancement.rs` and `builder_enhancement_logging.rs` tests cover
restricted additive typed queries, not PHP builder replacement, directive filtering or full enhancement parity:

- `custom_report_enhances_caller_builder_with_explicit_scopes` and
  `custom_report_enhances_caller_builder_for_changed_input`: explicit scope and changed `@eq` input affect rows/counts.
- `enhancement_rebinding_requires_fresh_canonical_provenance` and
  `enhancement_provenance_reconciliation_preserves_no_helper_paths`: canonical registration/rebinding checks,
  with existing non-helper alias paths retained.
- `enhancement_scopes_deletion_and_independent_queries_preserve_caller_state`: named/global scopes,
  soft deletes and independently enhanced count/row queries retain caller constraints, ordering and pagination.
- `enhancement_rejects_unsupported_operations_before_scopes_or_reads` and
  `enhancement_rejects_scope_mutation_and_unknown_columns_before_reads`: unsupported directives, unknown scopes/columns
  and non-additive output reject without subsequent caller reads; trusted callback effects are not rolled back.
- `enhancement_preserves_prepared_spread_rename_and_immutable_scope_arguments` and
  `enhancement_values_preserve_null_omission_defaults_and_bound_json`: finalized scope arguments, input preparation
  and native binding; not universal driver/column value compatibility.
- `enhancement_preserves_native_scope_conventions_and_middleware_forwarding`: native scope payloads and middleware remain separate.
- `enhancement_isolates_overlapping_authenticated_requests_and_aliases`: concurrent invocation/user/argument isolation.
- `enhancement_keeps_admission_guards_and_resolver_overrides_separate`: existing admission, guards and override boundaries.
- `builder_enhancement_logging.rs::enhancement_internal_logs_and_debug_errors_exclude_captured_values`: internal diagnostics omit captured values and column names.
- `enhancement_debug_excludes_private_captured_arguments`: after public arguments are cleared, `ResolveInfo` and
  clone Debug output omit privately captured values; public arguments remain visible when present.
- `enhancement_qualifies_only_canonical_columns_on_joined_model_queries`: caller joins survive; appended columns use the canonical table.
- `enhancement_rejects_nonspread_recursive_eq_before_scopes_or_reads` and
  `enhancement_preserves_recursive_plain_inputs_and_shared_input_types`: recursive plain inputs remain valid,
  while non-spread nested builder directives reject before scope callbacks or reads.

## Native handler characterization (not PHP ports)

- `core.rs::where_conditions_rejects_unknown_handler_at_schema_build`,
  `where_conditions_rejects_malformed_explicit_handlers` and `where_conditions_validates_handlers_after_ast_changes`
  cover exact-name lookup and final-schema handler validation.
- `core.rs::where_conditions_preserves_omitted_null_and_default_values` covers omitted input, explicit null,
  argument defaults and unchanged built-in handling.
- `advanced.rs::where_conditions_handler_preserves_scopes_order_and_filtered_pagination` characterizes the Laravel
  integration: existing argument/field constraints, named/global scopes, ordering and filtered pagination totals/pages.
  It is separate from the v6.77.1 handler adaptation above, not additional PHP-suite parity.
