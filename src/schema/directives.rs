//! The directives this crate understands, where they may appear, and which arguments they take.

use super::document::{Directive, Document, FieldDef, HasDirectives, Kind};
use super::manipulate::{GeneratedDirectives, PAGINATION_DIRECTIVES, pagination_kind};
use crate::error::SchemaError;

/// Where a directive may appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    /// On a field of an object or interface.
    Field,
    /// On a field argument.
    Argument,
    /// On an input object field.
    InputField,
    /// On an object type.
    Object,
    /// On an enum value.
    EnumValue,
    /// On a scalar.
    Scalar,
    /// On an interface.
    Interface,
    /// On a union.
    Union,
    /// On an input object type.
    InputObject,
}

use Location::{
    Argument as A, EnumValue as V, Field as F, InputField as I, InputObject as IO, Interface as IF, Object as O,
    Scalar as S, Union as U,
};

/// A supported directive: name, locations and argument names.
pub struct Spec {
    /// The name without `@`.
    pub name: &'static str,
    /// Where it may appear.
    pub locations: &'static [Location],
    /// The arguments it accepts.
    pub args: &'static [&'static str],
    /// The arguments it requires.
    pub required: &'static [&'static str],
}

/// Every directive this crate implements.
pub const SUPPORTED: &[Spec] = &[
    // Resolvers that query models.
    spec("all", &[F], &["model", "scopes", "builder"], &[]),
    spec("find", &[F], &["model", "scopes"], &[]),
    spec("first", &[F], &["model", "scopes"], &[]),
    spec(
        "paginate",
        &[F],
        &[
            "type",
            "model",
            "scopes",
            "defaultCount",
            "maxCount",
            "builder",
            "resolver",
        ],
        &[],
    ),
    spec(
        "count",
        &[F],
        &["relation", "model", "scopes", "columns", "distinct"],
        &[],
    ),
    spec(
        "aggregate",
        &[F],
        &["relation", "model", "column", "function", "scopes"],
        &["column", "function"],
    ),
    // Relations.
    spec(
        "belongsTo",
        &[F],
        &["relation", "scopes", "foreignKey", "ownerKey"],
        &[],
    ),
    spec("hasOne", &[F], &["relation", "scopes", "foreignKey", "localKey"], &[]),
    spec(
        "hasMany",
        &[F],
        &[
            "relation",
            "scopes",
            "foreignKey",
            "localKey",
            "type",
            "defaultCount",
            "maxCount",
        ],
        &[],
    ),
    spec(
        "belongsToMany",
        &[F],
        &[
            "relation",
            "scopes",
            "type",
            "defaultCount",
            "maxCount",
            "table",
            "foreignPivotKey",
            "relatedPivotKey",
            "parentKey",
            "relatedKey",
        ],
        &[],
    ),
    // Mutations.
    spec("create", &[F, A, I], &["model", "relation"], &[]),
    spec("createMany", &[F], &["model"], &[]),
    spec("update", &[F, A, I], &["model", "relation"], &[]),
    spec("updateMany", &[F], &["model"], &[]),
    spec("upsert", &[F, A, I], &["model", "identifyingColumns", "relation"], &[]),
    spec("upsertMany", &[F], &["model", "identifyingColumns"], &[]),
    spec("delete", &[F, A, I], &["model", "scopes", "relation"], &[]),
    spec("forceDelete", &[F], &["model", "scopes"], &[]),
    spec("restore", &[F], &["model", "scopes"], &[]),
    spec("softDeletes", &[F], &[], &[]),
    spec("trashed", &[A, I], &[], &[]),
    spec("withoutGlobalScopes", &[A, I], &["names"], &["names"]),
    spec("nest", &[A, I], &[], &[]),
    spec(
        "hasManyThrough",
        &[F],
        &[
            "relation",
            "scopes",
            "type",
            "defaultCount",
            "maxCount",
            "through",
            "firstKey",
            "secondKey",
            "localKey",
            "secondLocalKey",
        ],
        &[],
    ),
    spec(
        "hasOneThrough",
        &[F],
        &[
            "relation",
            "scopes",
            "through",
            "firstKey",
            "secondKey",
            "localKey",
            "secondLocalKey",
        ],
        &[],
    ),
    spec(
        "morphOne",
        &[F],
        &["relation", "scopes", "morphName", "morphType", "foreignKey", "localKey"],
        &[],
    ),
    spec(
        "morphMany",
        &[F],
        &[
            "relation",
            "scopes",
            "type",
            "defaultCount",
            "maxCount",
            "morphName",
            "morphType",
            "foreignKey",
            "localKey",
        ],
        &[],
    ),
    spec("morphTo", &[F], &["relation", "scopes", "id", "type"], &[]),
    spec(
        "morphToMany",
        &[F],
        &[
            "relation",
            "scopes",
            "type",
            "defaultCount",
            "maxCount",
            "morphName",
            "table",
            "foreignPivotKey",
            "relatedPivotKey",
            "parentKey",
            "relatedKey",
        ],
        &[],
    ),
    spec(
        "morphedByMany",
        &[F],
        &[
            "relation",
            "scopes",
            "type",
            "defaultCount",
            "maxCount",
            "morphName",
            "table",
            "foreignPivotKey",
            "relatedPivotKey",
            "parentKey",
            "relatedKey",
        ],
        &[],
    ),
    spec("with", &[F], &["relation", "scopes"], &["relation"]),
    spec("withCount", &[F], &["relation", "scopes"], &["relation"]),
    spec("lazyLoad", &[F], &["relations"], &["relations"]),
    spec("whereConditions", &[A], &["columns", "columnsEnum", "handler"], &[]),
    spec(
        "whereHasConditions",
        &[A],
        &["relation", "columns", "columnsEnum", "handler"],
        &[],
    ),
    spec("interface", &[IF], &["resolveType"], &[]),
    spec("union", &[U], &["resolveType"], &[]),
    spec("node", &[O], &["resolver", "model"], &[]),
    spec("globalId", &[F, A, I], &["decode"], &[]),
    spec("event", &[F], &["dispatch"], &["dispatch"]),
    spec("builder", &[F, A, I], &["method", "value"], &["method"]),
    spec(
        "rulesForArray",
        &[A, I],
        &["apply", "attribute", "messages"],
        &["apply"],
    ),
    spec("validator", &[F, IO], &["class"], &[]),
    spec("namespaced", &[F], &[], &[]),
    spec("whereAuth", &[F], &["relation", "guards"], &["relation"]),
    spec("complexity", &[F], &["resolver"], &["resolver"]),
    spec("cache", &[F], &["maxAge", "private"], &[]),
    spec("cacheKey", &[F], &[], &[]),
    spec("clearCache", &[F], &["type", "idSource", "field"], &["type"]),
    spec(
        "cacheControl",
        &[F, O, IF, U],
        &["maxAge", "scope", "inheritMaxAge"],
        &[],
    ),
    spec("upload", &[A, I], &["disk", "path", "public"], &[]),
    // Custom resolvers.
    spec("field", &[F], &["resolver"], &["resolver"]),
    spec("method", &[F], &["name"], &[]),
    spec("rename", &[F, A, I], &["attribute"], &["attribute"]),
    // Authentication and authorization.
    spec("auth", &[F], &["guards"], &[]),
    spec("guard", &[F, O], &["with"], &[]),
    spec(
        "can",
        &[F],
        &[
            "ability",
            "resolved",
            "model",
            "injectArgs",
            "args",
            "query",
            "scopes",
            "find",
            "findOrFail",
            "root",
        ],
        &["ability"],
    ),
    spec(
        "throttle",
        &[F],
        &["name", "maxAttempts", "decayMinutes", "prefix"],
        &[],
    ),
    spec(
        "canFind",
        &[F],
        &[
            "ability",
            "find",
            "model",
            "findOrFail",
            "scopes",
            "args",
            "injectArgs",
            "action",
            "returnValue",
        ],
        &["ability", "find"],
    ),
    spec(
        "canModel",
        &[F],
        &["ability", "model", "args", "injectArgs", "action", "returnValue"],
        &["ability"],
    ),
    spec(
        "canQuery",
        &[F],
        &["ability", "scopes", "args", "injectArgs", "action", "returnValue"],
        &["ability"],
    ),
    spec(
        "canResolved",
        &[F],
        &["ability", "args", "injectArgs", "action", "returnValue"],
        &["ability"],
    ),
    spec(
        "canRoot",
        &[F],
        &["ability", "args", "injectArgs", "action", "returnValue"],
        &["ability"],
    ),
    // Arguments.
    spec("inject", &[F], &["context", "name"], &["context", "name"]),
    spec("spread", &[A, I], &[], &[]),
    spec("drop", &[A, I], &[], &[]),
    spec("trim", &[F, A, I], &[], &[]),
    spec("convertEmptyStringsToNull", &[F, A, I], &[], &[]),
    spec("hash", &[A, I], &[], &[]),
    spec("rules", &[A, I], &["apply", "attribute", "messages"], &["apply"]),
    // Query builder arguments.
    spec("eq", &[F, A, I], &["key", "value"], &[]),
    spec("neq", &[A, I], &["key"], &[]),
    spec("in", &[A, I], &["key"], &[]),
    spec("notIn", &[A, I], &["key"], &[]),
    spec(
        "where",
        &[F, A, I],
        &["operator", "key", "clause", "value", "ignoreNull"],
        &[],
    ),
    spec("whereBetween", &[A, I], &["key"], &[]),
    spec("whereNotBetween", &[A, I], &["key"], &[]),
    spec("whereNull", &[F, A, I], &["key", "value"], &[]),
    spec("whereNotNull", &[F, A, I], &["key", "value"], &[]),
    spec("whereKey", &[A, I], &[], &[]),
    spec("whereJsonContains", &[A, I], &["key"], &[]),
    spec("like", &[F, A, I], &["key", "template", "value"], &[]),
    spec("limit", &[A, I], &[], &[]),
    spec("scope", &[A, I], &["name"], &[]),
    spec("search", &[A, I], &["within"], &[]),
    spec(
        "orderBy",
        &[F, A],
        &["columns", "columnsEnum", "column", "direction", "relations"],
        &[],
    ),
    // Types and schema.
    spec("model", &[O], &["class", "table"], &[]),
    spec("enum", &[V], &["value"], &["value"]),
    spec("scalar", &[S], &["class"], &["class"]),
    spec("deprecated", &[F, A, I, V], &["reason"], &[]),
    spec("show", &[F], &["env"], &["env"]),
    spec("hide", &[F], &["env"], &["env"]),
];

