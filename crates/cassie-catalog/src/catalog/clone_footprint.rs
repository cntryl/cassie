//! Conservative clone-size accounting for parsed SQL trees, charged against the query's memory budget.
//!
//! The walker measures the syntax tree a statement retains. Engine parse analysis
//! uses it to bound copies made for binding and retained prepared statements.

use std::cell::Cell;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
use cassie_runtime::CassieError;

use crate::subquery_outcome::SubqueryOutcome;

type Expr = cassie_sql::ast::Expr<SubqueryOutcome>;
type CteQuery = cassie_sql::ast::CteQuery<SubqueryOutcome>;
type FunctionCall = cassie_sql::ast::FunctionCall<SubqueryOutcome>;
type ParsedStatement = cassie_sql::ast::ParsedStatement<SubqueryOutcome>;
type QuerySource = cassie_sql::ast::QuerySource<SubqueryOutcome>;
type QueryStatement = cassie_sql::ast::QueryStatement<SubqueryOutcome>;
type SelectItem = cassie_sql::ast::SelectItem<SubqueryOutcome>;
type SelectStatement = cassie_sql::ast::SelectStatement<SubqueryOutcome>;
type OrderExpr = cassie_sql::ast::OrderExpr<SubqueryOutcome>;
type CommonTableExpression = cassie_sql::ast::CommonTableExpression<SubqueryOutcome>;
type SubqueryExpr = cassie_sql::ast::SubqueryExpr<SubqueryOutcome>;
type SelectSet = cassie_sql::ast::SelectSet<SubqueryOutcome>;
type RowComparison = cassie_sql::ast::RowComparison<SubqueryOutcome>;

/// Engine-supplied probe that reports whether a cast in an expression is rejected at parse time.
pub type RejectProbe = fn(&Expr, Option<&QueryExecutionControls>) -> Result<bool, CassieError>;

pub struct Footprint<'a> {
    controls: Option<&'a QueryExecutionControls>,
    pub rejected_cast: Cell<bool>,
    reject_probe: Option<RejectProbe>,
}

impl<'a> Footprint<'a> {
    #[must_use]
    pub const fn new(controls: &'a QueryExecutionControls) -> Self {
        Self::optional(Some(controls), None)
    }

    #[must_use]
    pub const fn optional(
        controls: Option<&'a QueryExecutionControls>,
        reject_probe: Option<RejectProbe>,
    ) -> Self {
        Self {
            controls,
            rejected_cast: Cell::new(false),
            reject_probe,
        }
    }

    /// Checks interruption and the finite parse-analysis depth.
    ///
    /// # Errors
    /// Returns an interruption or parse-analysis nesting resource error.
    pub fn check(&self, depth: usize) -> Result<(), CassieError> {
        if let Some(controls) = self.controls {
            controls.check_interruption()?;
        }
        if depth > 128 {
            return Err(CassieError::ResourceLimit(
                "Parse analysis nesting exceeds 128 levels".into(),
            ));
        }
        Ok(())
    }

