//! Evaluate qualified equijoin filters while joining comma-separated relations.
use crate::planner::lateral_filter::{collect_qualifiers, conjuncts};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{BinaryOp, Expr, JoinKind, QuerySource, SelectItem};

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
            kind: JoinKind::Cross | JoinKind::Inner,
            ..
        }
    ) {
        return;
    }
    let Some(filter) = &plan.filter else { return };
    let mut terms = Vec::new();
    conjuncts(filter, &mut terms);
    // `*` lists the columns in the order of the relations.
    let has_wildcard = plan
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard));
    if !has_wildcard {
        connect(&mut plan.source, &terms);
    }
    bind(&mut plan.source, &terms);
}

/// Put each comma-separated relation after one that an equality connects it to,
/// where the written order would multiply relations that have no condition in
/// common. The relations keep their written order otherwise.
fn connect(source: &mut QuerySource, terms: &[&Expr]) {
    let mut relations = Vec::new();
    if !independent_relations(source, terms, &mut relations) || relations.len() < 3 {
        return;
    }
    let names = relations
        .iter()
        .map(|relation| {
            let mut names = Vec::new();
            collect_qualifiers(&[relation], &mut names);
            names
        })
        .collect::<Vec<_>>();
    let owner = |qualifier: &str| {
        let mut owners = names
            .iter()
            .enumerate()
            .filter(|(_, names)| names.iter().any(|name| name == qualifier))
            .map(|(index, _)| index);
        owners.next().filter(|_| owners.next().is_none())
    };
    let edges = terms
        .iter()
        .filter_map(|term| {
            let Expr::Binary {
                left,
                op: BinaryOp::Eq,
                right,
            } = term
            else {
                return None;
            };
            let (Expr::Column(left), Expr::Column(right)) = (&**left, &**right) else {
                return None;
            };
            let left = owner(left.rsplit_once('.')?.0)?;
            let right = owner(right.rsplit_once('.')?.0)?;
            (left != right).then_some((left, right))
        })
        .collect::<Vec<_>>();
    let connects = |placed: &[usize], next: usize| {
        edges.iter().any(|(left, right)| {
            (*left == next && placed.contains(right)) || (*right == next && placed.contains(left))
        })
    };
    let written = (0..relations.len()).collect::<Vec<_>>();
    let mut order = vec![0];
    while order.len() < relations.len() {
        let mut open = written.iter().filter(|index| !order.contains(index));
        let first = open.clone().next().copied();
        let next = open
            .find(|index| connects(&order, **index))
            .copied()
            .or(first);
        order.extend(next);
    }
    let products = |order: &[usize]| {
        (1..order.len())
            .filter(|position| !connects(&order[..*position], order[*position]))
            .count()
    };
    if products(&order) >= products(&written) {
        return;
    }
    let mut ordered = order.into_iter().map(|index| relations[index].clone());
    let Some(first) = ordered.next() else { return };
    let joined = ordered.fold(first, |left, right| QuerySource::Join {
        left: Box::new(left),
        right: Box::new(right),
        kind: JoinKind::Cross,
        on: Expr::BoolLiteral(true),
        using: Box::default(),
    });
    drop(relations);
    *source = joined;
}

/// The relations of a tree of cross joins, when none reads another. A join whose
/// conditions are all copies of the terms of `WHERE` counts as one.
fn independent_relations<'a>(
    source: &'a QuerySource,
    terms: &[&Expr],
    relations: &mut Vec<&'a QuerySource>,
) -> bool {
    match source {
        QuerySource::Join {
            left,
            right,
            kind,
            on,
            using,
        } => {
            using.is_empty()
                && match kind {
                    JoinKind::Cross => matches!(on, Expr::BoolLiteral(true)),
                    JoinKind::Inner => {
                        let mut copies = Vec::new();
                        conjuncts(on, &mut copies);
                        copies
                            .iter()
                            .all(|copy| terms.iter().any(|term| term.structurally_eq(copy)))
                    }
                    _ => false,
                }
                && independent_relations(left, terms, relations)
                && independent_relations(right, terms, relations)
        }
        QuerySource::Aliased { source: inner, .. } => {
            relations.push(source);
            is_independent(inner)
        }
        _ => {
            relations.push(source);
            is_independent(source)
        }
    }
}

fn is_independent(source: &QuerySource) -> bool {
    match source {
        QuerySource::Collection(_) | QuerySource::Cte(_) => true,
        QuerySource::TableFunction { function, .. } => function.args.iter().all(|argument| {
            !argument.any_descendant_or_self(&mut |argument| {
                matches!(
                    argument,
                    Expr::Column(_) | Expr::Subquery(_) | Expr::Exists(_)
                )
            })
        }),
        _ => false,
    }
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