const fn spec(
    name: &'static str,
    locations: &'static [Location],
    args: &'static [&'static str],
    required: &'static [&'static str],
) -> Spec {
    Spec {
        name,
        locations,
        args,
        required,
    }
}

/// Lighthouse directives this crate does not implement yet; using one fails the schema with a clear message.
pub const NOT_SUPPORTED: &[&str] = &["async", "bind", "broadcast", "feature", "subscription"];

/// The spec of a supported directive.
#[must_use]
pub fn spec_of(name: &str) -> Option<&'static Spec> {
    SUPPORTED.iter().find(|spec| spec.name == name)
}

pub(crate) fn registered_definition<'a>(
    document: &'a Document,
    name: &str,
) -> Result<&'a super::document::DirectiveDefinition, SchemaError> {
    let definition = document
        .directive_definitions
        .get(name)
        .ok_or_else(|| SchemaError::definition(format!("No definition remains for registered directive @{name}.")))?;
    if definition.name != name {
        return Err(SchemaError::definition(format!(
            "The definition for registered directive @{name} has a different name."
        )));
    }
    Ok(definition)
}

fn check(
    directive: &Directive,
    location: Location,
    place: &str,
    document: &Document,
    stage: ValidationStage<'_>,
) -> Result<(), SchemaError> {
    check_with_location(directive, location, place, document, stage, None)
}

