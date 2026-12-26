//! Static analysis of a request before it runs: query complexity (with `@complexity`) and the `Cache-Control`
//! header from `@cacheControl`.

use std::collections::{HashMap, HashSet};

use crate::engine::parser::types::{
    DocumentOperations, ExecutableDocument, FragmentDefinition, OperationDefinition, OperationType, Selection,
    SelectionSet,
};
use crate::engine::{Name, Positioned, Variables};
use serde_json::Value as Json;

use super::resolve::Shared;
use super::value::to_json;
use crate::datasource::Row;
use crate::schema::{Directive, HasDirectives, Kind};

type Fragments = HashMap<Name, Positioned<FragmentDefinition>>;

/// The operation a request runs.
fn operation<'a>(document: &'a ExecutableDocument, name: Option<&str>) -> Option<&'a OperationDefinition> {
    match (&document.operations, name) {
        (DocumentOperations::Single(operation), _) => Some(&operation.node),
        (DocumentOperations::Multiple(operations), Some(name)) => operations.get(name).map(|operation| &operation.node),
        (DocumentOperations::Multiple(operations), None) if operations.len() == 1 => {
            operations.values().next().map(|operation| &operation.node)
        }
        _ => None,
    }
}

/// Variables with neither an explicit value nor a default in the selected operation.
pub(super) struct MissingVariables(pub(super) HashSet<Name>);

pub(super) fn missing_variables(request: &mut crate::engine::Request) -> Option<MissingVariables> {
    let name = request.operation_name.clone();
    let op = operation(request.parsed_query().ok()?, name.as_deref())?;
    let mut missing: HashSet<_> = op
        .variable_definitions
        .iter()
        .filter(|def| def.node.default_value.is_none())
        .map(|def| def.node.name.node.clone())
        .collect();
    missing.retain(|name| !request.variables.contains_key(name));
    (!missing.is_empty()).then_some(MissingVariables(missing))
}

fn root_type(kind: OperationType) -> &'static str {
    match kind {
        OperationType::Query => "Query",
        OperationType::Mutation => "Mutation",
        OperationType::Subscription => "Subscription",
    }
}

/// A selected field with the type it was selected on.
struct Selected<'a> {
    parent: String,
    field: &'a crate::engine::parser::types::Field,
}

/// Flatten fragments: every field of a selection set, with the type it is selected on.
fn fields<'a>(
    set: &'a SelectionSet,
    parent: &str,
    fragments: &'a Fragments,
    seen: &mut HashSet<Name>,
    out: &mut Vec<Selected<'a>>,
) {
    for item in &set.items {
        match &item.node {
            Selection::Field(field) => out.push(Selected {
                parent: parent.to_owned(),
                field: &field.node,
            }),
            Selection::InlineFragment(fragment) => {
                let on = fragment
                    .node
                    .type_condition
                    .as_ref()
                    .map_or_else(|| parent.to_owned(), |condition| condition.node.on.node.to_string());
                fields(&fragment.node.selection_set.node, &on, fragments, seen, out);
            }
            Selection::FragmentSpread(spread) => {
                let name = &spread.node.fragment_name.node;
                if !seen.insert(name.clone()) {
                    continue;
                }
                if let Some(fragment) = fragments.get(name) {
                    let on = fragment.node.type_condition.node.on.node.to_string();
                    fields(&fragment.node.selection_set.node, &on, fragments, seen, out);
                }
                seen.remove(name);
            }
        }
    }
}

fn arguments(field: &crate::engine::parser::types::Field, variables: &Variables) -> Row {
    field
        .arguments
        .iter()
        .filter_map(|(name, value)| {
            let value = value
                .node
                .clone()
                .into_const_with(|variable| Ok::<_, ()>(variables.get(&variable).cloned().unwrap_or_default()))
                .ok()?;
            Some((name.node.to_string(), to_json(value)))
        })
        .collect()
}

/// The complexity of a request, counting each field as 1 plus its children, paginated fields as their children
/// times the page size, and `@complexity` fields through their registered function.
pub(crate) fn complexity(
    shared: &Shared,
    document: &ExecutableDocument,
    operation_name: Option<&str>,
    variables: &Variables,
) -> usize {
    let Some(operation) = operation(document, operation_name) else {
        return 0;
    };

    let mut effective = variables.clone();
    for variable in &operation.variable_definitions {
        if !effective.contains_key(&variable.node.name.node)
            && let Some(default) = &variable.node.default_value
        {
            effective.insert(variable.node.name.node.clone(), default.node.clone());
        }
    }
    selection_complexity(
        shared,
        &operation.selection_set.node,
        root_type(operation.ty),
        &document.fragments,
        &effective,
        0,
    )
}

