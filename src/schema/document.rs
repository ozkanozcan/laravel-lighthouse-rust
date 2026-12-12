//! A small, owned representation of the schema SDL that the manipulators and the builder work on.

use std::fmt;

use async_graphql::Value;
use async_graphql::parser::types::{
    BaseType, ConstDirective, InputValueDefinition, Type, TypeKind, TypeSystemDefinition,
};
use indexmap::IndexMap;

use crate::error::SchemaError;

/// A type reference such as `[User!]!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    /// A named type.
    Named(String),
    /// A list.
    List(Box<Ty>),
    /// A non-null wrapper.
    NonNull(Box<Ty>),
}

impl Ty {
    /// A nullable named type.
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    /// A non-null named type.
    pub fn named_nn(name: impl Into<String>) -> Self {
        Self::NonNull(Box::new(Self::Named(name.into())))
    }

    /// The innermost type name.
    #[must_use]
    pub fn base(&self) -> &str {
        match self {
            Self::Named(name) => name,
            Self::List(inner) | Self::NonNull(inner) => inner.base(),
        }
    }

    /// Whether the outer type, ignoring non-null, is a list.
    #[must_use]
    pub fn is_list(&self) -> bool {
        match self {
            Self::Named(_) => false,
            Self::List(_) => true,
            Self::NonNull(inner) => inner.is_list(),
        }
    }

    /// Whether the outer type is non-null.
    #[must_use]
    pub fn is_non_null(&self) -> bool {
        matches!(self, Self::NonNull(_))
    }

    /// The type without its outer non-null wrapper.
    #[must_use]
    pub fn nullable(&self) -> &Self {
        match self {
            Self::NonNull(inner) => inner,
            other => other,
        }
    }

    /// The item type of a list, if this is one.
    #[must_use]
    pub fn item(&self) -> Option<&Self> {
        match self.nullable() {
            Self::List(inner) => Some(inner),
            _ => None,
        }
    }

    /// Replace the base name, keeping the wrappers.
    #[must_use]
    pub fn with_base(&self, name: &str) -> Self {
        match self {
            Self::Named(_) => Self::Named(name.to_owned()),
            Self::List(inner) => Self::List(Box::new(inner.with_base(name))),
            Self::NonNull(inner) => Self::NonNull(Box::new(inner.with_base(name))),
        }
    }

    pub(crate) fn from_parser(ty: &Type) -> Self {
        let inner = match &ty.base {
            BaseType::Named(name) => Self::Named(name.to_string()),
            BaseType::List(item) => Self::List(Box::new(Self::from_parser(item))),
        };

        if ty.nullable {
            inner
        } else {
            Self::NonNull(Box::new(inner))
        }
    }

    pub(crate) fn to_dynamic(&self) -> async_graphql::dynamic::TypeRef {
        use async_graphql::dynamic::TypeRef;

        match self {
            Self::Named(name) => TypeRef::Named(name.clone().into()),
            Self::List(inner) => TypeRef::List(Box::new(inner.to_dynamic())),
            Self::NonNull(inner) => TypeRef::NonNull(Box::new(inner.to_dynamic())),
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(f, "{name}"),
            Self::List(inner) => write!(f, "[{inner}]"),
            Self::NonNull(inner) => write!(f, "{inner}!"),
        }
    }
}

/// A directive applied in the schema, with constant arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct Directive {
    /// The name without `@`.
    pub name: String,
    /// The arguments.
    pub args: IndexMap<String, Value>,
}