    /// Accounts for a parsed statement and its nested CTE or expression state.
    ///
    /// # Errors
    /// Returns interruption, unsupported-syntax, serialization, or memory errors.
    pub fn statement(&self, parsed: &ParsedStatement, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        let bytes = add(size_of::<ParsedStatement>(), parsed.raw_sql.len())?;
        let children = match &parsed.statement {
            QueryStatement::Select(select) => self.select(select, depth + 1)?,
            QueryStatement::Explain(explain) => self.statement(&explain.statement, depth + 1)?,
            QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_) => {
                // A data-modifying CTE body retains its encoded statement.
                serde_json::to_vec(&parsed.statement)
                    .map(|encoded| encoded.len())
                    .map_err(|error| CassieError::ResourceLimit(error.to_string()))?
            }
            _ => {
                return Err(CassieError::Unsupported(
                    "non-SELECT CTE Parse analysis is not yet supported".into(),
                ));
            }
        };
        add(bytes, children)
    }

    fn strings(values: &[String]) -> Result<usize, CassieError> {
        values
            .iter()
            .try_fold(mul(values.len(), size_of::<String>())?, |bytes, value| {
                add(bytes, value.len())
            })
    }

    fn expressions(&self, values: &[Expr], depth: usize) -> Result<usize, CassieError> {
        values.iter().try_fold(0, |bytes, expr| {
            add(bytes, self.expression(expr, depth + 1)?)
        })
    }

    fn function(&self, function: &FunctionCall, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        let mut bytes = add(size_of::<FunctionCall>(), function.name.len())?;
        bytes = add(bytes, self.expressions(&function.args, depth + 1)?)?;
        if let Some(filter) = &function.filter {
            bytes = add(bytes, self.expression(filter, depth + 1)?)?;
        }
        for order in &function.order_by {
            bytes = add(bytes, size_of::<OrderExpr>())?;
            bytes = add(bytes, self.expression(&order.expr, depth + 1)?)?;
        }
        Ok(bytes)
    }

    /// Accounts for one expression and its nested subexpressions.
    ///
    /// # Errors
    /// Returns interruption or clone-accounting errors.
    pub fn expression(&self, expr: &Expr, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        if let Some(probe) = self.reject_probe {
            if probe(expr, self.controls)? {
                self.rejected_cast.set(true);
            }
        }
        let mut bytes = size_of::<Expr>();
        match expr {
            Expr::Column(text) | Expr::StringLiteral(text) | Expr::NumericLiteral(text) => {
                bytes = add(bytes, text.len())?;
            }
            Expr::Cast {
                data_type,
                source_type,
                ..
            } => {
                bytes = add(bytes, data_type_clone_bytes(data_type)?)?;
                if let Some(source) = source_type {
                    bytes = add(bytes, data_type_clone_bytes(source)?)?;
                }
            }
            Expr::Collate { collation, .. } => {
                bytes = add(bytes, collation.len())?;
            }
            Expr::Case { branches, .. } => {
                bytes = add(bytes, mul(branches.len(), size_of::<(Expr, Expr)>())?)?;
            }
            Expr::RowCompare(_) => {
                bytes = add(bytes, size_of::<RowComparison>())?;
            }
            Expr::Function(function) => return add(bytes, self.function(function, depth + 1)?),
            Expr::Exists(statement) => return add(bytes, self.statement(statement, depth + 1)?),
            Expr::Subquery(subquery) => {
                bytes = add(bytes, size_of::<SubqueryExpr>())?;
                bytes = add(bytes, self.statement(&subquery.query, depth + 1)?)?;
            }
            _ => {}
        }
        expr.try_visit_children(|child| {
            bytes = add(bytes, self.expression(child, depth + 1)?)?;
            Ok::<_, CassieError>(())
        })?;
        Ok(bytes)
    }

    fn source(&self, source: &QuerySource, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        let mut bytes = size_of::<QuerySource>();
        match source {
            QuerySource::SingleRow => {}
            QuerySource::Collection(path) => {
                bytes = add(bytes, path.len())?;
                bytes = add(
                    bytes,
                    mul(
                        path.components().len(),
                        size_of::<cassie_sql::ast::IdentifierComponent>(),
                    )?,
                )?;
                for component in path.components() {
                    bytes = add(bytes, component.value().len())?;
                }
            }
            QuerySource::Cte(name) => bytes = add(bytes, name.len())?,
            QuerySource::Values { rows } => {
                bytes = add(bytes, mul(rows.len(), size_of::<Vec<Expr>>())?)?;
                for row in rows {
                    bytes = add(bytes, self.expressions(row, depth + 1)?)?;
                }
            }
            QuerySource::Aliased {
                source,
                alias,
                column_aliases,
            } => {
                bytes = add(bytes, self.source(source, depth + 1)?)?;
                bytes = add(bytes, alias.len())?;
                bytes = add(bytes, Self::strings(column_aliases)?)?;
            }
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                bytes = add(bytes, self.source(source, depth + 1)?)?;
                bytes = add(bytes, self.expression(rate, depth + 1)?)?;
                if let Some(seed) = repeatable {
                    bytes = add(bytes, self.expression(seed, depth + 1)?)?;
                }
            }
            QuerySource::TableFunction {
                name,
                function,
                form,
                ..
            } => {
                bytes = add(bytes, name.len())?;
                bytes = add(bytes, self.function(function, depth + 1)?)?;
                for expr in form.iter().flat_map(|form| form.graph_expressions()) {
                    bytes = add(bytes, self.expression(expr, depth + 1)?)?;
                }
            }
            QuerySource::Subquery { alias, select, .. } => {
                bytes = add(bytes, alias.len())?;
                bytes = add(bytes, self.select(select, depth + 1)?)?;
            }
            QuerySource::Join {
                left, right, on, ..
            } => {
                bytes = add(bytes, self.source(left, depth + 1)?)?;
                bytes = add(bytes, self.source(right, depth + 1)?)?;
                bytes = add(bytes, self.expression(on, depth + 1)?)?;
            }
        }
        Ok(bytes)
    }

    fn cte(&self, cte: &CommonTableExpression, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        let mut bytes = add(size_of::<CommonTableExpression>(), cte.name.len())?;
        bytes = add(bytes, Self::strings(&cte.aliases)?)?;
        match &cte.query {
            CteQuery::Simple(statement) => {
                bytes = add(bytes, self.statement(statement, depth + 1)?)?;
            }
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                bytes = add(bytes, self.statement(base, depth + 1)?)?;
                bytes = add(bytes, self.statement(recursive, depth + 1)?)?;
            }
        }
        Ok(bytes)
    }

    fn item(&self, item: &SelectItem, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        let mut bytes = size_of::<SelectItem>();
        let alias = match item {
            SelectItem::Wildcard => None,
            SelectItem::Column { name, alias } => {
                bytes = add(bytes, name.len())?;
                alias.as_ref()
            }
            SelectItem::Expr { expr, alias } => {
                bytes = add(bytes, self.expression(expr, depth + 1)?)?;
                alias.as_ref()
            }
            SelectItem::Function { function, alias } => {
                bytes = add(bytes, self.function(function, depth + 1)?)?;
                alias.as_ref()
            }
            SelectItem::WindowFunction { function, alias } => {
                bytes = add(bytes, function.name.len())?;
                bytes = add(bytes, self.expressions(&function.args, depth + 1)?)?;
                if let Some(filter) = &function.filter {
                    bytes = add(bytes, self.expression(filter, depth + 1)?)?;
                }
                bytes = add(bytes, self.expressions(&function.partition_by, depth + 1)?)?;
                for order in &function.order_by {
                    bytes = add(bytes, size_of::<OrderExpr>())?;
                    bytes = add(bytes, self.expression(&order.expr, depth + 1)?)?;
                }
                alias.as_ref()
            }
        };
        if let Some(alias) = alias {
            bytes = add(bytes, alias.len())?;
        }
        Ok(bytes)
    }

    /// Accounts for a SELECT statement and all of its child state.
    ///
    /// # Errors
    /// Returns interruption or clone-accounting errors.
    pub fn select(&self, select: &SelectStatement, depth: usize) -> Result<usize, CassieError> {
        self.check(depth)?;
        let mut bytes = add(
            size_of::<SelectStatement>(),
            self.source(&select.source, depth + 1)?,
        )?;
        for cte in &select.ctes {
            bytes = add(bytes, self.cte(cte, depth)?)?;
        }
        for item in &select.projection {
            bytes = add(bytes, self.item(item, depth)?)?;
        }
        bytes = add(bytes, self.expressions(&select.distinct_on, depth + 1)?)?;
        bytes = add(bytes, self.expressions(&select.group_by, depth + 1)?)?;
        for expr in [
            &select.filter,
            &select.having,
            &select.limit,
            &select.offset,
        ]
        .into_iter()
        .flatten()
        {
            bytes = add(bytes, self.expression(expr, depth + 1)?)?;
        }
        for order in &select.order {
            bytes = add(bytes, size_of::<OrderExpr>())?;
            bytes = add(bytes, self.expression(&order.expr, depth + 1)?)?;
        }
        if let Some(set) = &select.set {
            bytes = add(bytes, size_of::<SelectSet>())?;
            bytes = add(bytes, self.select(&set.right, depth + 1)?)?;
        }
        Ok(bytes)
    }
}

