<?php declare(strict_types=1);

namespace Compatibility;

final class MutationCases
{
    /**
     * @return array<string, array{
     *     request: array{query: string, variables: array},
     *     ids: list<string>,
     *     deleted: list<int>,
     *     rustDeleted?: list<int>,
     *     rustError?: string
     * }>
     */
    public static function softDeletesAndRestores(): array
    {
        $deleteNotes = <<<'GRAPHQL'
            mutation DeleteNotes($ids: [ID!]!, $take: Int) {
                notes: deleteNotes(ids: $ids, take: $take) { id }
            }
            GRAPHQL;

        $restoreNotes = <<<'GRAPHQL'
            mutation RestoreNotes($ids: [ID!]!, $take: Int) {
                notes: restoreNotes(ids: $ids, take: $take) { id }
            }
            GRAPHQL;

        $deleteNotesByTitle = <<<'GRAPHQL'
            mutation DeleteNotesByTitle($ids: [ID!]) {
                notes: deleteNotesByTitle(ids: $ids, title: "Active note twenty-two") { id }
            }
            GRAPHQL;

        $restoreNotesByTitle = <<<'GRAPHQL'
            mutation RestoreNotesByTitle($ids: [ID!]) {
                notes: restoreNotesByTitle(ids: $ids, title: "Deleted note fifty-five") { id }
            }
            GRAPHQL;

        return [
            'Delete the two selected notes' => [
                'request' => [
                    'query' => $deleteNotes,
                    'variables' => ['ids' => ['11', '22']],
                ],
                'ids' => ['22', '11'],
                'deleted' => [11, 22, 33, 55, 66],
            ],
            'Limited delete returns one ID (PHP deletes both matches, Rust deletes one)' => [
                'request' => [
                    'query' => $deleteNotes,
                    'variables' => ['ids' => ['11', '22'], 'take' => 1],
                ],
                'ids' => ['22'],
                'deleted' => [11, 22, 33, 55, 66],
                'rustDeleted' => [22, 33, 55, 66],
            ],
            'Restore the two selected notes' => [
                'request' => [
                    'query' => $restoreNotes,
                    'variables' => ['ids' => ['33', '55']],
                ],
                'ids' => ['55', '33'],
                'deleted' => [66],
            ],
            'Limited restore returns one ID (PHP restores both matches, Rust restores one)' => [
                'request' => [
                    'query' => $restoreNotes,
                    'variables' => ['ids' => ['33', '55'], 'take' => 1],
                ],
                'ids' => ['55'],
                'deleted' => [66],
                'rustDeleted' => [33, 66],
            ],
            'Delete nothing for an empty list of keys' => [
                'request' => [
                    'query' => $deleteNotes,
                    'variables' => ['ids' => []],
                ],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],
            'Delete with a zero limit returns no IDs (PHP deletes both matches, Rust deletes none)' => [
                'request' => [
                    'query' => $deleteNotes,
                    'variables' => ['ids' => ['11', '22'], 'take' => 0],
                ],
                'ids' => [],
                'deleted' => [11, 22, 33, 55, 66],
                'rustDeleted' => [33, 55, 66],
            ],
            'Restore with a zero limit returns no IDs (PHP restores both matches, Rust restores none)' => [
                'request' => [
                    'query' => $restoreNotes,
                    'variables' => ['ids' => ['33', '55'], 'take' => 0],
                ],
                'ids' => [],
                'deleted' => [66],
                'rustDeleted' => [33, 55, 66],
            ],

            'Delete by title within the selected IDs' => [
                'request' => ['query' => $deleteNotesByTitle, 'variables' => ['ids' => ['11', '22']]],
                'ids' => ['22'],
                'deleted' => [22, 33, 55, 66],
            ],
            'Delete by title with omitted IDs (PHP deletes the match, Rust rejects the mutation)' => [
                'request' => ['query' => $deleteNotesByTitle, 'variables' => []],
                'ids' => ['22'],
                'deleted' => [22, 33, 55, 66],
                'rustError' => 'Provide a key for this mutation.',
            ],
            'Delete by title with null IDs matches nothing' => [
                'request' => ['query' => $deleteNotesByTitle, 'variables' => ['ids' => null]],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],
            'Delete by title with an empty ID list matches nothing' => [
                'request' => ['query' => $deleteNotesByTitle, 'variables' => ['ids' => []]],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],
            'Delete by title with a disjoint ID list matches nothing' => [
                'request' => ['query' => $deleteNotesByTitle, 'variables' => ['ids' => ['11']]],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],

            'Restore by title within the selected IDs' => [
                'request' => ['query' => $restoreNotesByTitle, 'variables' => ['ids' => ['33', '55']]],
                'ids' => ['55'],
                'deleted' => [33, 66],
            ],
            'Restore by title with omitted IDs (PHP restores the match, Rust rejects the mutation)' => [
                'request' => ['query' => $restoreNotesByTitle, 'variables' => []],
                'ids' => ['55'],
                'deleted' => [33, 66],
                'rustError' => 'Provide a key for this mutation.',
            ],
            'Restore by title with null IDs matches nothing' => [
                'request' => ['query' => $restoreNotesByTitle, 'variables' => ['ids' => null]],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],
            'Restore by title with an empty ID list matches nothing' => [
                'request' => ['query' => $restoreNotesByTitle, 'variables' => ['ids' => []]],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],
            'Restore by title with a disjoint ID list matches nothing' => [
                'request' => ['query' => $restoreNotesByTitle, 'variables' => ['ids' => ['33']]],
                'ids' => [],
                'deleted' => [33, 55, 66],
            ],
        ];
    }