impl Directive {
    /// A directive without arguments.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            args: IndexMap::new(),
        }
    }

    /// Add an argument.
    #[must_use]
    pub fn arg(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.args.insert(name.to_owned(), value.into());
        self
    }

    /// A string argument.
    #[must_use]
    pub fn string(&self, name: &str) -> Option<&str> {
        match self.args.get(name) {
            Some(Value::String(value)) => Some(value),
            Some(Value::Enum(value)) => Some(value.as_str()),
            _ => None,
        }
    }

    /// A boolean argument.
    #[must_use]
    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.args.get(name) {
            Some(Value::Boolean(value)) => Some(*value),
            _ => None,
        }
    }

    /// An integer argument.
    #[must_use]
    pub fn int(&self, name: &str) -> Option<i64> {
        match self.args.get(name) {
            Some(Value::Number(value)) => value.as_i64(),
            _ => None,
        }
    }

    /// A float argument.
    #[must_use]
    pub fn float(&self, name: &str) -> Option<f64> {
        match self.args.get(name) {
            Some(Value::Number(value)) => value.as_f64(),
            _ => None,
        }
    }

    /// A list of strings; a single string counts as a list of one.
    #[must_use]
    pub fn strings(&self, name: &str) -> Option<Vec<String>> {
        match self.args.get(name) {
            Some(Value::List(values)) => Some(
                values
                    .iter()
                    .filter_map(|value| match value {
                        Value::String(value) => Some(value.clone()),
                        Value::Enum(value) => Some(value.to_string()),
                        _ => None,
                    })
                    .collect(),
            ),
            Some(Value::String(value)) => Some(vec![value.clone()]),
            _ => None,
        }
    }

    /// Whether the argument is present.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.args.contains_key(name)
    }

    fn from_parser(directive: &ConstDirective) -> Self {
        Self {
            name: directive.name.node.to_string(),
            args: directive
                .arguments
                .iter()
                .map(|(name, value)| (name.node.to_string(), value.node.clone()))
                .collect(),
        }
    }
}

/// The directives on a definition.
pub trait HasDirectives {
    /// All directives.
    fn directives(&self) -> &[Directive];

    /// The first directive with this name.
    fn directive(&self, name: &str) -> Option<&Directive> {
        self.directives().iter().find(|directive| directive.name == name)
    }

    /// Every directive with this name.
    fn directives_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Directive> + 'a {
        self.directives().iter().filter(move |directive| directive.name == name)
    }

    /// Whether a directive with this name is present.
    fn has_directive(&self, name: &str) -> bool {
        self.directive(name).is_some()
    }
}

/// An argument or an input field.
#[derive(Debug, Clone, PartialEq)]
pub struct InputValueDef {
    /// The name.
    pub name: String,
    /// The description.
    pub description: Option<String>,
    /// The type.
    pub ty: Ty,
    /// The default value.
    pub default: Option<Value>,
    /// The directives.
    pub directives: Vec<Directive>,
}

impl InputValueDef {
    /// A new argument.
    pub fn new(name: impl Into<String>, ty: Ty) -> Self {
        Self {
            name: name.into(),
            description: None,
            ty,
            default: None,
            directives: Vec::new(),
        }
    }

    fn from_parser(value: &InputValueDefinition) -> Self {
        Self {
            name: value.name.node.to_string(),
            description: value.description.as_ref().map(|text| text.node.clone()),
            ty: Ty::from_parser(&value.ty.node),
            default: value.default_value.as_ref().map(|value| value.node.clone()),
            directives: value
                .directives
                .iter()
                .map(|d| Directive::from_parser(&d.node))
                .collect(),
        }
    }
}

impl HasDirectives for InputValueDef {
    fn directives(&self) -> &[Directive] {
        &self.directives
    }
}

/// A field of an object or interface type.
#[derive(Debug, Clone)]
pub struct FieldDef {
    /// The name.
    pub name: String,
    /// The description.
    pub description: Option<String>,
    /// The arguments.
    pub args: Vec<InputValueDef>,
    /// The type.
    pub ty: Ty,
    /// The directives.
    pub directives: Vec<Directive>,
}

impl FieldDef {
    /// A new field.
    pub fn new(name: impl Into<String>, ty: Ty) -> Self {
        Self {
            name: name.into(),
            description: None,
            args: Vec::new(),
            ty,
            directives: Vec::new(),
        }
    }

    /// Add a description.
    #[must_use]
    pub fn describe(mut self, description: &str) -> Self {
        self.description = Some(description.to_owned());
        self
    }

    /// An argument by name.
    #[must_use]
    pub fn arg(&self, name: &str) -> Option<&InputValueDef> {
        self.args.iter().find(|arg| arg.name == name)
    }
}

impl HasDirectives for FieldDef {
    fn directives(&self) -> &[Directive] {
        &self.directives
    }
}

/// An enum value.
#[derive(Debug, Clone)]
pub struct EnumValueDef {
    /// The name.
    pub name: String,
    /// The description.
    pub description: Option<String>,
    /// The directives.
    pub directives: Vec<Directive>,
}

impl HasDirectives for EnumValueDef {
    fn directives(&self) -> &[Directive] {
        &self.directives
    }
}

