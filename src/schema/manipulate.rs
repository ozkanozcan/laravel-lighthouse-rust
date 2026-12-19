//! Schema manipulation: the types and arguments that `@paginate`, paginated relations and `@orderBy` generate, and
//! `@show`/`@hide`.

use async_graphql::Value;

use super::document::{Directive, Document, EnumValueDef, FieldDef, HasDirectives, InputValueDef, Kind, Ty, TypeDef};
use crate::error::SchemaError;
use crate::naming::{enum_value_name, studly};
use crate::registry::Settings;

/// The pagination styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaginationKind {
    /// Offset pagination with a total (`PaginatorInfo`).
    Paginator,
    /// Offset pagination without a total (`SimplePaginatorInfo`).
    Simple,
    /// Relay cursor connection (`PageInfo`).
    Connection,
}

/// How a paginated field pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pagination {
    /// The style.
    pub kind: PaginationKind,
    /// The item type.
    pub node: String,
    /// The largest page size, if limited.
    pub max_count: Option<u64>,
}

/// Apply every manipulation to the document.
///
/// # Errors
///
/// [`SchemaError::Definition`] for an invalid pagination or ordering setup, or a reference to an unknown type.
pub fn manipulate(document: &mut Document, settings: &Settings) -> Result<(), SchemaError> {
    transform(document, settings)?;
    check_references(document)
}

/// Private generation evidence, kept outside the mutable document exposed to AST hooks.
pub(crate) struct GeneratedDirectives {
    relay_node: Option<FieldDef>,
    pub(crate) discarded_fields: Vec<(String, FieldDef)>,
}

impl GeneratedDirectives {
    pub(crate) fn authorizes_relay_node(&self, parent: &str, field: &FieldDef) -> bool {
        self.relay_node.as_ref().is_some_and(|generated| {
            parent == "Query"
                && field.name == generated.name
                && field.description == generated.description
                && field.ty == generated.ty
                && field.directives == generated.directives
                && field.args.len() == generated.args.len()
                && field.args.iter().zip(&generated.args).all(|(actual, expected)| {
                    actual.name == expected.name
                        && actual.description == expected.description
                        && actual.ty == expected.ty
                        && actual.default == expected.default
                        && actual.directives == expected.directives
                })
        })
    }
}

/// Transform once, retaining actual generated definitions independently of caller-owned AST data.
pub(crate) fn transform(document: &mut Document, settings: &Settings) -> Result<GeneratedDirectives, SchemaError> {
    let discarded_fields = apply_visibility(document, &settings.environment)?;
    apply_soft_deletes(document);
    let relay_node = apply_nodes(document);
    apply_pagination(document, settings)?;
    apply_order_by(document)?;
    apply_where_conditions(document)?;
    Ok(GeneratedDirectives {
        relay_node,
        discarded_fields,
    })
}

fn visible(field: &FieldDef, environment: &str) -> bool {
    let shown = field
        .directive("show")
        .and_then(|directive| directive.strings("env"))
        .is_none_or(|envs| envs.iter().any(|env| env == environment));
    let hidden = field
        .directive("hide")
        .and_then(|directive| directive.strings("env"))
        .is_some_and(|envs| envs.iter().any(|env| env == environment));
    shown && !hidden
}

fn apply_visibility(document: &mut Document, environment: &str) -> Result<Vec<(String, FieldDef)>, SchemaError> {
    let mut discarded = Vec::new();
    for ty in document.types.values() {
        for field in ty.fields().iter().filter(|field| !visible(field, environment)) {
            super::directives::validate_discarded_field(&ty.name, field, document)?;
            discarded.push((ty.name.clone(), field.clone()));
        }
    }
    for ty in document.types.values_mut() {
        if let Some(fields) = ty.fields_mut() {
            fields.retain(|field| visible(field, environment));
        }
    }
    Ok(discarded)
}

fn pagination_kind(
    directive: &Directive,
    default: Option<PaginationKind>,
) -> Result<Option<PaginationKind>, SchemaError> {
    match directive.string("type") {
        None => Ok(default),
        Some("PAGINATOR") => Ok(Some(PaginationKind::Paginator)),
        Some("SIMPLE") => Ok(Some(PaginationKind::Simple)),
        Some("CONNECTION") => Ok(Some(PaginationKind::Connection)),
        Some(other) => Err(SchemaError::definition(format!(
            "The pagination type [{other}] of @{} is not one of PAGINATOR, SIMPLE or CONNECTION.",
            directive.name
        ))),
    }
}

