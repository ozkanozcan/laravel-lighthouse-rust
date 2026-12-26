//! The argument pipeline: enum values, sanitizing, `@rules`, `@hash`, `@inject`, `@spread`/`@rename`/`@drop`, and the
//! query builder directives on arguments.

use serde_json::{Map, Value as Json};

use super::plan::{FieldPlan, Resolver};
use super::value::{Enums, integer_id};
use crate::datasource::{Context, DataSource, Row};
use crate::error::{Error, Result};
use crate::query::{Condition, DatePart, Operator, Order, TextPosition, Trashed};
use crate::registry::{Lighthouse, ValidatorFn};
use crate::rules::{FieldRules, RuleSpec, ValueKind};
use crate::schema::{Directive, Document, HasDirectives, InputValueDef, Kind, Ty, Value};

/// The input fields of an input object type.
pub(super) fn input_fields<'a>(document: &'a Document, ty: &Ty) -> Option<&'a [InputValueDef]> {
    let def = document.get(ty.base())?;

    match &def.kind {
        Kind::Input { fields } => Some(fields),
        _ => None,
    }
}

/// A nested mutation starts a separate model selection. Recursive input types
/// only need to be inspected once in each context.
pub(crate) fn has_where_key(document: &Document, defs: &[InputValueDef], parent: Option<&str>) -> bool {
    fn contains<'a>(
        document: &'a Document,
        defs: &'a [InputValueDef],
        parent: Option<&str>,
        visited: &mut std::collections::HashSet<(&'a str, bool)>,
    ) -> bool {
        defs.iter().any(|def| {
            if parent.is_some_and(|ty| super::nested::is_write(document, ty, def)) {
                return false;
            }
            let parent = parent.filter(|_| def.has_directive("spread"));
            def.has_directive("whereKey")
                || input_fields(document, &def.ty).is_some_and(|fields| {
                    visited.insert((def.ty.base(), parent.is_some())) && contains(document, fields, parent, visited)
                })
        })
    }

    contains(document, defs, parent, &mut std::collections::HashSet::new())
}

/// Whether this input can override global or soft-delete scopes.
pub(super) fn overrides_scopes(def: &InputValueDef) -> bool {
    def.has_directive("withoutGlobalScopes") || def.has_directive("trashed")
}

fn is_trashed_filter(def: &InputValueDef) -> bool {
    def.has_directive("trashed") && !def.has_directive("withoutGlobalScopes") && !def.has_directive("spread")
}

// A spread object can set @trashed even when the input field has no default of its own.
fn sets_trashed(document: &Document, fields: &[InputValueDef], value: &Value) -> bool {
    let Value::Object(object) = value else { return false };
    fields.iter().any(|field| {
        let Some(value) = object.get(&field.name) else {
            return false;
        };
        is_trashed_filter(field)
            || (field.has_directive("spread")
                && input_fields(document, &field.ty).is_some_and(|nested| sets_trashed(document, nested, value)))
    })
}

/// Whether a default for this argument can set @forceDelete's visibility, directly or inside @spread inputs.
pub(super) fn force_delete_default(document: &Document, def: &InputValueDef) -> bool {
    fn contains<'a>(
        document: &'a Document,
        def: &'a InputValueDef,
        visited: &mut std::collections::HashSet<&'a str>,
    ) -> bool {
        if is_trashed_filter(def) {
            return def.default.is_some();
        }
        def.has_directive("spread")
            && input_fields(document, &def.ty).is_some_and(|fields| {
                def.default
                    .as_ref()
                    .is_some_and(|default| sets_trashed(document, fields, default))
                    || (visited.insert(def.ty.base()) && fields.iter().any(|field| contains(document, field, visited)))
            })
    }

    !def.ty.is_list() && contains(document, def, &mut std::collections::HashSet::new())
}

#[derive(Clone, Copy)]
struct MutationFilters<'a> {
    model_type: &'a str,
    force_delete: bool,
    keyed: bool,
}

impl MutationFilters<'_> {
    /// Whether the default of this @trashed argument applies. With @whereKey only @forceDelete uses it.
    fn keeps_visibility(self, def: &InputValueDef) -> bool {
        if self.keyed {
            self.force_delete && is_trashed_filter(def)
        } else {
            def.has_directive("trashed")
        }
    }
}

/// Fill in the defaults of a field that selects rows, before validation and the builder directives run.
pub(super) fn coerce_model_filters(document: &Document, plan: &FieldPlan, args: &mut Row) -> Result<()> {
    let mutation = plan.is_delete_or_restore().then_some(MutationFilters {
        model_type: &plan.model_type,
        force_delete: matches!(plan.resolver, Resolver::ForceDelete),
        keyed: plan.has_where_key,
    });
    coerce_filters(document, &plan.field.args, args, mutation, &mut Vec::new(), None)
}

fn is_builder_arg(def: &InputValueDef) -> bool {
    def.directives()
        .iter()
        .any(|directive| ARG_BUILDERS.contains(&directive.name.as_str()))
}

/// An ordinary value, such as an implicit key. It stays null when its variable is omitted.
pub(super) fn is_plain_value(def: &InputValueDef) -> bool {
    !def.has_directive("spread") && !is_builder_arg(def)
}

/// The arguments of a delete or restore without @whereKey, split by origin. The client's own arguments
/// select the rows. Defaults may only narrow that selection.
pub(super) struct Selection {
    sent: Row,
    defaults: Row,
    /// Whether the client sent no filter, so that the first remaining argument is an implicit key.
    implicit_key: bool,
}

impl Selection {
    /// `sent` has the shape of the client's arguments before defaults were added to `args`.
    pub(super) fn new(document: &Document, plan: &FieldPlan, args: &Row, sent: &Row) -> Self {
        Self::split(document, &plan.field.args, args, sent)
    }

