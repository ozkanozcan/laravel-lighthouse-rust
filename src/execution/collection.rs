//! Collect the active fields of each concrete object after validation (GraphQL §6.3.2).
//!
//! The executor and the resolver both use the same groups that passed conflict validation.
//! The original document stays intact during validation, including branches that will be skipped.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use super::analysis::{self, Fragments};
use super::merging::{self, Budget, CheckedFields};
use crate::engine::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextExecute, NextParseQuery, ResolveInfo,
};
use crate::engine::parser::types::{
    DocumentOperations, ExecutableDocument, Field, FragmentDefinition, FragmentSpread, OperationDefinition, Selection,
    SelectionSet, TypeCondition,
};
use crate::engine::{
    Context, Name, Pos, Positioned, QueryPathSegment, Response, ServerError, ServerResult, Value, Variables,
};
use crate::schema::{Document, Kind};
use crate::selection::{Occurrence, SelectionLookup};
use crate::{Location, SelectionField};

/// Different concrete types can require distinct projections even for a small input document.
/// Bound the work on expanded branches separately from the original query's complexity.
pub(super) const MAX_COLLECTION_WORK: usize = 1_000_000;
type Checked<T> = Result<T, Box<ServerError>>;

/// Root queries complete concurrently; only their final response map needs ordering. The engine
/// already completes nested objects serially, using their actual concrete runtime type.
pub(super) struct RootOrderFactory;

impl ExtensionFactory for RootOrderFactory {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(RootOrder::default())
    }
}

#[derive(Default)]
struct RootOrder {
    parsed: Mutex<Option<(ExecutableDocument, Variables)>>,
}

fn root_order(document: &ExecutableDocument, name: Option<&str>, variables: &Variables) -> HashMap<Name, usize> {
    let mut order = HashMap::new();
    if let Some(operation) = analysis::operation(document, name) {
        analysis::fields(
            &operation.selection_set.node,
            analysis::root_type(operation.ty),
            &document.fragments,
            Some(variables),
            |selected, active| {
                if active.is_some() {
                    let rank = order.len();
                    order
                        .entry(selected.field.node.response_key().node.clone())
                        .or_insert(rank);
                }
            },
        );
    }
    order
}

fn order_root(data: &mut Value, order: &HashMap<Name, usize>) {
    if let Value::Object(fields) = data {
        // Ranks are first active response-key occurrences, not source positions or key names.
        // A stable sort retains any unrecognized keys without changing values or nested objects.
        fields.sort_by_key(|key, _| order.get(key).copied().unwrap_or(usize::MAX));
    }
}

#[crate::engine::async_trait]
impl Extension for RootOrder {
    async fn parse_query(
        &self,
        ctx: &ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: NextParseQuery<'_>,
    ) -> ServerResult<ExecutableDocument> {
        let document = next.run(ctx, query, variables).await?;
        if ctx.data_opt::<Collected>().is_none() {
            *self.parsed.lock().unwrap_or_else(PoisonError::into_inner) = Some((document.clone(), variables.clone()));
        }
        Ok(document)
    }

    async fn execute(
        &self,
        ctx: &ExtensionContext<'_>,
        operation_name: Option<&str>,
        next: NextExecute<'_>,
    ) -> Response {
        let parsed = self.parsed.lock().unwrap_or_else(PoisonError::into_inner).take();
        let order = ctx
            .data_opt::<Collected>()
            .map(|plan| {
                plan.roots
                    .iter()
                    .enumerate()
                    .map(|(rank, field)| (Name::new(field.response_key()), rank))
                    .collect()
            })
            .unwrap_or_else(|| {
                parsed.map_or_else(HashMap::new, |(document, variables)| {
                    root_order(&document, operation_name, &variables)
                })
            });
        // Stay outside null propagation so inserted null fields are ordered too. Never wrap or
        // sequence resolver futures: the engine retains its existing query concurrency.
        let mut response = next.run(ctx, operation_name).await;
        order_root(&mut response.data, &order);
        response
    }
}

