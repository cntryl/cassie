//! Query dependencies that bypass execution-result-cache admission.

use std::collections::HashSet;

use crate::catalog::ViewMeta;
use crate::planner::logical::LogicalPlan;
use crate::sql::functions::FunctionId;

use crate::sql::ast::{
    CommonTableExpression, CteQuery, Expr, FunctionCall, IdentifierPath, QuerySource,
    QueryStatement, SelectItem, SelectStatement,
};

/// Stops a walk over everything a plan evaluates, stored view bodies
/// included, by answering `true`.
pub(super) trait PlanProbe {
    fn function(&mut self, function: &FunctionCall) -> bool;

    fn expression(&mut self, _expression: &Expr) -> bool {
        false
    }

    /// A stored relation or view, before the walk enters a view's body.
    fn relation(&mut self, _name: &IdentifierPath) -> bool {
        false
    }

    /// A function that produces the rows of a source.
    fn table_function(&mut self, _function: &FunctionCall) -> bool {
        false
    }

    /// A sample without a seed, which draws different rows on every read.
    fn unseeded_sample(&mut self) -> bool {
        false
    }

    /// A stored view whose body does not parse as a query.
    fn unreadable_view(&mut self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
enum ResultCacheBypassDependency {
    VirtualCatalog,
    Volatile,
    ClockDependent,
    /// Session identity, authority or transaction state outside the cache key.
    Connection,
}

impl ResultCacheBypassDependency {
    fn matches_function(self, function: &FunctionCall) -> bool {
        match self {
            Self::VirtualCatalog => false,
            Self::Volatile => {
                crate::planner::cte_inlining::volatile_builtin_name(&function.name)
                    || crate::sql::functions::function(&function.name).is_some_and(|metadata| {
                        crate::planner::cte_inlining::volatile_builtin(&function.name, metadata.id)
                    })
            }
            Self::Connection => crate::sql::functions::function(&function.name)
                .is_some_and(|metadata| connection_function(metadata.id)),
            Self::ClockDependent => {
                crate::sql::functions::function(&function.name).is_some_and(|metadata| {
                    metadata.id == crate::sql::functions::FunctionId::Temporal
                        && clock_function(&function.name, function.args.len())
                })
            }
        }
    }

    fn matches_expression(self, expression: &Expr) -> bool {
        if !matches!(self, Self::ClockDependent) {
            return false;
        }
        let Expr::Cast {
            expr, data_type, ..
        } = expression
        else {
            return false;
        };
        is_temporal_type(data_type) && contains_clock_input(expr)
    }
}

impl PlanProbe for ResultCacheBypassDependency {
    fn function(&mut self, function: &FunctionCall) -> bool {
        self.matches_function(function)
    }

    fn expression(&mut self, expression: &Expr) -> bool {
        self.matches_expression(expression)
    }

    fn relation(&mut self, name: &IdentifierPath) -> bool {
        matches!(self, Self::VirtualCatalog)
            && crate::catalog::virtual_views::schema(name).is_some()
    }

    fn unseeded_sample(&mut self) -> bool {
        matches!(self, Self::Volatile)
    }
}

fn connection_function(id: FunctionId) -> bool {
    matches!(
        id,
        FunctionId::PgBackendPid
            | FunctionId::PgBlockingPids
            | FunctionId::CurrentSetting
            | FunctionId::PgShowAllSettings
            | FunctionId::HasDatabasePrivilege
            | FunctionId::HasSchemaPrivilege
            | FunctionId::HasTablePrivilege
            | FunctionId::HasAnyColumnPrivilege
            | FunctionId::AclDefault
            | FunctionId::PgDatabaseSize
            | FunctionId::PgRelationSize
            | FunctionId::PgTableSize
    )
}

fn clock_function(name: &str, argument_count: usize) -> bool {
    let name = name.rsplit('.').next().unwrap_or(name);
    match name.to_ascii_lowercase().as_str() {
        "now"
        | "transaction_timestamp"
        | "statement_timestamp"
        | "clock_timestamp"
        | "current_date"
        | "timeofday" => argument_count == 0,
        "current_timestamp" | "localtimestamp" | "current_time" | "localtime" => {
            argument_count <= 1
        }
        "age" => argument_count <= 1,
        _ => false,
    }
}

/// Whether another statement or session can get another answer from the same call.
pub(crate) fn depends_on_statement(call: &FunctionCall) -> bool {
    let name = call.name.to_ascii_lowercase();
    let local = name.strip_prefix("pg_catalog.").unwrap_or(&name);
    let id = crate::sql::functions::function(local).map(|metadata| metadata.id);
    clock_function(local, call.args.len())
        || crate::planner::cte_inlining::volatile_builtin_name(local)
        || id.is_some_and(|id| {
            connection_function(id) || crate::planner::cte_inlining::volatile_builtin(local, id)
        })
        || matches!(
            local,
            "current_user" | "session_user" | "current_role" | "user" | "current_catalog"
        )
        || local.starts_with("current_schema")
        || local == "current_database"
}

fn is_temporal_type(data_type: &crate::types::DataType) -> bool {
    use crate::types::{extended::ExtendedType, DataType};
    if let DataType::Array(element) = data_type {
        return is_temporal_type(element);
    }
    matches!(
        data_type,
        DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Extended(
                ExtendedType::Date
                    | ExtendedType::Time { .. }
                    | ExtendedType::TimeTz { .. }
                    | ExtendedType::Timestamp { .. }
                    | ExtendedType::TimestampTz { .. }
            )
    )
}

fn contains_clock_input(expression: &Expr) -> bool {
    if let Expr::StringLiteral(value) = expression {
        // An array such as `{now,infinity}` reads the clock for its elements.
        let mut elements = value.split(['{', '}', ',', '"']);
        if elements.any(crate::sql::functions::is_clock_input) {
            return true;
        }
    }
    expression.any_child(contains_clock_input)
}

/// The first dependency that makes a result unfit for another statement, as
/// its result-cache bypass reason.
pub(crate) fn plan_dependence_including_views(
    plan: &LogicalPlan,
    catalog: &crate::catalog::Catalog,
) -> Option<&'static str> {
    [
        (
            ResultCacheBypassDependency::VirtualCatalog,
            "virtual_catalog",
        ),
        (ResultCacheBypassDependency::Volatile, "volatile_builtin"),
        (
            ResultCacheBypassDependency::ClockDependent,
            "clock_dependent_builtin",
        ),
        (
            ResultCacheBypassDependency::Connection,
            "connection_dependent_function",
        ),
    ]
    .into_iter()
    .find(|(dependency, _)| probe_plan(plan, catalog, &mut { *dependency }))
    .map(|(_, reason)| reason)
}

/// Whether a `WITH` query calls a volatile function, in the views it reads too.
pub(crate) fn cte_evaluates_volatile(
    cte: &CommonTableExpression,
    catalog: &crate::catalog::Catalog,
) -> bool {
    cte_uses_with_views(
        cte,
        catalog,
        &mut HashSet::new(),
        &mut VolatileCalls { catalog },
    )
}

/// Whether `plan` evaluates something that can differ on every call.
pub(super) fn evaluates_volatile(plan: &LogicalPlan, catalog: &crate::catalog::Catalog) -> bool {
    probe_plan(plan, catalog, &mut VolatileCalls { catalog })
}

/// Whether `expr` evaluates something that can differ on every call, in the
/// views that its subqueries read too.
pub(super) fn expression_evaluates_volatile(
    expr: &Expr,
    catalog: &crate::catalog::Catalog,
) -> bool {
    expr_uses_with_views(
        expr,
        catalog,
        &mut HashSet::new(),
        &mut VolatileCalls { catalog },
    )
}

pub(super) fn item_evaluates_volatile(
    item: &SelectItem,
    catalog: &crate::catalog::Catalog,
) -> bool {
    item_uses_with_views(
        item,
        catalog,
        &mut HashSet::new(),
        &mut VolatileCalls { catalog },
    )
}

struct VolatileCalls<'a> {
    catalog: &'a crate::catalog::Catalog,
}

