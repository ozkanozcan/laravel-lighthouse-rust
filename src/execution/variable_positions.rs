//! Check variable declarations against input positions before substituting runtime values (§5.8.5).

use std::collections::{BTreeMap, HashMap, HashSet};

use indexmap::IndexMap;

use super::analysis::{Fragments, root_type};
use crate::engine::parser::types::{
    BaseType, Directive, ExecutableDocument, OperationDefinition, Selection, Type, VariableDefinition,
};
use crate::engine::registry::{MetaInputValue, MetaType, MetaTypeName, Registry};
use crate::engine::{Name, Pos, Positioned, QueryValue, ServerError, Value, Variables};

/// Every operation can repeat the errors of a shared fragment. Stop collecting at a readable number.
const MAX_ERRORS: usize = 100;

/// The parser keeps positions only on argument roots. For a nested value, remember which
/// variable token within the argument caused the error.
pub(super) struct InvalidUsage {
    error: ServerError,
    argument: Pos,
    occurrence: Option<usize>,
}

pub(super) fn locate(invalid: Vec<InvalidUsage>, query: &str) -> Vec<ServerError> {
    let mut tokens = None;
    let mut errors = Vec::with_capacity(invalid.len());
    for mut usage in invalid {
        let mut pos = usage.argument;
        if let Some(occurrence) = usage.occurrence {
            // Scan the source once, and only if a nested variable failed validation.
            let tokens = tokens.get_or_insert_with(|| variable_tokens(query));
            let first = tokens.partition_point(|token| *token < pos);
            if let Some(token) = tokens.get(first + occurrence) {
                pos = *token;
            }
        }
        usage.error.locations.push(pos);
        errors.push(usage.error);
    }
    // Selections are visited out of order. Report errors in source order.
    errors.sort_by(|left, right| left.locations.cmp(&right.locations));
    errors
}

struct Argument<'a> {
    input: &'a MetaInputValue,
    value: &'a QueryValue,
    selected: bool,
    fragment: bool,
    supplied: bool,
}

/// Check variable positions in every operation. In a document with multiple operations,
/// remember each argument containing variables once, even in a shared fragment.
pub(super) fn check(
    schema: &Registry,
    document: &ExecutableDocument,
    selected: Option<&str>,
    values: Option<&Variables>,
) -> (Vec<InvalidUsage>, bool) {
    let mut errors = Vec::new();
    let mut arguments = BTreeMap::new();
    let shape_values = values;
    let single_operation = document.operations.iter().len() == 1;
    let values = values.filter(|_| !single_operation);
    // Operations are stored in a hash map. Source order decides which errors fit within the limit.
    let mut operations: Vec<_> = document.operations.iter().collect();
    operations.sort_by_key(|(_, operation)| operation.pos);
    for (name, operation) in operations {
        if errors.len() == MAX_ERRORS {
            break;
        }
        let definitions = &operation.node.variable_definitions;
        let is_selected = name.map(Name::as_str) == selected || (selected.is_none() && single_operation);
        let mut checker = Checker {
            schema,
            variables: definitions.iter().map(|def| (&def.node.name.node, def)).collect(),
            errors: &mut errors,
            arguments: &mut arguments,
            values,
            shape_values: shape_values.filter(|_| is_selected),
            selected: is_selected,
        };
        checker.operation(&operation.node, &document.fragments);
    }
    // The engine visits named fragments before it enters any operation. If it can
    // substitute a value in an unrelated fragment, handle variable arguments here.
    let scoped = arguments
        .values()
        .any(|arg| arg.fragment && !arg.selected && arg.supplied);
    if errors.is_empty() {
        for (pos, arg) in arguments {
            if errors.len() == MAX_ERRORS {
                break;
            }
            if arg.selected && !scoped {
                continue; // The engine can check this argument itself.
            }
            if !valid_input(schema, &arg.input.ty, arg.value, values.filter(|_| arg.selected)) {
                errors.push(InvalidUsage {
                    error: ServerError::new(
                        format!(
                            r#"Invalid value for argument "{}", expected type "{}""#,
                            arg.input.name,
                            MetaTypeName::create(&arg.input.ty).unwrap_non_null()
                        ),
                        None,
                    ),
                    argument: pos,
                    occurrence: None,
                });
            }
        }
    }
    (errors, scoped)
}

