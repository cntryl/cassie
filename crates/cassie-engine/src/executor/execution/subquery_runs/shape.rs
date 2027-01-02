//! What a subquery mentions of the row around it, and how it can be run.

use super::super::exists_correlated::scoped_outer_row;
use super::super::exists_target::{bounded_exists_logical, ExistsClauses};
use super::super::plan_inspection::SearchFields;
use super::super::source::{condition_settings, SourceExecutionEnv};
use super::super::volatile_plan_inspection::evaluates_volatile;
use super::super::{filter, BatchRow, ExistsResolutionContext, Expr, LogicalPlan, QueryError};
use super::super::{SelectItem, Value};
use super::join_terms;
use super::names::{self, parsed};
use super::{closed_plan, Need, Planned};
use crate::catalog::CatalogQueryIndexes;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::ast::{BinaryOp, ParsedStatement, QuerySource, QueryStatement, SelectStatement};
use crate::sql::binder::clauses;
use crate::sql::functions::contains_aggregate;
use crate::sql::ColumnIdentifierPath;
use crate::types::ColumnName;

/// Looking rows up by an index costs about as much as reading this many rows.
const ROWS_PER_LOOKUP: u64 = 256;
/// Lookups in a table whose size is not known.
const LOOKUPS_IN_UNKNOWN: u64 = 32;

pub(super) enum Shape {
    /// The subquery mentions nothing of the row.
    Closed(Box<LogicalPlan>),
    Correlated(Box<Planned>),
}

/// The columns of the outer row that a subquery mentions. Their values follow
/// the parameters of the statement.
pub(super) struct Outer {
    columns: Vec<String>,
    first: usize,
    source: QuerySource,
}

impl Outer {
    pub(super) fn new(
        context: &ExistsResolutionContext<'_>,
        select: &SelectStatement,
        columns: Vec<String>,
    ) -> Self {
        Self {
            columns,
            first: context.params.len(),
            source: select.source.clone(),
        }
    }

    /// The parameters for `row`, or `None` when it has a value that a parameter
    /// does not stand for in every place.
    pub(super) fn parameters(
        &self,
        context: &ExistsResolutionContext<'_>,
        row: &BatchRow,
    ) -> Result<Option<Vec<Value>>, QueryError> {
        let mut params = Vec::with_capacity(self.first + self.columns.len());
        params.extend_from_slice(context.params);
        let mut scoped = None;
        for column in &self.columns {
            let value = if let Some(value) = own_value(row, column) {
                value
            } else {
                if scoped.is_none() {
                    scoped = Some(scoped_outer_row(context, &self.source, row)?);
                }
                match scoped.as_ref().and_then(|scoped| scoped.get(column)) {
                    Some(value) => value,
                    None => return Ok(None),
                }
            };
            if matches!(value, Value::Array(_) | Value::Json(_) | Value::Vector(_)) {
                return Ok(None);
            }
            params.push(value.clone());
        }
        Ok(Some(params))
    }

    fn parameter(&self, name: &str) -> Option<Expr> {
        let position = self.columns.iter().position(|column| column == name)?;
        Some(Expr::Param(self.first + position))
    }

    /// `select` with a parameter for every column of the outer row.
    pub(super) fn with_values(&self, select: &SelectStatement) -> SelectStatement {
        let mut select = select.clone();
        for item in &mut select.projection {
            if let SelectItem::Column { name, alias } = item {
                if let Some(expr) = self.parameter(name) {
                    let label = ColumnIdentifierPath::parse(name)
                        .map_or_else(|_| name.clone(), |path| path.implicit_output_label());
                    *item = SelectItem::Expr {
                        expr,
                        alias: alias.take().or(Some(label)),
                    };
                }
            }
        }
        let replaced = clauses::try_visit(&mut select, &mut |expression| {
            *expression = self.with_parameters(expression);
            Ok(())
        });
        debug_assert!(replaced.is_ok(), "replacing names cannot fail");
        select
    }