fn apply_pagination(document: &mut Document, settings: &Settings) -> Result<(), SchemaError> {
    let mut generated: Vec<TypeDef> = Vec::new();
    let mut found = Vec::new();

    for ty in document.types.values_mut() {
        let type_name = ty.name.clone();
        let Some(fields) = ty.fields_mut() else { continue };

        for field in fields.iter_mut() {
            let (directive, default) = if let Some(directive) = field.directive("paginate") {
                (directive.clone(), Some(PaginationKind::Paginator))
            } else if let Some(directive) = ["hasMany", "belongsToMany", "morphMany"]
                .into_iter()
                .find_map(|name| field.directive(name))
            {
                (directive.clone(), None)
            } else {
                continue;
            };

            let Some(kind) = pagination_kind(&directive, default)? else {
                continue;
            };

            if !field.ty.is_list() {
                return Err(SchemaError::definition(format!(
                    "The paginated field [{type_name}.{}] must have a list type such as [{}!]!.",
                    field.name,
                    field.ty.base()
                )));
            }

            let node = field.ty.base().to_owned();
            let default_count = directive
                .int("defaultCount")
                .and_then(|count| u64::try_from(count).ok())
                .or(settings.pagination_default_count);
            let max_count = directive
                .int("maxCount")
                .and_then(|count| u64::try_from(count).ok())
                .or(settings.pagination_max_count);

            let mut description = "Limits number of fetched items.".to_owned();
            if let Some(max) = max_count {
                description.push_str(&format!(" Maximum allowed value: {max}."));
            }

            let mut first = InputValueDef::new("first", Ty::named_nn("Int"));
            first.description = Some(description);
            first.default = default_count.map(Value::from);
            field.args.push(first);

            let (wrapper, extra) = match kind {
                PaginationKind::Paginator => {
                    let mut page = InputValueDef::new("page", Ty::named("Int"));
                    page.description = Some("The offset from which items are returned.".to_owned());
                    field.args.push(page);
                    (format!("{node}Paginator"), "PaginatorInfo")
                }
                PaginationKind::Simple => {
                    let mut page = InputValueDef::new("page", Ty::named("Int"));
                    page.description = Some("The offset from which items are returned.".to_owned());
                    field.args.push(page);
                    (format!("{node}SimplePaginator"), "SimplePaginatorInfo")
                }
                PaginationKind::Connection => {
                    let mut after = InputValueDef::new("after", Ty::named("String"));
                    after.description = Some("A cursor after which elements are returned.".to_owned());
                    field.args.push(after);
                    (format!("{node}Connection"), "PageInfo")
                }
            };

            field.ty = Ty::named_nn(&wrapper);
            generated.extend(wrapper_types(kind, &node, &wrapper, extra));
            found.push((
                (type_name.clone(), field.name.clone()),
                Pagination { kind, node, max_count },
            ));
        }
    }

    for ty in generated {
        document.ensure(ty);
    }

    document.paginated.extend(found);

    Ok(())
}

fn object(name: &str, description: &str, fields: Vec<FieldDef>) -> TypeDef {
    TypeDef {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        directives: Vec::new(),
        kind: Kind::Object {
            implements: Vec::new(),
            fields,
        },
    }
}