struct Checker<'a, 'e> {
    schema: &'a Registry,
    variables: HashMap<&'a Name, &'a Positioned<VariableDefinition>>,
    errors: &'e mut Vec<InvalidUsage>,
    arguments: &'e mut BTreeMap<Pos, Argument<'a>>,
    values: Option<&'e Variables>,
    shape_values: Option<&'e Variables>,
    selected: bool,
}

impl<'a> Checker<'a, '_> {
    fn operation(&mut self, operation: &'a OperationDefinition, fragments: &'a Fragments) {
        self.directives(&operation.directives, false);
        // A shared fragment is checked once in each operation's variable scope, even when skipped.
        let mut visited = HashSet::new();
        let mut pending = vec![(&operation.selection_set.node, root_type(operation.ty), false)];
        while self.errors.len() < MAX_ERRORS
            && let Some((set, parent, named)) = pending.pop()
        {
            let parent_type = self.schema.types.get(parent);
            for selection in &set.items {
                self.directives(selection.node.directives(), named);
                match &selection.node {
                    Selection::Field(field) => {
                        let field = &field.node;
                        if field.arguments.is_empty() && field.selection_set.node.items.is_empty() {
                            continue;
                        }
                        let Some(def) = parent_type.and_then(|ty| ty.field_by_name(&field.name.node)) else {
                            continue;
                        };
                        self.arguments(&field.arguments, &def.args, named);
                        if !field.selection_set.node.items.is_empty() {
                            pending.push((
                                &field.selection_set.node,
                                MetaTypeName::concrete_typename(&def.ty),
                                named,
                            ));
                        }
                    }
                    Selection::FragmentSpread(spread) => {
                        let name = &spread.node.fragment_name.node;
                        if visited.insert(name)
                            && let Some(fragment) = fragments.get(name)
                        {
                            self.directives(&fragment.node.directives, true);
                            pending.push((
                                &fragment.node.selection_set.node,
                                fragment.node.type_condition.node.on.node.as_str(),
                                true,
                            ));
                        }
                    }
                    Selection::InlineFragment(fragment) => {
                        let on = fragment
                            .node
                            .type_condition
                            .as_ref()
                            .map_or(parent, |condition| condition.node.on.node.as_str());
                        pending.push((&fragment.node.selection_set.node, on, named));
                    }
                }
            }
        }
    }

    fn directives(&mut self, directives: &'a [Positioned<Directive>], named: bool) {
        for directive in directives {
            if let Some(def) = self.schema.directives.get(directive.node.name.node.as_str()) {
                self.arguments(&directive.node.arguments, &def.args, named);
            }
        }
    }

    fn arguments(
        &mut self,
        arguments: &'a [(Positioned<Name>, Positioned<QueryValue>)],
        inputs: &'a IndexMap<String, MetaInputValue>,
        named: bool,
    ) {
        for (name, value) in arguments {
            if self.errors.len() == MAX_ERRORS {
                return;
            }
            let Some(input) = inputs.get(name.node.as_str()) else {
                continue;
            };
            if !valid_shape(self.schema, &input.ty, &value.node, self.shape_values, false) {
                self.errors.push(InvalidUsage {
                    error: ServerError::new(
                        format!(
                            r#"Invalid value for argument "{}", expected type "{}""#,
                            input.name, input.ty
                        ),
                        None,
                    ),
                    argument: name.pos,
                    occurrence: None,
                });
            }
            if let Some(supplied) = self.value(value, input) {
                self.arguments
                    .entry(name.pos)
                    .or_insert(Argument {
                        input,
                        value: &value.node,
                        selected: false,
                        fragment: named,
                        supplied,
                    })
                    .selected |= self.selected;
            }
        }
    }

    /// For an argument with variables in a multi-operation document, return whether
    /// the engine would be able to substitute every variable in it.
    fn value(&mut self, value: &Positioned<QueryValue>, input: &MetaInputValue) -> Option<bool> {
        // Count all variable tokens in source order, even in untyped parts of a custom scalar.
        let mut occurrence = 0;
        let mut supplied = true;
        let mut pending = Vec::new();
        let mut next = Some((&value.node, Some(input.ty.as_str()), input.default_value.is_some()));
        while let Some((literal, ty, has_default)) = next {
            match literal {
                QueryValue::Variable(name) => {
                    if let Some(ty) = ty {
                        let nested = (!matches!(value.node, QueryValue::Variable(_))).then_some(occurrence);
                        self.usage(name, ty, has_default, value.pos, nested);
                    }
                    occurrence += 1;
                    if let Some(values) = self.values {
                        supplied &= values.contains_key(name);
                    }
                }
                QueryValue::List(items) => {
                    // A custom scalar can itself accept a list literal. Its elements keep the scalar type.
                    let item = ty.map(|ty| match MetaTypeName::create(ty).unwrap_non_null() {
                        MetaTypeName::List(item) => item,
                        _ => MetaTypeName::concrete_typename(ty),
                    });
                    pending.extend(items.iter().rev().map(|value| (value, item, false)));
                }
                QueryValue::Object(fields) => {
                    let parent = ty.and_then(|ty| self.schema.types.get(MetaTypeName::concrete_typename(ty)));
                    for (name, value) in fields.iter().rev() {
                        let field = match parent {
                            Some(MetaType::InputObject { input_fields, .. }) => input_fields.get(name.as_str()),
                            _ => None,
                        };
                        pending.push((
                            value,
                            field.map(|f| f.ty.as_str()),
                            field.is_some_and(|f| f.default_value.is_some()),
                        ));
                    }
                }
                _ => {}
            }
            next = pending.pop();
        }
        (self.values.is_some() && occurrence > 0).then_some(supplied)
    }

    fn usage(&mut self, name: &Name, ty: &str, location_default: bool, argument: Pos, occurrence: Option<usize>) {
        if self.errors.len() == MAX_ERRORS {
            return;
        }
        let Some(def) = self.variables.get(name) else {
            return; // Undefined variables have their own validation rule.
        };
        let declared = &def.node.var_type.node;
        let variable_default = !matches!(def.node.default_value(), None | Some(Value::Null));
        if !compatible(declared, ty, variable_default || location_default) {
            let error = ServerError::new(
                format!(r#"Variable "${name}" of type "{declared}" used in position expecting type "{ty}"."#),
                Some(def.pos),
            );
            self.errors.push(InvalidUsage {
                error,
                argument,
                occurrence,
            });
        }
    }
}

