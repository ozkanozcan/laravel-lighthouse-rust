//! Immutable native inputs for opt-in caller-owned query composition.

use super::args::{ARG_BUILDERS, BuilderArgs};
use super::plan::{FieldPlan, model_for_type};
use crate::Row;
use crate::registry::{GlobalScopeFn, Lighthouse, ModelBinding, ScopeFn};
use crate::schema::{Document, HasDirectives, InputValueDef};
use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) state: Arc<State>,
    pub(crate) builder: BuilderArgs,
    pub(crate) args: Row,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot").finish_non_exhaustive()
    }
}

fn supported_args(
    document: &Document,
    args: &[InputValueDef],
    visited: &mut HashSet<(String, bool)>,
    allow_eq: bool,
) -> bool {
    args.iter().all(|arg| {
        if ARG_BUILDERS
            .iter()
            .any(|name| arg.has_directive(name) && !(allow_eq && *name == "eq"))
        {
            return false;
        }
        let name = arg.ty.base();
        if let Some(ty) = document.get(name)
            && let crate::schema::Kind::Input { fields } = &ty.kind
        {
            let allow_eq = allow_eq && arg.has_directive("spread");
            // The same input can be reached through both spread and non-spread edges.
            if !visited.insert((name.to_owned(), allow_eq)) {
                return true;
            }
            return supported_args(document, fields, visited, allow_eq);
        }
        true
    })
}

/// Final canonical policies are reconciled once, after AST manipulation.
pub(crate) struct State {
    pub(crate) bindings: HashMap<TypeId, ModelBinding>,
    pub(crate) scopes: HashMap<(String, String), ScopeFn>,
    pub(crate) global_scopes: HashMap<String, Vec<(String, GlobalScopeFn)>>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("models", &self.bindings.len())
            .finish_non_exhaustive()
    }
}

impl State {
    pub(crate) fn new(document: &Document, lighthouse: &Lighthouse) -> Self {
        let mut identities = HashMap::new();
        let mut conflicts = HashSet::new();
        for binding in &lighthouse.model_bindings {
            let identity = (binding.type_id, &binding.table, &binding.key);
            if let Some(previous) = identities.insert(&binding.name, identity)
                && previous != identity
            {
                conflicts.insert(&binding.name);
            }
        }
        let mut bindings = HashMap::new();
        let mut names = HashSet::new();
        for binding in &lighthouse.model_bindings {
            if !binding.canonical || conflicts.contains(&binding.name) {
                continue;
            }
            let model = model_for_type(document, lighthouse, &binding.name);
            if model.name == binding.name && model.table == binding.table && model.key == binding.key {
                names.insert(binding.name.clone());
                bindings.entry(binding.type_id).or_insert_with(|| binding.clone());
            }
        }
        Self {
            bindings,
            scopes: lighthouse
                .scopes
                .iter()
                .filter(|((name, _), _)| names.contains(name))
                .map(|(key, scope)| (key.clone(), Arc::clone(scope)))
                .collect(),
            global_scopes: lighthouse
                .global_scopes
                .iter()
                .filter(|(name, _)| names.contains(*name))
                .map(|(name, scopes)| (name.clone(), scopes.clone()))
                .collect(),
        }
    }
}

pub(crate) fn supported(document: &Document, lighthouse: &Lighthouse, plan: &FieldPlan) -> bool {
    plan.parent == "Query"
        && plan.field.has_directive("field")
        && !lighthouse.directive_map.contains_key("field")
        && plan.field_conditions.is_empty()
        && plan.field_orders.is_empty()
        && plan.field_builders.is_empty()
        && plan.where_auth.is_none()
        && plan.scopes.is_empty()
        && plan.builder.is_none()
        && supported_args(document, &plan.field.args, &mut HashSet::new(), true)
}

impl Snapshot {
    pub(crate) fn capture(state: &Arc<State>, builder: &BuilderArgs, args: &Row) -> Self {
        Self {
            state: Arc::clone(state),
            builder: builder.clone(),
            args: args.clone(),
        }
    }
}
