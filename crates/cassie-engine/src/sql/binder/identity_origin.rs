//! Provenance of physical row identities in a source shape.

use super::{BindingContext, Catalog, CommonTableExpression, CteQuery, CteScope, HashMap};
use super::{QuerySource, QueryStatement, SelectItem, SelectStatement};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_legacy_id_column;
use crate::types::{DataType, Schema};

/// Older materialized stars persisted a leading text identity. Require the
/// original star and a matching base schema so an ordinary column named `id`
/// can never be mistaken for that identity.
pub(crate) fn historical_star(
    select: &SelectStatement,
    stored: &Schema,
    catalog: &Catalog,
    context: &BindingContext,
) -> bool {
    let [first, rest @ ..] = stored.fields.as_slice() else {
        return false;
    };
    if first.name != "id"
        || first.data_type != DataType::Text
        || !matches!(select.projection.as_slice(), [SelectItem::Wildcard])
        || !select.ctes.is_empty()
        || select.set.is_some()
    {
        return false;
    }
    let QuerySource::Collection(name) = &select.source else {
        return false;
    };
    let Ok(table) = super::resolve_relation_path(name, catalog, context) else {
        return false;
    };
    catalog.get_schema(&table).is_some_and(|schema| {
        // A later ADD COLUMN must not erase the identity and accidentally
        // make the wider star fit the old width by shifting every field.
        !schema.declares_id()
            && schema.fields.len() >= rest.len()
            && schema.fields.iter().zip(rest).all(|(field, output)| {
                field.name == output.name && field.data_type == output.data_type
            })
    })
}