impl PlanProbe for VolatileCalls<'_> {
    fn function(&mut self, function: &FunctionCall) -> bool {
        ResultCacheBypassDependency::Volatile.matches_function(function)
            || matches!(
                self.catalog.function_volatility(&function.name),
                Some(crate::catalog::Volatility::Volatile)
            )
    }

    fn unseeded_sample(&mut self) -> bool {
        true
    }
}

/// Whether `probe` stops a walk over a bound mutation input and its views.
pub(super) fn probe_mutation_source(
    source: &crate::sql::ast::MutationSource,
    catalog: &crate::catalog::Catalog,
    probe: &mut dyn PlanProbe,
) -> bool {
    let mut visited = HashSet::new();
    if let Some(query) = &source.query {
        return select_uses_with_views(query, catalog, &mut visited, probe);
    }
    source_uses_with_views(&source.source, catalog, &mut visited, probe)
}

/// Whether `probe` stops a walk over `plan` and the views it reads.
pub(super) fn probe_plan(
    plan: &LogicalPlan,
    catalog: &crate::catalog::Catalog,
    probe: &mut dyn PlanProbe,
) -> bool {
    plan_uses_with_views(plan, catalog, &mut HashSet::new(), probe)
}

fn plan_uses_with_views(
    plan: &LogicalPlan,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    source_uses_with_views(&plan.source, catalog, visited_views, probe)
        || plan
            .projection
            .iter()
            .any(|item| item_uses_with_views(item, catalog, visited_views, probe))
        || plan
            .filter
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || plan
            .distinct_on
            .iter()
            .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || plan
            .group_by
            .iter()
            .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || plan
            .having
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || plan
            .order
            .iter()
            .any(|order| expr_uses_with_views(&order.expr, catalog, visited_views, probe))
        || plan
            .limit
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || plan
            .offset
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || plan
            .ctes
            .iter()
            .any(|cte| cte_uses_with_views(cte, catalog, visited_views, probe))
        || plan
            .set
            .as_ref()
            .is_some_and(|set| select_uses_with_views(&set.right, catalog, visited_views, probe))
}