fn validate_null_filter(directive: &Directive, location: Location, place: &str) -> Result<(), SchemaError> {
    if !matches!(directive.name.as_str(), "whereNull" | "whereNotNull") {
        return Ok(());
    }

    let issue = match location {
        Location::Field if directive.bool("value").is_none() => Some("requires a boolean `value`"),
        Location::Field => match directive.args.get("key") {
            Some(super::Value::String(key)) if !key.trim().is_empty() => None,
            Some(_) => Some("requires `key` to be a non-empty string"),
            None => None,
        },
        Location::Argument | Location::InputField if directive.has("value") => {
            Some("does not accept a `value` argument")
        }
        _ => None,
    };

    if let Some(issue) = issue {
        return Err(SchemaError::definition(format!(
            "The @{} directive on {place} {issue}.",
            directive.name
        )));
    }

    Ok(())
}

fn check_with_location(
    directive: &Directive,
    location: Location,
    place: &str,
    document: &Document,
    stage: ValidationStage<'_>,
    declared_location: Option<super::DirectiveLocation>,
) -> Result<(), SchemaError> {
    if directive.name == "lighthouseNodeField" {
        return Err(SchemaError::definition(format!(
            "The reserved directive @lighthouseNodeField on {place} requires an unchanged builtin-generated field."
        )));
    }
    if matches!(stage, ValidationStage::ReservedSource) {
        return Ok(());
    }

    validate_null_filter(directive, location, place)?;

    if matches!(directive.name.as_str(), "upsert" | "upsertMany")
        && let Some(columns) = directive.args.get("identifyingColumns")
    {
        use super::Value;

        let valid = match columns {
            Value::Null | Value::String(_) => true,
            Value::List(items) => {
                let mut seen = std::collections::HashSet::new();
                !items.is_empty()
                    && items
                        .iter()
                        .all(|item| matches!(item, Value::String(name) if seen.insert(name)))
            }
            _ => false,
        };
        if !valid {
            return Err(SchemaError::definition(format!(
                "The `identifyingColumns` argument of @{} on {place} must be a non-empty list of distinct strings.",
                directive.name
            )));
        }
    }

    if document.registered_directives.contains(&directive.name) {
        use super::DirectiveLocation as L;
        let declared_location = declared_location.unwrap_or(match location {
            Location::Field => L::FieldDefinition,
            Location::Argument => L::ArgumentDefinition,
            Location::InputField => L::InputFieldDefinition,
            Location::Object => L::Object,
            Location::EnumValue => L::EnumValue,
            Location::Scalar => L::Scalar,
            Location::Interface => L::Interface,
            Location::Union => L::Union,
            Location::InputObject => L::InputObject,
        });
        let definition = registered_definition(document, &directive.name)?;
        if !definition.locations.contains(&declared_location) {
            return Err(SchemaError::definition(format!(
                "The directive @{} can not be used on {place}.",
                directive.name
            )));
        }
        for name in directive.args.keys() {
            if !definition.args.iter().any(|arg| &arg.name == name) {
                return Err(SchemaError::definition(format!(
                    "The directive @{} on {place} has no argument `{name}`.",
                    directive.name
                )));
            }
        }
        for arg in &definition.args {
            if !directive.args.contains_key(&arg.name) && arg.ty.is_non_null() && arg.default.is_none() {
                return Err(SchemaError::definition(format!(
                    "The directive @{} on {place} requires the argument `{}`.",
                    directive.name, arg.name
                )));
            }
        }
        return Ok(());
    }

    // Check hidden fields before removal and surviving fields after AST hooks, even for SDL-declared directives.
    if location == Location::Field && PAGINATION_DIRECTIVES.contains(&directive.name.as_str()) {
        pagination_kind(directive)?;
    }

    if matches!(directive.name.as_str(), "specifiedBy" | "oneOf")
        || (document.registered_directives.is_empty() && document.declared_directives.contains(&directive.name))
    {
        return Ok(());
    }

    let Some(spec) = spec_of(&directive.name) else {
        if NOT_SUPPORTED.contains(&directive.name.as_str()) {
            return Err(SchemaError::definition(format!(
                "The Lighthouse directive @{} on {place} is not supported by laravel-lighthouse yet.",
                directive.name
            )));
        }

        if document.directive_definitions.contains_key(&directive.name) {
            return Err(SchemaError::definition(format!(
                "No executable directive registered for @{} on {place}.",
                directive.name
            )));
        }
        return Err(SchemaError::definition(format!(
            "No directive found for `{}` on {place}.",
            directive.name
        )));
    };

    if !spec.locations.contains(&location) {
        return Err(SchemaError::definition(format!(
            "The directive @{} can not be used on {place}.",
            directive.name
        )));
    }

    for arg in directive.args.keys() {
        if !spec.args.contains(&arg.as_str()) {
            return Err(SchemaError::definition(format!(
                "The directive @{} on {place} has no argument `{arg}`.",
                directive.name
            )));
        }
    }

    for required in spec.required {
        if !directive.args.contains_key(*required) {
            return Err(SchemaError::definition(format!(
                "The directive @{} on {place} requires the argument `{required}`.",
                directive.name
            )));
        }
    }

    Ok(())
}