/// What kind of type a definition is.
#[derive(Debug, Clone)]
pub enum Kind {
    /// An object type.
    Object {
        /// Implemented interfaces.
        implements: Vec<String>,
        /// The fields.
        fields: Vec<FieldDef>,
    },
    /// An interface.
    Interface {
        /// Implemented interfaces.
        implements: Vec<String>,
        /// The fields.
        fields: Vec<FieldDef>,
    },
    /// A union.
    Union {
        /// The member types.
        members: Vec<String>,
    },
    /// An enum.
    Enum {
        /// The values.
        values: Vec<EnumValueDef>,
    },
    /// An input object.
    Input {
        /// The fields.
        fields: Vec<InputValueDef>,
    },
    /// A scalar.
    Scalar,
}

/// A type definition.
#[derive(Debug, Clone)]
pub struct TypeDef {
    /// The name.
    pub name: String,
    /// The description.
    pub description: Option<String>,
    /// The directives.
    pub directives: Vec<Directive>,
    /// The kind and its members.
    pub kind: Kind,
}

impl TypeDef {
    /// The fields of an object or interface.
    #[must_use]
    pub fn fields(&self) -> &[FieldDef] {
        match &self.kind {
            Kind::Object { fields, .. } | Kind::Interface { fields, .. } => fields,
            _ => &[],
        }
    }

    /// The fields of an object or interface, mutable.
    pub fn fields_mut(&mut self) -> Option<&mut Vec<FieldDef>> {
        match &mut self.kind {
            Kind::Object { fields, .. } | Kind::Interface { fields, .. } => Some(fields),
            _ => None,
        }
    }

    /// The fields of an input object.
    #[must_use]
    pub fn input_fields(&self) -> &[InputValueDef] {
        match &self.kind {
            Kind::Input { fields } => fields,
            _ => &[],
        }
    }

    /// A field by name.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.fields().iter().find(|field| field.name == name)
    }

    /// Whether the type is an object, interface or union, whose values are records.
    #[must_use]
    pub fn is_composite(&self) -> bool {
        matches!(
            self.kind,
            Kind::Object { .. } | Kind::Interface { .. } | Kind::Union { .. }
        )
    }
}

impl HasDirectives for TypeDef {
    fn directives(&self) -> &[Directive] {
        &self.directives
    }
}

/// The names of the built-in scalars.
pub const BUILTIN_SCALARS: [&str; 5] = ["Int", "Float", "String", "Boolean", "ID"];

/// A directive's SDL contract, retained for validation and executable registration.
#[derive(Debug, Clone, PartialEq)]
pub struct DirectiveDefinition {
    /// The directive name, without `@`.
    pub name: String,
    /// The declaration description.
    pub description: Option<String>,
    /// The declared arguments, including descriptions, types and defaults.
    pub args: Vec<InputValueDef>,
    /// The exact SDL locations. Executable and type-system locations remain distinct.
    pub locations: Vec<async_graphql::parser::types::DirectiveLocation>,
    /// Whether multiple occurrences at one location are permitted.
    pub repeatable: bool,
}

/// A whole schema document, with `extend` definitions merged into their types.
#[derive(Debug, Clone, Default)]
pub struct Document {
    /// The types, in definition order.
    pub types: IndexMap<String, TypeDef>,
    /// The names of directives the schema declares itself with `directive @name`.
    pub declared_directives: Vec<String>,
    /// Structured declarations in definition order; names alone do not supply executable behavior.
    pub directive_definitions: IndexMap<String, DirectiveDefinition>,
    pub(crate) registered_directives: std::collections::HashSet<String>,
    /// The paginated fields, keyed by parent type and field name.
    pub(crate) paginated: std::collections::HashMap<(String, String), super::manipulate::Pagination>,
}