/// Ordinary selections are already grouped. Let the engine run them directly, in a single pass.
pub(super) fn needed(schema: &Document, operation: &OperationDefinition, fragments: &Fragments) -> bool {
    // A fragment shares its enclosing object's response keys, even when it is skipped.
    // Before validation, follow each named fragment at most once to bound cycles and repeated spreads.
    let root = &operation.selection_set;
    let mut pending = vec![(analysis::root_type(operation.ty), root, root.pos)];
    let mut opened = HashSet::new();
    let mut keys = HashSet::new();
    while let Some((parent, set, scope)) = pending.pop() {
        for item in &set.node.items {
            match &item.node {
                Selection::Field(field) => {
                    if !keys.insert((scope, &field.node.response_key().node)) {
                        return true;
                    }
                    let children = &field.node.selection_set;
                    if !children.node.items.is_empty() {
                        let child = return_type(schema, parent, &field.node);
                        if matches!(
                            schema.get(child).map(|ty| &ty.kind),
                            Some(Kind::Interface { .. } | Kind::Union { .. })
                        ) {
                            return true;
                        }
                        pending.push((child, children, children.pos));
                    }
                }
                Selection::InlineFragment(fragment) => {
                    if fragment
                        .node
                        .type_condition
                        .as_ref()
                        .is_some_and(|on| on.node.on.node != parent)
                    {
                        return true;
                    }
                    pending.push((parent, &fragment.node.selection_set, scope));
                }
                Selection::FragmentSpread(spread) => {
                    let name = &spread.node.fragment_name.node;
                    let Some(fragment) = fragments.get(name) else {
                        return true;
                    };
                    if !opened.insert(name) || fragment.node.type_condition.node.on.node != parent {
                        return true;
                    }
                    pending.push((parent, &fragment.node.selection_set, scope));
                }
            }
        }
    }
    false
}

fn return_type<'a>(schema: &'a Document, parent: &str, field: &Field) -> &'a str {
    schema
        .get(parent)
        .and_then(|ty| ty.field(&field.name.node))
        .map_or("", |field| field.ty.base())
}

fn location(pos: Pos) -> Location {
    Location {
        line: pos.line,
        column: pos.column,
    }
}

fn occurrence(parent: &str, field: &Positioned<Field>, shape: usize, children: Vec<SelectionField>) -> Occurrence {
    Occurrence {
        parent_type: parent.to_owned(),
        name: field.node.name.node.to_string(),
        alias: field.node.alias.as_ref().map(|alias| alias.node.to_string()),
        location: location(field.pos),
        shape,
        children,
    }
}

// The engine already removed skipped selections. Only concrete, unambiguous fields take this path.
fn direct(schema: &Document, parent: &str, field: &Positioned<Field>, fragments: &Fragments) -> Occurrence {
    let set = &field.node.selection_set.node;
    let mut children = Vec::with_capacity(set.items.len());
    if !set.items.is_empty() {
        let child = return_type(schema, parent, &field.node);
        analysis::fields(set, child, fragments, None, |item, _| {
            children.push(SelectionField::single(direct(schema, child, item.field, fragments)));
        });
    }
    occurrence(parent, field, 0, children)
}

tokio::task_local! {
    /// Scope to the field future, including its completion. Concurrent list items and sibling fields each see
    /// their own concrete parent's selection, including when two paths share an executable fragment.
    pub(super) static CURRENT: SelectionField;
}

pub(super) fn selection(schema: &Document, parent: &str, ctx: &Context<'_>) -> SelectionField {
    let build = || SelectionField::single(direct(schema, parent, ctx.item, &ctx.query_env.fragments));
    if ctx.data_opt::<Collected>().is_some() {
        return CURRENT.try_with(Clone::clone).unwrap_or_else(|_| build());
    }
    let Some(Selections(built)) = ctx.data_opt() else {
        return build();
    };
    let mut built = built.lock().unwrap_or_else(PoisonError::into_inner);
    built.entry(ctx.item.pos).or_insert_with(build).clone()
}