fn cte_uses_with_views(
    cte: &CommonTableExpression,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    match &cte.query {
        CteQuery::Simple(statement) => {
            parsed_statement_uses_with_views(statement, catalog, visited_views, probe)
        }
        CteQuery::Recursive {
            base, recursive, ..
        } => {
            parsed_statement_uses_with_views(base, catalog, visited_views, probe)
                || parsed_statement_uses_with_views(recursive, catalog, visited_views, probe)
        }
    }
}

fn parsed_statement_uses_with_views(
    statement: &crate::sql::ast::ParsedStatement,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    match &statement.statement {
        QueryStatement::Select(select) => {
            select_uses_with_views(select, catalog, visited_views, probe)
        }
        _ => false,
    }
}

fn select_uses_with_views(
    select: &SelectStatement,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    source_uses_with_views(&select.source, catalog, visited_views, probe)
        || select
            .projection
            .iter()
            .any(|item| item_uses_with_views(item, catalog, visited_views, probe))
        || select
            .filter
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || select
            .distinct_on
            .iter()
            .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || select
            .group_by
            .iter()
            .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || select
            .having
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || select
            .order
            .iter()
            .any(|order| expr_uses_with_views(&order.expr, catalog, visited_views, probe))
        || select
            .limit
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || select
            .offset
            .as_ref()
            .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        || select
            .ctes
            .iter()
            .any(|cte| cte_uses_with_views(cte, catalog, visited_views, probe))
        || select
            .set
            .as_ref()
            .is_some_and(|set| select_uses_with_views(&set.right, catalog, visited_views, probe))
}

fn item_uses_with_views(
    item: &SelectItem,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    match item {
        SelectItem::Function { function, .. } => {
            probe.function(function)
                || function
                    .expressions()
                    .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        }
        SelectItem::Expr { expr, .. } => expr_uses_with_views(expr, catalog, visited_views, probe),
        SelectItem::WindowFunction { function, .. } => function
            .args
            .iter()
            .chain(function.filter.as_deref())
            .chain(&function.partition_by)
            .chain(function.order_by.iter().map(|order| &order.expr))
            .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe)),
        SelectItem::Column { .. } | SelectItem::Wildcard => false,
    }
}

fn source_uses_with_views(
    source: &QuerySource,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    match source {
        QuerySource::Values { rows } => rows
            .iter()
            .flatten()
            .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe)),
        QuerySource::TableSample {
            source,
            rate,
            repeatable,
            ..
        } => {
            (repeatable.is_none() && probe.unseeded_sample())
                || source_uses_with_views(source, catalog, visited_views, probe)
                || expr_uses_with_views(rate, catalog, visited_views, probe)
                || repeatable
                    .as_ref()
                    .is_some_and(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        }
        QuerySource::Aliased { source, .. } => {
            source_uses_with_views(source, catalog, visited_views, probe)
        }
        QuerySource::Subquery { select, .. } => {
            select_uses_with_views(select, catalog, visited_views, probe)
        }
        QuerySource::Join {
            left, right, on, ..
        } => {
            source_uses_with_views(left, catalog, visited_views, probe)
                || source_uses_with_views(right, catalog, visited_views, probe)
                || expr_uses_with_views(on, catalog, visited_views, probe)
        }
        QuerySource::TableFunction { function, .. } => {
            probe.table_function(function)
                || function
                    .expressions()
                    .any(|expr| expr_uses_with_views(expr, catalog, visited_views, probe))
        }
        QuerySource::Collection(name) => {
            if probe.relation(name) {
                return true;
            }
            views_named(name, catalog)
                .iter()
                .any(|view| view_uses_with_views(view, catalog, visited_views, probe))
        }
        QuerySource::Cte(_) | QuerySource::SingleRow => false,
    }
}

