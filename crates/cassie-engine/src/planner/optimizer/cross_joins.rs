//! Evaluate qualified equijoin filters while joining comma-separated relations.
use crate::planner::lateral_filter::{collect_qualifiers, conjuncts};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{Expr, JoinKind, QuerySource};

#[cfg(test)]
#[path = "cross_joins_tests.rs"]
mod tests;

/// Copy an equality into the cross join that first brings both of its
/// qualified columns into scope. Keep the entire WHERE as a residual.
/// Outer joins are opaque operands: their nullable rows already exist
/// before any equality on the enclosing cross join is evaluated.
pub(super) fn bind_equalities(plan: &mut LogicalPlan) {
    if !matches!(
        plan.source,
        QuerySource::Join {
            kind: JoinKind::Cross,
            ..
        }
    ) {
        return;
    }
    let Some(filter) = &plan.filter else { return };
    let mut terms = Vec::new();
    conjuncts(filter, &mut terms);
    bind(&mut plan.source, &terms);
}

fn bind(source: &mut QuerySource, terms: &[&Expr]) {
    let QuerySource::Join {
        kind,
        left,
        right,
        on,
        ..
    } = source
    else {
        return;
    };
    if *kind != JoinKind::Cross || !matches!(on, Expr::BoolLiteral(true)) {
        return;
    }
    bind(left, terms);
    bind(right, terms);
    let mut left_names = Vec::new();
    let mut right_names = Vec::new();
    collect_qualifiers(&[left], &mut left_names);
    collect_qualifiers(&[right], &mut right_names);
    cassie_planner::optimizer::bind_cross_join_equalities(
        kind,
        on,
        terms,
        &left_names,
        &right_names,
    );
}