/// The selections of one request that runs without collection, so that the rows of a list share them.
/// Such a request reaches each source field on one parent type only, and its position identifies it.
#[derive(Default)]
pub(super) struct Selections(Mutex<HashMap<Pos, SelectionField>>);

pub(super) struct Collected {
    roots: Vec<SelectionField>,
    root_lookup: SelectionLookup,
}

impl Collected {
    pub(super) fn field(&self, info: &ResolveInfo<'_>) -> Option<SelectionField> {
        if info.is_for_introspection {
            return None;
        }
        let key = info.alias.unwrap_or(info.name);
        if info.path_node.parent.is_none() {
            return self.root_lookup.find(&self.roots, info.parent_type, key);
        }
        CURRENT
            .try_with(|parent| match info.path_node.segment {
                QueryPathSegment::Index(_) => Some(parent.clone()),
                QueryPathSegment::Name(_) => parent.find_child(info.parent_type, key),
            })
            .ok()
            .flatten()
    }
}

pub(super) fn locate(selected: &SelectionField, field: &Field, error: &mut ServerError) {
    if let [pos] = error.locations.as_slice()
        && *pos == field.response_key().pos
    {
        error.locations = selected
            .locations()
            .iter()
            .map(|pos| Pos {
                line: pos.line,
                column: pos.column,
            })
            .collect();
    }
}

/// Equal executable subtrees can have different source positions. Keep the two identities separate. A chain of
/// interface selections with one equivalent branch per object must not enumerate every combination of ancestors.
#[derive(PartialEq, Eq, Hash)]
struct Shape<'a> {
    parent: &'a str,
    name: &'a str,
    alias: Option<&'a str>,
    arguments: Vec<(&'a str, String)>,
    children: Vec<usize>,
    // The engine owns introspection subtrees and any remaining executable directives.
    opaque: Option<Pos>,
}

struct Collector<'a> {
    schema: &'a Document,
    checked: CheckedFields<'a>,
    fragments: &'a Fragments,
    sources: HashMap<(&'a str, Pos), Arc<Occurrence>>,
    originals: HashMap<Pos, &'a Positioned<Field>>,
    shapes: HashMap<Shape<'a>, usize>,
    generated: Fragments,
    branches: HashMap<Vec<usize>, Name>,
    serial: usize,
    remaining: usize,
}

impl<'a> Collector<'a> {
    fn account(&mut self, count: usize, pos: Pos) -> Checked<()> {
        self.remaining = self
            .remaining
            .checked_sub(count)
            .ok_or_else(|| Box::new(ServerError::new("Field collection planning limit exceeded.", Some(pos))))?;
        Ok(())
    }

