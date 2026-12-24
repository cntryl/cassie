//! The `ORDER BY` positions that the parser leaves to the binder: those at or
//! after a `*`, and those whose column another item's alias hides. A position
//! counts the columns that PostgreSQL shows, so it passes over the row identity
//! that a table without an `id` column adds to `*`.

use super::{Catalog, CteScope, Expr, QuerySource, SelectItem, SelectStatement};
use crate::sql::projection_slot::ProjectionSlot;
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_row_identity_column;
use cassie_runtime::CassieError;

/// One output column of the list as written.
struct Output {
    /// The item it comes from.
    item: usize,
    /// The bound column that a `*` stands for here.
    starred: Option<String>,
    /// Whether it is a row identity that PostgreSQL does not show.
    hidden: bool,
}

/// Whether the bound column `name` holds the row identity of a table.
fn is_row_identity(name: &str) -> bool {
    let name = ProjectionSlot::parse(name).map_or(name, |slot| slot.column);
    ColumnIdentifierPath::parse(name).is_ok_and(|path| is_row_identity_column(path.final_name()))
}

/// The output columns of a query that has a position to resolve.
pub(super) struct Outputs(Vec<Output>);

/// The output columns of `select` when it has a position to resolve. Call this
/// while each `*` still stands in its list.
pub(super) fn written(
    select: &SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Option<Outputs>, CassieError> {
    if !select
        .order
        .iter()
        .any(|order| matches!(order.expr, Expr::IntegerLiteral(_)))
    {
        return Ok(None);
    }
    let mut outputs = Vec::new();
    for (item, written) in select.projection.iter().enumerate() {
        let starred = match written {
            SelectItem::Wildcard => star_columns(select, catalog, scope)?,
            SelectItem::Column { name, .. }
                if ColumnIdentifierPath::is_qualified_wildcard(name) =>
            {
                super::aliases::qualified_wildcard_projection_items(
                    name,
                    &select.source,
                    catalog,
                    scope,
                )?
            }
            _ => {
                // `JOIN USING` has spelled out its own `*` by now.
                let hidden = matches!(written, SelectItem::Column { name, alias: Some(alias) }
                    if alias == "id" && is_row_identity(name));
                outputs.push(Output {
                    item,
                    starred: None,
                    hidden,
                });
                continue;
            }
        };
        outputs.extend(starred.into_iter().filter_map(|column| match column {
            SelectItem::Column { name, .. } => Some(Output {
                item,
                hidden: is_row_identity(&name),
                starred: Some(name),
            }),
            _ => None,
        }));
    }
    Ok(Some(Outputs(outputs)))
}

/// The columns that a bare `*` of `select` stands for.
fn star_columns(
    select: &SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Vec<SelectItem>, CassieError> {
    let mut probe = select.clone();
    probe.projection = vec![SelectItem::Wildcard];
    super::aliases::expand_star(&mut probe, catalog, scope)?;
    Ok(probe.projection)
}

impl Outputs {
    /// Replaces each position of `select`, whose names are bound now, by what it
    /// counts to. A set operation keeps positions, counted over every column
    /// that it returns.
    pub(super) fn resolve(
        &self,
        select: &mut SelectStatement,
        set: bool,
    ) -> Result<(), CassieError> {
        let shown = self
            .0
            .iter()
            .enumerate()
            .filter(|(_, output)| !output.hidden)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let mut order = std::mem::take(&mut select.order);
        for item in &mut order {
            let Expr::IntegerLiteral(position) = item.expr else {
                continue;
            };
            let index = usize::try_from(position)
                .ok()
                .and_then(|position| position.checked_sub(1))
                .and_then(|position| shown.get(position).copied())
                .ok_or_else(|| not_in_list(position))?;
            item.expr = if set {
                Expr::IntegerLiteral(i64::try_from(index + 1).unwrap_or(i64::MAX))
            } else {
                self.expression(index, select)?
            };
        }
        select.order = order;
        Ok(())
    }

    /// The expression that orders by the output column `index`.
    fn expression(&self, index: usize, select: &mut SelectStatement) -> Result<Expr, CassieError> {
        let output = &self.0[index];
        // Lowering either spells out every `*` or leaves the list as written.
        let spelled_out =
            select.projection.len() == self.0.len() && !select.projection.iter().any(is_star);
        if let (false, Some(name)) = (spelled_out, &output.starred) {
            return Ok(Expr::Column(plain_name(
                name,
                &select.source,
                &select.projection,
            )));
        }
        let at = if spelled_out { index } else { output.item };
        if let Some(SelectItem::WindowFunction { function, alias }) = select.projection.get_mut(at)
        {
            alias.get_or_insert_with(|| function.name.clone());
        }
        item_expression(at, &select.projection, &select.source)
    }
}

/// The expression that orders by the item `at` of a bound list.
fn item_expression(
    at: usize,
    items: &[SelectItem],
    source: &QuerySource,
) -> Result<Expr, CassieError> {
    let item = items.get(at).ok_or_else(hidden_column)?;
    // The alias of the item, when no other item has it too.
    let own_alias = alias_of(item)
        .map(ColumnIdentifierPath::stored_field_key)
        .filter(|key| !has_alias(items, at, key));
    match item {
        SelectItem::Column { name, .. } => {
            if !has_alias(items, at, &ColumnIdentifierPath::reference_field_key(name))
                || is_qualified(name)
            {
                return Ok(Expr::Column(name.clone()));
            }
            let name = match own_alias {
                Some(alias) => alias,
                None => format!("{}.{name}", relation(source).ok_or_else(hidden_column)?),
            };
            Ok(Expr::Column(name))
        }
        SelectItem::Function { function, .. } => {
            Ok(own_alias.map_or_else(|| Expr::Function(Box::new(function.clone())), Expr::Column))
        }
        SelectItem::Expr { expr, .. } => Ok(own_alias.map_or_else(|| expr.clone(), Expr::Column)),
        SelectItem::WindowFunction { .. } => own_alias.map(Expr::Column).ok_or_else(hidden_column),
        SelectItem::Wildcard => Err(hidden_column()),
    }
}

/// `name` without the single table or `WITH` query that qualifies it, as the
/// rest of the query writes it, unless an output of that name would take it.
fn plain_name(name: &str, source: &QuerySource, items: &[SelectItem]) -> String {
    relation(source)
        .and_then(|relation| name.strip_prefix(&format!("{relation}.")))
        .filter(|plain| {
            !has_alias(
                items,
                items.len(),
                &ColumnIdentifierPath::reference_field_key(plain),
            )
        })
        .map_or_else(|| name.to_owned(), str::to_owned)
}

/// The name that qualifies the columns of a source that is one relation.
fn relation(source: &QuerySource) -> Option<String> {
    match source {
        QuerySource::Collection(name) => Some(name.to_string()),
        QuerySource::Cte(name) => Some(crate::sql::cte_identity::qualifier(name)),
        _ => None,
    }
}

/// Whether an item of `items` other than the one at `own` has the alias `key`.
fn has_alias(items: &[SelectItem], own: usize, key: &str) -> bool {
    items.iter().enumerate().any(|(index, item)| {
        index != own
            && alias_of(item)
                .is_some_and(|alias| ColumnIdentifierPath::stored_field_key(alias) == key)
    })
}

fn alias_of(item: &SelectItem) -> Option<&str> {
    match item {
        SelectItem::Wildcard => None,
        SelectItem::Column { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::Expr { alias, .. }
        | SelectItem::WindowFunction { alias, .. } => alias.as_deref(),
    }
}

fn is_qualified(name: &str) -> bool {
    ProjectionSlot::parse(name).is_some()
        || ColumnIdentifierPath::parse(name).is_ok_and(|path| path.is_qualified())
}

fn is_star(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Wildcard)
        || matches!(item, SelectItem::Column { name, .. } if ColumnIdentifierPath::is_qualified_wildcard(name))
}

fn not_in_list(position: i64) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42P10",
        format!("ORDER BY position {position} is not in select list"),
    )
    .into()
}

fn hidden_column() -> CassieError {
    CassieError::Unsupported(
        "ORDER BY position of a column whose name another output column takes".into(),
    )
}
