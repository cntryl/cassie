//! Queries that compute with window functions, or sort by them.
//!
//! The engine computes a window function as a whole column. Where a query uses
//! one inside an expression, a derived table computes the window functions, and
//! with them the columns, aggregates and subqueries that the query reads. The
//! query itself computes its expressions from those columns:
//!
//! ```sql
//! SELECT n - lag(n) OVER (ORDER BY id) FROM t WHERE n > 0 ORDER BY id LIMIT 5
//! SELECT c0 - c1 FROM (SELECT n AS c0, lag(n) OVER (ORDER BY id) AS c1, id AS c2
//!                      FROM t WHERE n > 0) ORDER BY c2 LIMIT 5
//! ```
//!
//! A query whose window functions are all whole columns stays as it is.

use super::expr::subquery_output_name;
use super::order_ordinals::{alias_of, is_wildcard};
use super::query::select_item;
use super::window_scope::call_index;
use super::{Expr, FunctionCall, OrderExpr, QuerySource, SelectItem, SqlError, WindowFunctionCall};
use crate::ast::{SelectStatement, UnaryNumericOp, FIELD_ACCESS_ALL, FIELD_ACCESS_FUNCTION};
use crate::column_identifier::ColumnIdentifierPath;
use crate::output_label::function_label;
use crate::registry::functions::{self, FunctionId};
use crate::window_rows::{column, order_name, star, star_end, RELATION};

/// Puts the window functions `calls` in the place of their placeholders in the
/// list, the `ORDER BY` and the `DISTINCT ON` of `select`.
///
/// # Errors
///
/// Returns an error for a window function in an aggregate or a grouping key.
pub(super) fn place(
    mut select: SelectStatement,
    calls: &[WindowFunctionCall],
) -> Result<SelectStatement, SqlError> {
    if calls.is_empty() {
        return Ok(select);
    }
    let keys = select.order.iter().map(|order| &order.expr);
    let distinct_window = select.projection.iter().any(|item| {
        is_named(item, &select.distinct_on)
            && matches!(item, SelectItem::Column { name, .. } if call_index(name).is_some())
    });
    if distinct_window
        || keys.chain(&select.distinct_on).any(holds_call)
        || select.projection.iter().any(computes_with_call)
    {
        return derive(select, calls);
    }
    for item in &mut select.projection {
        if let SelectItem::Column { name, alias } = item {
            if let Some(call) = call_index(name).and_then(|index| calls.get(index)) {
                let alias = alias.take().or_else(|| qualified_aggregate_label(call));
                *item = SelectItem::WindowFunction {
                    function: call.clone(),
                    alias,
                };
            }
        }
    }
    Ok(select)
}

/// Sorts `select` by `order`, which is written after the parentheses around it
/// and holds the window functions `calls`.
///
/// # Errors
///
/// Returns an error for a window function in an aggregate.
pub(super) fn sort(
    mut select: SelectStatement,
    order: Vec<OrderExpr>,
    calls: &[WindowFunctionCall],
) -> Result<SelectStatement, SqlError> {
    let listed = is_listed(&select);
    if let QuerySource::Subquery {
        alias,
        select: inner,
        ..
    } = &mut select.source
    {
        if alias == RELATION {
            let columns = std::mem::take(&mut inner.projection);
            let mut rows = Rows::new(&inner.source, &inner.group_by, columns, calls);
            select.order = rows.sort_keys(order, &select.projection, listed)?;
            inner.projection = rows.columns;
            return Ok(select);
        }
    }
    place(SelectStatement { order, ..select }, calls)
}

/// Whether the `ORDER BY` of `select` has to name what the list or the
/// `DISTINCT ON` names.
fn is_listed(select: &SelectStatement) -> bool {
    select.distinct || !select.distinct_on.is_empty()
}