    fn split(document: &Document, defs: &[InputValueDef], args: &Row, sent: &Row) -> Self {
        let mut out = Self {
            sent: Row::new(),
            defaults: Row::new(),
            implicit_key: false,
        };
        for (name, value) in args {
            let def = defs.iter().find(|def| &def.name == name);
            let Some(raw) = sent.get(name) else {
                out.defaults.insert(name.clone(), value.clone());
                continue;
            };
            let mut own = value.clone();
            if let Some(def) = def {
                if def.has_directive("spread")
                    && let (Json::Object(args), Json::Object(sent)) = (value, raw)
                    && let Some(fields) = input_fields(document, &def.ty)
                {
                    let inner = Self::split(document, fields, args, sent);
                    out.defaults.insert(name.clone(), Json::Object(inner.defaults));
                    own = Json::Object(inner.sent);
                } else if is_builder_arg(def) {
                    remove_defaults(document, &def.ty, &mut own, raw);
                    // Where conditions supply their own default operator, and a handler expects the sent shape.
                    if &own != value
                        && !def.has_directive("whereConditions")
                        && !def.has_directive("whereHasConditions")
                    {
                        out.defaults.insert(name.clone(), value.clone());
                    }
                }
            }
            out.sent.insert(name.clone(), own);
        }
        out
    }

    /// The builder of the client's arguments, with the one of the defaults inside.
    pub(super) fn builder(&mut self, document: &Document, plan: &FieldPlan) -> Result<BuilderArgs> {
        let mut builder = builder_args(document, plan, &self.sent)?;
        self.implicit_key = builder.is_empty();
        builder.defaults = Some(Box::new(builder_args(document, plan, &self.defaults)?));
        Ok(builder)
    }

    /// Settle the implicit key from the client's arguments alone, then add the defaults that select no rows.
    pub(super) fn finish(
        self,
        document: &Document,
        plan: &FieldPlan,
        full: BuilderArgs,
        final_args: &mut Row,
        builder: &mut BuilderArgs,
    ) {
        // A default with the same final name must not hide the value that the client sent.
        for (name, value) in finalize(document, &plan.field.args, self.sent.clone()) {
            if let Some(slot) = final_args.get_mut(&name) {
                *slot = value;
            }
        }
        // A limit or an empty filter can leave @whereAuth as the only restriction.
        // Keep the caller's key in that case, even if a builder argument came first.
        let where_auth = plan.where_auth.is_some();
        if self.implicit_key || where_auth {
            let mut keys = self.sent;
            keep_key_values(document, &plan.field.args, &mut keys, where_auth);
            let keys = finalize(document, &plan.field.args, keys);
            let key = final_args.keys().find_map(|name| keys.get(name));
            // An absent key leaves @whereAuth in effect. An explicit null matches nothing.
            if key.is_some() || !where_auth {
                builder.where_key(key.unwrap_or(&Json::Null));
            }
        }
        if let Some(defaults) = &builder.defaults {
            builder.limit = builder.limit.into_iter().chain(defaults.limit).min();
        }
        builder.trashed = full.trashed;
        builder.conflicting_trashed_filters = full.conflicting_trashed_filters;
        builder.orders = full.orders;
        builder.invalid_orders = full.invalid_orders;
    }
}

/// Undo the input field defaults inside a value that the client sent.
fn remove_defaults(document: &Document, ty: &Ty, value: &mut Json, sent: &Json) {
    if let Some(item) = ty.item() {
        if let Json::Array(items) = value {
            for (index, value) in items.iter_mut().enumerate() {
                // A single value was wrapped in a list.
                let sent = sent.as_array().map_or(Some(sent), |sent| sent.get(index));
                if let Some(sent) = sent {
                    remove_defaults(document, item, value, sent);
                }
            }
        }
    } else if let (Json::Object(row), Json::Object(sent)) = (value, sent)
        && let Some(fields) = input_fields(document, ty)
    {
        row.retain(|name, _| sent.contains_key(name));
        for field in fields {
            if let (Some(value), Some(sent)) = (row.get_mut(&field.name), sent.get(&field.name)) {
                remove_defaults(document, &field.ty, value, sent);
            }
        }
    }
}

/// Visibility and scope arguments never identify a row, and an ignored filter value must not become a key.
fn keep_key_values(document: &Document, defs: &[InputValueDef], args: &mut Row, where_auth: bool) {
    for def in defs {
        if overrides_scopes(def) || (where_auth && is_builder_arg(def)) {
            args.remove(&def.name);
        } else if let Some(value) = args.get_mut(&def.name) {
            if def.has_directive("spread") {
                if let Json::Object(row) = value {
                    keep_key_values(
                        document,
                        input_fields(document, &def.ty).unwrap_or_default(),
                        row,
                        where_auth,
                    );
                }
            } else if is_builder_arg(def) {
                *value = Json::Null;
            }
        }
    }
}

/// The dynamic schema leaves input field defaults and singleton lists to the resolver.
/// Coerce them before ID conversion, validation and builder directives run.
fn coerce_filters<'a>(
    document: &'a Document,
    defs: &'a [InputValueDef],
    args: &mut Row,
    mutation: Option<MutationFilters<'_>>,
    expanding: &mut Vec<&'a InputValueDef>,
    mut defaults: Option<&mut SpreadDefaults<'a>>,
) -> Result<()> {
    for def in defs {
        let spread = def.has_directive("spread");
        if let Some(defaults) = defaults.as_deref_mut()
            && !spread
            && expanding.is_empty()
            && args.contains_key(&def.name)
        {
            defaults.used.extend(SpreadDefaults::names(def));
        }

        // A filter default must never start a write or opt out of an existing scope.
        // On @forceDelete, a spread object's own @trashed value precedes the field default.
        let visibility = mutation.is_some_and(|m| m.keeps_visibility(def));
        if (overrides_scopes(def) && !visibility)
            || mutation.is_some_and(|m| super::nested::is_write(document, m.model_type, def))
        {
            if !expanding.is_empty() {
                args.remove(&def.name);
            }
            continue;
        }
        let (value, defaulted) = if let Some(value) = args.get_mut(&def.name) {
            (value, false)
        } else {
            let Some(default) = &def.default else { continue };
            if expanding.contains(&def) {
                return Err(Error::internal("Cyclic input field default."));
            }
            expanding.push(def);
            let value = args.entry(&def.name).or_insert_with(|| default.to_json());
            (value, true)
        };

        if let Some(defaults) = defaults.as_deref_mut() {
            if spread {
                defaults.expand(document, def, value, expanding)?;
            } else if !expanding.is_empty() {
                defaults.added.push((defaults.path.clone(), def));
            }
        } else {
            coerce_filter_value(document, &def.ty, value, mutation.filter(|_| spread), expanding)?;
        }
        if defaulted {
            expanding.pop();
        }
    }

    Ok(())
}