fn wrapper_types(kind: PaginationKind, node: &str, wrapper: &str, info: &str) -> Vec<TypeDef> {
    let mut types = Vec::new();

    match kind {
        PaginationKind::Paginator | PaginationKind::Simple => {
            types.push(object(
                wrapper,
                &format!("A paginated list of {node} items."),
                vec![
                    FieldDef::new("paginatorInfo", Ty::named_nn(info))
                        .describe("Pagination information about the list of items."),
                    FieldDef::new("data", Ty::NonNull(Box::new(Ty::List(Box::new(Ty::named_nn(node))))))
                        .describe(&format!("A list of {node} items.")),
                ],
            ));
        }
        PaginationKind::Connection => {
            let edge = format!("{node}Edge");
            types.push(object(
                wrapper,
                &format!("A paginated list of {node} edges."),
                vec![
                    FieldDef::new("pageInfo", Ty::named_nn("PageInfo"))
                        .describe("Pagination information about the list of edges."),
                    FieldDef::new("edges", Ty::NonNull(Box::new(Ty::List(Box::new(Ty::named_nn(&edge))))))
                        .describe(&format!("A list of {node} edges.")),
                ],
            ));
            types.push(object(
                &edge,
                &format!("An edge that contains a node of type {node} and a cursor."),
                vec![
                    FieldDef::new("node", Ty::named_nn(node)).describe(&format!("The {node} node.")),
                    FieldDef::new("cursor", Ty::named_nn("String"))
                        .describe("A unique cursor that can be used for pagination."),
                ],
            ));
        }
    }

    types.push(match kind {
        PaginationKind::Paginator => object(
            "PaginatorInfo",
            "Information about pagination using a fully featured paginator.",
            vec![
                FieldDef::new("count", Ty::named_nn("Int")).describe("Number of items in the current page."),
                FieldDef::new("currentPage", Ty::named_nn("Int")).describe("Index of the current page."),
                FieldDef::new("firstItem", Ty::named("Int")).describe("Index of the first item in the current page."),
                FieldDef::new("hasMorePages", Ty::named_nn("Boolean")).describe("Are there more pages after this one?"),
                FieldDef::new("lastItem", Ty::named("Int")).describe("Index of the last item in the current page."),
                FieldDef::new("lastPage", Ty::named_nn("Int")).describe("Index of the last available page."),
                FieldDef::new("perPage", Ty::named_nn("Int")).describe("Number of items per page."),
                FieldDef::new("total", Ty::named_nn("Int")).describe("Number of total available items."),
            ],
        ),
        PaginationKind::Simple => object(
            "SimplePaginatorInfo",
            "Information about pagination using a simple paginator.",
            vec![
                FieldDef::new("count", Ty::named_nn("Int")).describe("Number of items in the current page."),
                FieldDef::new("currentPage", Ty::named_nn("Int")).describe("Index of the current page."),
                FieldDef::new("firstItem", Ty::named("Int")).describe("Index of the first item in the current page."),
                FieldDef::new("lastItem", Ty::named("Int")).describe("Index of the last item in the current page."),
                FieldDef::new("perPage", Ty::named_nn("Int")).describe("Number of items per page."),
                FieldDef::new("hasMorePages", Ty::named_nn("Boolean")).describe("Are there more pages after this one?"),
            ],
        ),
        PaginationKind::Connection => object(
            "PageInfo",
            "Information about pagination using a Relay style cursor connection.",
            vec![
                FieldDef::new("hasNextPage", Ty::named_nn("Boolean"))
                    .describe("When paginating forwards, are there more items?"),
                FieldDef::new("hasPreviousPage", Ty::named_nn("Boolean"))
                    .describe("When paginating backwards, are there more items?"),
                FieldDef::new("startCursor", Ty::named("String"))
                    .describe("The cursor to continue paginating backwards."),
                FieldDef::new("endCursor", Ty::named("String")).describe("The cursor to continue paginating forwards."),
                FieldDef::new("total", Ty::named_nn("Int"))
                    .describe("Total number of nodes in the paginated connection."),
                FieldDef::new("count", Ty::named_nn("Int")).describe("Number of nodes in the current page."),
                FieldDef::new("currentPage", Ty::named_nn("Int")).describe("Index of the current page."),
                FieldDef::new("lastPage", Ty::named_nn("Int")).describe("Index of the last available page."),
            ],
        ),
    });

    types
}

fn sort_order() -> TypeDef {
    TypeDef {
        name: "SortOrder".to_owned(),
        description: Some("Directions for ordering a list of records.".to_owned()),
        directives: Vec::new(),
        kind: Kind::Enum {
            values: vec![
                EnumValueDef {
                    name: "ASC".to_owned(),
                    description: Some("Sort records in ascending order.".to_owned()),
                    directives: Vec::new(),
                },
                EnumValueDef {
                    name: "DESC".to_owned(),
                    description: Some("Sort records in descending order.".to_owned()),
                    directives: Vec::new(),
                },
            ],
        },
    }
}

fn order_by_clause(name: &str, description: &str, column_type: &str) -> TypeDef {
    let mut column = InputValueDef::new("column", Ty::named_nn(column_type));
    column.description = Some("The column that is used for ordering.".to_owned());
    let mut order = InputValueDef::new("order", Ty::named_nn("SortOrder"));
    order.description = Some("The direction that is used for ordering.".to_owned());

    TypeDef {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        directives: Vec::new(),
        kind: Kind::Input {
            fields: vec![column, order],
        },
    }
}

