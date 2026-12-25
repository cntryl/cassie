//! The positions that the binder resolves: the keys of `DISTINCT ON` that are
//! integers, and the `ORDER BY` positions that the parser leaves to it, those at
//! or after a `*` and those whose column another item's alias hides. A position
//! counts the columns that PostgreSQL shows, so it passes over the row identity
//! that a table without an `id` column adds to `*`.
//!
//! A position stands for one output column, while a bare name in `ORDER BY`
//! stands for the output of that name. So where another output takes the name of
//! the column at a position, the position reads it behind a relation of the source.
//!
//! A position is resolved here once. What stands for it is then an expression,
//! or a place in the result that the sort reads; neither is a position again.

use super::{Catalog, CteScope, Expr, HashSet, QuerySource, SelectItem, SelectStatement};
use crate::executor::sort::alias_expr;
use crate::sql::ast::OrderPosition;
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
pub(super) struct Outputs {
    columns: Vec<Output>,
    /// The keys of `DISTINCT ON` written as positions: their place among the
    /// keys, and the position.
    distinct: Vec<(usize, i64)>,
}

/// What a key reads for the output column that its position counts to.
enum Key {
    Expression(Expr),
    /// The column at this index of the result, which no expression names.
    Output(usize),
}

/// The output columns of `select` when it has a position to resolve. Call this
/// while each `*` still stands in its list and each key of `DISTINCT ON` is as
/// written.
pub(super) fn written(
    select: &SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Result<Option<Outputs>, CassieError> {
    let distinct = select
        .distinct_on
        .iter()
        .enumerate()
        .filter_map(|(key, expr)| match expr {
            Expr::IntegerLiteral(position) => Some((key, *position)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if distinct.is_empty()
        && !select
            .order
            .iter()
            .any(|order| matches!(order.position, Some(OrderPosition::Written(_))))
    {
        return Ok(None);
    }
    let mut outputs = Vec::new();
    for (item, written) in select.projection.iter().enumerate() {
        if super::is_hidden_window_helper(written) {
            continue;
        }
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
    Ok(Some(Outputs {
        columns: outputs,
        distinct,
    }))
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
    /// Replaces each position of `select`, whose names are bound now over a
    /// source that has the columns `fields`, by what it counts to. A set
    /// operation keeps `ORDER BY` positions, counted over every column that it
    /// returns.
    pub(super) fn resolve(
        &self,
        select: &mut SelectStatement,
        set: bool,
        fields: &HashSet<String>,
    ) -> Result<(), CassieError> {
        let shown = self
            .columns
            .iter()
            .enumerate()
            .filter(|(_, output)| !output.hidden)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let column_at = |position: i64| {
            usize::try_from(position)
                .ok()
                .and_then(|position| position.checked_sub(1))
                .and_then(|position| shown.get(position).copied())
        };
        for &(key, position) in &self.distinct {
            let index = column_at(position).ok_or_else(|| not_in_list("DISTINCT ON", position))?;
            let read = self.distinct_key(index, select, fields)?;
            select.distinct_on[key] = read;
        }
        let mut order = std::mem::take(&mut select.order);
        for item in &mut order {
            let Some(OrderPosition::Written(position)) = item.position else {
                continue;
            };
            let index = column_at(position).ok_or_else(|| not_in_list("ORDER BY", position))?;
            if set {
                item.position = Some(OrderPosition::Output(index));
                continue;
            }
            match self.key(index, select, fields)? {
                Key::Expression(expr) => {
                    item.expr = expr;
                    item.position = None;
                }
                Key::Output(at) => item.position = Some(OrderPosition::Output(at)),
            }
        }
        select.order = order;
        Ok(())
    }

    /// What `DISTINCT ON` reads for the output column `index`: what a sort by
    /// that column reads, from the source.
    fn distinct_key(
        &self,
        index: usize,
        select: &mut SelectStatement,
        fields: &HashSet<String>,
    ) -> Result<Expr, CassieError> {
        let at = if self.is_spelled_out(select) {
            index
        } else {
            self.columns[index].item
        };
        if matches!(
            select.projection.get(at),
            Some(SelectItem::WindowFunction { .. })
        ) {
            return Err(window_key());
        }
        let Key::Expression(expr) = self.key(index, select, fields)? else {
            return Err(window_key());
        };
        let read = alias_expr(&expr, &select.projection).unwrap_or(expr);
        Ok(constant_key(read))
    }

    /// Lowering either spells out every `*` or leaves the list as written.
    fn is_spelled_out(&self, select: &SelectStatement) -> bool {
        select.projection.len() == self.columns.len() && !select.projection.iter().any(is_star)
    }

    /// What orders by the output column `index`.
    fn key(
        &self,
        index: usize,
        select: &mut SelectStatement,
        fields: &HashSet<String>,
    ) -> Result<Key, CassieError> {
        let output = &self.columns[index];
        let spelled_out = self.is_spelled_out(select);
        if let (false, Some(name)) = (spelled_out, &output.starred) {
            let items = &select.projection;
            let name = plain_name(name, &select.source, items);
            return source_column(&name, items, items.len(), fields).map(Key::Expression);
        }
        let at = if spelled_out { index } else { output.item };
        if let Some(SelectItem::WindowFunction { function, alias }) = select.projection.get_mut(at)
        {
            alias.get_or_insert_with(|| function.name.clone());
        }
        item_key(at, &select.projection, fields)
    }
}

/// What orders by the item `at` of a bound list.
fn item_key(at: usize, items: &[SelectItem], fields: &HashSet<String>) -> Result<Key, CassieError> {
    let item = items.get(at).ok_or_else(hidden_column)?;
    // The alias of the item, when no other item has it too.
    let own_alias = alias_of(item)
        .map(ColumnIdentifierPath::stored_field_key)
        .filter(|key| !has_alias(items, at, key));
    match item {
        SelectItem::Column { name, .. }
        | SelectItem::Expr {
            expr: Expr::Column(name),
            ..
        } => match own_alias.filter(|_| is_taken(name, items, at)) {
            Some(alias) => Ok(Key::Expression(Expr::Column(alias))),
            None => source_column(name, items, at, fields).map(Key::Expression),
        },
        SelectItem::Function { function, .. } => Ok(Key::Expression(
            own_alias.map_or_else(|| Expr::Function(Box::new(function.clone())), Expr::Column),
        )),
        SelectItem::Expr { expr, .. } => Ok(Key::Expression(
            own_alias.map_or_else(|| expr.clone(), Expr::Column),
        )),
        // The sort reads a window result by its place in the list.
        SelectItem::WindowFunction { .. } => Ok(own_alias.map_or(Key::Output(at), |alias| {
            Key::Expression(Expr::Column(alias))
        })),
        SelectItem::Wildcard => Err(hidden_column()),
    }
}

/// Whether an alias of an item other than the one at `own` takes the bare name
/// `name` from the column that it names.
fn is_taken(name: &str, items: &[SelectItem], own: usize) -> bool {
    !is_qualified(name) && has_alias(items, own, &ColumnIdentifierPath::reference_field_key(name))
}

/// The column `name` as `ORDER BY` reads it for the item at `own`.
pub(super) fn source_column(
    name: &str,
    items: &[SelectItem],
    own: usize,
    fields: &HashSet<String>,
) -> Result<Expr, CassieError> {
    if !is_taken(name, items, own) {
        return Ok(Expr::Column(name.to_owned()));
    }
    let suffix = format!(".{name}");
    fields
        .iter()
        .filter(|field| field.ends_with(&suffix) && !field.starts_with("__cassie_"))
        .min_by(|left, right| left.len().cmp(&right.len()).then_with(|| left.cmp(right)))
        .map(|field| Expr::Column(field.clone()))
        .ok_or_else(hidden_column)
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

pub(super) fn alias_of(item: &SelectItem) -> Option<&str> {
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

/// Whether every row reads the same value from `expr`, which is a literal.
pub(super) fn is_constant(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::StringLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::IntegerLiteral(_)
            | Expr::NumericLiteral(_)
            | Expr::BoolLiteral(_)
            | Expr::Null
    )
}

/// The key of `DISTINCT ON` that `read` makes. All constants keep one row, and
/// none may be taken for a position when the statement is bound again.
pub(super) fn constant_key(read: Expr) -> Expr {
    if is_constant(&read) {
        Expr::Null
    } else {
        read
    }
}

pub(super) fn window_key() -> CassieError {
    CassieError::Unsupported("DISTINCT ON a window function result".into())
}

fn not_in_list(clause: &str, position: i64) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42P10",
        format!("{clause} position {position} is not in select list"),
    )
    .into()
}

fn hidden_column() -> CassieError {
    CassieError::Unsupported(
        "ORDER BY position of a column whose name another output column takes".into(),
    )
}