// Resolve constants against final input types without admitting private annotations through this check.
pub(crate) fn validate_constants(document: &Document) -> Result<(), SchemaError> {
    if document.registered_directives.is_empty() {
        return Ok(());
    }
    for definition in document.directive_definitions.values() {
        for arg in &definition.args {
            if let Some(default) = &arg.default
                && !valid_constant(document, &arg.ty, default)
            {
                return Err(SchemaError::definition(format!(
                    "The directive @{} has an invalid default for `{}`.",
                    definition.name, arg.name
                )));
            }
            check_constants(
                arg.directives(),
                &format!("[@{}({}:)]", definition.name, arg.name),
                document,
            )?;
        }
    }
    for ty in document.types.values() {
        check_constants(ty.directives(), &format!("type [{}]", ty.name), document)?;
        for field in ty.fields() {
            check_constants(field.directives(), &format!("[{}.{}]", ty.name, field.name), document)?;
            for arg in &field.args {
                check_constants(
                    arg.directives(),
                    &format!("[{}.{}({}:)]", ty.name, field.name, arg.name),
                    document,
                )?;
            }
        }
        for field in ty.input_fields() {
            check_constants(field.directives(), &format!("[{}.{}]", ty.name, field.name), document)?;
        }
        if let Kind::Enum { values } = &ty.kind {
            for value in values {
                check_constants(value.directives(), &format!("[{}.{}]", ty.name, value.name), document)?;
            }
        }
    }
    Ok(())
}