fn selection_complexity(
    shared: &Shared,
    set: &SelectionSet,
    parent: &str,
    fragments: &Fragments,
    variables: &Variables,
    depth: usize,
) -> usize {
    if depth > 64 {
        return 0;
    }

    let mut selected = Vec::new();
    fields(set, parent, fragments, &mut HashSet::new(), &mut selected);

    selected
        .iter()
        .map(|selected| {
            let definition = shared
                .document
                .get(&selected.parent)
                .and_then(|ty| ty.field(&selected.field.name.node));
            let child_type = definition.map_or_else(String::new, |definition| definition.ty.base().to_owned());
            let children = selection_complexity(
                shared,
                &selected.field.selection_set.node,
                &child_type,
                fragments,
                variables,
                depth + 1,
            );
            let Some(definition) = definition else {
                return 1 + children;
            };
            let args = arguments(selected.field, variables);

            if let Some(function) = definition
                .directive("complexity")
                .and_then(|directive| directive.string("resolver"))
                .and_then(|name| shared.lighthouse.complexities.get(name))
            {
                return function(children, &args);
            }

            if shared
                .document
                .paginated
                .contains_key(&(selected.parent.clone(), selected.field.name.node.to_string()))
            {
                let first = args
                    .get("first")
                    .and_then(Json::as_u64)
                    .or_else(|| {
                        definition
                            .arg("first")
                            .and_then(|arg| arg.default.clone())
                            .and_then(|value| value.into_json().as_u64())
                    })
                    .unwrap_or(1);
                return 1 + children.saturating_mul(usize::try_from(first).unwrap_or(usize::MAX));
            }

            1 + children
        })
        .fold(0usize, usize::saturating_add)
}

/// `Cache-Control` settings collected from the selected fields.
#[derive(Debug, Default)]
struct CacheControl {
    max_age: Option<i64>,
    private: bool,
}

impl CacheControl {
    fn add_max_age(&mut self, max_age: i64) {
        self.max_age = Some(self.max_age.map_or(max_age, |current| current.min(max_age)));
    }

    fn apply(&mut self, directive: &Directive) {
        if !directive.bool("inheritMaxAge").unwrap_or(false) {
            self.add_max_age(directive.int("maxAge").unwrap_or(0));
        }
        if directive.string("scope") == Some("PRIVATE") {
            self.private = true;
        }
    }
}

/// The `Cache-Control` header for a request, as Lighthouse computes it from `@cacheControl`.
pub(crate) fn cache_control(shared: &Shared, document: &ExecutableDocument, operation_name: Option<&str>) -> String {
    let mut control = CacheControl::default();

    if let Some(operation) = operation(document, operation_name) {
        visit_cache(
            shared,
            &operation.selection_set.node,
            root_type(operation.ty),
            &document.fragments,
            &mut control,
            0,
        );
    }

    let scope = if control.private { "private" } else { "public" };
    match control.max_age.unwrap_or(0) {
        age if age > 0 => format!("max-age={age}, {scope}"),
        _ => format!("no-cache, {scope}"),
    }
}

fn visit_cache(
    shared: &Shared,
    set: &SelectionSet,
    parent: &str,
    fragments: &Fragments,
    control: &mut CacheControl,
    depth: usize,
) {
    if depth > 64 {
        return;
    }

    let mut selected = Vec::new();
    fields(set, parent, fragments, &mut HashSet::new(), &mut selected);
    let root = matches!(parent, "Query" | "Mutation" | "Subscription");

    for item in selected {
        let Some(definition) = shared
            .document
            .get(&item.parent)
            .and_then(|ty| ty.field(&item.field.name.node))
        else {
            continue;
        };

        if let Some(directive) = definition.directive("cacheControl") {
            control.apply(directive);
        } else if root {
            control.add_max_age(0);
            control.private = true;
        } else {
            let node = shared.document.get(definition.ty.base());
            match node.and_then(|ty| ty.directive("cacheControl")) {
                Some(directive) => control.apply(directive),
                None if node.is_some_and(|ty| !matches!(ty.kind, Kind::Scalar | Kind::Enum { .. })) => {
                    control.add_max_age(0)
                }
                None => {}
            }
        }

        visit_cache(
            shared,
            &item.field.selection_set.node,
            definition.ty.base(),
            fragments,
            control,
            depth + 1,
        );
    }
}