fn derive(
    select: SelectStatement,
    calls: &[WindowFunctionCall],
) -> Result<SelectStatement, SqlError> {
    let listed = is_listed(&select);
    let group_by = select
        .group_by
        .into_iter()
        .map(|key| written_key(key, &select.projection))
        .collect::<Result<Vec<_>, _>>()?;
    let mut rows = Rows::new(&select.source, &group_by, stars(&select.projection), calls);
    for item in &select.projection {
        if is_named(item, &group_by) {
            rows.hold_named(item);
        }
    }
    let mut starred = 0;
    let mut projection = Vec::with_capacity(select.projection.len());
    for item in select.projection {
        projection.push(if is_star(&item) {
            starred += 1;
            SelectItem::Column {
                name: star(starred - 1),
                alias: None,
            }
        } else {
            rows.output(item)?
        });
    }
    let order = rows.sort_keys(select.order, &projection, listed)?;
    let distinct_on = select
        .distinct_on
        .into_iter()
        .map(|key| rows.sort_key(key, &projection, listed))
        .collect::<Result<Vec<_>, _>>()?;
    let inner = SelectStatement {
        source: select.source,
        ctes: Vec::new(),
        recursive: false,
        distinct: false,
        distinct_on: Vec::new(),
        projection: rows.columns,
        filter: select.filter,
        group_by,
        grouping_subtotal: select.grouping_subtotal,
        having: select.having,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    };
    Ok(SelectStatement {
        source: QuerySource::Subquery {
            alias: RELATION.to_owned(),
            select: Box::new(inner),
            lateral: false,
        },
        ctes: select.ctes,
        recursive: select.recursive,
        distinct: select.distinct,
        distinct_on,
        projection,
        filter: None,
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order,
        limit: select.limit,
        offset: select.offset,
        set: select.set,
    })
}

/// The derived table while its columns are collected.
struct Rows<'a> {
    calls: &'a [WindowFunctionCall],
    /// The names of the relations in the source (see [`relation_names`]).
    relations: Vec<Option<String>>,
    /// The grouping keys, and what their names in the list stand for.
    keys: Vec<Expr>,
    /// Each `*` with its marker, then the hidden columns.
    columns: Vec<SelectItem>,
    /// What the columns hold, and the names to read them by.
    held: Vec<(Expr, String)>,
}

impl<'a> Rows<'a> {
    fn new(
        source: &QuerySource,
        group_by: &[Expr],
        columns: Vec<SelectItem>,
        calls: &'a [WindowFunctionCall],
    ) -> Self {
        let mut relations = Vec::new();
        relation_names(source, &mut relations);
        let mut rows = Self {
            calls,
            relations,
            keys: Vec::new(),
            columns,
            held: Vec::new(),
        };
        rows.keys = group_by.iter().map(|key| rows.unqualified(key)).collect();
        rows.held = rows
            .columns
            .iter()
            .filter_map(|item| {
                let held = rows.unqualified(&item_expr(item)?);
                Some((
                    held,
                    ColumnIdentifierPath::stored_field_key(alias_of(item)?),
                ))
            })
            .collect();
        rows
    }

    /// Holds an item whose alias is a grouping key under that alias, so that
    /// the binder finds out what the key means as it always does.
    fn hold_named(&mut self, item: &SelectItem) {
        let (Some(expr), Some(alias)) = (item_expr(item), alias_of(item)) else {
            return;
        };
        let calls = self.calls;
        if let Some(index) = first_call(&expr) {
            // Refused by the binder, unless the source has a column of that name.
            if let Some(call) = calls.get(index) {
                self.columns.push(SelectItem::WindowFunction {
                    function: call.clone(),
                    alias: Some(alias.to_owned()),
                });
            }
            return;
        }
        let held = self.unqualified(&expr);
        self.keys.push(held.clone());
        self.held
            .push((held, ColumnIdentifierPath::stored_field_key(alias)));
        self.columns.push(item.clone());
    }

