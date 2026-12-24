//! Every row Cassie builds carries an internal document identity. Nearly
//! every read-path optimization (point lookups, keyset pagination, covering
//! indexes, projected/column-batch scan field selection) assumes any
//! reference to a column literally named `id` (or `_id`) means that reserved
//! identity, never a real stored field — see the many `is_row_id_column`
//! call sites in `crate::planner::physical` and
//! `crate::executor::execution::projected_read`.
//!
//! When a table declares its own `id` field, that assumption is simply
//! wrong, and was previously silently wrong: `WHERE id = 42`, `ORDER BY id`,
//! and `SELECT id` all resolved to the internal identity instead of the
//! user's value, because the optimizations can't tell the two cases apart
//! from a bare column name alone.
//!
//! Rather than threading schema awareness through every one of those call
//! sites, this rewrites the query at the logical-plan level, once, right
//! after it's built: for a plain single-table query whose target schema
//! does *not* declare its own `id` field, every bare `id` reference is
//! renamed to `_id` (the name that already means "the reserved identity"
//! everywhere else, e.g. `INSERT ... RETURNING *`). Every existing
//! optimization then keeps working unchanged, because it's matching `_id`
//! instead of `id`. When the schema *does* declare its own `id` field, no
//! rewrite happens, so `id` simply stops matching any of those
//! optimizations' `is_row_id_column` checks and is treated as an ordinary
//! column everywhere — which is exactly correct.
//!
//! Scope: every source shape that can put the internal identity in a row
//! is rewritten, because the row shape itself is global — `scan` stores the
//! identity only under `_id`, so any `id` reference left unrewritten
//! resolves to nothing at all. A bare `id` is rewritten whenever *nothing*
//! in scope declares its own `id`: a single collection, both sides of a
//! join, and the body of a subquery or CTE reference (recursively). A
//! subquery or CTE that projects an explicit `id` output column already
//! carries a real `id` entry, so references to it are left alone.

use super::LogicalPlan;
use crate::catalog::Catalog;
use crate::sql::ast::{
    CommonTableExpression, CteQuery, Expr, OrderExpr, QuerySource, QueryStatement, SelectItem,
    SelectStatement,
};

use crate::types::row_identity::{is_legacy_id_column as is_reserved_id, ROW_IDENTITY_COLUMN};

/// Whether `collection`'s schema declares its own `id` field, i.e. whether
/// a bare `id` reference against it means the user's field rather than
/// Cassie's reserved internal identity. Shared with callers that evaluate a
/// filter expression directly against constructed rows instead of going
/// through a `LogicalPlan` (see `rewrite_expr_for_schema`).
#[must_use]
pub fn collection_declares_id(catalog: &Catalog, collection: &str) -> bool {
    catalog
        .get_materialized_projection(collection)
        .and_then(|projection| projection.materialized)
        .is_some_and(|materialized| {
            crate::types::row_identity::declares_id(
                materialized
                    .output_schema
                    .fields
                    .iter()
                    .map(|field| field.name.as_str()),
            )
        })
        || catalog
            .get_schema(collection)
            .is_some_and(|schema| schema.declares_id())
}

/// Rewrites a single expression in place exactly as
/// `rewrite_reserved_id_references` would, for callers (DML `WHERE`
/// evaluation) that evaluate an expression directly against constructed
/// rows rather than going through a `LogicalPlan`. `schema_has_id` should
/// come from `collection_declares_id` for the expression's target table.
pub fn rewrite_expr_for_schema(expr: &mut Expr, schema_has_id: bool) {
    if schema_has_id {
        return;
    }
    rewrite_expr(expr);
}

