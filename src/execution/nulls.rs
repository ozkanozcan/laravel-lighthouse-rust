//! Null propagation for failed fields.
//!
//! When a field fails, async-graphql records the error and leaves the field out of its parent object, and it adds no
//! path to an error that a resolver returned. The GraphQL specification asks for `null` at the nearest nullable
//! position instead. This extension sees every field and list item with its path and type, so it can do that.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::resolve::Shared;
use crate::engine::extensions::{Extension, ExtensionContext, ExtensionFactory, NextExecute, NextResolve, ResolveInfo};
use crate::engine::{PathSegment, QueryPathNode, QueryPathSegment, Response, ServerError, ServerResult, Value};
use crate::registry::ScalarCodec;

/// Creates the per-request [`NullPropagation`].
pub(super) struct NullPropagationFactory(pub(super) Arc<Shared>);

impl ExtensionFactory for NullPropagationFactory {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(NullPropagation {
            shared: Arc::clone(&self.0),
            failed: AtomicBool::default(),
            state: Mutex::default(),
        })
    }
}

struct NullPropagation {
    shared: Arc<Shared>,
    /// Whether any field failed. Requests without failures never build a path.
    failed: AtomicBool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    errors: Vec<ServerError>,
    /// The response positions that must be null. The empty path is `data` itself.
    nulls: HashSet<Vec<String>>,
}

impl NullPropagation {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Serialize a completed leaf. `null` never reaches the codec.
fn serialize(codec: &ScalarCodec, domain: Value, non_null: bool) -> crate::Result<Value> {
    if domain == Value::Null {
        return Ok(domain);
    }
    let value = crate::engine::value((codec.serialize)(&super::value::to_json(domain))?);
    if non_null && value == Value::Null {
        return Err(crate::Error::internal(
            "Scalar serializer returned null for a non-null field.",
        ));
    }
    Ok(value)
}

fn error_path(node: &QueryPathNode<'_>) -> Vec<PathSegment> {
    let mut path: Vec<_> = std::iter::once(node)
        .chain(node.parents())
        .map(|node| match node.segment {
            QueryPathSegment::Name(name) => PathSegment::Field(name.to_owned()),
            QueryPathSegment::Index(index) => PathSegment::Index(index),
        })
        .collect();
    path.reverse();
    path
}

fn set_null(data: &mut Value, path: &[String]) {
    let Some((segment, rest)) = path.split_first() else {
        *data = Value::Null;
        return;
    };
    let child = match data {
        Value::Object(fields) => fields.get_mut(segment.as_str()),
        Value::List(items) => segment.parse::<usize>().ok().and_then(|index| items.get_mut(index)),
        // An ancestor is already null.
        _ => None,
    };
    if let Some(child) = child {
        set_null(child, rest);
    }
}

#[crate::engine::async_trait]
impl Extension for NullPropagation {
    async fn execute(
        &self,
        ctx: &ExtensionContext<'_>,
        operation_name: Option<&str>,
        next: NextExecute<'_>,
    ) -> Response {
        let mut response = next.run(ctx, operation_name).await;
        let State { errors, nulls } = std::mem::take(&mut *self.state());

        response.errors.extend(errors);
        // Applied to the finished response because the engine merges the results of a field that is selected twice,
        // and that merge would drop a null from one of them.
        for path in &nulls {
            set_null(&mut response.data, path);
        }

        response
    }

    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        let node = info.path_node;
        let non_null = info.return_type.ends_with('!');

        let codec = self
            .shared
            .lighthouse
            .codec_for(&self.shared.document, info.return_type.trim_end_matches('!'))
            .map(|codec| {
                (
                    codec,
                    info.field.alias.as_ref().map_or(info.field.name.pos, |alias| alias.pos),
                )
            });

        let mut outcome = next.run(ctx, info).await;
        let mut codec_failed = false;
        if let Some((codec, position)) = codec
            && let Ok(Some(domain)) = &mut outcome
        {
            match serialize(codec, std::mem::take(domain), non_null) {
                Ok(value) => *domain = value,
                Err(error) => {
                    codec_failed = true;
                    let error = super::graphql_error(&self.shared, error, Some(*node));
                    outcome = Err(error.into_server_error(position));
                }
            }
        }

        let value = match outcome {
            Ok(value) => {
                if !self.failed.load(Ordering::Acquire) || !self.state().nulls.contains(&node.to_string_vec()) {
                    return Ok(value);
                }
                value
            }
            Err(mut error) => {
                if error.path.is_empty() {
                    error.path = error_path(node);
                }
                // The engine stops a list at the first item error and hands that error to the list.
                // A failed serialization is recorded here instead, so the other items still complete.
                if non_null && matches!(node.segment, QueryPathSegment::Index(_)) && !codec_failed {
                    return Err(error);
                }
                let mut state = self.state();
                state.errors.push(error);
                state.nulls.insert(node.to_string_vec());
                self.failed.store(true, Ordering::Release);
                None
            }
        };

        // This position is null. A non-null type passes the null on to its parent, which completes after it.
        if non_null {
            let mut parent = node.to_string_vec();
            parent.pop();
            self.state().nulls.insert(parent);
        }

        Ok(value)
    }
}