fn apply_order_by(document: &mut Document) -> Result<(), SchemaError> {
    let mut generated = Vec::new();

    for ty in document.types.values_mut() {
        let type_name = ty.name.clone();
        let Some(fields) = ty.fields_mut() else { continue };

        for field in fields.iter_mut() {
            let field_name = field.name.clone();

            for arg in &mut field.args {
                let Some(directive) = arg.directive("orderBy").cloned() else {
                    continue;
                };

                if directive.has("relations") {
                    return Err(SchemaError::definition(format!(
                        "@orderBy(relations: ...) on [{type_name}.{field_name}] is not supported by laravel-lighthouse yet."
                    )));
                }

                if directive.has("columns") && directive.has("columnsEnum") {
                    return Err(SchemaError::definition(
                        "The @orderBy directive can only have one of the following arguments: `columns`, `columnsEnum`.",
                    ));
                }

                generated.push(sort_order());

                let prefix = format!("{}{}{}", studly(&type_name), studly(&field_name), studly(&arg.name));
                let column_type = if let Some(columns) = directive.strings("columns") {
                    let enum_name = format!("{prefix}Column");
                    generated.push(TypeDef {
                        name: enum_name.clone(),
                        description: Some(format!(
                            "Allowed column names for {type_name}.{field_name}.{}.",
                            arg.name
                        )),
                        directives: Vec::new(),
                        kind: Kind::Enum {
                            values: columns
                                .iter()
                                .map(|column| EnumValueDef {
                                    name: enum_value_name(column),
                                    description: None,
                                    directives: vec![Directive::new("enum").arg("value", column.as_str())],
                                })
                                .collect(),
                        },
                    });
                    Some(enum_name)
                } else {
                    directive.string("columnsEnum").map(str::to_owned)
                };

                let clause = match column_type {
                    Some(column_type) => {
                        let clause = format!("{prefix}OrderByClause");
                        generated.push(order_by_clause(
                            &clause,
                            &format!("Order by clause for {type_name}.{field_name}.{}.", arg.name),
                            &column_type,
                        ));
                        clause
                    }
                    None => {
                        generated.push(order_by_clause(
                            "OrderByClause",
                            "Allows ordering a list of records.",
                            "String",
                        ));
                        "OrderByClause".to_owned()
                    }
                };

                arg.ty = Ty::List(Box::new(Ty::named_nn(clause)));
            }
        }
    }

    for ty in generated {
        document.ensure(ty);
    }

    Ok(())
}