    /// `expression` with a parameter for every column of the outer row.
    fn with_parameters(&self, expression: &Expr) -> Expr {
        if let Expr::Column(name) = expression {
            return self.parameter(name).unwrap_or_else(|| expression.clone());
        }
        let mut replaced = expression.map_children(|child| self.with_parameters(child));
        if let Some(statement) = replaced.subquery_statement_mut() {
            if let QueryStatement::Select(select) = &mut statement.statement {
                **select = self.with_values(select);
            }
        }
        replaced
    }

    fn mentioned_in(&self, expression: &Expr) -> bool {
        expression.any_descendant_or_self(&mut |node| match node {
            Expr::Column(name) => self.columns.contains(name),
            _ => node
                .subquery_statement()
                .is_some_and(|statement| match &statement.statement {
                    QueryStatement::Select(select) => self.mentioned_in_query(select),
                    _ => true,
                }),
        })
    }

    fn mentioned_in_query(&self, select: &SelectStatement) -> bool {
        select.projection.iter().any(
            |item| matches!(item, SelectItem::Column { name, .. } if self.columns.contains(name)),
        ) || names::any_expression(select, &mut |expression| self.mentioned_in(expression))
    }
}

/// A qualified name that is spelled as the row stores it.
fn own_value<'r>(row: &'r BatchRow, column: &str) -> Option<&'r Value> {
    row.entries()
        .iter()
        .find(|(name, _)| name == column)
        .filter(|_| column.contains('.'))
        .map(|(_, value)| value)
}

/// A subquery that runs once for all outer rows.
pub(super) struct Keyed {
    /// The subquery without its conditions on the outer row. Its last columns
    /// are the compared ones, followed by those that `test` reads.
    pub(super) plan: LogicalPlan,
    /// What an outer row compares with the added columns, in order.
    pub(super) keys: Vec<Expr>,
    /// The conditions on the outer row that are not equalities.
    pub(super) test: Option<Expr>,
    /// The settings of the columns that `test` searches, by their names there.
    pub(super) search: Option<filter::SearchContext>,
    pub(super) test_columns: usize,
    /// The columns that the subquery itself returns.
    pub(super) width: usize,
    pub(super) limit: usize,
    pub(super) offset: usize,
    /// For aggregates over all rows of a key, which have a row for no rows.
    pub(super) without_rows: Option<LogicalPlan>,
    /// The keys that have rows, when `HAVING` can leave such a key out of
    /// `plan`. It then has no row, which is not what a key without rows has.
    pub(super) keys_with_rows: Option<LogicalPlan>,
}

pub(super) const TEST_COLUMN: &str = "__cassie_test_";

pub(super) fn of(
    context: &ExistsResolutionContext<'_>,
    statement: &ParsedStatement,
    row: &BatchRow,
    need: Need,
) -> Result<Option<Shape>, QueryError> {
    let QueryStatement::Select(select) = &statement.statement else {
        return Ok(None);
    };
    if let Need::Columns(width) = need {
        if select.projection.len() != width || select.projection.iter().any(is_wildcard) {
            return Ok(None);
        }
    }
    let _scratch = super::super::exists_projection::reserve_clone(statement, context)?;
    let closed =
        || closed_plan(context, statement).map(|plan| Shape::Closed(Box::new(bounded(plan, need))));
    if !names::has_subquery(select) {
        if let Some(shape) = closed() {
            return Ok(Some(shape));
        }
    }
    let moved = join_terms::with_outer_terms_in_filter(select);
    let _moved_scratch = moved
        .is_some()
        .then(|| super::super::exists_projection::reserve_clone(statement, context))
        .transpose()?;
    let in_join = moved.is_some();
    let select = moved.as_ref().unwrap_or(select);
    let Some(columns) = names::of_outer_rows(context, select)? else {
        return Ok(None);
    };
    if columns.is_empty() {
        return Ok(closed());
    }
    // No value stands for a column of the row in a subquery of a sample argument.
    if select.set.is_some() || names::samples_by_subquery(&select.source) {
        return Ok(None);
    }
    let outer = Outer::new(context, select, columns);
    // Replacing the searched column by a parameter would erase the identity
    // of its analyzer. The generic correlated path keeps it as a column.
    let mut searches = SearchFields::default();
    searches.items(&select.projection, context.params);
    for clause in select.filter.iter().chain(&select.having) {
        searches.expression(clause, context.params);
    }
    if outer
        .columns
        .iter()
        .any(|name| searches.references.contains(name) || searches.nested.contains(name))
    {
        return Ok(None);
    }
    let scoped = scoped_outer_row(context, &select.source, row)?;
    if outer.columns.iter().any(|name| scoped.get(name).is_none()) {
        return Ok(None);
    }
    let lookup = outer.with_values(select);
    let Some(lookup) = closed_plan(context, &parsed(lookup)) else {
        return Ok(None);
    };
    let volatile = evaluates_volatile(&lookup, &context.cassie.catalog);
    // Without the outer row, nothing would join the relations that only its
    // values compare, so such a subquery is never read for all keys at once.
    let parts = (!volatile && !in_join)
        .then(|| Parts::of(select, &outer, need))
        .flatten();
    let keyed = parts
        .as_ref()
        .and_then(|parts| parts.keyed(context, select, &outer, need));
    let lookups = match (&keyed, parts) {
        (Some(_), Some(parts)) => lookups_before_reading(context, select, &parts),
        _ => u64::MAX,
    };
    Ok(Some(Shape::Correlated(Box::new(Planned {
        outer,
        lookup: bounded(lookup, need),
        lookups,
        keyed,
        rows: None,
    }))))
}