pub fn rewrite_reserved_id_references(plan: &mut LogicalPlan, catalog: &Catalog) {
    if !source_resolves_id_to_identity(&plan.source, &[plan.ctes.as_slice()], catalog) {
        return;
    }

    for item in &mut plan.projection {
        rewrite_select_item(item);
    }
    if let Some(filter) = &mut plan.filter {
        rewrite_expr(filter);
    }
    for expr in &mut plan.group_by {
        rewrite_expr(expr);
    }
    if let Some(having) = &mut plan.having {
        rewrite_expr(having);
    }
    // `ORDER BY id` and `DISTINCT ON (id)` mean an output of that name first.
    let renamed = names_another_output_id(&plan.projection);
    let keeps = |expr: &Expr| renamed && matches!(expr, Expr::Column(name) if is_reserved_id(name));
    for order in &mut plan.order {
        if !keeps(&order.expr) {
            rewrite_order_expr(order);
        }
    }
    for expr in &mut plan.distinct_on {
        if !keeps(expr) {
            rewrite_expr(expr);
        }
    }
}

/// Whether the output called `id` is something else than the row identity, as in
/// `SELECT total AS id`.
fn names_another_output_id(projection: &[SelectItem]) -> bool {
    let output = projection.iter().find(|item| match item {
        SelectItem::Column { alias, .. }
        | SelectItem::Function { alias, .. }
        | SelectItem::Expr { alias, .. }
        | SelectItem::WindowFunction { alias, .. } => alias.as_deref().is_some_and(is_reserved_id),
        SelectItem::Wildcard => false,
    });
    output.is_some_and(
        |item| !matches!(item, SelectItem::Column { name, .. } if name == ROW_IDENTITY_COLUMN),
    )
}

/// Whether a bare `id` reference against `source` means Cassie's reserved
/// internal identity rather than a real column that something in scope
/// declares or projects. Only then is rewriting `id` to `_id` correct.
fn source_resolves_id_to_identity(
    source: &QuerySource,
    scopes: &[&[CommonTableExpression]],
    catalog: &Catalog,
) -> bool {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            source_resolves_id_to_identity(source, scopes, catalog)
        }
        QuerySource::Collection(collection) => !collection_declares_id(catalog, collection),
        // A join row carries each side's entries, so `id` means the identity
        // only when neither side declares one of its own.
        QuerySource::Join { left, right, .. } => {
            source_resolves_id_to_identity(left, scopes, catalog)
                && source_resolves_id_to_identity(right, scopes, catalog)
        }
        QuerySource::Subquery { select, .. } => {
            inner_resolves_id_to_identity(select, scopes, catalog)
        }
        QuerySource::Cte(name) => {
            for (scope_index, ctes) in scopes.iter().enumerate().rev() {
                let Some(index) = ctes.iter().rposition(|cte| cte.name == *name) else {
                    continue;
                };
                let cte = &ctes[index];
                if cte.aliases.iter().any(|alias| is_reserved_id(alias)) {
                    return false;
                }
                let Some(select) = cte_body(cte) else {
                    return false;
                };
                // A definition sees its enclosing scopes and earlier siblings,
                // not itself, later siblings, or its consumer's inner scope.
                let mut body_scopes = scopes[..=scope_index].to_vec();
                body_scopes[scope_index] = &ctes[..index];
                return inner_resolves_id_to_identity(select, &body_scopes, catalog);
            }
            false
        }
        // A table function's rows and the single synthetic row have no
        // document identity to resolve to, so `id` is left as written.
        QuerySource::TableFunction { .. } | QuerySource::Values { .. } | QuerySource::SingleRow => {
            false
        }
    }
}

/// A subquery or CTE body that projects an explicit `id` output column
/// hands its consumer a real `id` entry (a rewritten `_id AS id`, or a
/// user's own aliased value), so an outer reference must not be rewritten.
/// Otherwise the body just passes its source's rows through and the same
/// question applies one level down.
fn inner_resolves_id_to_identity(
    select: &SelectStatement,
    outer_scopes: &[&[CommonTableExpression]],
    catalog: &Catalog,
) -> bool {
    if projects_id_output(select) {
        return false;
    }
    if select.ctes.is_empty() {
        return source_resolves_id_to_identity(&select.source, outer_scopes, catalog);
    }
    let mut scopes = outer_scopes.to_vec();
    scopes.push(&select.ctes);
    source_resolves_id_to_identity(&select.source, &scopes, catalog)
}

