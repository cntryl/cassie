//! Which column each name of a column alias list renames.
//!
//! The list names the declared columns in their order. The hidden row identity
//! of a table without an `id` takes no name. Binding stores the list with one
//! entry per column, `_id` standing for each hidden one, so that every later
//! reader can apply it by position. A derived table whose columns repeat a name
//! gives each of them a name of its own, because a lookup by name finds only
//! the first.

use super::{
    BindingContext, Catalog, CommonTableExpression, CteQuery, CteScope, Expr, ParsedStatement,
    QuerySource, QueryStatement, Schema, SelectItem, SelectStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::ROW_IDENTITY_COLUMN;
use cassie_runtime::CassieError;
use std::borrow::Cow;

/// Whether `projection` passes on the columns of a source, among them perhaps a
/// hidden row identity.
pub(crate) fn has_star(projection: &[SelectItem]) -> bool {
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
/// positions. Unlisted columns keep their name, as `columns` spells it.
pub(super) fn spread(columns: &[String], hidden: &[usize], names: &[String]) -> Vec<String> {
    let mut names = names.iter();
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            if hidden.contains(&index) {
                ROW_IDENTITY_COLUMN.to_string()
            } else {
                names.next().unwrap_or(column).clone()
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

/// The list `names` as written, with `_id` put at the `hidden` positions that
/// it passes over. A list that already is bound is returned as it is.
pub(super) fn aligned(names: &[String], hidden: &[usize]) -> Vec<String> {
    let bound = hidden.iter().any(|&index| {
        names
            .get(index)
            .is_some_and(|name| name == ROW_IDENTITY_COLUMN)
    });
    if bound || hidden.is_empty() {
        return names.to_vec();
    }
    let mut listed = Vec::with_capacity(names.len() + hidden.len());
    let mut rest = names.iter().peekable();
    while rest.peek().is_some() {
        if hidden.contains(&listed.len()) {
            listed.push(ROW_IDENTITY_COLUMN.to_string());
        } else {
            listed.extend(rest.next().cloned());
        }
    }
    listed
}

/// The list `names` over `source` as written, for a reader that sees the
/// statement before its names are bound.
pub(crate) fn written_list(
    source: &QuerySource,
    names: &[String],
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Vec<String> {
    if names.is_empty() {
        return Vec::new();
    }
    let hidden = super::identity_origin::written_positions(source, ctes, catalog);
    aligned(names, &hidden)
}

/// The `WITH` list as written, with each column list aligned with the columns
/// of its query as [`written_list`] aligns one.
pub(crate) fn written_ctes<'a>(
    ctes: &'a [CommonTableExpression],
    catalog: &Catalog,
) -> Cow<'a, [CommonTableExpression]> {
    let listed = |cte: &CommonTableExpression| {
        !cte.aliases.is_empty() && !cte.aliases.iter().any(|alias| alias == "*")
    };
    if !ctes.iter().any(listed) {
        return Cow::Borrowed(ctes);
    }
    let mut written = ctes.to_vec();
    for index in 0..written.len() {
        if listed(&written[index]) {
            let hidden = super::identity_origin::written_cte_positions(
                &written[index],
                &written[..index],
                catalog,
            );
            written[index].aliases = aligned(&written[index].aliases, &hidden);
        }
    }
    Cow::Owned(written)
}

/// Rewrites the bound body of a `WITH` query with the column list `names` to
/// return only the listed and unlisted declared columns, so that `*` over the
/// query shows no hidden row identity.
pub(super) fn drop_hidden_columns(
    query: &mut CteQuery,
    names: &mut Vec<String>,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) {
    let CteQuery::Simple(statement) = query else {
        return;
    };
    let QueryStatement::Select(select) = &mut statement.statement else {
        return;
    };
    if select.set.is_some() {
        return;
    }
    let width = names.len();
    let hidden = super::identity_origin::select_positions(select, width, scope, catalog);
    if hidden.is_empty() {
        return;
    }
    let mut expanded = select.as_ref().clone();
    if super::aliases::expand_star(&mut expanded, catalog, scope).is_err()
        || expanded.projection.len() != width
    {
        return;
    }
    let mut index = 0;
    expanded.projection.retain(|_| {
        index += 1;
        !hidden.contains(&(index - 1))
    });
    let mut index = 0;
    names.retain(|_| {
        index += 1;
        !hidden.contains(&(index - 1))
    });
    **select = expanded;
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
    let mut listed = spread(&columns, &hidden, names);
    for index in hidden {
        if !names.contains(&columns[index]) {
            listed[index].clone_from(&columns[index]);
        }
    }
    *names = listed;
}

/// The columns of a source of an alias list.
struct Shape {
    /// Their names, each as a reference to it is keyed.
    names: Vec<String>,
    /// The positions of the hidden row identities among them.
    hidden: Vec<usize>,
}

fn keys(names: &[String]) -> Vec<String> {
    names
        .iter()
        .map(|name| ColumnIdentifierPath::stored_field_key(name))
        .collect()
}

/// The columns of `source`, or `None` when they cannot be told.
fn shape(
    source: &QuerySource,
    starred: bool,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Option<Shape>, CassieError> {
    let found = match source {
        QuerySource::Collection(name) => {
            let fields = super::aliases::columns(source, &[], catalog, scope)?;
            let passed_on = super::identity_origin::stored_positions(catalog, name);
            let hidden: Vec<usize> = fields
                .iter()
                .enumerate()
                .filter_map(|(index, (_, physical))| {
                    (physical == ROW_IDENTITY_COLUMN || passed_on.contains(&index)).then_some(index)
                })
                .collect();
            // `aliases::columns` has keyed them.
            let names = fields.into_iter().map(|(name, _)| name).collect();
            Some(Shape { names, hidden })
        }
        QuerySource::Cte(name) => scope.get(name).map(|binding| Shape {
            names: binding
                .row_fields
                .iter()
                .enumerate()
                .map(|(index, field)| {
                    if binding.identities.contains(&index) {
                        return ROW_IDENTITY_COLUMN.to_owned();
                    }
                    let visible_index = index
                        - binding
                            .identities
                            .iter()
                            .filter(|hidden| **hidden < index)
                            .count();
                    binding
                        .visible
                        .get(visible_index)
                        .cloned()
                        .unwrap_or_else(|| ColumnIdentifierPath::stored_field_key(&field.name))
                })
                .collect(),
            hidden: binding.identities.clone(),
        }),
        QuerySource::Subquery { select, .. } => {
            let names = super::aliases::subquery_names(select, catalog, scope)?;
            let hidden = if starred {
                super::identity_origin::select_positions(select, names.len(), scope, catalog)
            } else {
                Vec::new()
            };
            Some(Shape {
                names: keys(&names),
                hidden,
            })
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
/// columns, or when it belongs to a definition of an earlier version and passes
/// over a hidden row identity.
pub(super) fn bind(
    source: QuerySource,
    alias: &str,
    names: Vec<String>,
    starred: bool,
    catalog: &Catalog,
    (scope, context): (&CteScope<'_>, &BindingContext),
) -> Result<(QuerySource, Vec<String>), CassieError> {
    if names.is_empty() {
        return Ok((source, names));
    }
    let (mut source, starred) = reread_repeated_cte(source, alias, starred, scope);
    let Some(Shape {
        names: columns,
        hidden,
    }) = shape(&source, starred, catalog, scope)?
    else {
        return Ok((source, names));
    };
    // Earlier definitions counted the physical identity even though the
    // current output schema omits it. Check provenance before aligning names.
    if !hidden.is_empty()
        || (!context.older_definitions.is_empty()
            && !super::aliases::source_identity_positions(&source, catalog, scope)?.is_empty())
    {
        super::stored_definitions::refuse_hidden_list(context)?;
    }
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
    let names = spread(&columns, &hidden, &names);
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
        .filter(|&index| is_repeated(columns, index))
        .collect::<Vec<_>>();
    if repeated.is_empty() {
        return Ok(false);
    }
    super::aliases::expand_star(select, catalog, scope)?;
    if select.projection.len() != columns.len() {
        return Ok(false);
    }
    let own_name = |index: usize| format!("__cassie_column_{index}");
    for order in &mut select.order {
        if let Some(&index) = repeated
            .iter()
            .find(|&&index| names_output(&order.expr, &columns[index]))
        {
            order.expr = Expr::Column(own_name(index));
        }
    }
    for index in repeated {
        if let SelectItem::Column { alias, .. }
        | SelectItem::Expr { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::WindowFunction { alias, .. } = &mut select.projection[index]
        {
            *alias = Some(own_name(index));
        }
    }
    Ok(true)
}

/// Whether another one of `columns` has the name of the column `index`. A hidden
/// row identity counts: a row finds the first column of a name.
fn is_repeated(columns: &[String], index: usize) -> bool {
    let mut others = columns.iter().enumerate();
    others.any(|(other, name)| other != index && *name == columns[index])
}

/// Whether a sort key is the bare name of the output keyed `column`. Such a name
/// means the output, also where a column of the source has it. Binding has
/// refused a name that outputs of different values share.
fn names_output(key: &Expr, column: &str) -> bool {
    let Expr::Column(name) = key else {
        return false;
    };
    ColumnIdentifierPath::parse(name)
        .is_ok_and(|path| !path.is_qualified() && path.field_lookup_key() == column)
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
        let visible = binding
            .row_fields
            .iter()
            .enumerate()
            .filter(|(index, _)| !binding.identities.contains(index))
            .map(|(_, field)| ColumnIdentifierPath::stored_field_key(&field.name))
            .collect::<Vec<_>>();
        (0..visible.len()).any(|index| is_repeated(&visible, index))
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