fn bounded(plan: LogicalPlan, need: Need) -> LogicalPlan {
    match need {
        Need::Existence => bounded_exists_logical(plan),
        Need::Columns(_) => plan,
    }
}

fn is_wildcard(item: &SelectItem) -> bool {
    matches!(item, SelectItem::Wildcard)
}

/// Whether a search in `term` reads statistics of its column.
fn reads_statistics(term: &Expr) -> bool {
    SearchFields::for_expression(term, &[]).needs_statistics()
}

/// The analyzers with which the conditions `others` search the columns that
/// `plan` reads for them, under the names they have in `test`.
fn test_settings(
    context: &ExistsResolutionContext<'_>,
    plan: &LogicalPlan,
    others: &[&Expr],
    read: &[String],
) -> Result<Option<filter::SearchContext>, QueryError> {
    let mut fields = SearchFields::default();
    for term in others {
        fields.expression(term, context.params);
    }
    if !fields.uses_search() {
        return Ok(None);
    }
    let env = SourceExecutionEnv {
        cassie: context.cassie,
        session: context.session,
        binding_context: context.binding_context,
        user_functions: context.user_functions,
        params: context.params,
        parameter_type_oids: context.parameter_type_oids,
        controls: context.controls,
        columns: None,
    };
    let mut ctes = context.cte_context.copy(context.controls)?;
    let columns = condition_settings(&env, &plan.source, &plan.ctes, &mut ctes, &fields)?;
    let analyzers = read
        .iter()
        .enumerate()
        .filter_map(|(position, name)| {
            let analyzer = columns.get(name)?.analyzer_for_field(name);
            Some((format!("{TEST_COLUMN}{position}"), analyzer))
        })
        .collect();
    Ok(Some(filter::SearchContext::with_analyzers(analyzers)))
}

/// The conditions of a subquery that runs once for all outer rows.
struct Parts<'s> {
    /// Each compared expression of the subquery, and the outer one.
    keys: Vec<(&'s Expr, &'s Expr)>,
    own: Vec<&'s Expr>,
    others: Vec<&'s Expr>,
    aggregates: bool,
    any_target: bool,
}