pub(crate) fn check_references(document: &Document) -> Result<(), SchemaError> {
    let input_ok = |name: &str| {
        super::document::BUILTIN_SCALARS.contains(&name)
            || document
                .get(name)
                .is_some_and(|ty| matches!(ty.kind, Kind::Input { .. } | Kind::Enum { .. } | Kind::Scalar))
    };
    let output_ok = |name: &str| {
        super::document::BUILTIN_SCALARS.contains(&name)
            || document
                .get(name)
                .is_some_and(|ty| !matches!(ty.kind, Kind::Input { .. }))
    };

    if !document.types.contains_key("Query") {
        return Err(SchemaError::definition("The schema must define a Query type."));
    }

    if !document.registered_directives.is_empty() {
        for definition in document.directive_definitions.values() {
            for arg in &definition.args {
                if !input_ok(arg.ty.base()) {
                    return Err(SchemaError::definition(format!(
                        "The type [{}] of [@{}({}:)] is not defined or is not an input type.",
                        arg.ty.base(),
                        definition.name,
                        arg.name
                    )));
                }
            }
        }
    }
    for ty in document.types.values() {
        for field in ty.fields() {
            if !output_ok(field.ty.base()) {
                return Err(SchemaError::definition(format!(
                    "The type [{}] of [{}.{}] is not defined or is not an output type.",
                    field.ty.base(),
                    ty.name,
                    field.name
                )));
            }

            for arg in &field.args {
                if !input_ok(arg.ty.base()) {
                    return Err(SchemaError::definition(format!(
                        "The type [{}] of [{}.{}({}:)] is not defined or is not an input type.",
                        arg.ty.base(),
                        ty.name,
                        field.name,
                        arg.name
                    )));
                }
            }
        }

        for field in ty.input_fields() {
            if !input_ok(field.ty.base()) {
                return Err(SchemaError::definition(format!(
                    "The type [{}] of [{}.{}] is not defined or is not an input type.",
                    field.ty.base(),
                    ty.name,
                    field.name
                )));
            }
        }

        match &ty.kind {
            Kind::Object { implements, .. } | Kind::Interface { implements, .. } => {
                for interface in implements {
                    if !document
                        .get(interface)
                        .is_some_and(|ty| matches!(ty.kind, Kind::Interface { .. }))
                    {
                        return Err(SchemaError::definition(format!(
                            "The type [{}] implements [{interface}], which is not a defined interface.",
                            ty.name
                        )));
                    }
                }
            }
            Kind::Union { members } => {
                for member in members {
                    if !document
                        .get(member)
                        .is_some_and(|ty| matches!(ty.kind, Kind::Object { .. }))
                    {
                        return Err(SchemaError::definition(format!(
                            "The union [{}] contains [{member}], which is not a defined object type.",
                            ty.name
                        )));
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn enum_type(name: &str, description: &str, values: &[(&str, Option<&str>, &str)]) -> TypeDef {
    TypeDef {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        directives: Vec::new(),
        kind: Kind::Enum {
            values: values
                .iter()
                .map(|(value, internal, description)| EnumValueDef {
                    name: (*value).to_owned(),
                    description: Some((*description).to_owned()),
                    directives: internal
                        .map(|internal| vec![Directive::new("enum").arg("value", internal)])
                        .unwrap_or_default(),
                })
                .collect(),
        },
    }
}

/// `@softDeletes` adds a `trashed: Trashed @trashed` argument and the `Trashed` enum.
fn apply_soft_deletes(document: &mut Document) {
    let mut used = false;

    for ty in document.types.values_mut() {
        let Some(fields) = ty.fields_mut() else { continue };
        for field in fields.iter_mut() {
            if field.has_directive("softDeletes") && field.arg("trashed").is_none() {
                let mut trashed = InputValueDef::new("trashed", Ty::named("Trashed"));
                trashed.description = Some("Allows to filter if trashed elements should be fetched.".to_owned());
                trashed.directives.push(Directive::new("trashed"));
                field.args.push(trashed);
                used = true;
            }
            used |= field.args.iter().any(|arg| arg.has_directive("trashed"));
        }
    }

    if used {
        document.ensure(enum_type(
            "Trashed",
            "Specify if you want to include or exclude trashed results from a query.",
            &[
                ("ONLY", Some("only"), "Only return trashed results."),
                ("WITH", Some("with"), "Return both trashed and non-trashed results."),
                ("WITHOUT", Some("without"), "Only return non-trashed results."),
            ],
        ));
    }
}

/// `@node` makes a type implement `Node` and adds `Query.node(id:)`.
fn apply_nodes(document: &mut Document) -> Option<FieldDef> {
    let mut any = false;

    for ty in document.types.values_mut() {
        if ty.has_directive("node")
            && let Kind::Object { implements, .. } = &mut ty.kind
        {
            if !implements.iter().any(|name| name == "Node") {
                implements.push("Node".to_owned());
            }
            any = true;
        }
    }

    if !any {
        return None;
    }

    let mut id = FieldDef::new("id", Ty::named_nn("ID"));
    id.description = Some("Global identifier that can be used to resolve any Node implementation.".to_owned());
    document.ensure(TypeDef {
        name: "Node".to_owned(),
        description: Some("Any object implementing this type can be found by ID through `Query.node`.".to_owned()),
        directives: Vec::new(),
        kind: Kind::Interface {
            implements: Vec::new(),
            fields: vec![id],
        },
    });

    if let Some(query) = document.types.get_mut("Query")
        && let Some(fields) = query.fields_mut()
        && !fields.iter().any(|field| field.name == "node")
    {
        let mut node = FieldDef::new("node", Ty::named("Node"));
        node.args.push(InputValueDef::new("id", Ty::named_nn("ID")));
        node.directives.push(Directive::new("lighthouseNodeField"));
        fields.push(node.clone());
        return Some(node);
    }
    None
}

fn condition_input(name: &str, description: &str, column_type: &str, relation: &str) -> TypeDef {
    let mut column = InputValueDef::new("column", Ty::named(column_type));
    column.description = Some("The column that is used for the condition.".to_owned());
    let mut operator = InputValueDef::new("operator", Ty::named("SQLOperator"));
    operator.description = Some("The operator that is used for the condition.".to_owned());
    operator.default = Some(async_graphql::Value::Enum(async_graphql::Name::new("EQ")));
    let mut value = InputValueDef::new("value", Ty::named("Mixed"));
    value.description = Some("The value that is used for the condition.".to_owned());
    let mut and = InputValueDef::new("AND", Ty::List(Box::new(Ty::named_nn(name))));
    and.description = Some("A set of conditions that requires all conditions to match.".to_owned());
    let mut or = InputValueDef::new("OR", Ty::List(Box::new(Ty::named_nn(name))));
    or.description = Some("A set of conditions that requires at least one condition to match.".to_owned());
    let mut has = InputValueDef::new("HAS", Ty::named(relation));
    has.description =
        Some("Check whether a relation exists. Extra conditions or a minimum amount can be applied.".to_owned());

    TypeDef {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        directives: Vec::new(),
        kind: Kind::Input {
            fields: vec![column, operator, value, and, or, has],
        },
    }
}

fn has_relation_input(name: &str, description: &str, condition: &str) -> TypeDef {
    let mut relation = InputValueDef::new("relation", Ty::named_nn("String"));
    relation.description = Some("The relation that is checked.".to_owned());
    let mut operator = InputValueDef::new("operator", Ty::named("SQLOperator"));
    operator.description = Some("The comparison operator to test against the amount.".to_owned());
    operator.default = Some(async_graphql::Value::Enum(async_graphql::Name::new("GTE")));
    let mut amount = InputValueDef::new("amount", Ty::named("Int"));
    amount.description = Some("The amount to test.".to_owned());
    amount.default = Some(async_graphql::Value::from(1));
    let mut condition_field = InputValueDef::new("condition", Ty::named(condition));
    condition_field.description = Some("Additional condition logic.".to_owned());

    TypeDef {
        name: name.to_owned(),
        description: Some(description.to_owned()),
        directives: Vec::new(),
        kind: Kind::Input {
            fields: vec![relation, operator, amount, condition_field],
        },
    }
}

/// The inputs, operator enum and scalar of the condition types named after `name`.
fn condition_types(name: &str, column_type: &str, description: &str) -> Vec<TypeDef> {
    let relation = format!("{name}Relation");
    let condition = format!("{name}HasCondition");

    vec![
        condition_input(name, description, column_type, &relation),
        condition_input(
            &condition,
            "Dynamic WHERE conditions for HAS conditions.",
            column_type,
            &relation,
        ),
        has_relation_input(
            &relation,
            "Dynamic HAS conditions for WHERE condition queries.",
            &condition,
        ),
    ]
}

pub(super) fn sql_operator() -> TypeDef {
    enum_type(
        "SQLOperator",
        "The available SQL operators that are used to filter query results.",
        &[
            ("EQ", Some("="), "Equal operator (`=`)"),
            ("NEQ", Some("!="), "Not equal operator (`!=`)"),
            ("GT", Some(">"), "Greater than operator (`>`)"),
            ("GTE", Some(">="), "Greater than or equal operator (`>=`)"),
            ("LT", Some("<"), "Less than operator (`<`)"),
            ("LTE", Some("<="), "Less than or equal operator (`<=`)"),
            ("LIKE", Some("LIKE"), "Simple pattern matching (`LIKE`)"),
            (
                "NOT_LIKE",
                Some("NOT LIKE"),
                "Negation of simple pattern matching (`NOT LIKE`)",
            ),
            ("IN", Some("In"), "Whether a value is within a set of values (`IN`)"),
            (
                "NOT_IN",
                Some("NotIn"),
                "Whether a value is not within a set of values (`NOT IN`)",
            ),
            (
                "BETWEEN",
                Some("Between"),
                "Whether a value is within a range of values (`BETWEEN`)",
            ),
            (
                "NOT_BETWEEN",
                Some("NotBetween"),
                "Whether a value is not within a range of values (`NOT BETWEEN`)",
            ),
            ("IS_NULL", Some("Null"), "Whether a value is null (`IS NULL`)"),
            (
                "IS_NOT_NULL",
                Some("NotNull"),
                "Whether a value is not null (`IS NOT NULL`)",
            ),
            (
                "JSON_CONTAINS_KEY",
                Some("JsonContainsKey"),
                "Whether the JSON path given in `column` exists.",
            ),
            (
                "JSON_DOESNT_CONTAIN_KEY",
                Some("JsonDoesntContainKey"),
                "Whether the JSON path given in `column` does not exist.",
            ),
            ("JSON_CONTAINS", Some("JsonContains"), "Whether a value is in the JSON."),
            (
                "JSON_DOESNT_CONTAIN",
                Some("JsonDoesntContain"),
                "Whether a value is not in the JSON.",
            ),
            (
                "JSON_LENGTH_EQ",
                Some("JsonLengthEq"),
                "Whether the length of the JSON array equals the value.",
            ),
            (
                "JSON_LENGTH_NEQ",
                Some("JsonLengthNeq"),
                "Whether the length of the JSON array does not equal the value.",
            ),
            (
                "JSON_LENGTH_LT",
                Some("JsonLengthLt"),
                "Whether the length of the JSON array is less than the value.",
            ),
            (
                "JSON_LENGTH_GT",
                Some("JsonLengthGt"),
                "Whether the length of the JSON array is greater than the value.",
            ),
            (
                "JSON_LENGTH_LTE",
                Some("JsonLengthLte"),
                "Whether the length of the JSON array is less than or equal to the value.",
            ),
            (
                "JSON_LENGTH_GTE",
                Some("JsonLengthGte"),
                "Whether the length of the JSON array is greater than or equal to the value.",
            ),
        ],
    )
}

/// `@whereConditions` and `@whereHasConditions` generate their condition inputs, like Lighthouse.
fn apply_where_conditions(document: &mut Document) -> Result<(), SchemaError> {
    let mut generated = Vec::new();

    for ty in document.types.values_mut() {
        let type_name = ty.name.clone();
        let Some(fields) = ty.fields_mut() else { continue };

        for field in fields.iter_mut() {
            let field_name = field.name.clone();

            for arg in &mut field.args {
                let Some(directive) = arg
                    .directive("whereConditions")
                    .or_else(|| arg.directive("whereHasConditions"))
                    .cloned()
                else {
                    continue;
                };

                let suffix = if directive.name == "whereConditions" {
                    "WhereConditions"
                } else {
                    "WhereHasConditions"
                };
                let prefix = format!("{}{}{}", studly(&type_name), studly(&field_name), studly(&arg.name));
                let column_type = if let Some(columns) = directive.strings("columns") {
                    let enum_name = format!("{prefix}Column");
                    generated.push(TypeDef {
                        name: enum_name.clone(),
                        description: Some(format!(
                            "Allowed column names for {type_name}.{field_name}.{}.",
                            arg.name
                        )),
                        directives: Vec::new(),
                        kind: Kind::Enum {
                            values: columns
                                .iter()
                                .map(|column| EnumValueDef {
                                    name: enum_value_name(column),
                                    description: None,
                                    directives: vec![Directive::new("enum").arg("value", column.as_str())],
                                })
                                .collect(),
                        },
                    });
                    Some(enum_name)
                } else {
                    directive.string("columnsEnum").map(str::to_owned)
                };

                let name = match column_type {
                    Some(column_type) => {
                        let name = format!("{prefix}{suffix}");
                        generated.extend(condition_types(
                            &name,
                            &column_type,
                            &format!(
                                "Dynamic WHERE conditions for the `{}` argument of the query `{field_name}`.",
                                arg.name
                            ),
                        ));
                        name
                    }
                    None => {
                        generated.extend(condition_types(
                            "WhereConditions",
                            "String",
                            "Dynamic WHERE conditions for queries.",
                        ));
                        "WhereConditions".to_owned()
                    }
                };

                arg.ty = Ty::named(name);
                generated.push(sql_operator());
                generated.push(TypeDef {
                    name: "Mixed".to_owned(),
                    description: Some(
                        "Loose type that allows any value. Be careful when passing in large `Int` or `Float` literals."
                            .to_owned(),
                    ),
                    directives: Vec::new(),
                    kind: Kind::Scalar,
                });
            }
        }
    }

    for ty in generated {
        document.ensure(ty);
    }

    Ok(())
}