pub(super) fn historical_insert_columns(
    select: &SelectStatement,
    enclosing: &[CommonTableExpression],
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<Vec<SelectItem>> {
    if !matches!(select.projection.as_slice(), [SelectItem::Wildcard]) {
        return None;
    }
    let QuerySource::Collection(path) = &select.source else {
        return None;
    };
    if let Some(name) = crate::sql::cte_identity::reference_name(path) {
        if select
            .ctes
            .iter()
            .chain(enclosing)
            .any(|cte| cte.name == name)
        {
            return None;
        }
    }
    let name = super::resolve_relation_path(path, catalog, context).ok()?;
    let projection = catalog.get_materialized_projection(&name)?;
    let definition = projection.materialized?;
    let context =
        super::stored_definitions::projection_context(&projection.collection, &definition);
    let parsed =
        crate::sql::parse_statement_in_catalog(catalog, &context, &definition.query).ok()?;
    let QueryStatement::Select(select) = parsed.statement else {
        return None;
    };
    if !historical_star(&select, &definition.output_schema, catalog, &context) {
        return None;
    }
    Some(
        definition
            .output_schema
            .fields
            .iter()
            .skip(1)
            .map(|field| SelectItem::Column {
                name: ColumnIdentifierPath::stored_field_key(&field.name),
                alias: None,
            })
            .collect(),
    )
}

/// A column as a row holds it.
#[derive(Clone)]
struct Held {
    /// The path of its relation, as [`relation_of`] spells it.
    relation: Option<String>,
    name: String,
    identity: bool,
}

impl Held {
    /// Whether the column is of the relation that `written` names.
    fn is_of(&self, written: &str) -> bool {
        self.relation.as_ref().is_some_and(|path| {
            let schemas = path.strip_suffix(written);
            schemas.is_some_and(|schemas| schemas.is_empty() || schemas.ends_with('.'))
        })
    }
}

/// The columns of each CTE in scope.
type Scope = HashMap<String, Vec<Held>>;

/// Whether the columns of the bound `select` are known, and none of its `width`
/// columns is a hidden row identity.
pub(crate) fn passes_no_identity(
    select: &SelectStatement,
    width: usize,
    catalog: &Catalog,
) -> bool {
    output_columns(select, &Scope::new(), catalog)
        .is_some_and(|held| held.len() == width && held.iter().all(|column| !column.identity))
}

/// The positions of the row identities among the `width` columns of `select`.
pub(super) fn select_positions(
    select: &SelectStatement,
    width: usize,
    scope: &CteScope<'_>,
    catalog: &Catalog,
) -> Vec<usize> {
    let held = output_columns(select, &outer_scope(scope), catalog);
    identities(held.as_deref(), width)
}

/// The positions of the hidden row identities that the view or materialized
/// projection `name` passes on among its columns, as its query tells.
pub(super) fn stored_positions(catalog: &Catalog, name: &str) -> Vec<usize> {
    let (query, fields, mut context) = if let Some(view) = catalog.get_view(name) {
        let context = super::stored_definitions::view_context(&view, BindingContext::default());
        (view.query, view.schema.fields, context)
    } else if let Some((collection, Some(definition))) = catalog
        .get_materialized_projection(name)
        .map(|projection| (projection.collection, projection.materialized))
    {
        let context = super::stored_definitions::projection_context(&collection, &definition);
        (definition.query, definition.output_schema.fields, context)
    } else {
        return Vec::new();
    };
    if !fields.iter().any(|field| is_legacy_id_column(&field.name)) {
        return Vec::new();
    }
    context.enforce_database_scope = true;
    // Only a `*` passes a hidden identity on; a query that names `id` declares
    // a column of that name.
    let written = crate::sql::parse_statement_in_catalog(catalog, &context, &query);
    let starred = written.is_ok_and(|parsed| {
        matches!(&parsed.statement, QueryStatement::Select(select)
            if super::column_list::has_star(&select.projection))
    });
    if !starred {
        return Vec::new();
    }
    let Ok(bound) = super::stored_definitions::bind_stored(&query, catalog, &context) else {
        return Vec::new();
    };
    let QueryStatement::Select(select) = &bound.statement.statement else {
        return Vec::new();
    };
    let mut positions = select_positions(select, fields.len(), &CteScope::default(), catalog);
    positions.retain(|&index| is_legacy_id_column(&fields[index].name));
    positions
}

/// The positions of the row identities among the columns of `source` as
/// written, before its names are bound. An explicit list names no hidden one.
pub(super) fn written_positions(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Vec<usize> {
    if !written_star(source, ctes) {
        return Vec::new();
    }
    let held = source_columns(source, &written_scope(ctes, catalog), catalog);
    identities(held.as_deref(), held.as_ref().map_or(0, Vec::len))
}

/// The positions of the row identities among the `width` columns of `source`,
/// whose names are bound.
pub(super) fn bound_positions(
    source: &QuerySource,
    width: usize,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Vec<usize> {
    let held = source_columns(source, &written_scope(ctes, catalog), catalog);
    identities(held.as_deref(), width)
}

/// The positions of the row identities among the columns of `cte` as written,
/// after the queries `earlier` of its list.
pub(super) fn written_cte_positions(
    cte: &CommonTableExpression,
    earlier: &[CommonTableExpression],
    catalog: &Catalog,
) -> Vec<usize> {
    if !cte_star(cte) {
        return Vec::new();
    }
    let held = cte_columns(cte, &written_scope(earlier, catalog), catalog);
    identities(held.as_deref(), held.as_ref().map_or(0, Vec::len))
}

fn written_scope(ctes: &[CommonTableExpression], catalog: &Catalog) -> Scope {
    let mut scope = Scope::new();
    for cte in ctes {
        if let Some(held) = cte_columns(cte, &scope, catalog) {
            scope.insert(cte.name.clone(), held);
        }
    }
    scope
}

fn written_star(source: &QuerySource, ctes: &[CommonTableExpression]) -> bool {
    let named = |name: &str| ctes.iter().find(|cte| cte.name == name);
    match source {
        QuerySource::Subquery { select, .. } => super::column_list::has_star(&select.projection),
        QuerySource::Cte(name) => named(name).is_some_and(cte_star),
        QuerySource::Collection(path) => crate::sql::cte_identity::reference_name(path)
            .and_then(named)
            .is_none_or(cte_star),
        QuerySource::TableSample { source, .. } => written_star(source, ctes),
        _ => true,
    }
}

fn cte_star(cte: &CommonTableExpression) -> bool {
    let statement = match &cte.query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    super::cte_bodies::select_view(statement)
        .is_some_and(|body| super::column_list::has_star(&body.projection))
}

fn identities(held: Option<&[Held]>, width: usize) -> Vec<usize> {
    held.filter(|held| held.len() == width)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, column)| column.identity.then_some(index))
        .collect()
}

fn outer_scope(scope: &CteScope<'_>) -> Scope {
    scope
        .iter()
        .map(|(name, binding)| {
            let fields = binding.row_fields.iter().enumerate();
            let held = fields.map(|(index, field)| Held {
                relation: None,
                identity: binding.identities.contains(&index),
                name: field.name.clone(),
            });
            (name.clone(), held.collect())
        })
        .collect()
}

fn cte_columns(cte: &CommonTableExpression, scope: &Scope, catalog: &Catalog) -> Option<Vec<Held>> {
    let statement = match &cte.query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    let body = super::cte_bodies::select_view(statement)?;
    let mut held = output_columns(&body, scope, catalog)?;
    if !cte.aliases.iter().any(|alias| alias == "*") {
        for (column, alias) in held.iter_mut().zip(&cte.aliases) {
            column.name.clone_from(alias);
        }
    }
    let search = cte.search.iter().map(|search| &search.sequence_column);
    let cycle = cte.cycle.iter();
    let cycle = cycle.flat_map(|cycle| [&cycle.mark_column, &cycle.path_column]);
    held.extend(search.chain(cycle).map(|name| real(name.clone())));
    Some(held)
}

/// The columns that `select` returns, or `None` for a source not known here.
fn output_columns(select: &SelectStatement, outer: &Scope, catalog: &Catalog) -> Option<Vec<Held>> {
    let mut scope = outer.clone();
    for cte in &select.ctes {
        let held = cte_columns(cte, &scope, catalog)?;
        scope.insert(cte.name.clone(), held);
    }
    let source = source_columns(&select.source, &scope, catalog)?;
    let mut held = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::Wildcard => held.extend(starred(&source)),
            SelectItem::Column { name, .. }
                if ColumnIdentifierPath::is_qualified_wildcard(name) =>
            {
                held.extend(relation_columns(name, &source)?);
            }
            SelectItem::Column { name, alias } => held.push(Held {
                relation: None,
                identity: false,
                name: alias.clone().unwrap_or_else(|| final_name(name)),
            }),
            SelectItem::Expr { alias, .. }
            | SelectItem::Function { alias, .. }
            | SelectItem::WindowFunction { alias, .. } => {
                held.push(real(alias.clone().unwrap_or_default()));
            }
        }
    }
    if let Some(set) = &select.set {
        let right = output_columns(&set.right, &scope, catalog)?;
        for (column, right) in held.iter_mut().zip(right) {
            column.identity &= right.identity;
        }
    }
    Some(held)
}