impl<'s> Parts<'s> {
    fn of(select: &'s SelectStatement, outer: &Outer, need: Need) -> Option<Self> {
        let clauses = ExistsClauses::of_select(select);
        let any_target = need == Need::Existence && clauses.target_is_irrelevant();
        let mut parts = Self {
            keys: Vec::new(),
            own: Vec::new(),
            others: Vec::new(),
            aggregates: !any_target
                && (!select.group_by.is_empty()
                    || select.having.is_some()
                    || select.projection.iter().any(is_aggregate)
                    || select
                        .order
                        .iter()
                        .any(|order| contains_aggregate(&order.expr))),
            any_target,
        };
        let mut terms = Vec::new();
        conjuncts(select.filter.as_ref()?, &mut terms);
        for term in terms {
            if !outer.mentioned_in(term) {
                parts.own.push(term);
            } else if let Some(key) = compared(term, outer) {
                parts.keys.push(key);
            } else {
                parts.others.push(term);
            }
        }
        // A search that reads statistics is checked by running the subquery,
        // which has them. Any other one only needs the analyzer of its column.
        let supported = !parts.keys.is_empty()
            && !parts
                .others
                .iter()
                .any(|term| term.contains_subquery() || reads_statistics(term))
            && (parts.others.is_empty() || any_target || !parts.aggregates && !select.distinct)
            && (any_target || Self::other_clauses_are_own(select, outer));
        supported.then_some(parts)
    }

    fn other_clauses_are_own(select: &SelectStatement, outer: &Outer) -> bool {
        let mut rest = select.clone();
        rest.filter = None;
        let mut own = !rest.grouping_subtotal
            && rest.distinct_on.is_empty()
            && !rest.projection.iter().any(|item| match item {
                SelectItem::Wildcard | SelectItem::WindowFunction { .. } => true,
                SelectItem::Column { name, .. } => outer.columns.contains(name),
                _ => false,
            });
        clauses::try_visit(&mut rest, &mut |expression| {
            own &= !outer.mentioned_in(expression);
            Ok(())
        })
        .is_ok()
            && own
    }

    fn keyed(
        &self,
        context: &ExistsResolutionContext<'_>,
        select: &SelectStatement,
        outer: &Outer,
        need: Need,
    ) -> Option<Keyed> {
        let (limit, offset) = if self.any_target {
            (1, 0)
        } else {
            (
                constant(select.limit.as_ref(), usize::MAX)?,
                constant(select.offset.as_ref(), 0)?,
            )
        };
        let mut all = select.clone();
        all.filter = all_of(&self.own);
        (all.limit, all.offset) = (None, None);
        if self.any_target {
            all.projection.clear();
            all.group_by.clear();
            all.order.clear();
            all.distinct_on.clear();
            all.distinct = false;
        }
        let width = all.projection.len();
        for (position, (own, _)) in self.keys.iter().enumerate() {
            all.projection
                .push(column(own, format!("__cassie_key_{position}")));
            if self.aggregates || self.any_target && self.others.is_empty() {
                all.group_by.push((*own).clone());
            }
        }
        let mut read = Vec::new();
        let test = all_of(&self.others).map(|test| test_on_read_columns(&test, outer, &mut read));
        for (position, name) in read.iter().enumerate() {
            all.projection.push(SelectItem::Column {
                name: name.clone(),
                alias: Some(format!("{TEST_COLUMN}{position}")),
            });
        }
        let without_rows = if self.aggregates && select.group_by.is_empty() {
            let mut none = select.clone();
            none.filter = Some(Expr::BoolLiteral(false));
            Some(bounded(closed_plan(context, &parsed(none))?, need))
        } else {
            None
        };
        let keys_with_rows = if without_rows.is_some() && all.having.is_some() {
            Some(closed_plan(context, &parsed(keys_only(&all, width)))?)
        } else {
            None
        };
        let plan = closed_plan(context, &parsed(all))?;
        let search = test_settings(context, &plan, &self.others, &read).ok()?;
        Some(Keyed {
            plan,
            search,
            keys: self
                .keys
                .iter()
                .map(|(_, key)| outer.with_parameters(key))
                .collect(),
            test,
            test_columns: read.len(),
            width,
            limit,
            offset,
            without_rows,
            keys_with_rows,
        })
    }
}

/// The keys of `all`, whose columns follow the first `width`.
fn keys_only(all: &SelectStatement, width: usize) -> SelectStatement {
    let mut keys = all.clone();
    keys.projection.drain(..width);
    keys.having = None;
    keys.order.clear();
    keys.distinct_on.clear();
    keys.distinct = false;
    keys
}

