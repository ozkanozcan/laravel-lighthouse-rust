# PHP-to-Rust test mapping

Oracle: **nuwave/lighthouse v6.72.5**, commit **`574cdcfe20331cb8bb8c3a82288a3d78f9656561`**.
PHP sources were consulted, not executed; these are selected contract adaptations, not full-suite parity.
Original copyright and MIT notices remain in adapted test files and [NOTICE](../NOTICE).

| PHP source and method | Rust destination | Adaptation |
|---|---|---|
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