    /**
     * @return array<string, array{
     *     request: array{query: string, variables: array},
     *     ids: list<string>,
     *     removed: list<int>,
     *     rustRemoved?: list<int>
     * }>
     */
    public static function forceDeletes(): array
    {
        $forceDeleteNotes = <<<'GRAPHQL'
            mutation ForceDeleteNotes($ids: [ID!]!, $take: Int) {
                notes: forceDeleteNotes(ids: $ids, take: $take) { id }
            }
            GRAPHQL;

        $forceDeleteNotesByIds = <<<'GRAPHQL'
            mutation ForceDeleteNotesByIds($trashed: Trashed) {
                notes: forceDeleteNotesByIds(ids: [22, 33], trashed: $trashed) { id }
            }
            GRAPHQL;

        $forceDeleteWithoutScope = <<<'GRAPHQL'
            mutation ForceDeleteWithoutScope($trashed: Trashed) {
                notes: forceDeleteNotesByIds(ids: [22, 33], trashed: $trashed, unscoped: true) { id }
            }
            GRAPHQL;

        $forceDeleteFilteredNotes = <<<'GRAPHQL'
            mutation ForceDeleteFilteredNotes($mode: Trashed, $trashed: Trashed) {
                notes: forceDeleteFilteredNotes(ids: [22, 33], mode: $mode, trashed: $trashed) { id }
            }
            GRAPHQL;

        return [
            'Force delete an active note and a soft-deleted note' => [
                'request' => [
                    'query' => $forceDeleteNotes,
                    'variables' => ['ids' => ['22', '33']],
                ],
                'ids' => ['33', '22'],
                'removed' => [22, 33],
            ],
            'Force delete nothing for an empty list of keys' => [
                'request' => [
                    'query' => $forceDeleteNotes,
                    'variables' => ['ids' => []],
                ],
                'ids' => [],
                'removed' => [],
            ],
            'Limited force delete returns one ID (PHP removes both matches, Rust removes one)' => [
                'request' => [
                    'query' => $forceDeleteNotes,
                    'variables' => ['ids' => ['22', '33'], 'take' => 1],
                ],
                'ids' => ['33'],
                'removed' => [22, 33],
                'rustRemoved' => [33],
            ],
            'Force delete with a zero limit returns no IDs (PHP removes both matches, Rust removes none)' => [
                'request' => [
                    'query' => $forceDeleteNotes,
                    'variables' => ['ids' => ['22', '33'], 'take' => 0],
                ],
                'ids' => [],
                'removed' => [22, 33],
                'rustRemoved' => [],
            ],

            '@forceDelete uses the WITHOUT default when trashed is absent' => [
                'request' => [
                    'query' => 'mutation { notes: forceDeleteNotesByIds(ids: [22, 33]) { id } }',
                    'variables' => [],
                ],
                'ids' => ['22'],
                'removed' => [22],
            ],
            '@forceDelete uses the WITHOUT default with an omitted variable' => [
                'request' => ['query' => $forceDeleteNotesByIds, 'variables' => []],
                'ids' => ['22'],
                'removed' => [22],
            ],
            '@forceDelete with explicit null removes both matching notes' => [
                'request' => ['query' => $forceDeleteNotesByIds, 'variables' => ['trashed' => null]],
                'ids' => ['33', '22'],
                'removed' => [22, 33],
            ],
            '@forceDelete removes only the active note for WITHOUT' => [
                'request' => ['query' => $forceDeleteNotesByIds, 'variables' => ['trashed' => 'WITHOUT']],
                'ids' => ['22'],
                'removed' => [22],
            ],
            '@forceDelete removes both matching notes for WITH' => [
                'request' => ['query' => $forceDeleteNotesByIds, 'variables' => ['trashed' => 'WITH']],
                'ids' => ['33', '22'],
                'removed' => [22, 33],
            ],
            '@forceDelete removes only the soft-deleted note for ONLY' => [
                'request' => ['query' => $forceDeleteNotesByIds, 'variables' => ['trashed' => 'ONLY']],
                'ids' => ['33'],
                'removed' => [33],
            ],
            '@forceDelete keeps the WITHOUT default when SoftDeletingScope is disabled' => [
                'request' => ['query' => $forceDeleteWithoutScope, 'variables' => []],
                'ids' => ['22'],
                'removed' => [22],
            ],
            '@forceDelete keeps explicit WITHOUT when SoftDeletingScope is disabled' => [
                'request' => ['query' => $forceDeleteWithoutScope, 'variables' => ['trashed' => 'WITHOUT']],
                'ids' => ['22'],
                'removed' => [22],
            ],
            '@forceDelete uses the ONLY default with an omitted variable and no @whereKey' => [
                'request' => [
                    'query' => <<<'GRAPHQL'
                        mutation ($trashed: Trashed) {
                            notes: forceDeleteNotesByLabel(label: "blue", trashed: $trashed) { id }
                        }
                        GRAPHQL,
                    'variables' => [],
                ],
                'ids' => ['33'],
                'removed' => [33],
            ],
            '@forceDelete keeps an explicit ONLY filter alongside the WITH default' => [
                'request' => ['query' => $forceDeleteFilteredNotes, 'variables' => ['mode' => 'ONLY']],
                'ids' => ['33'],
                'removed' => [33],
            ],
            '@forceDelete matches nothing when the WITHOUT default and ONLY conflict' => [
                'request' => ['query' => $forceDeleteFilteredNotes, 'variables' => ['trashed' => 'ONLY']],
                'ids' => [],
                'removed' => [],
            ],
        ];
    }