// Shared controlled AST clone accounting for the CTE planner's temporary copy.
/// Counts clone footprint for a query source.
///
/// # Errors
/// Returns interruption or clone-accounting errors.
pub fn source_clone_bytes(
    source: &QuerySource,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    Footprint::new(controls).source(source, 0)
}
/// Counts clone footprint for a common-table expression.
///
/// # Errors
/// Returns interruption or clone-accounting errors.
pub fn cte_clone_bytes(
    cte: &CommonTableExpression,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    Footprint::new(controls).cte(cte, 0)
}
/// Counts clone footprint for a select item.
///
/// # Errors
/// Returns interruption or clone-accounting errors.
pub fn item_clone_bytes(
    item: &SelectItem,
    depth: usize,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    Footprint::new(controls).item(item, depth)
}
/// Counts clone footprint for an expression.
///
/// # Errors
/// Returns interruption or clone-accounting errors.
pub fn expression_clone_bytes(
    expr: &Expr,
    depth: usize,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    Footprint::new(controls).expression(expr, depth)
}
/// Counts clone footprint for a SELECT statement.
///
/// # Errors
/// Returns interruption or clone-accounting errors.
pub fn select_clone_bytes(
    select: &SelectStatement,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    Footprint::new(controls).select(select, 0)
}