impl Document {
    /// Parse SDL.
    ///
    /// # Errors
    ///
    /// [`SchemaError::Syntax`] when the SDL does not parse, [`SchemaError::Definition`] for a duplicate type or an
    /// extension of an unknown type.
    pub fn parse(sdl: &str) -> Result<Self, SchemaError> {
        let parsed =
            async_graphql::parser::parse_schema(sdl).map_err(|error| SchemaError::Syntax(error.to_string()))?;
        super::parser_checks::validate(&parsed)?;
        let mut document = Self::default();
        let mut extensions = Vec::new();
        let repeatable_locations = repeatable_locations(sdl);

        for definition in parsed.definitions {
            match definition {
                TypeSystemDefinition::Schema(_) => {}
                TypeSystemDefinition::Directive(directive) => {
                    let directive = directive.node;
                    let name = directive.name.node.to_string();
                    if document.directive_definitions.contains_key(&name) {
                        return Err(SchemaError::definition(format!(
                            "The directive @{name} is defined more than once."
                        )));
                    }
                    document.declared_directives.push(name.clone());
                    document.directive_definitions.insert(
                        name.clone(),
                        DirectiveDefinition {
                            name,
                            description: directive.description.map(|text| text.node),
                            args: directive
                                .arguments
                                .iter()
                                .map(|arg| InputValueDef::from_parser(&arg.node))
                                .collect(),
                            locations: directive.locations.iter().map(|location| location.node).collect(),
                            repeatable: directive.locations.first().is_some_and(|location| {
                                repeatable_locations.contains(&(location.pos.line, location.pos.column))
                            }),
                        },
                    );
                }
                TypeSystemDefinition::Type(ty) => {
                    let ty = ty.node;
                    let def = TypeDef {
                        name: ty.name.node.to_string(),
                        description: ty.description.as_ref().map(|text| text.node.clone()),
                        directives: ty.directives.iter().map(|d| Directive::from_parser(&d.node)).collect(),
                        kind: match &ty.kind {
                            TypeKind::Scalar => Kind::Scalar,
                            TypeKind::Object(object) => Kind::Object {
                                implements: object.implements.iter().map(|name| name.node.to_string()).collect(),
                                fields: object
                                    .fields
                                    .iter()
                                    .map(|field| field_from_parser(&field.node))
                                    .collect(),
                            },
                            TypeKind::Interface(interface) => Kind::Interface {
                                implements: interface.implements.iter().map(|name| name.node.to_string()).collect(),
                                fields: interface
                                    .fields
                                    .iter()
                                    .map(|field| field_from_parser(&field.node))
                                    .collect(),
                            },
                            TypeKind::Union(union) => Kind::Union {
                                members: union.members.iter().map(|name| name.node.to_string()).collect(),
                            },
                            TypeKind::Enum(enumeration) => Kind::Enum {
                                values: enumeration
                                    .values
                                    .iter()
                                    .map(|value| EnumValueDef {
                                        name: value.node.value.node.to_string(),
                                        description: value.node.description.as_ref().map(|text| text.node.clone()),
                                        directives: value
                                            .node
                                            .directives
                                            .iter()
                                            .map(|d| Directive::from_parser(&d.node))
                                            .collect(),
                                    })
                                    .collect(),
                            },
                            TypeKind::InputObject(input) => Kind::Input {
                                fields: input
                                    .fields
                                    .iter()
                                    .map(|field| InputValueDef::from_parser(&field.node))
                                    .collect(),
                            },
                        },
                    };

                    if ty.extend {
                        extensions.push(def);
                    } else if document.types.contains_key(&def.name) {
                        return Err(SchemaError::definition(format!(
                            "The type [{}] is defined more than once.",
                            def.name
                        )));
                    } else {
                        document.types.insert(def.name.clone(), def);
                    }
                }
            }
        }

        for extension in extensions {
            document.extend(extension)?;
        }

        Ok(document)
    }

    fn extend(&mut self, extension: TypeDef) -> Result<(), SchemaError> {
        let name = extension.name.clone();

        // `extend type Query` without a `type Query` is allowed, as in Lighthouse.
        let target = self.types.entry(name.clone()).or_insert_with(|| TypeDef {
            name: name.clone(),
            description: None,
            directives: Vec::new(),
            kind: match &extension.kind {
                Kind::Object { .. } => Kind::Object {
                    implements: Vec::new(),
                    fields: Vec::new(),
                },
                other => other.clone(),
            },
        });

        target.directives.extend(extension.directives);

        match (&mut target.kind, extension.kind) {
            (
                Kind::Object { implements, fields },
                Kind::Object {
                    implements: more,
                    fields: added,
                },
            )
            | (
                Kind::Interface { implements, fields },
                Kind::Interface {
                    implements: more,
                    fields: added,
                },
            ) => {
                implements.extend(more);
                for field in added {
                    if fields.iter().any(|existing| existing.name == field.name) {
                        return Err(SchemaError::definition(format!(
                            "The field [{name}.{}] is defined more than once.",
                            field.name
                        )));
                    }
                    fields.push(field);
                }
            }
            (Kind::Input { fields }, Kind::Input { fields: added }) => fields.extend(added),
            (Kind::Enum { values }, Kind::Enum { values: added }) => values.extend(added),
            (Kind::Union { members }, Kind::Union { members: added }) => members.extend(added),
            (Kind::Scalar, Kind::Scalar) => {}
            _ => {
                return Err(SchemaError::definition(format!(
                    "The extension of [{name}] does not match the kind of the type it extends."
                )));
            }
        }

        Ok(())
    }