    /// The item of the query itself for `item`, which is no `*`.
    fn output(&mut self, item: SelectItem) -> Result<SelectItem, SqlError> {
        if let SelectItem::WindowFunction { function, alias } = item {
            let label = alias.unwrap_or_else(|| call_label(&function));
            let name = column(self.columns.len());
            self.columns.push(SelectItem::WindowFunction {
                function,
                alias: Some(name.clone()),
            });
            return Ok(select_item(Expr::Column(name), Some(label)));
        }
        let Some(mut expr) = item_expr(&item) else {
            return Ok(item);
        };
        let label = match alias_of(&item) {
            // The parser names a cast after the column that it converts.
            Some(alias) if call_index(alias).is_none() => alias.to_owned(),
            _ => self.label(&expr),
        };
        if self.is_computed_outside(&expr) {
            self.compute(&mut expr)?;
        } else if matches!(expr, Expr::Column(_)) || self.is_key(&expr) {
            expr = self.hold(&expr);
        } else {
            // Computed for each item, as it can be volatile.
            expr = self.add(&expr, column(self.columns.len()));
        }
        Ok(select_item(expr, Some(label)))
    }

    fn sort_keys(
        &mut self,
        order: Vec<OrderExpr>,
        outputs: &[SelectItem],
        listed: bool,
    ) -> Result<Vec<OrderExpr>, SqlError> {
        order
            .into_iter()
            .map(|key| {
                Ok(OrderExpr {
                    expr: self.sort_key(key.expr, outputs, listed)?,
                    ..key
                })
            })
            .collect()
    }

    /// What a key of `ORDER BY` or `DISTINCT ON` reads. `listed` tells that it
    /// has to be in the list `outputs`.
    fn sort_key(
        &mut self,
        mut key: Expr,
        outputs: &[SelectItem],
        listed: bool,
    ) -> Result<Expr, SqlError> {
        if let Expr::Column(name) = &key {
            if call_index(name).is_none() {
                return Ok(self.sort_column(name, outputs, listed));
            }
        }
        if self.is_computed_outside(&key) {
            self.compute(&mut key)?;
            return Ok(key);
        }
        Ok(self.hold(&key))
    }

    /// The same for the column `name`. A bare name means an output first.
    fn sort_column(&mut self, name: &str, outputs: &[SelectItem], listed: bool) -> Expr {
        let written = Expr::Column(name.to_owned());
        let starred = self.columns.iter().any(is_star);
        let every = self.columns.iter().any(|item| match item {
            SelectItem::Wildcard => true,
            _ => self.relations.len() == 1 && is_wildcard(item),
        });
        if self.is_enclosing(name) {
            return written;
        }
        if is_bare(name) {
            let mut labels = outputs.iter().filter_map(alias_of);
            if labels.any(|label| is_name_of(name, label)) || (starred && (every || listed)) {
                return written;
            }
            if starred {
                return self.add(&written, order_name(self.columns.len()));
            }
        } else if every {
            if let Some(field) = self.own_field(name) {
                return Expr::Column(format!("{RELATION}.{field}"));
            }
        }
        self.hold(&written)
    }

    /// Makes `expr` read the derived table instead of the source.
    fn compute(&mut self, expr: &mut Expr) -> Result<(), SqlError> {
        let calls = first_call(expr).is_some();
        if calls
            && matches!(expr, Expr::Function(call) if crate::registry::table_sources::is_generated(&call.name))
        {
            return Err(SqlError::diagnostic(
                "0A000",
                "set-returning functions cannot contain window function calls".into(),
            ));
        }
        if calls && is_aggregate(expr) {
            return Err(SqlError::diagnostic(
                "42803",
                "aggregate function calls cannot contain window function calls".into(),
            ));
        }
        let whole = matches!(expr, Expr::Column(_)) || !calls;
        if whole && (self.reads_source(expr) || self.is_key(expr)) {
            *expr = self.hold(expr);
            return Ok(());
        }
        expr.try_visit_children_mut(|child| self.compute(child))
    }

    /// Whether the query itself computes `expr`: around a window function, with
    /// a column of an enclosing query, from nothing that the source has, or into
    /// several rows.
    fn is_computed_outside(&self, expr: &Expr) -> bool {
        let makes_rows = matches!(expr, Expr::Function(function) if matches!(
            function.name.to_ascii_lowercase().as_str(),
            "json_object_keys" | "jsonb_object_keys"
        ));
        let mut encloses =
            |part: &Expr| matches!(part, Expr::Column(name) if self.is_enclosing(name));
        makes_rows
            || holds_call(expr)
            || expr.any_descendant_or_self(&mut encloses)
            || !expr.any_descendant_or_self(&mut |part: &Expr| self.reads_source(part))
    }