/// Check only the shapes the engine loses or omits. Scalar callbacks, required fields,
/// unknown fields and enum membership still belong to its existing validation pass.
fn valid_shape(
    schema: &Registry,
    ty: &str,
    value: &QueryValue,
    values: Option<&Variables>,
    variable_value: bool,
) -> bool {
    if !matches!(
        schema.types.get(MetaTypeName::concrete_typename(ty)),
        Some(MetaType::Enum { .. } | MetaType::InputObject { .. })
    ) {
        return true;
    }
    if let QueryValue::Variable(name) = value {
        return values
            .and_then(|values| values.get(name))
            .is_none_or(|value| valid_shape(schema, ty, &value.clone().into_value(), None, true));
    }
    if matches!(value, QueryValue::Null) {
        return true;
    }
    let ty = MetaTypeName::create(ty).unwrap_non_null();
    if let MetaTypeName::List(item) = ty {
        return match value {
            QueryValue::List(items) => items
                .iter()
                .all(|value| valid_shape(schema, item, value, values, variable_value)),
            _ => valid_shape(schema, item, value, values, variable_value),
        };
    }
    let MetaTypeName::Named(name) = ty else { return true };
    match schema.types.get(name) {
        Some(MetaType::Enum { .. }) => variable_value || !matches!(value, QueryValue::String(_)),
        Some(MetaType::InputObject { input_fields, .. }) => {
            let QueryValue::Object(fields) = value else {
                return false;
            };
            fields.iter().all(|(name, value)| {
                input_fields
                    .get(name.as_str())
                    .is_none_or(|field| valid_shape(schema, &field.ty, value, values, variable_value))
            })
        }
        _ => true,
    }
}