// Builtin visibility must not erase source errors, while surviving fields remain repairable by AST hooks.
pub(crate) fn validate_discarded_constants(
    document: &Document,
    fields: &[(String, FieldDef)],
) -> Result<(), SchemaError> {
    for (parent, field) in fields {
        check_constants(field.directives(), &format!("[{parent}.{}]", field.name), document)?;
        for arg in &field.args {
            check_constants(
                arg.directives(),
                &format!("[{parent}.{}({}:)]", field.name, arg.name),
                document,
            )?;
        }
    }
    Ok(())
}

fn check_constants(directives: &[Directive], place: &str, document: &Document) -> Result<(), SchemaError> {
    for directive in directives {
        if document.registered_directives.contains(&directive.name) {
            let definition = registered_definition(document, &directive.name)?;
            for arg in &definition.args {
                if let Some(value) = directive.args.get(&arg.name)
                    && !valid_constant(document, &arg.ty, value)
                {
                    return Err(SchemaError::definition(format!(
                        "The directive @{} on {place} has an invalid value for `{}` (expected {}).",
                        directive.name, arg.name, arg.ty
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn valid_constant(document: &Document, ty: &super::document::Ty, value: &super::Value) -> bool {
    use super::Value as V;
    use super::document::Ty;
    if value == &V::Null {
        return !ty.is_non_null();
    }
    match ty.nullable() {
        Ty::List(item) => match value {
            V::List(values) => values.iter().all(|value| valid_constant(document, item, value)),
            value => valid_constant(document, item, value),
        },
        Ty::Named(name) => match name.as_str() {
            "Int" => matches!(value, V::Number(n) if n.as_i64().is_some_and(|n| i32::try_from(n).is_ok())),
            "Float" => matches!(value, V::Number(_)),
            "String" => matches!(value, V::String(_)),
            "Boolean" => matches!(value, V::Boolean(_)),
            "ID" => matches!(value, V::String(_)) || matches!(value, V::Number(n) if n.is_i64() || n.is_u64()),
            _ => match document.get(name).map(|def| &def.kind) {
                Some(Kind::Enum { values }) => {
                    matches!(value, V::Enum(name) if values.iter().any(|def| def.name == name.as_str()))
                }
                Some(Kind::Input { fields }) => match value {
                    V::Object(values) => {
                        values
                            .keys()
                            .all(|name| fields.iter().any(|def| def.name == name.as_str()))
                            && fields.iter().all(|def| {
                                values
                                    .get(def.name.as_str())
                                    .map_or(!def.ty.is_non_null() || def.default.is_some(), |value| {
                                        valid_constant(document, &def.ty, value)
                                    })
                            })
                    }
                    _ => false,
                },
                Some(Kind::Scalar) => true,
                _ => false,
            },
        },
        Ty::NonNull(_) => unreachable!("nullable removes non-null wrapper"),
    }
}

/// Check that every directive in the document is known, placed where it may appear, and has valid arguments.
///
/// # Errors
///
/// [`SchemaError::Definition`] naming the first offending directive.
pub fn validate(document: &Document) -> Result<(), SchemaError> {
    validate_admission(document)?;
    validate_constants(document)
}

pub(crate) fn validate_admission(document: &Document) -> Result<(), SchemaError> {
    validate_document(document, ValidationStage::Source)
}

/// Preserve source directive checks on a subtree that builtins are about to discard.
pub(crate) fn validate_discarded_field(parent: &str, field: &FieldDef, document: &Document) -> Result<(), SchemaError> {
    for directive in field.directives() {
        check(
            directive,
            Location::Field,
            &format!("[{parent}.{}]", field.name),
            document,
            ValidationStage::Source,
        )?;
    }
    for arg in &field.args {
        for directive in arg.directives() {
            check(
                directive,
                Location::Argument,
                &format!("[{parent}.{}({}:)]", field.name, arg.name),
                document,
                ValidationStage::Source,
            )?;
        }
    }
    Ok(())
}

pub(crate) fn validate_reserved_source(document: &Document) -> Result<(), SchemaError> {
    validate_document(document, ValidationStage::ReservedSource)
}

pub(crate) fn validate_manipulated(document: &Document, generated: &GeneratedDirectives) -> Result<(), SchemaError> {
    validate_document(document, ValidationStage::Manipulated(generated))
}

#[derive(Clone, Copy)]
enum ValidationStage<'a> {
    ReservedSource,
    Source,
    Manipulated(&'a GeneratedDirectives),
}

fn validate_document(document: &Document, stage: ValidationStage<'_>) -> Result<(), SchemaError> {
    for name in &document.registered_directives {
        registered_definition(document, name)?;
    }
    let mut relay_node_seen = false;

    if !document.registered_directives.is_empty() {
        for definition in document.directive_definitions.values() {
            let mut names = std::collections::HashSet::new();
            let mut locations = Vec::new();
            for location in &definition.locations {
                if locations.contains(location) {
                    return Err(SchemaError::definition(format!(
                        "A location of @{} is defined more than once.",
                        definition.name
                    )));
                }
                locations.push(*location);
            }
            for arg in &definition.args {
                if !names.insert(&arg.name) {
                    return Err(SchemaError::definition(format!(
                        "The argument @{}({}:) is defined more than once.",
                        definition.name, arg.name
                    )));
                }

                for directive in arg.directives() {
                    check(
                        directive,
                        Location::Argument,
                        &format!("[@{}({}:)]", definition.name, arg.name),
                        document,
                        stage,
                    )?;
                }
            }
        }
    }
    for ty in document.types.values() {
        let location = match ty.kind {
            Kind::Object { .. } => Location::Object,
            Kind::Scalar => Location::Scalar,
            Kind::Interface { .. } => Location::Interface,
            Kind::Union { .. } => Location::Union,
            Kind::Input { .. } => Location::InputObject,
            Kind::Enum { .. } => Location::Object,
        };

        for directive in ty.directives() {
            let enum_location = matches!(ty.kind, Kind::Enum { .. }).then_some(super::DirectiveLocation::Enum);
            check_with_location(
                directive,
                location,
                &format!("type [{}]", ty.name),
                document,
                stage,
                enum_location,
            )?;
        }

        for field in ty.fields() {
            let place = format!("[{}.{}]", ty.name, field.name);
            for directive in field.directives() {
                if let ValidationStage::Manipulated(generated) = stage
                    && directive.name == "lighthouseNodeField"
                    && !relay_node_seen
                    && generated.authorizes_relay_node(&ty.name, field)
                {
                    relay_node_seen = true;
                    continue;
                }
                check(directive, Location::Field, &place, document, stage)?;
            }
            for arg in &field.args {
                for directive in arg.directives() {
                    check(
                        directive,
                        Location::Argument,
                        &format!("[{}.{}({}:)]", ty.name, field.name, arg.name),
                        document,
                        stage,
                    )?;
                }
            }
        }

        for field in ty.input_fields() {
            for directive in field.directives() {
                check(
                    directive,
                    Location::InputField,
                    &format!("[{}.{}]", ty.name, field.name),
                    document,
                    stage,
                )?;
            }
        }

        if let Kind::Enum { values } = &ty.kind {
            for value in values {
                for directive in value.directives() {
                    check(
                        directive,
                        Location::EnumValue,
                        &format!("[{}.{}]", ty.name, value.name),
                        document,
                        stage,
                    )?;
                }
            }
        }
    }

    Ok(())
}
