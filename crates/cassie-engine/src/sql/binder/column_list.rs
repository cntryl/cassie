//! Which column each name of a column alias list renames.
//!
//! The list names the declared columns in their order. The hidden row identity
//! of a table without an `id` takes no name. Binding stores the list with one
//! entry per column, `_id` standing for each hidden one, so that every later
//! reader can apply it by position. A derived table whose columns repeat a name
//! gives each of them a name of its own, because a lookup by name finds only
//! the first.

use super::{
    BindingContext, Catalog, CteScope, ParsedStatement, QuerySource, QueryStatement, Schema,
    SelectItem, SelectStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::ROW_IDENTITY_COLUMN;
use cassie_runtime::CassieError;

/// Whether `projection` passes on the columns of a source, among them perhaps a
/// hidden row identity.
pub(super) fn has_star(projection: &[SelectItem]) -> bool {
    projection.iter().any(|item| match item {
        SelectItem::Wildcard => true,
        SelectItem::Column { name, .. } => ColumnIdentifierPath::is_qualified_wildcard(name),
        _ => false,
    })
}

/// Whether the derived table `source`, as written, has a `*` in its list.
pub(super) fn starred(source: &QuerySource) -> bool {
    match source {
        QuerySource::Subquery { select, .. } => has_star(&select.projection),
        QuerySource::TableSample { source, .. } => starred(source),
        _ => false,
    }
}

/// The list `names` over the columns `columns`, with `_id` at the `hidden`
/// positions. Unlisted columns keep their name, as `fill` spells it.
pub(super) fn spread(
    columns: &[String],
    hidden: &[usize],
    names: &[String],
    fill: impl Fn(&str) -> String,
) -> Vec<String> {
    let mut names = names.iter();
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            if hidden.contains(&index) {
                ROW_IDENTITY_COLUMN.to_string()
            } else {
                names.next().cloned().unwrap_or_else(|| fill(column))
            }
        })
        .collect()
}

/// Whether `names` already is the result of [`spread`].
pub(super) fn is_spread(names: &[String], width: usize, hidden: &[usize]) -> bool {
    names.len() == width
        && !hidden.is_empty()
        && hidden.iter().all(|&index| {
            names
                .get(index)
                .is_some_and(|name| name == ROW_IDENTITY_COLUMN)
        })
}

/// The positions of the hidden row identities among the `width` output columns
/// of the query `statement`.
///
/// # Errors
///
/// Returns an error when the query cannot be bound.
pub(crate) fn hidden_output_positions(
    statement: &ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    width: usize,
) -> Result<Vec<usize>, CassieError> {
    let QueryStatement::Select(select) = &statement.statement else {
        return Ok(Vec::new());
    };
    if !has_star(&select.projection) {
        return Ok(Vec::new());
    }
    let scope = CteScope::default();
    let bound = super::select::bind_select(select.as_ref().clone(), catalog, &scope, context)?;
    Ok(super::identity_origin::select_positions(
        &bound, width, &scope, catalog,
    ))
}

/// Writes the column list `names` of a view over all columns of its query,
/// written with the list `written`, the hidden row identities keeping their
/// name.
pub(super) fn name_view_query_columns(
    names: &mut Vec<String>,
    (written, bound): (&[SelectItem], &SelectStatement),
    schema: &Schema,
    catalog: &Catalog,
) {
    if names.is_empty() || !has_star(written) {
        return;
    }
    let width = schema.fields.len();
    let hidden =
        super::identity_origin::select_positions(bound, width, &CteScope::default(), catalog);
    if hidden.is_empty() || names.len() > width.saturating_sub(hidden.len()) {
        return;
    }
    let columns = schema
        .fields
        .iter()
        .map(|field| field.name.clone())
        .collect::<Vec<_>>();
    let mut listed = spread(&columns, &hidden, names, str::to_owned);
    for index in hidden {
        if !names.contains(&columns[index]) {
            listed[index].clone_from(&columns[index]);
        }
    }
    *names = listed;
}