/// The engine skips an argument if any variable cannot be substituted. Check literal
/// siblings as well, so an invalid list item cannot be hidden behind a missing variable.
fn valid_input(schema: &Registry, ty: &str, value: &QueryValue, values: Option<&Variables>) -> bool {
    if let QueryValue::Variable(name) = value {
        return values
            .and_then(|vars| vars.get(name))
            .is_none_or(|value| valid_input(schema, ty, &value.clone().into_value(), None));
    }
    let ty = MetaTypeName::create(ty);
    if matches!(value, QueryValue::Null) {
        return !ty.is_non_null();
    }
    if let MetaTypeName::List(item) = ty.unwrap_non_null() {
        return match value {
            QueryValue::List(items) => items.iter().all(|v| valid_input(schema, item, v, values)),
            _ => valid_input(schema, item, value, values),
        };
    }
    let MetaTypeName::Named(name) = ty.unwrap_non_null() else {
        return false;
    };
    match schema.types.get(name) {
        Some(MetaType::InputObject { input_fields, .. }) => {
            let QueryValue::Object(fields) = value else {
                return false;
            };
            fields.keys().all(|key| input_fields.contains_key(key.as_str()))
                && input_fields
                    .values()
                    .all(|field| match fields.get(field.name.as_str()) {
                        Some(value) => valid_input(schema, &field.ty, value, values),
                        None => field.default_value.is_some() || !MetaTypeName::create(&field.ty).is_non_null(),
                    })
        }
        Some(MetaType::Enum { enum_values, .. }) => match value {
            QueryValue::Enum(key) => enum_values.contains_key(key.as_str()),
            QueryValue::String(key) => enum_values.contains_key(key),
            _ => false,
        },
        Some(MetaType::Scalar {
            is_valid: Some(check), ..
        }) => {
            // A custom scalar can only check a complete object. In an unselected operation,
            // validate constant objects but leave variables unresolved until that operation runs.
            if values.is_none()
                && matches!(value, QueryValue::Object(_))
                && !crate::schema::document::BUILTIN_SCALARS.contains(&name)
            {
                return value.clone().into_const().is_none_or(|value| check(&value));
            }

            value
                .clone()
                .into_const_with(|key| Ok::<_, ()>(values.and_then(|vars| vars.get(&key)).cloned().unwrap_or_default()))
                .is_ok_and(|value| check(&value))
        }
        _ => true,
    }
}

/// Find the dollar signs in an already parsed document, ignoring comments and string contents.
fn variable_tokens(query: &str) -> Vec<Pos> {
    #[derive(Clone, Copy)]
    enum Mode {
        Code,
        Comment,
        Quoted,
        Block,
    }
    use Mode::*;

    let mut tokens = Vec::new();
    let mut mode = Code;
    let mut pos = Pos::from((1, 1));
    let mut chars = query.chars();
    while let Some(ch) = chars.next() {
        match (mode, ch) {
            (Code, '$') => tokens.push(pos),
            (Code, '#') => mode = Comment,
            (Comment, '\r' | '\n') => mode = Code,
            (Code | Block, '"') if chars.as_str().starts_with("\"\"") => {
                mode = if matches!(mode, Code) { Block } else { Code };
                chars.nth(1);
                pos.column += 2;
            }
            (Code, '"') => mode = Quoted,
            (Quoted, '"') => mode = Code,
            (Quoted, '\\') => {
                chars.next();
                pos.column += 1;
            }
            (Block, '\\') if chars.as_str().starts_with("\"\"\"") => {
                chars.nth(2);
                pos.column += 3;
            }
            _ => {}
        }
        match ch {
            '\n' => pos = Pos::from((pos.line + 1, 1)),
            '\r' => pos.column = 1,
            _ => pos.column += 1,
        }
    }
    tokens
}

/// A default can relax only the outer non-null requirement, never that of a list's elements.
fn compatible(variable: &Type, expected: &str, has_default: bool) -> bool {
    let expected = MetaTypeName::create(expected);
    if expected.is_non_null() && variable.nullable && !has_default {
        return false;
    }
    match (&variable.base, expected.unwrap_non_null()) {
        (BaseType::Named(actual), MetaTypeName::Named(expected)) => actual == expected,
        (BaseType::List(actual), MetaTypeName::List(expected)) => compatible(actual, expected, false),
        _ => false,
    }
}