    /// Whether only the source can tell the value of `expr`.
    fn reads_source(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Column(name) => !self.is_enclosing(name),
            Expr::Function(function) => reads_row(function),
            _ => expr.is_subquery_node(),
        }
    }

    /// Whether the column `name` is of an enclosing query, as its qualifier
    /// names no relation of the source. The derived table could not read it.
    fn is_enclosing(&self, name: &str) -> bool {
        let path = ColumnIdentifierPath::parse(name).ok();
        let Some(qualifier) = path.and_then(|path| path.namespace_qualifier()) else {
            return false;
        };
        self.relations.iter().all(|relation| {
            relation
                .as_ref()
                .is_some_and(|relation| !relation.eq_ignore_ascii_case(&qualifier))
        })
    }

    /// Whether `expr` is a grouping key.
    fn is_key(&self, expr: &Expr) -> bool {
        let expr = self.unqualified(expr);
        self.keys.iter().any(|key| key.structurally_eq(&expr))
    }

    /// The column that holds `expr`, a new one if there is none yet.
    fn hold(&mut self, expr: &Expr) -> Expr {
        let wanted = self.unqualified(expr);
        let known = self
            .held
            .iter()
            .find(|(held, _)| held.structurally_eq(&wanted));
        if let Some((_, name)) = known {
            return Expr::Column(name.clone());
        }
        self.add(expr, column(self.columns.len()))
    }

    fn add(&mut self, expr: &Expr, name: String) -> Expr {
        let calls = self.calls;
        let call = match expr {
            Expr::Column(name) => call_index(name).and_then(|index| calls.get(index)),
            _ => None,
        };
        let alias = Some(name.clone());
        self.columns.push(match call {
            Some(call) => SelectItem::WindowFunction {
                function: call.clone(),
                alias,
            },
            None => select_item(expr.clone(), alias),
        });
        self.held.push((self.unqualified(expr), name.clone()));
        Expr::Column(name)
    }

    /// PostgreSQL's name for an output column without an alias.
    fn label(&self, expr: &Expr) -> String {
        self.inner_label(expr)
            .unwrap_or_else(|| expr.implicit_output_name())
    }

    /// The name of the column or function that gives `expr` its name.
    fn inner_label(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::Column(name) => call_index(name)
                .and_then(|index| self.calls.get(index))
                .map(call_label)
                .or_else(|| {
                    let path = ColumnIdentifierPath::parse(name).ok()?;
                    Some(path.implicit_output_label())
                }),
            Expr::Function(function) if function.name == FIELD_ACCESS_FUNCTION => {
                match function.args.as_slice() {
                    [_, Expr::StringLiteral(field)] => Some(field.clone()),
                    _ => None,
                }
            }
            Expr::Function(function) => function_label(&function.name),
            Expr::Cast { expr, .. }
            | Expr::Collate { expr, .. }
            | Expr::ArraySubscript { array: expr, .. } => self.inner_label(expr),
            Expr::Case { else_expr, .. } => self.inner_label(else_expr.as_deref()?),
            Expr::Exists(_) => Some("exists".to_owned()),
            Expr::Subquery(subquery) => subquery_output_name(subquery),
            _ => None,
        }
    }

    /// `expr` without the name of the only relation, to compare it by.
    fn unqualified(&self, expr: &Expr) -> Expr {
        let mut expr = expr.clone();
        self.leave_out_relation(&mut expr);
        expr
    }

    fn leave_out_relation(&self, expr: &mut Expr) {
        if let Expr::Column(name) = expr {
            if let Some(field) = self.own_field(name) {
                *name = field;
            }
            return;
        }
        let _ = expr.try_visit_children_mut(|child| {
            self.leave_out_relation(child);
            Ok::<(), std::convert::Infallible>(())
        });
    }

    /// The bare name of the column `name` when it names the only relation.
    fn own_field(&self, name: &str) -> Option<String> {
        let [Some(relation)] = self.relations.as_slice() else {
            return None;
        };
        let path = ColumnIdentifierPath::parse(name).ok()?;
        (path.namespace_qualifier().as_ref() == Some(relation)).then(|| path.field_lookup_key())
    }
}