fn cte_body(cte: &CommonTableExpression) -> Option<&SelectStatement> {
    let statement = match &cte.query {
        CteQuery::Simple(statement) => statement,
        // A recursive CTE's output shape is its base branch's shape.
        CteQuery::Recursive { base, .. } => base,
    };
    match &statement.statement {
        QueryStatement::Select(select) => Some(select),
        _ => None,
    }
}

fn projects_id_output(select: &SelectStatement) -> bool {
    select.projection.iter().any(|item| match item {
        SelectItem::Column { name, alias } => alias
            .as_deref()
            .map_or_else(|| is_reserved_id(name), is_reserved_id),
        SelectItem::Function { alias, .. }
        | SelectItem::Expr { alias, .. }
        | SelectItem::WindowFunction { alias, .. } => alias.as_deref().is_some_and(is_reserved_id),
        SelectItem::Wildcard => false,
    })
}

fn rewrite_select_item(item: &mut SelectItem) {
    match item {
        SelectItem::Column { name, alias } => {
            if is_reserved_id(name) {
                if alias.is_none() {
                    *alias = Some(name.clone());
                }
                *name = ROW_IDENTITY_COLUMN.to_string();
            }
        }
        SelectItem::Function { function, .. } => {
            for arg in function.expressions_mut() {
                rewrite_expr(arg);
            }
        }
        SelectItem::Expr { expr, .. } => rewrite_expr(expr),
        SelectItem::WindowFunction { function, .. } => {
            for arg in function
                .args
                .iter_mut()
                .chain(function.filter.as_deref_mut())
            {
                rewrite_expr(arg);
            }
        }
        SelectItem::Wildcard => {}
    }
}

fn rewrite_order_expr(order: &mut OrderExpr) {
    rewrite_expr(&mut order.expr);
}

fn rewrite_expr(expr: &mut Expr) {
    match expr {
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            if let Some(operand) = operand {
                rewrite_expr(operand);
            }
            for (when, then) in branches {
                rewrite_expr(when);
                rewrite_expr(then);
            }
            if let Some(else_expr) = else_expr {
                rewrite_expr(else_expr);
            }
        }
        Expr::Column(name) => {
            if is_reserved_id(name) {
                *name = ROW_IDENTITY_COLUMN.to_string();
            }
        }
        Expr::RowCompare(comparison) => comparison
            .left
            .iter_mut()
            .chain(&mut comparison.right)
            .for_each(rewrite_expr),
        Expr::Binary { left, right, .. } => {
            rewrite_expr(left);
            rewrite_expr(right);
        }
        Expr::ArraySubscript { array, subscripts } => {
            rewrite_expr(array);
            for subscript in subscripts {
                match subscript {
                    crate::sql::ast::ArraySubscript::Index(index) => rewrite_expr(index),
                    crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                        if let Some(lower) = lower {
                            rewrite_expr(lower);
                        }
                        if let Some(upper) = upper {
                            rewrite_expr(upper);
                        }
                    }
                }
            }
        }
        Expr::IsNull { expr, .. }
        | Expr::TruthTest { expr, .. }
        | Expr::Not { expr }
        | Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::UnaryNumeric { expr, .. }
        | Expr::IntegerNegate { expr, .. } => {
            rewrite_expr(expr);
        }
        Expr::InList { expr, values, .. } => {
            rewrite_expr(expr);
            for value in values {
                rewrite_expr(value);
            }
        }
        Expr::Between {
            expr, low, high, ..
        }
        | Expr::Like {
            expr,
            pattern: low,
            escape: high,
            ..
        } => {
            rewrite_expr(expr);
            rewrite_expr(low);
            rewrite_expr(high);
        }
        Expr::Function(function) => {
            for arg in function.expressions_mut() {
                rewrite_expr(arg);
            }
        }
        Expr::Subquery(subquery) => subquery.operands_mut().iter_mut().for_each(rewrite_expr),
        // A subquery has its own, potentially different, target schema; it
        // is out of scope (see module docs) and left unrewritten.
        Expr::Exists(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => {}
    }
}