fn coerce_filter_value<'a>(
    document: &'a Document,
    ty: &Ty,
    value: &mut Json,
    mutation: Option<MutationFilters<'_>>,
    expanding: &mut Vec<&'a InputValueDef>,
) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    if let Some(item) = ty.item() {
        if !value.is_array() {
            *value = Json::Array(vec![value.take()]);
        }
        if let Json::Array(items) = value {
            for value in items {
                coerce_filter_value(document, item, value, mutation, expanding)?;
            }
        }
    } else if let Json::Object(row) = value
        && let Some(fields) = input_fields(document, ty)
    {
        coerce_filters(document, fields, row, mutation, expanding, None)?;
    }
    Ok(())
}

/// Validate the complete input, then discard only defaults that would
/// override an argument supplied by the caller or injected by the server.
#[derive(Default)]
pub(super) struct SpreadDefaults<'a> {
    path: Vec<&'a str>,
    added: Vec<(Vec<&'a str>, &'a InputValueDef)>,
    used: std::collections::HashSet<&'a str>,
}

impl<'a> SpreadDefaults<'a> {
    fn names(def: &InputValueDef) -> [&str; 2] {
        let key = def.directive("rename").and_then(|rename| rename.string("attribute"));
        [&def.name, key.unwrap_or(&def.name)]
    }

    // Only spread edges share an argument namespace. Ordinary input objects
    // and lists retain their own fields, including any nested injections.
    fn expand(
        &mut self,
        document: &'a Document,
        def: &'a InputValueDef,
        value: &mut Json,
        expanding: &mut Vec<&'a InputValueDef>,
    ) -> Result<()> {
        if let Json::Object(row) = value
            && let Some(fields) = input_fields(document, &def.ty)
        {
            self.path.push(&def.name);
            coerce_filters(document, fields, row, None, expanding, Some(self))?;
            self.path.pop();
        }
        Ok(())
    }

    pub(super) fn apply(
        document: &'a Document,
        plan: &'a FieldPlan,
        args: &mut Row,
        omitted: Vec<&InputValueDef>,
    ) -> Result<Self> {
        let mut defaults = Self::default();
        for def in &plan.field.args {
            if def.has_directive("spread")
                && let Some(value) = args.get_mut(&def.name)
            {
                defaults.expand(document, def, value, &mut Vec::new())?;
            }
        }
        if defaults.added.is_empty() {
            return Ok(defaults);
        }

        // Only repair omitted direct variables that could hide a new default.
        for def in omitted {
            let names = Self::names(def);
            if defaults
                .added
                .iter()
                .any(|(_, field)| Self::names(field).iter().any(|key| names.contains(key)))
            {
                if let Some(value) = &def.default
                    && !overrides_scopes(def)
                {
                    args.insert(def.name.clone(), value.to_json());
                } else {
                    args.remove(&def.name);
                }
            }
        }
        for def in &plan.field.args {
            if !def.has_directive("spread") && args.contains_key(&def.name) {
                defaults.used.extend(Self::names(def));
            }
        }
        Ok(defaults)
    }

    fn resolve(self, document: &Document, plan: &FieldPlan, args: &mut Row, injected: &Row) {
        // An injected @drop field still participates in the query builder.
        fn reserve<'b>(
            document: &'b Document,
            defs: &'b [InputValueDef],
            row: &'b Row,
            used: &mut std::collections::HashSet<&'b str>,
        ) {
            for (name, value) in row {
                let Some(def) = defs.iter().find(|def| &def.name == name) else {
                    used.insert(name);
                    continue;
                };
                if def.has_directive("spread")
                    && let Json::Object(fields) = value
                {
                    reserve(
                        document,
                        input_fields(document, &def.ty).unwrap_or_default(),
                        fields,
                        used,
                    );
                } else {
                    used.extend(SpreadDefaults::names(def));
                }
            }
        }

        let mut used = self.used;
        reserve(document, &plan.field.args, injected, &mut used);
        for (path, def) in self.added {
            let names = Self::names(def);
            if names.iter().any(|key| used.contains(key)) {
                if let Some(row) = path
                    .iter()
                    .try_fold(&mut *args, |row, key| row.get_mut(*key)?.as_object_mut())
                {
                    row.remove(&def.name);
                }
            } else {
                used.extend(names);
            }
        }
    }
}

/// Map enum names to internal values, trim strings and turn empty strings into null.
pub(crate) fn prepare(
    document: &Document,
    enums: &Enums,
    defs: &[InputValueDef],
    args: &mut Row,
    trim: bool,
    empty: bool,
) {
    prepare_input(document, enums, defs, args, trim, empty, true);
}

/// Arguments with a custom `handler:` keep the shape the client sent.
pub(super) fn wraps_singletons(def: &InputValueDef) -> bool {
    def.directive("whereConditions")
        .is_none_or(|directive| where_handler(directive.args.get("handler")).is_none())
}

