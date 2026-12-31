//! Paths that need special GraphQL value completion.
//!
//! `FieldValue::list` has no `None` item representation, and the resolve hook only sees a path and type. Therefore
//! explicit null list items are recorded here before `FieldValue::NULL` is handed to the engine.
//!
//! The engine completes an object to `null` when its selection set adds no field, because every field is skipped or
//! belongs to a fragment on another type. The GraphQL specification asks for `{}`. The engine returns the same `null`
//! when it drops the only field of an object for a missing variable, or for a `null` list item. So the resolver of a
//! field notes the objects that are really empty, and `NullPropagation` completes those.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use super::analysis::Fragments;
use crate::engine::QueryPathSegment;
use crate::engine::parser::types::{Selection, SelectionSet};
use crate::engine::{Context, QueryPathNode};
use crate::schema::Document;

/// A response-path trie with completion markers at object and list positions.
#[derive(Default)]
struct PathNode {
    fields: HashMap<String, PathNode>,
    items: HashMap<usize, PathNode>,
    null_indexes: HashSet<usize>,
    empty_object: bool,
    error: Option<crate::Error>,
}

impl PathNode {
    fn at_mut(&mut self, path: &QueryPathNode<'_>) -> &mut PathNode {
        let node = if let Some(parent) = path.parent {
            self.at_mut(parent)
        } else {
            self
        };
        match path.segment {
            QueryPathSegment::Name(name) => node.fields.entry(name.to_owned()).or_default(),
            QueryPathSegment::Index(index) => node.items.entry(index).or_default(),
        }
    }

    fn at(&self, path: &QueryPathNode<'_>) -> Option<&PathNode> {
        let node = if let Some(parent) = path.parent {
            self.at(parent)?
        } else {
            self
        };
        match path.segment {
            QueryPathSegment::Name(name) => node.fields.get(name),
            QueryPathSegment::Index(index) => node.items.get(&index),
        }
    }
}

/// Completion markers for one request.
#[derive(Default)]
pub(super) struct Completion(OnceLock<Mutex<PathNode>>);

impl Completion {
    fn markers(&self) -> MutexGuard<'_, PathNode> {
        self.0
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn contains(&self, path: &QueryPathNode<'_>, matches: impl FnOnce(&PathNode) -> bool) -> bool {
        self.0.get().is_some_and(|markers| {
            markers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .at(path)
                .is_some_and(matches)
        })
    }

    pub(super) fn take_error(&self, path: &QueryPathNode<'_>) -> Option<crate::Error> {
        let mut markers = self.0.get()?.lock().unwrap_or_else(PoisonError::into_inner);
        markers.at(path)?.error.as_ref()?;
        markers.at_mut(path).error.take()
    }

    pub(super) fn contains_empty_object(&self, path: &QueryPathNode<'_>) -> bool {
        self.contains(path, |node| node.empty_object)
    }

    pub(super) fn contains_null_item(&self, path: &QueryPathNode<'_>) -> bool {
        let QueryPathSegment::Index(index) = path.segment else {
            return false;
        };
        let Some(parent) = path.parent else { return false };
        self.contains(parent, |node| node.null_indexes.contains(&index))
    }
}

/// A stack-local path cursor shared by list and object completion.
#[derive(Clone, Copy)]
pub(super) struct Finder<'a> {
    schema: &'a Document,
    fragments: &'a Fragments,
    set: &'a SelectionSet,
    can_be_empty: bool,
    found: &'a Completion,
    path: QueryPathNode<'a>,
}

impl<'a> Finder<'a> {
    /// Create a cursor for output that may contain list items or objects with empty selections.
    pub(super) fn new(schema: &'a Document, ctx: &Context<'a>) -> Option<Self> {
        let set = &ctx.item.node.selection_set.node;
        let found = ctx.data_opt()?;
        let path = ctx.path_node?;
        Some(Self {
            schema,
            fragments: &ctx.query_env.fragments,
            set,
            can_be_empty: !set.items.iter().any(|item| matches!(item.node, Selection::Field(_))),
            found,
            path,
        })
    }

    pub(super) fn item(&self, index: usize) -> Finder<'_> {
        Finder {
            path: QueryPathNode {
                parent: Some(&self.path),
                segment: QueryPathSegment::Index(index),
            },
            ..*self
        }
    }

    pub(super) fn error(&self, error: crate::Error) {
        self.found.markers().at_mut(&self.path).error = Some(error);
    }

    pub(super) fn null_item(&self, index: usize) {
        self.found.markers().at_mut(&self.path).null_indexes.insert(index);
    }

    /// Note the object at the current path if nothing is selected for its type.
    pub(super) fn object(&self, name: &str) {
        if self.can_be_empty && !self.selects_a_field(self.set, name) {
            self.found.markers().at_mut(&self.path).empty_object = true;
        }
    }

    /// The engine has already removed skipped selections, and validation has ruled out fragment cycles.
    fn selects_a_field(&self, set: &SelectionSet, name: &str) -> bool {
        set.items.iter().any(|item| {
            let (condition, set) = match &item.node {
                Selection::Field(_) => return true,
                Selection::InlineFragment(fragment) => {
                    (fragment.node.type_condition.as_ref(), &fragment.node.selection_set)
                }
                Selection::FragmentSpread(spread) => match self.fragments.get(&spread.node.fragment_name.node) {
                    Some(fragment) => (Some(&fragment.node.type_condition), &fragment.node.selection_set),
                    None => return false,
                },
            };
            condition.is_none_or(|condition| {
                self.schema
                    .type_condition_applies(condition.node.on.node.as_str(), name)
            }) && self.selects_a_field(&set.node, name)
        })
    }
}