/// `test` over the columns that are read for it, whose names go into `read`.
fn test_on_read_columns(test: &Expr, outer: &Outer, read: &mut Vec<String>) -> Expr {
    match test {
        Expr::Column(name) => outer.parameter(name).unwrap_or_else(|| {
            names::add(name, read);
            let position = read.iter().position(|known| known == name).unwrap_or(0);
            Expr::Column(format!("{TEST_COLUMN}{position}"))
        }),
        _ => test.map_children(|child| test_on_read_columns(child, outer, read)),
    }
}

fn column(expression: &Expr, alias: String) -> SelectItem {
    match expression {
        Expr::Column(name) => SelectItem::Column {
            name: name.clone(),
            alias: Some(alias),
        },
        _ => SelectItem::Expr {
            expr: expression.clone(),
            alias: Some(alias),
        },
    }
}

fn is_aggregate(item: &SelectItem) -> bool {
    match item {
        SelectItem::Function { function, .. } => {
            crate::sql::functions::is_aggregate_function(&function.name)
                || function.expressions().any(contains_aggregate)
        }
        SelectItem::Expr { expr, .. } => contains_aggregate(expr),
        _ => false,
    }
}

/// The two sides of an equality between the subquery and the outer row.
fn compared<'s>(term: &'s Expr, outer: &Outer) -> Option<(&'s Expr, &'s Expr)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = term
    else {
        return None;
    };
    let own =
        |side: &Expr| !outer.mentioned_in(side) && has_column(side) && !side.contains_subquery();
    let of_outer = |side: &Expr| {
        !side.contains_subquery()
            && !side.any_descendant_or_self(
                &mut |node| matches!(node, Expr::Column(name) if !outer.columns.contains(name)),
            )
    };
    if own(left) && of_outer(right) {
        Some((left, right))
    } else if own(right) && of_outer(left) {
        Some((right, left))
    } else {
        None
    }
}

fn has_column(expression: &Expr) -> bool {
    expression.any_descendant_or_self(&mut |node| matches!(node, Expr::Column(_)))
}

fn all_of(terms: &[&Expr]) -> Option<Expr> {
    terms
        .iter()
        .map(|term| (*term).clone())
        .reduce(|left, right| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        })
}

fn constant(bound: Option<&Expr>, absent: usize) -> Option<usize> {
    match bound {
        None | Some(Expr::Null) => Some(absent),
        Some(Expr::IntegerLiteral(value)) => usize::try_from(*value).ok(),
        Some(_) => None,
    }
}

/// How many outer rows to look up in an index before everything is read.
fn lookups_before_reading(
    context: &ExistsResolutionContext<'_>,
    select: &SelectStatement,
    parts: &Parts<'_>,
) -> u64 {
    let mut tables = Vec::new();
    collections(&select.source, &mut tables);
    let mut most = 0;
    for table in tables {
        let known = context.cassie.catalog.list_query_indexes(table);
        let leads = |field: &str| {
            known.iter().any(|index| {
                index
                    .normalized_fields()
                    .first()
                    .is_some_and(|first| ColumnIdentifierPath::stored_field_key(first) == field)
            })
        };
        let indexed = parts.keys.iter().any(|(own, _)| {
            matches!(own, Expr::Column(name)
                if leads(&ColumnIdentifierPath::stored_row_field_key(name)))
        });
        if indexed {
            most = most.max(
                context
                    .cassie
                    .approximate_row_count(context.session, table)
                    .map_or(LOOKUPS_IN_UNKNOWN, |rows| rows / ROWS_PER_LOOKUP),
            );
        }
    }
    most
}

fn collections<'s>(source: &'s QuerySource, tables: &mut Vec<&'s str>) {
    match source {
        QuerySource::Collection(name) => tables.push(name),
        QuerySource::Aliased { source, .. } => collections(source, tables),
        QuerySource::Join { left, right, .. } => {
            collections(left, tables);
            collections(right, tables);
        }
        _ => {}
    }
}

/// The value of an expression that reads only parameters.
pub(super) fn value(
    context: &ExistsResolutionContext<'_>,
    expression: &Expr,
    params: &[Value],
) -> Result<Value, QueryError> {
    filter::evaluate_expr_value(
        &Vec::<(ColumnName, Value)>::new(),
        expression,
        params,
        None,
        context.user_functions,
        context.session,
        None,
    )
}