    /**
     * @return array<string, array{
     *     request: array{query: string, variables: array},
     *     ids: list<string>,
     *     removed: list<int>,
     *     rustIds?: list<string>,
     *     rustRemoved?: list<int>
     * }>
     */
    public static function spreadForceDeletes(): array
    {
        // The blue pair is returned in descending ID order. Removed IDs follow the table snapshot.
        $active = ['ids' => ['22'], 'removed' => [22]];
        $trashed = ['ids' => ['33'], 'removed' => [33]];
        $both = ['ids' => ['33', '22'], 'removed' => [22, 33]];
        $neither = ['ids' => [], 'removed' => []];
        // Rust never lets a default select the rows on its own.
        $rustNone = ['rustIds' => [], 'rustRemoved' => []];

        $case = static fn (string $query, array $variables, array $expected): array => [
            'request' => ['query' => $query, 'variables' => $variables],
            ...$expected,
        ];

        $options = <<<'GRAPHQL'
            mutation ($options: NoteVisibility) {
                notes: forceDeleteVisibleNotes(ids: [22, 33], options: $options) { id }
            }
            GRAPHQL;
        $field = <<<'GRAPHQL'
            mutation ($trashed: Trashed) {
                notes: forceDeleteVisibleNotes(ids: [22, 33], options: { trashed: $trashed }) { id }
            }
            GRAPHQL;
        $argumentDefault = <<<'GRAPHQL'
            mutation ($options: NoteVisibility) {
                notes: forceDeleteVisibleNotesByDefault(ids: [22, 33], options: $options) { id }
            }
            GRAPHQL;
        $variableDefault = <<<'GRAPHQL'
            mutation ($trashed: Trashed = ONLY) {
                notes: forceDeleteVisibleNotes(ids: [22, 33], options: { trashed: $trashed }) { id }
            }
            GRAPHQL;
        $visibility = <<<'GRAPHQL'
            mutation ($visibility: NoteVisibility) {
                notes: forceDeleteScopedNotes(ids: [22, 33], scope: { visibility: $visibility }) { id }
            }
            GRAPHQL;
        $nestedField = <<<'GRAPHQL'
            mutation ($trashed: Trashed) {
                notes: forceDeleteScopedNotes(ids: [22, 33], scope: { visibility: { trashed: $trashed } }) { id }
            }
            GRAPHQL;
        $byLabel = <<<'GRAPHQL'
            mutation ($options: NoteVisibility) {
                notes: forceDeleteVisibleNotesByLabel(label: "blue", options: $options) { id }
            }
            GRAPHQL;
        $archived = <<<'GRAPHQL'
            mutation ($options: NoteVisibility) {
                notes: forceDeleteArchivedNotes(ids: [22, 33], options: $options) { id }
            }
            GRAPHQL;
        $archivedInScope = <<<'GRAPHQL'
            mutation ($visibility: NoteVisibility) {
                notes: forceDeleteArchivedNotesInScope(ids: [22, 33], scope: { visibility: $visibility }) { id }
            }
            GRAPHQL;
        $archivedByLabel = <<<'GRAPHQL'
            mutation ($options: NoteDeletionFilter) {
                notes: forceDeleteArchivedNotesByLabel(label: "blue", options: $options) { id }
            }
            GRAPHQL;
        $selection = <<<'GRAPHQL'
            mutation ($options: NoteLabelVisibility) {
                notes: forceDeleteNotesInSelection(ids: [22, 33, 55, 66], options: $options) { id }
            }
            GRAPHQL;
        $selectionByLabel = <<<'GRAPHQL'
            mutation ($label: String) {
                notes: forceDeleteNotesInSelection(ids: [22, 33, 55, 66], options: { label: $label, trashed: WITH }) { id }
            }
            GRAPHQL;
        $selectionByDate = <<<'GRAPHQL'
            mutation ($date: String) {
                notes: forceDeleteNotesInSelection(ids: [22, 33, 55, 66], deletedAt: $date) { id }
            }
            GRAPHQL;
        $idOrFilter = <<<'GRAPHQL'
            mutation ($ids: [ID!]) {
                notes: forceDeleteNotesByIdOrFilter(ids: $ids) { id }
            }
            GRAPHQL;
        $filtered = <<<'GRAPHQL'
            mutation ($filter: NoteFilter) {
                notes: forceDeleteNotesWithFilters(
                    where: { column: ID, operator: IN, value: [22, 33, 66] }
                    options: { filter: $filter, trashed: WITH }
                ) { id }
            }
            GRAPHQL;

        return [
            '@spread skips the field default without an argument' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33]) { id } }', [], $both,
            ),
            '@spread skips the field default for an omitted input variable' => $case($options, [], $both),
            '@spread skips the field default for a null input' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: null) { id } }', [], $both,
            ),
            '@spread applies WITHOUT to an empty input' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: {}) { id } }', [], $active,
            ),
            '@spread applies WITHOUT to an empty object variable' => $case($options, ['options' => (object) []], $active),
            '@spread applies WITHOUT to an omitted field variable' => $case($field, [], $active),
            '@spread keeps an explicit null field' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: { trashed: null }) { id } }', [], $both,
            ),
            '@spread keeps explicit WITH' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: { trashed: WITH }) { id } }', [], $both,
            ),
            '@spread keeps explicit ONLY' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: { trashed: ONLY }) { id } }', [], $trashed,
            ),

            '@spread uses the empty argument default when the argument is absent' => $case(
                'mutation { notes: forceDeleteVisibleNotesByDefault(ids: [22, 33]) { id } }', [], $active,
            ),
            '@spread uses the empty argument default for an omitted variable' => $case($argumentDefault, [], $active),
            '@spread lets null override the empty argument default' => $case($argumentDefault, ['options' => null], $both),
            '@spread applies WITHOUT inside an empty variable default' => $case(
                'mutation ($o: NoteVisibility = {}) { notes: forceDeleteVisibleNotes(ids: [22, 33], options: $o) { id } }',
                [],
                $active,
            ),
            '@spread prefers the variable default ONLY to the field default WITHOUT' => $case($variableDefault, [], $trashed),
            '@spread lets null override both defaults' => $case($variableDefault, ['trashed' => null], $both),
            '@spread lets WITHOUT override the variable default ONLY' => $case(
                $variableDefault, ['trashed' => 'WITHOUT'], $active,
            ),

            'Nested @spread skips defaults for a null scope' => $case(
                'mutation { notes: forceDeleteScopedNotes(ids: [22, 33], scope: null) { id } }', [], $both,
            ),
            'Nested @spread takes the visibility default for an empty scope' => $case(
                'mutation { notes: forceDeleteScopedNotes(ids: [22, 33], scope: {}) { id } }', [], $active,
            ),
            'Nested @spread applies WITHOUT inside explicit empty visibility' => $case(
                'mutation { notes: forceDeleteScopedNotes(ids: [22, 33], scope: { visibility: {} }) { id } }', [], $active,
            ),
            'Nested @spread defaults an omitted visibility variable' => $case($visibility, [], $active),
            'Nested @spread preserves a null visibility variable' => $case($visibility, ['visibility' => null], $both),
            'Nested @spread defaults an omitted field variable' => $case($nestedField, [], $active),
            'Nested @spread preserves a null field variable' => $case($nestedField, ['trashed' => null], $both),
            'Nested @spread applies a supplied ONLY variable' => $case($nestedField, ['trashed' => 'ONLY'], $trashed),

            '@spread defaults an omitted input without @whereKey' => $case($byLabel, [], $active),
            '@spread defaults an omitted field without @whereKey' => $case(
                'mutation ($t: Trashed) { notes: forceDeleteVisibleNotesByLabel(label: "blue", options: { trashed: $t }) { id } }',
                [],
                $active,
            ),
            '@spread keeps the label filter with WITH' => $case($byLabel, ['options' => ['trashed' => 'WITH']], $both),
            '@spread keeps WITHOUT with SoftDeletingScope disabled' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: {}, unscoped: true) { id } }', [], $active,
            ),
            '@spread keeps WITHOUT alongside a direct WITH filter' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: {}, mode: WITH) { id } }', [], $active,
            ),
            '@spread intersects WITHOUT with a direct ONLY filter' => $case(
                'mutation { notes: forceDeleteVisibleNotes(ids: [22, 33], options: {}, mode: ONLY) { id } }', [], $neither,
            ),

            '@spread takes ONLY from the object default when the argument is absent' => $case(
                'mutation { notes: forceDeleteArchivedNotes(ids: [22, 33]) { id } }', [], $trashed,
            ),
            '@spread takes ONLY from the object default for an omitted variable' => $case($archived, [], $trashed),
            '@spread takes WITHOUT from the field when given an empty object' => $case(
                $archived, ['options' => (object) []], $active,
            ),
            '@spread skips the object and field defaults for explicit null' => $case($archived, ['options' => null], $both),
            'Nested @spread takes ONLY from the object default inside an empty scope' => $case(
                'mutation { notes: forceDeleteArchivedNotesInScope(ids: [22, 33], scope: {}) { id } }', [], $trashed,
            ),
            'Nested @spread takes ONLY for an omitted visibility variable' => $case($archivedInScope, [], $trashed),
            'Nested @spread replaces the ONLY default with an empty object' => $case(
                $archivedInScope, ['visibility' => (object) []], $active,
            ),
            '@spread takes ONLY from the object without a field default or @whereKey' => $case($archivedByLabel, [], $trashed),
            '@spread applies no filter to an empty object without a field default' => $case(
                $archivedByLabel, ['options' => (object) []], $both,
            ),

            '@spread combines the ONLY object default with the blue field default' => $case($selection, [], $trashed),
            '@spread with only a default label (PHP removes the match, Rust removes none)' => $case(
                'mutation { notes: forceDeleteNotesInSelection { id } }', [], [...$trashed, ...$rustNone],
            ),
            '@spread combines the default label with a null equality filter' => $case(
                'mutation { notes: forceDeleteNotesInSelection(deletedAt: null, options: { trashed: WITH }) { id } }',
                [],
                $active,
            ),
            '@spread keeps only the blue field default for an empty selection' => $case(
                $selection, ['options' => (object) []], $both,
            ),
            '@spread defaults an omitted label alongside WITH' => $case($selectionByLabel, [], $both),
            '@spread keeps a null label and the ID restriction alongside WITH' => $case(
                $selectionByLabel, ['label' => null], ['ids' => ['55'], 'removed' => [55]],
            ),
            '@spread keeps a supplied label and the ID restriction alongside WITH' => $case(
                $selectionByLabel, ['label' => 'green'], ['ids' => ['66'], 'removed' => [66]],
            ),
            '@spread keeps ONLY when the adjacent equality variable is omitted' => $case($selectionByDate, [], $trashed),
            '@spread combines ONLY with an explicit null equality variable' => $case(
                $selectionByDate, ['date' => null], $neither,
            ),
            '@spread applies the supplied date alongside ONLY' => $case(
                $selectionByDate, ['date' => '2025-03-03 11:15:00'], $neither,
            ),
            '@spread keeps the blue label for a single ID passed to @in' => $case($idOrFilter, ['ids' => 55], $neither),
            '@spread keeps the same restriction for a one-item ID list' => $case($idOrFilter, ['ids' => [55]], $neither),
            '@spread matches a blue note for a single ID passed to @in' => $case($idOrFilter, ['ids' => 33], $trashed),
            '@spread with a selector only in the object default (PHP removes the match, Rust removes none)' => $case(
                'mutation { notes: forceDeleteGreenNotes { id } }',
                [],
                ['ids' => ['44'], 'removed' => [44], ...$rustNone],
            ),
            '@spread with an omitted variable and a default selector (PHP removes the match, Rust removes none)' => $case(
                'mutation ($o: NoteLabelVisibility) { notes: forceDeleteGreenNotes(options: $o) { id } }',
                [],
                ['ids' => ['44'], 'removed' => [44], ...$rustNone],
            ),
            '@spread with a default selector and an unannotated ID (PHP ignores the ID, Rust removes none)' => $case(
                'mutation { notes: forceDeleteGreenNotes(id: 22) { id } }',
                [],
                ['ids' => ['44'], 'removed' => [44], ...$rustNone],
            ),

            'Nested @spread narrows @in with both the label and tag defaults' => $case(
                'mutation { notes: forceDeleteNotesWithFilters(ids: [22, 33, 66]) { id } }', [], $active,
            ),
            'Nested @spread applies both defaults to @whereConditions for an omitted filter' => $case(
                $filtered, [], $active,
            ),
            'Nested @spread skips both defaults for an explicit null filter' => $case(
                $filtered, ['filter' => null], ['ids' => ['66', '33', '22'], 'removed' => [22, 33, 66]],
            ),
            'Nested @spread keeps the default label when the tag changes' => $case(
                $filtered, ['filter' => ['tag' => 'rust']], $trashed,
            ),
        ];
    }
}