    fn concrete_types(&self, name: &'a str) -> Vec<&'a str> {
        match self.schema.get(name).map(|ty| &ty.kind) {
            Some(Kind::Union { members }) => members.iter().map(String::as_str).collect(),
            Some(Kind::Interface { .. }) => self
                .schema
                .types
                .keys()
                .filter(|ty| self.schema.type_condition_applies(name, ty))
                .map(String::as_str)
                .collect(),
            _ => vec![name],
        }
    }

    /// Every possible parent type uses the same validated groups, filtered by runtime conditions.
    fn fields(&mut self, parent: &'a str, set: Pos) -> Checked<Vec<SelectionField>> {
        let groups = self.checked.active(self.schema, set, parent);
        let mut fields = Vec::with_capacity(groups.len());
        for group in groups {
            self.account(group.len(), set)?;
            let nodes = group
                .into_iter()
                .map(|selected| self.occurrence(parent, selected.field))
                .collect::<Checked<_>>()?;
            fields.push(SelectionField::from_occurrences(nodes));
        }
        Ok(fields)
    }

    fn occurrence(&mut self, parent: &'a str, field: &'a Positioned<Field>) -> Checked<Arc<Occurrence>> {
        let source = &field.node;
        let key = (parent, field.pos);
        if let Some(node) = self.sources.get(&key) {
            return Ok(Arc::clone(node));
        }
        let mut children = Vec::new();
        let introspection = matches!(source.name.node.as_str(), "__schema" | "__type");
        if !introspection && !source.selection_set.node.items.is_empty() {
            let target = return_type(self.schema, parent, source);
            for concrete in self.concrete_types(target) {
                children.extend(self.fields(concrete, source.selection_set.pos)?);
            }
        }

        self.originals.insert(field.pos, field);
        if !self.checked.shares_subtrees {
            return Ok(Arc::new(occurrence(parent, field, 0, children)));
        }

        let shape = Shape {
            parent,
            name: source.name.node.as_str(),
            alias: source.alias.as_ref().map(|alias| alias.node.as_str()),
            arguments: source
                .arguments
                .iter()
                .map(|(key, value)| (key.node.as_str(), value.node.to_string()))
                .collect(),
            children: children
                .iter()
                .flat_map(|field| field.occurrences())
                .map(|child| child.shape)
                .collect(),
            opaque: (introspection
                || source
                    .directives
                    .iter()
                    .any(|d| !matches!(d.node.name.node.as_str(), "skip" | "include")))
            .then_some(field.pos),
        };
        let next = self.shapes.len();
        let id = *self.shapes.entry(shape).or_insert(next);
        let node = Arc::new(occurrence(parent, field, id, children));
        self.sources.insert(key, Arc::clone(&node));
        Ok(node)
    }

    fn next_name(&mut self) -> Name {
        loop {
            let name = Name::new(format!("__Collected{}", self.serial));
            self.serial += 1;
            if !self.fragments.contains_key(&name) {
                return name;
            }
        }
    }

    fn branch(&mut self, fields: &[SelectionField], pos: Pos) -> Checked<Name> {
        let key: Vec<_> = fields
            .iter()
            .flat_map(|group| group.occurrences())
            .map(|item| item.shape)
            .collect();
        self.account(key.len(), pos)?;
        if let Some(name) = self.branches.get(&key) {
            return Ok(name.clone());
        }
        let selection_set = self.project(fields)?;
        let name = self.next_name();
        self.generated.insert(
            name.clone(),
            Positioned::new(
                FragmentDefinition {
                    type_condition: Positioned::new(
                        TypeCondition {
                            on: Positioned::new(Name::new(fields[0].parent_type()), pos),
                        },
                        pos,
                    ),
                    directives: Vec::new(),
                    selection_set: Positioned::new(selection_set, pos),
                },
                pos,
            ),
        );
        self.branches.insert(key, name.clone());
        Ok(name)
    }

    fn original(&self, location: Location) -> &'a Positioned<Field> {
        self.originals[&Pos {
            line: location.line,
            column: location.column,
        }]
    }

    /// Only shared subtrees need generated fragments. A concrete tree can be emitted inline.
    fn project(&mut self, fields: &[SelectionField]) -> Checked<SelectionSet> {
        let mut items = Vec::with_capacity(fields.len());
        for selected in fields {
            let first = self.original(selected.locations()[0]);
            let source = &first.node;
            let pos = source.selection_set.pos;
            let mut children = Vec::new();
            if source.name.node.starts_with("__") {
                for &location in selected.locations() {
                    let part = self.original(location);
                    children.extend(part.node.selection_set.node.items.iter().cloned());
                }
            } else if !self.checked.shares_subtrees {
                let fields = selected.selection_set();
                self.account(fields.iter().map(|field| field.occurrences().len()).sum(), pos)?;
                children = self.project(fields)?.items;
            } else {
                for branch in selected
                    .selection_set()
                    .chunk_by(|a, b| a.parent_type() == b.parent_type())
                {
                    let spread = FragmentSpread {
                        fragment_name: Positioned::new(self.branch(branch, pos)?, pos),
                        directives: Vec::new(),
                    };
                    children.push(Positioned::new(
                        Selection::FragmentSpread(Positioned::new(spread, pos)),
                        pos,
                    ));
                }
            }
            let field = Field {
                name: source.name.clone(),
                alias: source.alias.clone(),
                arguments: source.arguments.clone(),
                directives: source
                    .directives
                    .iter()
                    .filter(|directive| !matches!(directive.node.name.node.as_str(), "skip" | "include"))
                    .cloned()
                    .collect(),
                selection_set: Positioned::new(SelectionSet { items: children }, pos),
            };
            items.push(Positioned::new(
                Selection::Field(Positioned::new(field, first.pos)),
                first.pos,
            ));
        }
        Ok(SelectionSet { items })
    }
}