/// Each `*` of the list `items` with the marker that ends its columns.
fn stars(items: &[SelectItem]) -> Vec<SelectItem> {
    let starred = items.iter().filter(|item| is_star(item)).enumerate();
    starred
        .flat_map(|(index, item)| {
            let end = SelectItem::Expr {
                expr: Expr::BoolLiteral(true),
                alias: Some(star_end(index)),
            };
            [item.clone(), end]
        })
        .collect()
}

/// Whether `item` stands for several columns: `*`, `t.*` or `(record).*`.
fn is_star(item: &SelectItem) -> bool {
    match item {
        SelectItem::Function { function, .. } => is_record_star(function),
        _ => is_wildcard(item),
    }
}

fn is_record_star(function: &FunctionCall) -> bool {
    let field = match function.args.last() {
        Some(Expr::StringLiteral(field)) => field.as_str(),
        _ => return false,
    };
    function.name == FIELD_ACCESS_FUNCTION && field == FIELD_ACCESS_ALL
}

/// A grouping key with the item of the list in the place of its position.
fn written_key(key: Expr, items: &[SelectItem]) -> Result<Expr, SqlError> {
    let Expr::IntegerLiteral(position) = key else {
        return Ok(key);
    };
    let place = usize::try_from(position).unwrap_or(0);
    if items.iter().take(place).any(is_star) {
        return Err(SqlError::unsupported(
            "GROUP BY position is not supported with SELECT *".into(),
        ));
    }
    let item = place.checked_sub(1).and_then(|index| items.get(index));
    let Some(expr) = item.and_then(item_expr) else {
        return Err(SqlError::diagnostic(
            "42P10",
            format!("GROUP BY position {position} is not in select list"),
        ));
    };
    if first_call(&expr).is_some() {
        return Err(SqlError::diagnostic(
            "42P20",
            "window functions are not allowed in GROUP BY".into(),
        ));
    }
    Ok(match expr {
        // A constant, not another position.
        Expr::IntegerLiteral(_) => Expr::UnaryNumeric {
            expr: Box::new(expr),
            op: UnaryNumericOp::Plus,
        },
        expr => expr,
    })
}

/// Whether a grouping key is the alias of `item`.
fn is_named(item: &SelectItem, group_by: &[Expr]) -> bool {
    alias_of(item).is_some_and(|alias| {
        group_by.iter().any(
            |key| matches!(key, Expr::Column(name) if is_bare(name) && is_name_of(name, alias)),
        )
    })
}

fn is_bare(name: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
}

fn is_name_of(name: &str, alias: &str) -> bool {
    ColumnIdentifierPath::reference_field_key(name) == ColumnIdentifierPath::stored_field_key(alias)
}

/// The expression of an item that is no `*` and no window function.
fn item_expr(item: &SelectItem) -> Option<Expr> {
    match item {
        SelectItem::Column { name, .. } if !is_wildcard(item) => Some(Expr::Column(name.clone())),
        SelectItem::Function { function, .. } => Some(Expr::Function(Box::new(function.clone()))),
        SelectItem::Expr { expr, .. } => Some(expr.clone()),
        SelectItem::Column { .. } | SelectItem::Wildcard | SelectItem::WindowFunction { .. } => {
            None
        }
    }
}

/// Whether `item` is an expression around a window function.
fn computes_with_call(item: &SelectItem) -> bool {
    match item {
        SelectItem::Function { function, .. } => function.expressions().any(holds_call),
        SelectItem::Expr { expr, .. } => holds_call(expr),
        SelectItem::Wildcard | SelectItem::Column { .. } | SelectItem::WindowFunction { .. } => {
            false
        }
    }
}

fn holds_call(expr: &Expr) -> bool {
    first_call(expr).is_some()
}

/// The first window function in `expr`, as its place among the calls.
fn first_call(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Column(name) => call_index(name),
        _ => expr.find_map_child(first_call),
    }
}

