<?php declare(strict_types=1);

namespace Compatibility;

final class FilterCases
{
    /**
     * @return array<string, array{
     *     request: array{query: string, variables: array},
     *     notes: list<array{
     *         id: string,
     *         label: ?string,
     *         comments?: list<array{id: string}>,
     *         preloadedComments?: list<array{noteId: string}>,
     *     }>,
     *     rustNotes?: list<array{id: string, label: ?string}>,
     *     phpError?: string,
     * }>
     */
    public static function all(): array
    {
        $unlabeled = ['id' => '11', 'label' => null];
        $blue = ['id' => '22', 'label' => 'blue'];
        $deletedBlue = ['id' => '33', 'label' => 'blue'];
        $green = ['id' => '44', 'label' => 'green'];
        $deletedUnlabeled = ['id' => '55', 'label' => null];
        $deletedGreen = ['id' => '66', 'label' => 'green'];
        $all = [$unlabeled, $blue, $green];
        $labeled = [$blue, $green];
        $withTrashed = [$unlabeled, $blue, $deletedBlue, $green, $deletedUnlabeled, $deletedGreen];
        $onlyTrashed = [$deletedBlue, $deletedUnlabeled, $deletedGreen];

        $nullFilters = <<<'GRAPHQL'
            query Notes($isNull: Boolean, $isNotNull: Boolean) {
                notes(labelIsNull: $isNull, labelIsNotNull: $isNotNull) { id label }
            }
            GRAPHQL;
        $listFilters = <<<'GRAPHQL'
            query Notes($labels: [String!], $excluded: [String!]) {
                notes(labels: $labels, excludedLabels: $excluded) { id label }
            }
            GRAPHQL;
        $withDefault = 'query ($isNull: Boolean = true) { notes(labelIsNull: $isNull) { id label } }';
        $byLabel = 'query ($label: String) { notes(label: $label) { id label } }';
        $notLabel = 'query ($label: String) { notes(notLabel: $label) { id label } }';
        $ignoreNull = 'query ($label: String) { notes(optionalLabel: $label) { id label } }';
        $afterId = 'query ($id: Int) { notes(afterId: $id) { id label } }';
        $titlePattern = 'query ($pattern: String) { notes(titlePattern: $pattern) { id label } }';
        $titleContains = 'query ($text: String) { notes(titleContains: $text) { id label } }';
        $idRange = 'query ($range: NoteIdRange) { notes(idRange: $range) { id label } }';
        $outsideIdRange = 'query ($range: NoteIdRange) { notes(outsideIdRange: $range) { id label } }';
        $hasComments = 'query ($filter: WhereConditions) { notes(hasComments: $filter) { id label } }';
        $byKey = 'query ($ids: [ID!]) { notes: notesWithLabel(ids: $ids) { id label } }';
        $byTrashed = 'query ($trashed: Trashed = WITH) { notes(trashed: $trashed) { id label } }';
        $scopedNotes = 'query ($label: String) { notes: scopedNotes(label: $label) { id label } }';
        $notesByIds = 'query ($ids: [ID!]) { notes: notesByIds(ids: $ids) { id label } }';
        $notesByTitle = 'query ($pattern: String) { notes: notesByTitle(pattern: $pattern) { id label } }';
        $notesByNullLabel = 'query ($isNull: Boolean) { notes: notesByNullLabel(isNull: $isNull) { id label } }';
        $limitedNotes = 'query ($take: Int) { notes: limitedNotes(take: $take) { id label } }';
        $orderedNotes = 'query ($order: [OrderByClause!]) { notes: orderedNotes(orderBy: $order) { id label } }';
        $notesByScope = 'query ($unscoped: Boolean) { notes: notesByScope(unscoped: $unscoped) { id label } }';
        $notesByDeletion = 'query ($trashed: Trashed) { notes: notesByDeletion(trashed: $trashed) { id label } }';
        $searchedNotes = 'query ($term: String) { notes: searchedNotes(term: $term) { id label } }';
        $notesByTag = 'query ($tag: String) { notes: notesByTag(tag: $tag) { id label } }';
        $builtNotes = 'query ($label: String) { notes: builtNotes(label: $label) { id label } }';
        $filteredNotes = 'query ($where: WhereConditions) { notes: filteredNotes(where: $where) { id label } }';
        $noteReport = 'query ($label: String) { notes: noteReport(label: $label) { id label } }';
        $notesByFilter = 'query ($filter: NoteFilter) { notes: notesByFilter(filter: $filter) { id label } }';
        $directLabel = 'query ($label: String) { notes: notesByFilter(filter: {}, label: $label) { id label } }';
        $filteredReport = 'query ($filter: ReportFilter) { notes: filteredNoteReport(filter: $filter) { id label } }';
        $notesByFilterFields = <<<'GRAPHQL'
            query ($label: String, $tag: String) {
                notes: notesByFilter(filter: { label: $label, tag: $tag }) { id label }
            }
            GRAPHQL;

        $case = static fn (string $query, array $variables, array $notes): array => [
            'request' => ['query' => $query, 'variables' => $variables],
            'notes' => $notes,
        ];

        $withComments = [
            $unlabeled + ['comments' => [['id' => '104'], ['id' => '101']]],
            $blue + ['comments' => [['id' => '103'], ['id' => '102']]],
            $green + ['comments' => []],
        ];

        return [
            'Omitting both null filters returns all active notes' => $case($nullFilters, [], $all),
            '@whereNull with true selects unlabeled notes' => $case($nullFilters, ['isNull' => true], [$unlabeled]),
            '@whereNull with false selects labeled notes' => $case($nullFilters, ['isNull' => false], $labeled),
            '@whereNull ignores null' => $case($nullFilters, ['isNull' => null], $all),
            '@whereNotNull with true selects labeled notes' => $case($nullFilters, ['isNotNull' => true], $labeled),
            '@whereNotNull with false selects unlabeled notes' => $case($nullFilters, ['isNotNull' => false], [$unlabeled]),
            '@whereNotNull ignores null' => $case($nullFilters, ['isNotNull' => null], $all),
            'Conflicting null filters match nothing' => $case($nullFilters, ['isNull' => true, 'isNotNull' => true], []),
            'An omitted variable uses its default' => $case($withDefault, [], [$unlabeled]),
            'An explicit null overrides the default' => $case($withDefault, ['isNull' => null], $all),

            '@softDeletes WITHOUT returns active notes' => $case($byTrashed, ['trashed' => 'WITHOUT'], $all),
            '@softDeletes ONLY returns deleted notes' => $case($byTrashed, ['trashed' => 'ONLY'], $onlyTrashed),
            '@softDeletes defaults to WITH when the variable declares it' => $case($byTrashed, [], $withTrashed),
            '@softDeletes explicit null overrides the WITH default' => $case($byTrashed, ['trashed' => null], $all),
            '@softDeletes WITH includes both notes matching @eq' => $case(
                '{ notes(trashed: WITH, label: "blue") { id label } }',
                [],
                [$blue, $deletedBlue],
            ),
            '@softDeletes ONLY respects @whereKey and the fixed @whereNotNull filter' => $case(
                '{ notes: notesWithLabel(ids: [22, 33, 55], trashed: ONLY) { id label } }',
                [],
                [$deletedBlue],
            ),

            '@withoutGlobalScopes without an argument keeps SoftDeletingScope' => $case(
                '{ notes: notesByScope { id label } }', [], $all,
            ),
            '@withoutGlobalScopes with an omitted variable keeps SoftDeletingScope' => $case($notesByScope, [], $all),
            '@withoutGlobalScopes with null keeps SoftDeletingScope' => $case($notesByScope, ['unscoped' => null], $all),
            '@withoutGlobalScopes with false keeps SoftDeletingScope' => $case($notesByScope, ['unscoped' => false], $all),
            '@withoutGlobalScopes with a true variable removes SoftDeletingScope' => $case(
                $notesByScope, ['unscoped' => true], $withTrashed,
            ),
            '@withoutGlobalScopes with a true literal removes SoftDeletingScope' => $case(
                '{ notes: notesByScope(unscoped: true) { id label } }', [], $withTrashed,
            ),

            '@eq with null selects unlabeled notes' => $case($byLabel, ['label' => null], [$unlabeled]),
            'Omitting the @eq variable applies no filter' => $case($byLabel, [], $all),
            '@eq matches the given label' => $case($byLabel, ['label' => 'blue'], [$blue]),
            '@neq excludes matching and null labels' => $case($notLabel, ['label' => 'blue'], [$green]),
            '@neq with null selects labeled notes' => $case($notLabel, ['label' => null], $labeled),
            '@where with ignoreNull skips null' => $case($ignoreNull, ['label' => null], $all),
            '@where with ignoreNull still matches a label' => $case($ignoreNull, ['label' => 'blue'], [$blue]),
            '@where with > selects only higher IDs' => $case($afterId, ['id' => 22], [$green]),

            '@like treats % as a wildcard' => $case($titlePattern, ['pattern' => 'Active%'], [$unlabeled, $blue]),
            '@like treats _ as a wildcard' => $case($titlePattern, ['pattern' => 'Active note _leven'], [$unlabeled]),
            '@like with a template matches a title fragment' => $case($titleContains, ['text' => 'twenty'], [$blue]),
            '@like with a template and % matches no titles' => $case($titleContains, ['text' => '%'], []),
            '@like with a template and _ matches no titles' => $case($titleContains, ['text' => '_'], []),
            '@like with a template ignores null' => $case($titleContains, ['text' => null], $all),
            '@like and @where narrow the results together' => $case(
                '{ notes(afterId: 11, titlePattern: "Active%") { id label } }', [], [$blue],
            ),

            '@whereBetween includes both endpoints' => $case(
                $idRange, ['range' => ['from' => 22, 'to' => 44]], [$blue, $green],
            ),
            '@whereBetween matches a note inside the range' => $case(
                $idRange, ['range' => ['from' => 12, 'to' => 43]], [$blue],
            ),
            '@whereBetween with reversed bounds matches nothing' => $case(
                $idRange, ['range' => ['from' => 44, 'to' => 22]], [],
            ),
            '@whereBetween ignores a null range' => $case($idRange, ['range' => null], $all),

            '@whereNotBetween excludes both endpoints' => $case(
                $outsideIdRange, ['range' => ['from' => 22, 'to' => 44]], [$unlabeled],
            ),
            '@whereNotBetween keeps notes on both sides of the range' => $case(
                $outsideIdRange, ['range' => ['from' => 12, 'to' => 43]], [$unlabeled, $green],
            ),
            '@whereNotBetween with reversed bounds keeps all active notes' => $case(
                $outsideIdRange, ['range' => ['from' => 44, 'to' => 22]], $all,
            ),
            '@whereNotBetween ignores a null range' => $case($outsideIdRange, ['range' => null], $all),
            '@whereNotBetween skips an omitted range variable' => $case($outsideIdRange, [], $all),

            '@whereHasConditions skips an omitted filter variable' => $case($hasComments, [], $all),
            '@whereHasConditions ignores a null filter' => $case($hasComments, ['filter' => null], $all),
            '@whereHasConditions with an empty object selects notes with comments' => $case(
                $hasComments, ['filter' => (object) []], [$unlabeled, $blue],
            ),
            '@whereHasConditions matches a comment by ID' => $case(
                $hasComments, ['filter' => ['column' => 'id', 'operator' => 'EQ', 'value' => 103]], [$blue],
            ),
            '@whereHasConditions with no matching comments returns no notes' => $case(
                $hasComments, ['filter' => ['column' => 'id', 'operator' => 'GT', 'value' => 104]], [],
            ),
            '@whereHasConditions returns each note once when several comments match' => $case(
                $hasComments, ['filter' => ['column' => 'id', 'operator' => 'IN', 'value' => [102, 103]]], [$blue],
            ),

            'Omitting IDs keeps the fixed @whereNotNull filter' => $case($byKey, [], $labeled),
            '@whereKey with null matches nothing' => $case($byKey, ['ids' => null], []),
            '@whereKey with an empty list matches nothing' => $case($byKey, ['ids' => []], []),
            '@whereKey narrows the labeled notes' => $case($byKey, ['ids' => ['11', '22', '33']], [$blue]),

            '@in matches both labels in a variable' => $case($listFilters, ['labels' => ['green', 'blue']], $labeled),
            '@notIn excludes both labels in a variable' => $case($listFilters, ['excluded' => ['blue', 'green']], []),
            '@in accepts a scalar for a list variable' => $case($listFilters, ['labels' => 'blue'], [$blue]),
            '@notIn accepts a scalar for a list variable' => $case($listFilters, ['excluded' => 'blue'], [$green]),

            '@notIn removes one of two labels selected by @in' => $case(
                $listFilters, ['labels' => ['blue', 'green'], 'excluded' => ['blue']], [$green],
            ),
            '@notIn removes the only label selected by @in' => $case(
                $listFilters, ['labels' => ['blue'], 'excluded' => ['blue']], [],
            ),
            '@notIn still applies when @in is null' => $case(
                $listFilters, ['labels' => null, 'excluded' => ['blue']], [$green],
            ),
            'An empty @in list matches nothing even with @notIn' => $case(
                $listFilters, ['labels' => [], 'excluded' => ['blue']], [],
            ),
            '@in still applies when @notIn is null' => $case(
                $listFilters, ['labels' => ['green'], 'excluded' => null], [$green],
            ),
            '@in still applies when the @notIn list is empty' => $case(
                $listFilters, ['labels' => ['green'], 'excluded' => []], [$green],
            ),

            // Use literals on a field without @whereKey, which has its own list coercion.
            '@in ignores null' => $case('{ notes(labels: null) { id label } }', [], $all),
            '@in with an empty list matches nothing' => $case('{ notes(labels: []) { id label } }', [], []),
            '@in accepts a single value' => $case('{ notes(labels: "blue") { id label } }', [], [$blue]),
            '@in accepts a one-item list' => $case('{ notes(labels: ["blue"]) { id label } }', [], [$blue]),

            '@notIn ignores null' => $case('{ notes(excludedLabels: null) { id label } }', [], $all),
            '@notIn with an empty list matches all' => $case('{ notes(excludedLabels: []) { id label } }', [], $all),
            '@notIn accepts a single value' => $case('{ notes(excludedLabels: "blue") { id label } }', [], [$green]),
            '@notIn accepts a one-item list' => $case('{ notes(excludedLabels: ["blue"]) { id label } }', [], [$green]),

            '@orderBy sorts comments within each note' => $case(
                '{ notes { id label comments { id } } }', [], $withComments,
            ),
            '@lazyLoad preserves @orderBy on comments within each note' => $case(
                '{ notes: notesWithComments { id label comments { id } } }', [], $withComments,
            ),

            // The preloaded relation has no guaranteed order. Check its parent IDs instead.
            '@lazyLoad exposes the preloaded comments for each note through @rename' => $case(
                '{ notes: notesWithComments { id label comments { id } preloadedComments { noteId } } }',
                [],
                [
                    $withComments[0] + ['preloadedComments' => [['noteId' => '11'], ['noteId' => '11']]],
                    $withComments[1] + ['preloadedComments' => [['noteId' => '22'], ['noteId' => '22']]],
                    $withComments[2] + ['preloadedComments' => []],
                ],
            ),

            '@scope skips an absent argument' => $case('{ notes: scopedNotes { id label } }', [], $all),
            '@scope skips the filter with an omitted variable' => $case($scopedNotes, [], $all),
            '@scope with explicit null selects unlabeled notes' => $case($scopedNotes, ['label' => null], [$unlabeled]),
            '@scope matches the given label' => $case($scopedNotes, ['label' => 'blue'], [$blue]),

            '@in uses the schema default without an argument' => $case(
                '{ notes: notesByIds { id label } }', [], [$blue],
            ),
            '@in uses the schema default with an omitted variable' => $case($notesByIds, [], [$blue]),
            '@in with explicit null clears the schema default' => $case($notesByIds, ['ids' => null], $all),
            '@in overrides the schema default with the given IDs' => $case($notesByIds, ['ids' => ['44']], [$green]),

            '@like uses the schema default without an argument' => $case(
                '{ notes: notesByTitle { id label } }', [], [$unlabeled, $blue],
            ),
            '@like uses the schema default with an omitted variable' => $case($notesByTitle, [], [$unlabeled, $blue]),
            '@like with explicit null clears the schema default' => $case($notesByTitle, ['pattern' => null], $all),
            '@like overrides the schema default with the given pattern' => $case(
                $notesByTitle, ['pattern' => 'Control%'], [$green],
            ),

            '@whereNull uses the schema default without an argument' => $case(
                '{ notes: notesByNullLabel { id label } }', [], [$unlabeled],
            ),
            '@whereNull uses the schema default with an omitted variable' => $case($notesByNullLabel, [], [$unlabeled]),
            '@whereNull with explicit null clears the schema default' => $case($notesByNullLabel, ['isNull' => null], $all),
            '@whereNull overrides the schema default with false' => $case($notesByNullLabel, ['isNull' => false], $labeled),

            '@limit uses the schema default without an argument' => $case(
                '{ notes: limitedNotes { id label } }', [], [$unlabeled, $blue],
            ),
            '@limit uses the schema default with an omitted variable' => $case($limitedNotes, [], [$unlabeled, $blue]),
            '@limit with explicit null clears the schema default' => $case($limitedNotes, ['take' => null], $all),
            '@limit overrides the schema default with the given count' => $case($limitedNotes, ['take' => 1], [$unlabeled]),

            '@orderBy uses the schema default without an argument' => $case(
                '{ notes: orderedNotes { id label } }', [], [$green, $blue, $unlabeled],
            ),
            '@orderBy uses the schema default with an omitted variable' => $case(
                $orderedNotes, [], [$green, $blue, $unlabeled],
            ),
            '@orderBy with explicit null errors in PHP and keeps the fixed order in Rust' => $case(
                $orderedNotes, ['order' => null], $all,
            ) + ['phpError' => 'Internal server error'],
            '@orderBy uses the supplied column before the fixed order' => $case(
                $orderedNotes, ['order' => [['column' => 'tags', 'order' => 'ASC']]], [$blue, $unlabeled, $green],
            ),

            '@trashed uses the schema default without an argument' => $case(
                '{ notes: notesByDeletion { id label } }', [], $withTrashed,
            ),
            '@trashed uses the schema default with an omitted variable' => $case($notesByDeletion, [], $withTrashed),
            '@trashed with explicit null returns active notes' => $case($notesByDeletion, ['trashed' => null], $all),
            '@trashed returns only deleted notes when given ONLY' => $case($notesByDeletion, ['trashed' => 'ONLY'], $onlyTrashed),

            '@spread skips input defaults when the argument is absent' => $case(
                '{ notes: notesByFilter { id label } }', [], $all,
            ),
            '@spread skips input defaults with an omitted input variable' => $case($notesByFilter, [], $all),
            '@spread skips input defaults with a null input' => $case($notesByFilter, ['filter' => null], $all),
            '@spread applies field defaults to an empty input object' => $case(
                '{ notes: notesByFilter(filter: {}) { id label } }', [], [$blue],
            ),
            '@spread applies field defaults to an empty object variable' => $case(
                $notesByFilter, ['filter' => (object) []], [$blue],
            ),
            '@spread keeps the field default when a matching direct variable is omitted' => $case(
                $directLabel, [], [$blue],
            ),
            'A direct null takes priority over an @spread default' => $case(
                $directLabel, ['label' => null], [$unlabeled, $blue],
            ),
            '@spread keeps both field defaults with omitted variables' => $case($notesByFilterFields, [], [$blue]),
            '@spread lets explicit null override the label default' => $case(
                $notesByFilterFields, ['label' => null], [$unlabeled],
            ),
            '@spread keeps the tag default with an omitted variable and a supplied label' => $case(
                $notesByFilterFields, ['label' => 'green'], [],
            ),
            '@spread lets a supplied tag override the tag default' => $case(
                $notesByFilterFields, ['tag' => 'rust'], [],
            ),
            'A custom resolver applies the @eq default inside a supplied @spread input' => $case(
                '{ notes: filteredNoteReport(filter: {}) { id label } }', [], [$green],
            ),
            'A custom resolver applies field defaults inside an empty @spread argument default' => $case(
                '{ notes: filteredNoteReport { id label } }', [], [$green],
            ),
            'A custom resolver keeps the empty @spread argument default for an omitted variable' => $case(
                $filteredReport, [], [$green],
            ),
            'A null variable overrides the empty @spread argument default' => $case(
                $filteredReport, ['filter' => null], $all,
            ),
            'A direct @eq argument takes precedence over a matching @spread default' => $case(
                '{ notes: filteredNoteReport(label: "blue", filter: {}) { id label } }', [], [$blue],
            ),

            '@search uses the schema default without an argument' => $case(
                '{ notes: searchedNotes { id label } }', [], [$unlabeled],
            ),
            '@search uses the schema default with an omitted variable' => $case($searchedNotes, [], [$unlabeled]),
            '@search with explicit null skips the search' => $case($searchedNotes, ['term' => null], $all),
            '@search overrides the schema default with the given term' => $case(
                $searchedNotes, ['term' => 'forty'], [$green],
            ),

            '@whereJsonContains uses the schema default without an argument' => $case(
                '{ notes: notesByTag { id label } }', [], [$unlabeled],
            ),
            '@whereJsonContains uses the schema default with an omitted variable' => $case(
                $notesByTag, [], [$unlabeled],
            ),
            '@whereJsonContains with explicit null matches no notes in PHP and all active notes in Rust' => $case(
                $notesByTag, ['tag' => null], [],
            ) + ['rustNotes' => $all],
            '@whereJsonContains overrides the schema default with the given tag' => $case(
                $notesByTag, ['tag' => 'php'], [$unlabeled, $blue],
            ),

            '@builder receives the schema default without an argument' => $case(
                '{ notes: builtNotes { id label } }', [], [$blue],
            ),
            '@builder receives the schema default with an omitted variable' => $case($builtNotes, [], [$blue]),
            '@builder receives explicit null' => $case($builtNotes, ['label' => null], [$unlabeled]),
            '@builder receives the supplied label' => $case($builtNotes, ['label' => 'green'], [$green]),

            '@whereConditions uses the schema default without an argument' => $case(
                '{ notes: filteredNotes { id label } }', [], [$green],
            ),
            '@whereConditions uses the schema default with an omitted variable' => $case($filteredNotes, [], [$green]),
            '@whereConditions with explicit null clears the schema default' => $case(
                $filteredNotes, ['where' => null], $all,
            ),
            '@whereConditions overrides the schema default with the given condition' => $case(
                $filteredNotes, ['where' => ['column' => 'label', 'operator' => 'EQ', 'value' => 'blue']], [$blue],
            ),

            'A custom resolver skips @eq without an argument' => $case('{ notes: noteReport { id label } }', [], $all),
            'A custom resolver skips @eq with an omitted variable' => $case($noteReport, [], $all),
            'A custom resolver applies @eq to explicit null' => $case($noteReport, ['label' => null], [$unlabeled]),
            'A custom resolver applies @eq to the given label' => $case($noteReport, ['label' => 'blue'], [$blue]),
        ];
    }
}