impl Collected {
    pub(super) fn new(
        schema: &Document,
        document: &mut ExecutableDocument,
        name: Option<&str>,
        variables: &Variables,
        merging: &Budget,
    ) -> Checked<Self> {
        Self::with_budget(schema, document, name, variables, merging, MAX_COLLECTION_WORK)
    }

    fn with_budget(
        schema: &Document,
        document: &mut ExecutableDocument,
        name: Option<&str>,
        variables: &Variables,
        merging: &Budget,
        remaining: usize,
    ) -> Checked<Self> {
        let checked = merging::check(schema, document, name, Some(variables), merging)?;
        let operation = analysis::operation(document, name)
            .ok_or_else(|| Box::new(ServerError::new("Operation not found.", None)))?;
        let mut collector = Collector {
            schema,
            checked,
            fragments: &document.fragments,
            generated: Fragments::new(),
            branches: HashMap::new(),
            originals: HashMap::new(),
            sources: HashMap::new(),
            shapes: HashMap::new(),
            serial: 0,
            remaining,
        };
        let roots = collector.fields(analysis::root_type(operation.ty), operation.selection_set.pos)?;
        let root = collector.project(&roots)?;
        let generated = collector.generated;
        let operation = match &mut document.operations {
            DocumentOperations::Single(operation) => Some(operation),
            DocumentOperations::Multiple(operations) => match name {
                Some(name) => operations.get_mut(name),
                None => operations.values_mut().next(),
            },
        }
        .ok_or_else(|| Box::new(ServerError::new("Operation not found.", None)))?;
        operation.node.selection_set.node = root;
        document.fragments.extend(generated);
        Ok(Self {
            roots,
            root_lookup: SelectionLookup::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use futures_util::future::BoxFuture;
    use serde_json::{Value, json};

    use super::*;
    use crate::query::{Aggregate, QuerySpec};
    use crate::{DataSource, GraphQL, Lighthouse, Mutation, MutationOutput, Result, Row};

    #[test]
    fn only_unambiguous_concrete_selections_can_run_directly() {
        let schema = Document::parse(
            "type Query { box: Box pet: Pet } type Box { a: Int b: Int } union Pet = Dog type Dog { id: ID }",
        )
        .unwrap();
        let needs_collection = |text| {
            let document = crate::engine::parser::parse_query(text).unwrap();
            needed(
                &schema,
                analysis::operation(&document, None).unwrap(),
                &document.fragments,
            )
        };
        assert!(!needs_collection(
            "{ box { a ...B } } fragment B on Box { ... on Box { b } }"
        ));
        assert!(needs_collection(
            "{ box { a ...B @skip(if: true) } } fragment B on Box { a: b }"
        ));
        assert!(needs_collection("{ box { ...B ...B } } fragment B on Box { a }"));
        assert!(needs_collection("{ box { ...B } } fragment B on Box { ...B }"));
        assert!(needs_collection("{ pet { ... on Dog { id } } }"));
    }

    struct NoData;

    impl DataSource for NoData {
        fn select(&self, _: QuerySpec) -> BoxFuture<'_, Result<Vec<Row>>> {
            panic!("these resolvers must not access a database")
        }

        fn aggregate(
            &self,
            _: QuerySpec,
            _: Aggregate,
            _: String,
            _: Option<String>,
        ) -> BoxFuture<'_, Result<Vec<(Value, Value)>>> {
            panic!("these resolvers must not access a database")
        }

        fn mutate(&self, _: Vec<Mutation>) -> BoxFuture<'_, Result<Vec<MutationOutput>>> {
            panic!("these resolvers must not access a database")
        }
    }