/// GraphQL input coercion: a single value at a list type is a one-item list, at every list level.
fn wrap_singletons(ty: &Ty, value: &mut Json) {
    let Some(item) = ty.item() else { return };
    if value.is_null() {
        return;
    }
    if !value.is_array() {
        *value = Json::Array(vec![value.take()]);
    }
    if let Json::Array(items) = value {
        for value in items {
            wrap_singletons(item, value);
        }
    }
}

fn prepare_input(
    document: &Document,
    enums: &Enums,
    defs: &[InputValueDef],
    args: &mut Row,
    trim: bool,
    empty: bool,
    wrap: bool,
) {
    for def in defs {
        if let Some(value) = args.get_mut(&def.name) {
            let wrap = wrap && wraps_singletons(def);
            if wrap {
                wrap_singletons(&def.ty, value);
            }
            if let Some(directive) = def.directive("globalId") {
                decode_global_ids(value, directive.string("decode").unwrap_or("ARRAY"));
                continue;
            }
            let trim = trim || def.has_directive("trim");
            let empty = empty || def.has_directive("convertEmptyStringsToNull");
            prepare_value(document, enums, &def.ty, value, trim, empty, wrap);
        }
    }
}

fn decode_global_ids(value: &mut Json, mode: &str) {
    match value {
        Json::Array(items) => {
            for item in items {
                decode_global_ids(item, mode);
            }
        }
        Json::String(text) => {
            if let Some((type_name, id)) = super::resolve::decode_global_id(text) {
                *value = match mode {
                    "TYPE" => Json::String(type_name),
                    "ID" => id,
                    _ => Json::Array(vec![Json::String(type_name), id]),
                };
            }
        }
        _ => {}
    }
}

fn prepare_value(document: &Document, enums: &Enums, ty: &Ty, value: &mut Json, trim: bool, empty: bool, wrap: bool) {
    match ty.nullable() {
        Ty::List(item) => {
            if let Json::Array(items) = value {
                for item_value in items {
                    prepare_value(document, enums, item, item_value, trim, empty, wrap);
                }
            }
        }
        Ty::Named(name) => match document.get(name).map(|def| &def.kind) {
            Some(Kind::Enum { .. }) => {
                if let Some(internal) = value.as_str().and_then(|text| enums.internal(name, text)) {
                    *value = internal;
                }
            }
            Some(Kind::Input { fields }) => {
                if let Json::Object(row) = value {
                    prepare_input(document, enums, fields, row, trim, empty, wrap);
                }
            }
            _ => {
                if let Json::String(text) = value {
                    if trim {
                        let trimmed = text.trim();
                        if trimmed.len() != text.len() {
                            *text = trimmed.to_owned();
                        }
                    }

                    if empty && text.is_empty() {
                        *value = Json::Null;
                        return;
                    }

                    // Integer IDs arrive as strings; compare them as integers so typed databases match them.
                    if name == "ID"
                        && let Some(int) = integer_id(text)
                    {
                        *value = Json::from(int);
                    }
                }
            }
        },
        Ty::NonNull(_) => {}
    }
}

fn value_kind(ty: &Ty) -> ValueKind {
    if ty.is_list() {
        return ValueKind::List;
    }

    match ty.base() {
        "Int" | "Float" => ValueKind::Number,
        "String" | "ID" => ValueKind::String,
        _ => ValueKind::Other,
    }
}

/// One `@rules` directive: the rules, the custom attribute and the custom messages.
pub(crate) type RuleSet = (Vec<RuleSpec>, Option<String>, Vec<(String, String)>);

/// Parse the `@rules` of an argument or input field.
///
/// # Errors
///
/// A message for an unknown rule.
pub(crate) fn parse_rules(def: &InputValueDef) -> std::result::Result<Vec<RuleSet>, String> {
    let mut sets = parse_rules_named(def, "rules")?;
    sets.extend(parse_rules_named(def, "rulesForArray")?);
    Ok(sets)
}