fn is_aggregate(expr: &Expr) -> bool {
    matches!(expr, Expr::Function(function) if functions::is_aggregate_function(&function.name))
}

/// Adds the names of the relations in `source`, `None` for one that only the
/// binder can name.
fn relation_names(source: &QuerySource, names: &mut Vec<Option<String>>) {
    match source {
        QuerySource::Collection(path) => names.push(path.column_name()),
        QuerySource::Aliased { alias, .. } | QuerySource::Subquery { alias, .. } => {
            let path = ColumnIdentifierPath::parse(alias).ok();
            names.push(path.map(|path| path.declared_name()));
        }
        QuerySource::TableSample { source, .. } => relation_names(source, names),
        QuerySource::Join { left, right, .. } => {
            relation_names(left, names);
            relation_names(right, names);
        }
        QuerySource::Cte(_) | QuerySource::TableFunction { .. } | QuerySource::Values { .. } => {
            names.push(None);
        }
        QuerySource::SingleRow => {}
    }
}

/// Whether the value of a call of `function` hangs on more than its arguments:
/// on the group or on the search that found the row.
fn reads_row(function: &FunctionCall) -> bool {
    let of_row = |id: FunctionId| {
        matches!(
            id,
            FunctionId::Grouping
                | FunctionId::Search
                | FunctionId::SearchScore
                | FunctionId::VectorDistance
                | FunctionId::VectorScore
                | FunctionId::CosineDistance
                | FunctionId::DotProduct
                | FunctionId::HybridScore
                | FunctionId::Snippet
        )
    };
    functions::is_aggregate_function(&function.name)
        || functions::function(&function.name).is_some_and(|known| of_row(known.id))
        || function
            .args
            .iter()
            .any(|argument| matches!(argument, Expr::Column(name) if name.ends_with('*')))
}

fn call_label(call: &WindowFunctionCall) -> String {
    function_label(&call.name).unwrap_or_else(|| call.name.clone())
}

/// The label of an aggregate that is called as `pg_catalog.name`.
fn qualified_aggregate_label(call: &WindowFunctionCall) -> Option<String> {
    functions::aggregate_window_function(&call.name)?;
    let prefix = call.name.get(..11)?;
    prefix
        .eq_ignore_ascii_case("pg_catalog.")
        .then(|| call.name[11..].to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use crate::ast::{QuerySource, QueryStatement, SelectItem, SelectStatement};

    fn select(sql: &str) -> SelectStatement {
        match crate::parser::parse_statement(sql).expect(sql).statement {
            QueryStatement::Select(select) => *select,
            statement => panic!("not a query: {statement:?}"),
        }
    }

    #[test]
    fn should_keep_a_query_whose_window_functions_are_columns() {
        // Arrange
        let sql = "SELECT id, lag(n) OVER (ORDER BY id) AS before, (rank() OVER w) \
                   FROM t WINDOW w AS (ORDER BY n) ORDER BY id";

        // Act
        let select = select(sql);

        // Assert
        assert!(matches!(select.source, QuerySource::Collection(_)));
        let aliases = select.projection.iter().filter_map(|item| match item {
            SelectItem::WindowFunction { function, alias } => {
                Some((function.name.as_str(), alias.as_deref()))
            }
            _ => None,
        });
        assert_eq!(
            aliases.collect::<Vec<_>>(),
            [("lag", Some("before")), ("rank", None)]
        );
    }

    #[test]
    fn should_compute_a_repeated_window_function_once() {
        // Arrange
        let sql = "SELECT n - lag(n) OVER (ORDER BY id), lag(n) OVER (ORDER BY id) + t.n \
                   FROM t ORDER BY lag(n) OVER (ORDER BY id)";

        // Act
        let select = select(sql);

        // Assert
        let QuerySource::Subquery { select: rows, .. } = select.source else {
            panic!("no derived table");
        };
        assert!(matches!(
            rows.projection.as_slice(),
            [SelectItem::Column { .. }, SelectItem::WindowFunction { .. }]
        ));
    }
}