#[cfg(test)]
mod tests {
    use super::rewrite_reserved_id_references;
    use crate::catalog::Catalog;
    use crate::planner::logical::LogicalPlan;
    use crate::sql::ast::{
        BinaryOp, Expr, NullsOrder, OrderExpr, QuerySource, SelectItem, SortDirection,
    };
    use crate::types::DataType;

    fn id_lookup_plan(collection: &str) -> LogicalPlan {
        LogicalPlan {
            command: None,
            source: QuerySource::Collection(
                crate::sql::IdentifierPath::parse(collection).expect("id lookup relation path"),
            ),
            collection: collection.to_string(),
            ctes: Vec::new(),
            distinct: false,
            distinct_on: Vec::new(),
            projection: vec![
                SelectItem::Column {
                    name: "id".to_string(),
                    alias: None,
                },
                SelectItem::Column {
                    name: "name".to_string(),
                    alias: None,
                },
            ],
            filter: Some(Expr::Binary {
                left: Box::new(Expr::Column("id".to_string())),
                op: BinaryOp::Eq,
                right: Box::new(Expr::IntegerLiteral(42)),
            }),
            group_by: Vec::new(),
            grouping_subtotal: false,
            having: None,
            order: vec![OrderExpr {
                expr: Expr::Column("id".to_string()),
                direction: SortDirection::Asc,
                nulls: None::<NullsOrder>,
            }],
            limit: None,
            offset: None,
            set: None,
        }
    }

    #[test]
    fn should_rewrite_bare_id_when_schema_has_no_id_field() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection("t", vec![("name".to_string(), DataType::Text)]);
        let mut plan = id_lookup_plan("t");

        // Act
        rewrite_reserved_id_references(&mut plan, &catalog);

        // Assert
        let SelectItem::Column { name, alias } = &plan.projection[0] else {
            panic!("expected column projection");
        };
        assert_eq!(name, "_id");
        assert_eq!(alias.as_deref(), Some("id"));
        assert!(matches!(
            &plan.filter,
            Some(Expr::Binary { left, .. }) if matches!(left.as_ref(), Expr::Column(name) if name == "_id")
        ));
        assert!(matches!(
            &plan.order[0].expr,
            Expr::Column(name) if name == "_id"
        ));
    }

    #[test]
    fn should_not_rewrite_id_when_schema_declares_its_own_id_field() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection(
            "t",
            vec![
                ("id".to_string(), DataType::Int),
                ("name".to_string(), DataType::Text),
            ],
        );
        let mut plan = id_lookup_plan("t");

        // Act
        rewrite_reserved_id_references(&mut plan, &catalog);

        // Assert
        let SelectItem::Column { name, alias } = &plan.projection[0] else {
            panic!("expected column projection");
        };
        assert_eq!(name, "id");
        assert_eq!(*alias, None);
        assert!(matches!(
            &plan.filter,
            Some(Expr::Binary { left, .. }) if matches!(left.as_ref(), Expr::Column(name) if name == "id")
        ));
        assert!(matches!(
            &plan.order[0].expr,
            Expr::Column(name) if name == "id"
        ));
    }

    #[test]
    fn should_not_rewrite_ordinary_expressions_beyond_id() {
        // Arrange
        let catalog = Catalog::new();
        catalog.register_collection("t", vec![("name".to_string(), DataType::Text)]);
        let mut plan = id_lookup_plan("t");

        // Act
        rewrite_reserved_id_references(&mut plan, &catalog);

        // Assert
        let SelectItem::Column { name, .. } = &plan.projection[1] else {
            panic!("expected column projection");
        };
        assert_eq!(name, "name");
    }
}