/// Parse the `@rules` or `@rulesForArray` directives of an argument.
pub(crate) fn parse_rules_named(def: &InputValueDef, name: &str) -> std::result::Result<Vec<RuleSet>, String> {
    def.directives_named(name)
        .map(|directive| {
            let rules = directive
                .strings("apply")
                .unwrap_or_default()
                .iter()
                .map(|rule| RuleSpec::parse(rule))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let attribute = directive.string("attribute").map(str::to_owned);
            let messages = match directive.args.get("messages") {
                Some(crate::schema::Value::List(items)) => items
                    .iter()
                    .filter_map(|item| match item {
                        crate::schema::Value::Object(map) => {
                            let rule = map.get("rule")?;
                            let message = map.get("message")?;
                            match (rule, message) {
                                (crate::schema::Value::String(rule), crate::schema::Value::String(message)) => {
                                    Some((rule.clone(), message.clone()))
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    })
                    .collect(),
                Some(crate::schema::Value::Object(map)) => map
                    .iter()
                    .filter_map(|(rule, message)| match message {
                        crate::schema::Value::String(message) => Some((rule.to_string(), message.clone())),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };

            Ok((rules, attribute, messages))
        })
        .collect()
}

/// Collect the `@rules` that apply to the given arguments, at concrete paths.
pub(crate) fn collect_rules(
    lighthouse: &Lighthouse,
    document: &Document,
    defs: &[InputValueDef],
    args: &Row,
    prefix: &str,
    out: &mut Vec<FieldRules>,
) -> Result<()> {
    for def in defs {
        let path = if prefix.is_empty() {
            def.name.clone()
        } else {
            format!("{prefix}.{}", def.name)
        };
        let value = args.get(&def.name);

        // Rules were checked when the schema was built. `@rules` on a list checks each item, like Lighthouse;
        // `@rulesForArray` checks the list itself.
        let item_type = def.ty.item();
        if let Ok(sets) = parse_rules_named(def, "rules") {
            for (rules, attribute, messages) in sets {
                match (item_type, value) {
                    (Some(item), Some(Json::Array(items))) => {
                        for index in 0..items.len() {
                            out.push(FieldRules {
                                path: format!("{path}.{index}"),
                                rules: rules.clone(),
                                attribute: attribute.clone(),
                                messages: messages.clone(),
                                kind: value_kind(item),
                            });
                        }
                    }
                    (Some(_), _) => {}
                    (None, _) => out.push(FieldRules {
                        path: path.clone(),
                        rules,
                        attribute,
                        messages,
                        kind: value_kind(&def.ty),
                    }),
                }
            }
        }
        if let Ok(sets) = parse_rules_named(def, "rulesForArray") {
            for (rules, attribute, messages) in sets {
                out.push(FieldRules {
                    path: path.clone(),
                    rules,
                    attribute,
                    messages,
                    kind: ValueKind::List,
                });
            }
        }

        let Some(fields) = input_fields(document, &def.ty) else {
            continue;
        };
        let validator = input_validator(lighthouse, document, def.ty.base());

        if let Some(value) = value {
            visit_inputs(value, &path, &mut |row, path| {
                if let Some(validator) = validator {
                    out.extend(validator_rules(validator.as_ref(), row, path)?);
                }
                collect_rules(lighthouse, document, fields, row, path, out)
            })?;
        }
    }
    Ok(())
}

/// Visit every input object, also inside nested lists, for validation and filtering. Only validation needs
/// indexed paths.
fn visit_inputs(value: &Json, path: &str, visit: &mut impl FnMut(&Row, &str) -> Result<()>) -> Result<()> {
    match value {
        Json::Object(row) => visit(row, path)?,
        Json::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let indexed = (!path.is_empty()).then(|| format!("{path}.{index}"));
                visit_inputs(item, indexed.as_deref().unwrap_or_default(), visit)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The validator of an input type with `@validator`.
fn input_validator<'a>(lighthouse: &'a Lighthouse, document: &Document, type_name: &str) -> Option<&'a ValidatorFn> {
    let directive = document.get(type_name)?.directive("validator")?;
    let name = directive
        .string("class")
        .map_or_else(|| format!("{type_name}Validator"), str::to_owned);
    lighthouse.validators.get(&name)
}

/// A registered validator function.
pub(crate) type ValidatorFnRef = dyn Fn(&Row) -> Vec<(String, Vec<String>)> + Send + Sync;

/// The rules a `@validator` returns, at paths under `prefix`.
pub(crate) fn validator_rules(validator: &ValidatorFnRef, input: &Row, prefix: &str) -> Result<Vec<FieldRules>> {
    validator(input)
        .into_iter()
        .map(|(field, rules)| {
            let rules = rules
                .iter()
                .map(|rule| RuleSpec::parse(rule))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|_| {
                    Error::internal("A registered validator returned an unsupported or malformed validation rule.")
                })?;
            let kind = match input.get(&field) {
                Some(Json::Number(_)) => ValueKind::Number,
                Some(Json::Array(_)) => ValueKind::List,
                Some(Json::String(_)) => ValueKind::String,
                _ => ValueKind::Other,
            };
            Ok(FieldRules {
                path: if prefix.is_empty() {
                    field
                } else {
                    format!("{prefix}.{field}")
                },
                rules,
                attribute: None,
                messages: Vec::new(),
                kind,
            })
        })
        .collect()
}

/// The paths of the values that `@hash` transforms.
fn hash_paths(
    document: &Document,
    defs: &[InputValueDef],
    args: &Row,
    prefix: &mut Vec<PathSeg>,
    out: &mut Vec<Vec<PathSeg>>,
) {
    for def in defs {
        let Some(value) = args.get(&def.name) else { continue };
        prefix.push(PathSeg::Key(def.name.clone()));

        if def.has_directive("hash") {
            match value {
                Json::String(_) => out.push(prefix.clone()),
                Json::Array(items) => {
                    for (index, item) in items.iter().enumerate() {
                        if item.is_string() {
                            let mut path = prefix.clone();
                            path.push(PathSeg::Index(index));
                            out.push(path);
                        }
                    }
                }
                _ => {}
            }
        } else if let Some(fields) = input_fields(document, &def.ty) {
            match value {
                Json::Object(row) => hash_paths(document, fields, row, prefix, out),
                Json::Array(items) => {
                    for (index, item) in items.iter().enumerate() {
                        if let Json::Object(row) = item {
                            prefix.push(PathSeg::Index(index));
                            hash_paths(document, fields, row, prefix, out);
                            prefix.pop();
                        }
                    }
                }
                _ => {}
            }
        }

        prefix.pop();
    }
}

#[derive(Debug, Clone)]
enum PathSeg {
    Key(String),
    Index(usize),
}

fn value_at<'a>(args: &'a mut Row, path: &[PathSeg]) -> Option<&'a mut Json> {
    let (PathSeg::Key(first), rest) = path.split_first()? else {
        return None;
    };
    let mut current = args.get_mut(first)?;

    for segment in rest {
        current = match (segment, current) {
            (PathSeg::Key(key), Json::Object(row)) => row.get_mut(key)?,
            (PathSeg::Index(index), Json::Array(items)) => items.get_mut(*index)?,
            _ => return None,
        };
    }

    Some(current)
}

/// Apply `@hash` through the data source.
pub(crate) async fn transform(
    document: &Document,
    defs: &[InputValueDef],
    args: &mut Row,
    source: &dyn DataSource,
) -> Result<()> {
    let mut paths = Vec::new();
    hash_paths(document, defs, args, &mut Vec::new(), &mut paths);

    for path in paths {
        let Some(Json::String(plain)) = value_at(args, &path).map(|value| value.clone()) else {
            continue;
        };
        let hashed = source.hash(plain).await?;

        if let Some(value) = value_at(args, &path) {
            *value = Json::String(hashed);
        }
    }

    Ok(())
}

/// Read a dotted path such as `user.id` from the request context.
pub(crate) fn context_value(context: &Context, path: &str) -> Option<Json> {
    let mut segments = path.split('.');

    let root = segments.next()?;
    let builtin = match root {
        "user" => Some(Json::Object(context.user()?.attributes().clone())),
        "request" => {
            let mut request = Map::new();
            if let Some(ip) = context.ip() {
                request.insert("ip".to_owned(), Json::String(ip.to_owned()));
            }
            Some(Json::Object(request))
        }
        _ => None,
    };
    let mut current = builtin.as_ref().or_else(|| context.injection_value(root))?;

    for segment in segments {
        current = current.as_object()?.get(segment)?;
    }

    Some(current.clone())
}

/// Apply `@inject(context: ..., name: ...)` directives.
pub(super) fn inject(
    document: &Document,
    plan: &FieldPlan,
    args: &mut Row,
    context: &Context,
    defaults: Option<SpreadDefaults<'_>>,
) {
    let values = plan
        .injects
        .iter()
        .map(|(from, name)| (name, context_value(context, from).unwrap_or(Json::Null)));
    let Some(defaults) = defaults.filter(|defaults| !defaults.added.is_empty()) else {
        for (name, value) in values {
            set_path(args, name, value);
        }
        return;
    };

    // Reserve injected values before resolving collisions, then apply them once.
    let values: Vec<_> = values.collect();
    let mut injected = Row::new();
    for (name, value) in &values {
        set_path(&mut injected, name, value.clone());
    }
    defaults.resolve(document, plan, args, &injected);
    for (name, value) in values {
        set_path(args, name, value);
    }
}

fn set_path(args: &mut Row, path: &str, value: Json) {
    let mut segments: Vec<&str> = path.split('.').collect();
    let Some(last) = segments.pop() else { return };
    let mut current = args;

    for segment in segments {
        let entry = current
            .entry(segment.to_owned())
            .or_insert_with(|| Json::Object(Map::new()));

        if !entry.is_object() {
            *entry = Json::Object(Map::new());
        }

        match entry {
            Json::Object(row) => current = row,
            _ => return,
        }
    }

    current.insert(last.to_owned(), value);
}

pub(super) fn final_name(def: &InputValueDef) -> &str {
    def.directive("rename")
        .and_then(|directive| directive.string("attribute"))
        .unwrap_or(&def.name)
}

/// The arguments a resolver sees: `@spread` merged, `@rename` applied and `@drop` removed.
pub(crate) fn finalize(document: &Document, defs: &[InputValueDef], args: Row) -> Row {
    let mut out = Map::new();
    let mut rest = args;

    for def in defs {
        let Some(mut value) = rest.remove(&def.name) else {
            continue;
        };

        if def.has_directive("drop") {
            continue;
        }

        if let Some(fields) = input_fields(document, &def.ty) {
            value = match value {
                Json::Object(row) => Json::Object(finalize(document, fields, row)),
                Json::Array(items) => Json::Array(
                    items
                        .into_iter()
                        .map(|item| match item {
                            Json::Object(row) => Json::Object(finalize(document, fields, row)),
                            other => other,
                        })
                        .collect(),
                ),
                other => other,
            };
        }

        if def.has_directive("spread") {
            if let Json::Object(row) = value {
                out.extend(row);
            }
            continue;
        }

        out.insert(final_name(def).to_owned(), value);
    }

    // Values that `@inject` added without a matching argument.
    out.extend(rest);
    out
}

/// PHP Lighthouse's default `handler:` value for `@whereConditions` and `@whereHasConditions`.
const PHP_DEFAULT_WHERE_HANDLER: &str = "Nuwave\\Lighthouse\\WhereConditions\\WhereConditionsHandler";

/// The explicit `handler:` of a where-conditions directive, with PHP Lighthouse's default treated as
/// no handler so ported schemas that spell out the default keep the built-in handling.
pub(crate) fn where_handler(handler: Option<&crate::schema::Value>) -> Option<&crate::schema::Value> {
    match handler {
        Some(crate::schema::Value::String(name)) if name.trim_start_matches('\\') == PHP_DEFAULT_WHERE_HANDLER => None,
        other => other,
    }
}

#[derive(Debug, Clone)]
pub(crate) enum WhereConditions {
    BuiltIn { value: Json, relation: Option<String> },
    Handler { value: Json, name: String },
}

/// What the query builder directives on arguments ask for.
#[derive(Debug, Default, Clone)]
pub(crate) struct BuilderArgs {
    pub(crate) custom_values: Row,
    pub(crate) conditions: Vec<Condition>,
    /// Filters from schema defaults on a delete or restore. They apply after the guard has accepted the
    /// client's own selection.
    pub(super) defaults: Option<Box<BuilderArgs>>,
    pub(crate) orders: Vec<Order>,
    /// Retain malformed clauses for helper rejection without changing native omission.
    pub(crate) invalid_orders: bool,
    pub(crate) limit: Option<u64>,
    pub(crate) scopes: Vec<(String, Json)>,
    pub(crate) searches: Vec<String>,
    /// One set per supplied `@whereKey`. An empty set matches nothing. An omitted key adds no set.
    pub(crate) key_sets: Vec<Vec<Json>>,
    pub(crate) trashed: Option<Trashed>,
    pub(crate) conflicting_trashed_filters: bool,
    pub(crate) without_scopes: Vec<String>,
    /// `@whereConditions` values, and `@whereHasConditions` values with their relation.
    pub(crate) where_conditions: Vec<WhereConditions>,
    /// `@builder(method: ...)` calls with the argument value.
    pub(crate) builder_methods: Vec<(String, Json)>,
}

impl BuilderArgs {
    pub(crate) fn where_key(&mut self, value: &Json) {
        self.key_sets.push(match value {
            Json::Array(values) => values.clone(),
            Json::Null => Vec::new(),
            key => vec![key.clone()],
        });
    }

    pub(crate) fn selects_nothing(&self) -> bool {
        self.key_sets.iter().any(Vec::is_empty)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.custom_values.is_empty()
            && self.conditions.is_empty()
            && self.orders.is_empty()
            && self.limit.is_none()
            && self.scopes.is_empty()
            && self.searches.is_empty()
            && self.key_sets.is_empty()
            && self.where_conditions.is_empty()
            && self.builder_methods.is_empty()
    }
}

/// The names of the builder directives on arguments.
pub(crate) const ARG_BUILDERS: [&str; 21] = [
    "eq",
    "neq",
    "in",
    "notIn",
    "where",
    "whereBetween",
    "whereNotBetween",
    "whereNull",
    "whereNotNull",
    "whereKey",
    "whereJsonContains",
    "like",
    "limit",
    "scope",
    "search",
    "orderBy",
    "trashed",
    "withoutGlobalScopes",
    "whereConditions",
    "whereHasConditions",
    "builder",
];

/// Comparison filters can be direct arguments or part of a spread input.
pub(super) fn is_comparison_or_spread(def: &InputValueDef) -> bool {
    def.directives()
        .iter()
        .any(|d| matches!(d.name.as_str(), "eq" | "neq" | "where" | "spread"))
}

/// Model reads can restore these defaults when a variable supplies the whole argument.
pub(super) fn tracks_omission(def: &InputValueDef) -> bool {
    // A builder method receives explicit null, so omission must be tracked even without a default.
    tracks_nested_omission(def)
        || def.has_directive("builder")
        || (def.default.is_some()
            && def.directives().iter().any(|d| {
                matches!(
                    d.name.as_str(),
                    "orderBy" | "trashed" | "search" | "whereJsonContains" | "whereConditions" | "whereHasConditions"
                )
            }))
}

/// Filters that also distinguish omission from null inside supplied inputs.
pub(super) fn tracks_nested_omission(def: &InputValueDef) -> bool {
    if is_comparison_or_spread(def) || def.has_directive("scope") {
        return true;
    }

    // These directives ignore null, but an omitted variable keeps the schema default.
    def.default.is_some()
        && def.directives().iter().any(|d| {
            matches!(
                d.name.as_str(),
                "in" | "notIn" | "like" | "whereNull" | "whereNotNull" | "whereBetween" | "whereNotBetween" | "limit"
            )
        })
}

/// Whether any argument (or nested input field) carries a builder directive.
pub(crate) fn has_builder_args(document: &Document, defs: &[InputValueDef]) -> bool {
    defs.iter().any(|def| {
        ARG_BUILDERS.iter().any(|name| def.has_directive(name))
            || input_fields(document, &def.ty)
                .is_some_and(|fields| def.has_directive("spread") && has_builder_args(document, fields))
    })
}

/// Build the null check represented by a `@whereNull` or `@whereNotNull` Boolean value.
pub(crate) fn where_null_condition(name: &str, column: String, value: bool) -> Condition {
    Condition::Null {
        column,
        negate: if name == "whereNull" { !value } else { value },
    }
}

fn column_of(def: &InputValueDef, directive: &Directive) -> String {
    directive
        .string("key")
        .or_else(|| def.directive("rename").and_then(|rename| rename.string("attribute")))
        .unwrap_or(&def.name)
        .to_owned()
}

/// Escape and place a value for a `@like` template.
pub(crate) fn like_condition(column: String, template: Option<&str>, value: &Json) -> Option<Condition> {
    let text = match value {
        Json::String(text) => text.clone(),
        Json::Null => return None,
        other => other.to_string(),
    };

    let Some(template) = template else {
        return Some(Condition::compare(column, Operator::Like, Json::String(text)));
    };

    let position = match template {
        "%{}%" => TextPosition::Contains,
        "{}%" => TextPosition::StartsWith,
        "%{}" => TextPosition::EndsWith,
        "{}" => TextPosition::Exact,
        other => {
            let escaped = text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            return Some(Condition::compare(
                column,
                Operator::Like,
                Json::String(other.replace("{}", &escaped)),
            ));
        }
    };

    Some(Condition::Text {
        column,
        position,
        value: text,
    })
}

/// A `@where` condition, for arguments and fields.
pub(crate) fn where_condition(column: String, directive: &Directive, value: Json) -> Result<Condition> {
    let operator_text = directive.string("operator").unwrap_or("=");
    let operator = Operator::parse(operator_text)
        .ok_or_else(|| Error::internal(format!("unsupported @where operator [{operator_text}]")))?;

    let part = match directive.string("clause") {
        None | Some("where") => None,
        Some("whereDate") => Some(DatePart::Date),
        Some("whereYear") => Some(DatePart::Year),
        Some("whereMonth") => Some(DatePart::Month),
        Some("whereDay") => Some(DatePart::Day),
        Some("whereTime") => Some(DatePart::Time),
        Some(other) => return Err(Error::internal(format!("unsupported @where clause [{other}]"))),
    };

    Ok(Condition::Compare {
        column,
        operator,
        value,
        part,
    })
}

fn pair(document: &Document, def: &InputValueDef, value: &Json) -> Option<(Json, Json)> {
    match value {
        Json::Array(items) if items.len() == 2 => Some((items[0].clone(), items[1].clone())),
        Json::Object(row) => {
            let mut values = match input_fields(document, &def.ty) {
                Some(fields) => fields
                    .iter()
                    .filter_map(|field| row.get(&field.name).cloned())
                    .collect::<Vec<_>>(),
                None => row.values().cloned().collect(),
            };
            if values.len() == 2 {
                let high = values.pop()?;
                let low = values.pop()?;
                Some((low, high))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Collect the builder directives of the given (prepared) arguments.
pub(crate) fn builder_args(document: &Document, plan: &FieldPlan, args: &Row) -> Result<BuilderArgs> {
    let mut out = BuilderArgs::default();
    collect_builder_args(document, plan, &plan.field.args, args, true, &mut out)?;
    // Resolvers such as @update only use these keys for authorization. Preserve
    // the original set of subjects when the resolver does not use a model query.
    if !plan.has_where_key && !out.key_sets.is_empty() {
        let keys: Vec<_> = std::mem::take(&mut out.key_sets).into_iter().flatten().collect();
        if !keys.is_empty() {
            out.key_sets.push(keys);
        }
    }
    Ok(out)
}

fn collect_builder_args(
    document: &Document,
    plan: &FieldPlan,
    defs: &[InputValueDef],
    args: &Row,
    flat: bool,
    out: &mut BuilderArgs,
) -> Result<()> {
    let controls = flat || has_where_key(document, defs, None);
    for def in defs {
        let Some(value) = args.get(&def.name) else { continue };
        if flat && plan.is_delete_or_restore() && super::nested::is_write(document, &plan.model_type, def) {
            continue;
        }

        for directive in def.directives() {
            let column = column_of(def, directive);

            match directive.name.as_str() {
                "eq" => out.conditions.push(Condition::eq(column, value.clone())),
                "neq" => out
                    .conditions
                    .push(Condition::compare(column, Operator::Ne, value.clone())),
                "in" | "notIn" => {
                    if let Json::Array(values) = value {
                        out.conditions.push(Condition::In {
                            column,
                            values: values.clone(),
                            negate: directive.name == "notIn",
                        });
                    }
                }
                "where" => {
                    if value.is_null() && directive.bool("ignoreNull").unwrap_or(false) {
                        continue;
                    }
                    out.conditions.push(where_condition(column, directive, value.clone())?);
                }
                "whereBetween" | "whereNotBetween" => {
                    if let Some((low, high)) = pair(document, def, value) {
                        out.conditions.push(Condition::Between {
                            column,
                            low,
                            high,
                            negate: directive.name == "whereNotBetween",
                        });
                    }
                }
                "whereNull" | "whereNotNull" => {
                    if let Json::Bool(flag) = value {
                        out.conditions
                            .push(where_null_condition(&directive.name, column, *flag));
                    }
                }
                "whereKey" => out.where_key(value),
                "whereJsonContains" => {
                    if !value.is_null() {
                        out.conditions.push(Condition::JsonContains {
                            column,
                            value: value.clone(),
                        });
                    }
                }
                "like" => {
                    if let Some(condition) = like_condition(column, directive.string("template"), value) {
                        out.conditions.push(condition);
                    }
                }
                "trashed" if flat => {
                    let mode = match value.as_str() {
                        Some("ONLY" | "only") => Trashed::Only,
                        Some("WITH" | "with") => Trashed::With,
                        Some("WITHOUT" | "without") => Trashed::Without,
                        _ => continue,
                    };

                    // PHP's @forceDelete keeps every restriction, regardless of argument order.
                    if matches!(plan.resolver, Resolver::ForceDelete)
                        && let Some(previous) = out.trashed
                        && previous != Trashed::With
                    {
                        out.conflicting_trashed_filters |= mode != Trashed::With && mode != previous;
                        continue;
                    }

                    out.trashed = Some(mode);
                }
                "withoutGlobalScopes" if flat => {
                    if value.as_bool() == Some(true) {
                        out.without_scopes
                            .extend(directive.strings("names").unwrap_or_default());
                    }
                }
                "whereConditions" => {
                    if !value.is_null() {
                        out.where_conditions
                            .push(match where_handler(directive.args.get("handler")) {
                                Some(crate::schema::Value::String(name)) => WhereConditions::Handler {
                                    value: value.clone(),
                                    name: name.clone(),
                                },
                                _ => WhereConditions::BuiltIn {
                                    value: value.clone(),
                                    relation: None,
                                },
                            });
                    }
                }
                "whereHasConditions" => {
                    if !value.is_null() {
                        let relation = directive.string("relation").map_or_else(
                            || {
                                let name = def.name.split_once("has").map_or(def.name.as_str(), |(_, name)| name);
                                let mut relation = name.to_owned();
                                if let Some(first) = relation.get_mut(..1) {
                                    first.make_ascii_lowercase();
                                }
                                relation
                            },
                            str::to_owned,
                        );
                        out.where_conditions.push(WhereConditions::BuiltIn {
                            value: value.clone(),
                            relation: Some(relation),
                        });
                    }
                }
                "builder" if controls => {
                    if let Some(method) = directive.string("method") {
                        out.builder_methods.push((method.to_owned(), value.clone()));
                    }
                }
                "limit" if controls => {
                    if let Some(limit) = value.as_u64() {
                        out.limit = Some(limit);
                    }
                }
                "scope" if controls => {
                    let name = directive.string("name").unwrap_or(&def.name).to_owned();
                    out.scopes.push((name, value.clone()));
                }
                "search" if controls => {
                    if let Some(terms) = value.as_str() {
                        out.searches.push(terms.to_owned());
                    }
                }
                "orderBy" if controls => {
                    if let Json::Array(clauses) = value {
                        for clause in clauses {
                            let Some(column) = clause.get("column").and_then(Json::as_str) else {
                                out.invalid_orders = true;
                                continue;
                            };
                            let descending = clause
                                .get("order")
                                .and_then(Json::as_str)
                                .is_some_and(|order| order.eq_ignore_ascii_case("DESC"));
                            out.orders.push(Order {
                                column: column.to_owned(),
                                descending,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        // Keep sibling predicates with the key. Only the original flat and
        // `@spread` paths may change global and soft-delete scopes.
        let spread = flat && def.has_directive("spread");
        if (plan.has_where_key || spread)
            && let Some(fields) = input_fields(document, &def.ty)
        {
            match value {
                Json::Object(row) => collect_builder_args(document, plan, fields, row, spread, out)?,
                Json::Array(_) if plan.has_where_key => visit_inputs(value, "", &mut |row, _| {
                    collect_builder_args(document, plan, fields, row, false, out)
                })?,
                _ => {}
            }
        }
    }

    Ok(())
}