/// The views `name` can mean. A stored view body may keep a short name, whose
/// schema depends on how that view is bound, so it stands for every match.
fn views_named(name: &IdentifierPath, catalog: &crate::catalog::Catalog) -> Vec<ViewMeta> {
    if crate::catalog::relation_database_name(name).is_some() {
        return catalog.get_view(name).into_iter().collect();
    }
    catalog
        .matching_relation_names(name)
        .iter()
        .filter_map(|name| catalog.get_view(name))
        .collect()
}

fn view_uses_with_views(
    view: &ViewMeta,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    let key = view.name.to_ascii_lowercase();
    if !visited_views.insert(key.clone()) {
        return false;
    }
    // Stored view bodies resolve type names from the view's own
    // database and schema, including enum/domain/composite types.
    let context = cassie_binder::BindingContext::unscoped(
        crate::catalog::relation_database_name(&view.name)
            .unwrap_or_else(|| cassie_binder::BindingContext::default().database),
        vec![
            crate::catalog::relation_schema_name(&view.name),
            "public".to_string(),
        ],
    );
    let body = crate::sql::parse_statement_in_catalog(catalog, &context, &view.query)
        .ok()
        .and_then(|parsed| match parsed.statement {
            QueryStatement::Select(select) => Some(select),
            _ => None,
        });
    let found = match body {
        Some(select) => select_uses_with_views(&select, catalog, visited_views, probe),
        None => probe.unreadable_view(),
    };
    visited_views.remove(&key);
    found
}

fn expr_uses_with_views(
    expr: &Expr,
    catalog: &crate::catalog::Catalog,
    visited_views: &mut HashSet<String>,
    probe: &mut dyn PlanProbe,
) -> bool {
    if probe.expression(expr) {
        return true;
    }
    if let Expr::Function(function) = expr {
        if probe.function(function) {
            return true;
        }
    }
    if let Some(statement) = expr.subquery_statement() {
        if parsed_statement_uses_with_views(statement, catalog, visited_views, probe) {
            return true;
        }
    }
    expr.any_child(|child| expr_uses_with_views(child, catalog, visited_views, probe))
}

#[cfg(test)]
mod tests {
    use super::super::plan_inspection::plan_uses_function_including_views;
    use crate::catalog::{Catalog, FunctionArgMeta, FunctionMeta, ViewMeta, Volatility};
    use crate::types::{DataType, Schema};

    #[test]
    fn should_find_non_immutable_udf_in_a_stored_view_body() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_function(FunctionMeta {
            definition_semantics_version: 0,
            name: "volatile_cache_random_value".to_owned(),
            args: Vec::<FunctionArgMeta>::new(),
            return_type: DataType::Float,
            volatility: Volatility::Volatile,
            body: "random()".to_owned(),
            object_id: 0,
        });
        catalog.register_view(ViewMeta::new(
            "volatile_cache_udf_view",
            "SELECT volatile_cache_random_value() AS value",
            Schema::from_iter([(String::from("value"), DataType::Float)]),
        ));
        let parsed = crate::sql::parse_statement("SELECT value FROM volatile_cache_udf_view")
            .expect("outer view query");
        let bound = crate::sql::bind(parsed, &catalog).expect("bound view query");
        let plan = crate::planner::logical::plan(&bound).expect("logical view plan");

        // Act
        let contains_volatile_udf =
            plan_uses_function_including_views(&plan, "volatile_cache_random_value", &catalog);

        // Assert
        assert_eq!(
            catalog
                .get_function("volatile_cache_random_value")
                .expect("function metadata")
                .volatility,
            Volatility::Volatile
        );
        assert!(contains_volatile_udf);
    }
}
