//! Which statements may read the activity of the server while every query
//! worker is busy (#2073).

use crate::sql::ast::{Expr, FunctionCall, QuerySource, QueryStatement, SelectItem};

/// Whether `statement` only reads `pg_stat_activity`, or asks which sessions
/// block one, with plain columns, comparisons and an order. It then does a
/// bounded amount of work and needs no storage.
pub(crate) fn reads_only_activity(statement: &QueryStatement) -> bool {
    let QueryStatement::Select(select) = statement else {
        return false;
    };
    let source = match &select.source {
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } if column_aliases.is_empty() => source.as_ref(),
        source => source,
    };
    let QuerySource::Collection(name) = source else {
        return false;
    };
    let name = name.to_string();
    let bounded = |expr: &Option<Expr>| expr.as_ref().is_none_or(is_bounded);
    matches!(
        name.strip_prefix("pg_catalog.").unwrap_or(&name),
        "pg_stat_activity"
    ) && select.ctes.is_empty()
        && !select.distinct
        && select.distinct_on.is_empty()
        && select.group_by.is_empty()
        && select.having.is_none()
        && select.set.is_none()
        && select.projection.iter().all(|item| match item {
            SelectItem::Wildcard | SelectItem::Column { .. } => true,
            SelectItem::Function { function, .. } => is_bounded_call(function),
            SelectItem::Expr { expr, .. } => is_bounded(expr),
            SelectItem::WindowFunction { .. } => false,
        })
        && bounded(&select.filter)
        && bounded(&select.limit)
        && bounded(&select.offset)
        && select.order.iter().all(|order| is_bounded(&order.expr))
}

fn is_bounded(expr: &Expr) -> bool {
    match expr {
        Expr::Column(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => true,
        Expr::Binary { left, right, .. } => is_bounded(left) && is_bounded(right),
        Expr::IsNull { expr, .. } | Expr::Not { expr } | Expr::TruthTest { expr, .. } => {
            is_bounded(expr)
        }
        Expr::InList { expr, values, .. } => is_bounded(expr) && values.iter().all(is_bounded),
        Expr::Function(function) => is_bounded_call(function),
        _ => false,
    }
}

fn is_bounded_call(function: &FunctionCall) -> bool {
    let name = function.name.to_ascii_lowercase();
    matches!(
        name.strip_prefix("pg_catalog.").unwrap_or(&name),
        "pg_blocking_pids" | "pg_backend_pid"
    ) && function.filter.is_none()
        && function.args.iter().all(is_bounded)
}

#[cfg(test)]
mod tests {
    use super::reads_only_activity;

    /// Refs #2073.
    #[test]
    fn should_admit_only_plain_reads_of_the_activity() {
        // Arrange
        let admits = |sql: &str| {
            let parsed = crate::sql::parser::parse_statement(sql).expect(sql);
            reads_only_activity(&parsed.statement)
        };

        // Act
        let plain = [
            "SELECT * FROM pg_stat_activity",
            "SELECT a.pid, pg_blocking_pids(a.pid) FROM pg_catalog.pg_stat_activity a \
             WHERE state = 'active' AND query IS NOT NULL ORDER BY pid LIMIT 5",
        ]
        .map(admits);
        let other = [
            "SELECT * FROM t",
            "SELECT count(*) FROM pg_stat_activity",
            "SELECT pg_sleep(1) FROM pg_stat_activity",
            "SELECT * FROM pg_stat_activity, t",
            "SELECT * FROM pg_stat_activity WHERE pid = (SELECT max(id) FROM t)",
            "DELETE FROM t",
        ]
        .map(admits);

        // Assert
        assert_eq!(plain, [true; 2]);
        assert_eq!(other, [false; 6]);
    }
}