    #[tokio::test]
    async fn rows_share_one_selection_per_field_position() {
        const ROWS: usize = 5;
        let seen = Arc::new(Mutex::new(HashMap::<String, Vec<SelectionField>>::new()));
        let resolver_seen = Arc::clone(&seen);
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl(
                    r#"
                    type Query { boxes: [Box!]! @field(resolver: "Boxes") }
                    type Box { child: Child @field(resolver: "Child") }
                    type Child { a: Int b: Int }
                    "#,
                )
                .resolver("Boxes", |_| async { Ok(json!(vec![json!({}); ROWS])) })
                .resolver("Child", move |info| {
                    let selection = info.selection().clone();
                    let mut seen = resolver_seen.lock().unwrap();
                    seen.entry(info.response_key().to_owned()).or_default().push(selection);
                    async { Ok(json!({ "a": 1, "b": 2 })) }
                }),
        )
        .unwrap();

        let query = "{ boxes { one: child { a } ...Two } } fragment Two on Box { two: child { b x: a } }";
        for _ in 0..2 {
            let response = graphql.execute(query, crate::Context::new(Arc::new(NoData))).await;
            let row = json!({ "one": { "a": 1 }, "two": { "b": 2, "x": 1 } });
            assert_eq!(response.data, json!({ "boxes": vec![row; ROWS] }));

            let seen = std::mem::take(&mut *seen.lock().unwrap());
            for (key, children) in [("one", &["a"][..]), ("two", &["b", "x"])] {
                assert_eq!(seen[key].len(), ROWS);
                for selection in &seen[key] {
                    assert_eq!(selection.parent_type(), "Box");
                    let keys: Vec<_> = selection.selection_set().iter().map(|f| f.response_key()).collect();
                    assert_eq!(keys, children);
                    assert!(Arc::ptr_eq(&selection.occurrences()[0], &seen[key][0].occurrences()[0]));
                }
            }
        }
    }

    #[test]
    fn root_ranks_follow_active_spread_encounters_not_source_positions() {
        let document = crate::engine::parser::parse_query(
            r#"
            fragment Early on Query { second: one first: one }
            query Other { other: one }
            query Chosen($hide: Boolean!) {
                gone: one @skip(if: $hide)
                first: one
                ...Early @include(if: false)
                ...Early
            }
            "#,
        )
        .unwrap();
        let mut variables = Variables::default();
        variables.insert(Name::new("hide"), crate::engine::Value::Boolean(true));
        assert_eq!(
            root_order(&document, Some("Chosen"), &variables),
            HashMap::from([(Name::new("first"), 0), (Name::new("second"), 1)])
        );
        assert_eq!(
            root_order(&document, Some("Other"), &variables),
            HashMap::from([(Name::new("other"), 0)])
        );
    }

    #[test]
    fn root_reordering_preserves_nulls_nested_values_and_unrecognized_keys() {
        let original = json!({ "late": { "b": 2, "a": 1 }, "early": null, "extra_one": 3, "extra_two": 4 });
        let mut value = super::super::value::to_value(original.clone());
        let order = HashMap::from([(Name::new("early"), 0), (Name::new("late"), 1)]);
        order_root(&mut value, &order);
        let ordered = super::super::value::to_json(value);
        assert_eq!(ordered, original);
        assert_eq!(
            ordered
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["early", "late", "extra_one", "extra_two"]
        );
        assert_eq!(
            ordered["late"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        let mut null = crate::engine::Value::Null;
        order_root(&mut null, &order);
        assert_eq!(null, crate::engine::Value::Null);
    }

    #[test]
    fn collected_root_keys_keep_the_first_alias_and_merge_children() {
        let schema = Document::parse("type Query { one: Int box: Box } type Box { a: Int b: Int }").unwrap();
        let mut document = crate::engine::parser::parse_query(
            "fragment Later on Query { a: one } query { z: one box { a } z: one box { b } ...Later }",
        )
        .unwrap();
        let plan = Collected::new(
            &schema,
            &mut document,
            None,
            &Variables::default(),
            &Budget::new(MAX_COLLECTION_WORK),
        )
        .unwrap();
        assert_eq!(
            plan.roots.iter().map(SelectionField::response_key).collect::<Vec<_>>(),
            ["z", "box", "a"]
        );
        assert_eq!(
            plan.roots[1]
                .selection_set()
                .iter()
                .map(SelectionField::response_key)
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[tokio::test]
    async fn root_ordering_preserves_query_concurrency_for_direct_and_prepared_requests() {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let slow_barrier = Arc::clone(&barrier);
        let graphql = GraphQL::build(
            Lighthouse::new()
                .schema_sdl("type Query { slow: Int @field(resolver: \"Slow\") fast: Int @field(resolver: \"Fast\") }")
                .resolver("Slow", move |_| {
                    let barrier = Arc::clone(&slow_barrier);
                    async move {
                        let _wait = barrier.wait().await;
                        Ok(json!(10))
                    }
                })
                .resolver("Fast", move |_| {
                    let barrier = Arc::clone(&barrier);
                    async move {
                        let _wait = barrier.wait().await;
                        Ok(json!(1))
                    }
                }),
        )
        .unwrap();
        for prepared in [false, true] {
            let context = crate::Context::new(Arc::new(NoData));
            let response = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                if prepared {
                    graphql.prepare("{ slow fast }", context).await.unwrap().execute().await
                } else {
                    graphql.execute("{ slow fast }", context).await
                }
            })
            .await
            .expect("root query resolvers must reach the barrier concurrently");
            assert_eq!(response.data, json!({ "slow": 10, "fast": 1 }));
            assert!(response.errors.is_empty());
            assert_eq!(
                response
                    .data
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                ["slow", "fast"]
            );
        }
    }

    #[test]
    fn concrete_duplicates_keep_the_work_limit_without_generating_fragments() {
        let schema = Document::parse("type Query { box: Box } type Box { a: Int b: Int }").unwrap();
        let mut query = crate::engine::parser::parse_query("{ box { a } box { b } }").unwrap();
        let variables = Variables::default();
        let merging = Budget::new(MAX_COLLECTION_WORK);
        // Two parent occurrences, two child occurrences and two references to the merged children.
        assert!(Collected::with_budget(&schema, &mut query.clone(), None, &variables, &merging, 5).is_err());
        let plan = Collected::with_budget(&schema, &mut query, None, &variables, &merging, 6).unwrap();
        assert!(query.fragments.is_empty());
        assert_eq!(plan.roots.len(), 1);
        assert_eq!(plan.roots[0].selection_set().len(), 2);
    }

    #[test]
    fn concrete_branches_share_one_work_budget() {
        let schema =
            Document::parse("type Query { pet: Pet } union Pet = Dog | Cat type Dog { id: ID } type Cat { id: ID }")
                .unwrap();
        let mut query = crate::engine::parser::parse_query("{ pet { ... on Dog { id } ... on Cat { id } } }").unwrap();
        let variables = Variables::default();
        let merging = Budget::new(MAX_COLLECTION_WORK);
        assert!(Collected::with_budget(&schema, &mut query.clone(), None, &variables, &merging, 5).is_ok());
        let error = Collected::with_budget(&schema, &mut query, None, &variables, &merging, 4)
            .err()
            .unwrap();
        assert!(error.message.contains("planning limit"));
        assert_eq!(error.locations, [Pos { line: 1, column: 7 }]);
    }
}