/// What `relation.*` returns of a row, or `None` when no column of `source`
/// is known to be of that relation.
fn relation_columns(wildcard: &str, source: &[Held]) -> Option<Vec<Held>> {
    let names = source.iter().map(|held| held.name.as_str());
    if let Some(range) = cassie_sql::window_rows::star_range(wildcard, names) {
        return Some(source[range].to_vec());
    }
    let relation = wildcard.strip_suffix(".*")?;
    let column = ColumnIdentifierPath::parse(&format!("{relation}.id")).ok()?;
    let relation = relation_of(&column)?;
    let columns = source
        .iter()
        .filter(|held| held.is_of(&relation))
        .cloned()
        .collect::<Vec<_>>();
    (!columns.is_empty()).then_some(columns)
}

/// What `*` returns of a row: with an `id`, no column held as `_id`.
fn starred(source: &[Held]) -> Vec<Held> {
    source.to_vec()
}

fn source_columns(source: &QuerySource, scope: &Scope, catalog: &Catalog) -> Option<Vec<Held>> {
    let (held, qualifier) = match source {
        QuerySource::Collection(name) => {
            let local = crate::sql::cte_identity::reference_name(name);
            if let Some(held) = local.and_then(|local| scope.get(local)) {
                (held.clone(), name.to_string())
            } else {
                let fields = super::wildcard::relation_fields(catalog, name).ok()?;
                let held = fields.into_iter().map(|field| Held {
                    identity: false,
                    ..real(field.name)
                });
                (held.collect(), name.to_string())
            }
        }
        QuerySource::Cte(name) => {
            let qualifier = crate::sql::cte_identity::qualifier(name);
            (scope.get(name)?.clone(), qualifier)
        }
        QuerySource::Subquery { select, alias, .. } => {
            (output_columns(select, scope, catalog)?, alias.clone())
        }
        QuerySource::Aliased { source, alias, .. } => (
            source_columns(source, scope, catalog)?,
            cassie_binder::aliases::qualifier(alias),
        ),
        QuerySource::TableSample { source, .. } => return source_columns(source, scope, catalog),
        QuerySource::Join { left, right, .. } => {
            let mut held = source_columns(left, scope, catalog)?;
            held.extend(source_columns(right, scope, catalog)?);
            return Some(held);
        }
        QuerySource::SingleRow => return Some(Vec::new()),
        QuerySource::Values { rows } => (
            super::values::names(rows).map(real).collect(),
            String::new(),
        ),
        QuerySource::TableFunction { name, .. } => {
            let columns = super::select::table_function_columns(source).into_iter();
            (columns.map(|(name, _)| real(name)).collect(), name.clone())
        }
    };
    let relation = ColumnIdentifierPath::parse(&format!("{qualifier}.id"))
        .ok()
        .and_then(|column| relation_of(&column));
    let of_relation = |column: Held| Held {
        relation: relation.clone(),
        ..column
    };
    Some(held.into_iter().map(of_relation).collect())
}

fn real(name: String) -> Held {
    Held {
        relation: None,
        name,
        identity: false,
    }
}

fn final_name(name: &str) -> String {
    ColumnIdentifierPath::parse(name)
        .map_or_else(|_| name.to_owned(), |path| path.final_name().to_owned())
}

/// The path of the relation that `column` names, with quoted names kept apart.
fn relation_of(column: &ColumnIdentifierPath) -> Option<String> {
    let key = column.namespace_key();
    let relation = key.strip_suffix(&column.field_lookup_key())?;
    relation.strip_suffix('.').map(str::to_owned)
}