/// The names of the columns of `source` and the positions of its hidden row
/// identities, or `None` for a source that has none.
fn shape(
    source: &QuerySource,
    starred: bool,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Option<(Vec<String>, Vec<usize>)>, CassieError> {
    let found = match source {
        QuerySource::Collection(_) => {
            let fields = super::aliases::columns(source, &[], catalog, scope)?;
            let hidden: Vec<usize> = fields
                .iter()
                .enumerate()
                .filter_map(|(index, (_, physical))| {
                    (physical == ROW_IDENTITY_COLUMN).then_some(index)
                })
                .collect();
            Some((fields.into_iter().map(|(name, _)| name).collect(), hidden))
        }
        QuerySource::Cte(name) => scope
            .get(name)
            .map(|binding| (binding.visible.clone(), binding.identities.clone())),
        QuerySource::Subquery { select, .. } => {
            let names = super::aliases::subquery_names(select, catalog, scope)?;
            let hidden = if starred {
                super::identity_origin::select_positions(select, names.len(), scope, catalog)
            } else {
                Vec::new()
            };
            Some((names, hidden))
        }
        QuerySource::TableSample { source, .. } => return shape(source, starred, catalog, scope),
        _ => None,
    };
    Ok(found)
}

/// Binds the list `names` of the relation `alias` over its bound `source`.
///
/// # Errors
///
/// Returns an error when the list has more names than the source has declared
/// columns.
pub(super) fn bind(
    source: QuerySource,
    alias: &str,
    names: Vec<String>,
    starred: bool,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<(QuerySource, Vec<String>), CassieError> {
    if names.is_empty() {
        return Ok((source, names));
    }
    let (mut source, starred) = reread_repeated_cte(source, alias, starred, scope);
    let Some((columns, hidden)) = shape(&source, starred, catalog, scope)? else {
        return Ok((source, names));
    };
    if is_spread(&names, columns.len(), &hidden) {
        return Ok((source, names));
    }
    if names.len() > columns.len().saturating_sub(hidden.len()) {
        return Err(CassieError::Planner(
            "relation alias list has more names than source columns".into(),
        ));
    }
    let renamed = match &mut source {
        QuerySource::Subquery { select, .. } => {
            rename_repeated(select, &columns, &hidden, catalog, scope)?
        }
        _ => false,
    };
    if hidden.is_empty() && !renamed {
        return Ok((source, names));
    }
    let names = spread(
        &columns,
        &hidden,
        &names,
        ColumnIdentifierPath::stored_field_key,
    );
    Ok((source, names))
}

/// Gives each column of `select` whose name repeats a name of its own.
fn rename_repeated(
    select: &mut SelectStatement,
    columns: &[String],
    hidden: &[usize],
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<bool, CassieError> {
    let shown = |index: &usize| !hidden.contains(index);
    let repeated = (0..columns.len())
        .filter(shown)
        .filter(|&index| {
            (0..columns.len())
                .filter(shown)
                .any(|other| other != index && columns[other] == columns[index])
        })
        .collect::<Vec<_>>();
    if repeated.is_empty() {
        return Ok(false);
    }
    super::aliases::expand_star(select, catalog, scope)?;
    if select.projection.len() != columns.len() {
        return Ok(false);
    }
    for index in repeated {
        if let SelectItem::Column { alias, .. }
        | SelectItem::Expr { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::WindowFunction { alias, .. } = &mut select.projection[index]
        {
            *alias = Some(format!("__cassie_column_{index}"));
        }
    }
    Ok(true)
}

/// A list over a `WITH` query with repeated names reads it through a derived
/// table, whose columns can be told apart.
fn reread_repeated_cte(
    source: QuerySource,
    alias: &str,
    starred: bool,
    scope: &CteScope<'_>,
) -> (QuerySource, bool) {
    let QuerySource::Cte(name) = &source else {
        return (source, starred);
    };
    let repeats = scope.get(name).is_some_and(|binding| {
        binding.visible.iter().enumerate().any(|(index, column)| {
            !binding.identities.contains(&index) && binding.visible[..index].contains(column)
        })
    });
    if !repeats {
        return (source, starred);
    }
    let select = SelectStatement {
        source,
        ctes: Vec::new(),
        recursive: false,
        distinct: false,
        distinct_on: Vec::new(),
        projection: vec![SelectItem::Wildcard],
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    };
    let source = QuerySource::Subquery {
        alias: alias.to_owned(),
        select: Box::new(select),
        lateral: false,
    };
    (source, true)
}