    /// A type by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&TypeDef> {
        self.types.get(name)
    }

    /// Whether a type name is a known type or built-in scalar.
    #[must_use]
    pub fn has_type(&self, name: &str) -> bool {
        BUILTIN_SCALARS.contains(&name) || self.types.contains_key(name)
    }

    /// Whether values of this type are records (objects, interfaces, unions).
    #[must_use]
    pub fn is_composite(&self, name: &str) -> bool {
        self.get(name).is_some_and(TypeDef::is_composite)
    }

    /// Whether the type is an input object.
    #[must_use]
    pub fn is_input(&self, name: &str) -> bool {
        self.get(name).is_some_and(|ty| matches!(ty.kind, Kind::Input { .. }))
    }

    /// Insert a type unless one with that name exists.
    pub fn ensure(&mut self, ty: TypeDef) {
        if !self.types.contains_key(&ty.name) {
            self.types.insert(ty.name.clone(), ty);
        }
    }
}

// async-graphql-parser 7.2.1's always-present `repeatable` rule makes is_repeatable
// true even for an empty match. Recover only this keyword from syntax-validated SDL.
fn repeatable_locations(sdl: &str) -> std::collections::HashSet<(usize, usize)> {
    let mut locations = std::collections::HashSet::new();
    let mut chars = sdl.char_indices().peekable();
    let (mut line, mut column) = (1, 1);
    let (mut before, mut previous) = ("", "");
    fn take(
        chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
        line: &mut usize,
        column: &mut usize,
    ) -> (usize, char) {
        let item = chars.next().expect("syntax-validated token with lookahead");
        match item.1 {
            '\n' => {
                *line += 1;
                *column = 1;
            }
            '\r' => *column = 1,
            _ => *column += 1,
        }
        item
    }
    while let Some(&(start, ch)) = chars.peek() {
        let position = (line, column);
        take(&mut chars, &mut line, &mut column);
        if ch.is_whitespace() || matches!(ch, ',' | '|' | '\u{feff}') {
            continue;
        }
        if ch == '#' {
            while chars.peek().is_some_and(|(_, ch)| *ch != '\n' && *ch != '\r') {
                take(&mut chars, &mut line, &mut column);
            }
            continue;
        }
        if ch == '"' {
            let mut look = chars.clone();
            let block = look.next().is_some_and(|(_, ch)| ch == '"') && look.next().is_some_and(|(_, ch)| ch == '"');
            if block {
                take(&mut chars, &mut line, &mut column);
                take(&mut chars, &mut line, &mut column);
            }
            while chars.peek().is_some() {
                let (_, ch) = take(&mut chars, &mut line, &mut column);
                if ch == '\\' {
                    take(&mut chars, &mut line, &mut column);
                } else if ch == '"' {
                    let mut look = chars.clone();
                    if !block {
                        break;
                    }
                    if look.next().is_some_and(|(_, ch)| ch == '"') && look.next().is_some_and(|(_, ch)| ch == '"') {
                        take(&mut chars, &mut line, &mut column);
                        take(&mut chars, &mut line, &mut column);
                        break;
                    }
                }
            }
            before = previous;
            previous = "string";
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            while chars
                .peek()
                .is_some_and(|(_, ch)| ch.is_ascii_alphanumeric() || *ch == '_')
            {
                take(&mut chars, &mut line, &mut column);
            }
        }
        let end = chars.peek().map_or(sdl.len(), |(offset, _)| *offset);
        if before == "repeatable" && previous == "on" {
            locations.insert(position);
        }
        before = previous;
        previous = &sdl[start..end];
    }
    locations
}

fn field_from_parser(field: &async_graphql::parser::types::FieldDefinition) -> FieldDef {
    FieldDef {
        name: field.name.node.to_string(),
        description: field.description.as_ref().map(|text| text.node.clone()),
        args: field
            .arguments
            .iter()
            .map(|arg| InputValueDef::from_parser(&arg.node))
            .collect(),
        ty: Ty::from_parser(&field.ty.node),
        directives: field
            .directives
            .iter()
            .map(|d| Directive::from_parser(&d.node))
            .collect(),
    }
}
