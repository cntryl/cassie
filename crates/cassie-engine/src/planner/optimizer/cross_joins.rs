//! Evaluate equijoin filters while joining comma-separated relations.
use crate::planner::lateral_filter::{collect_qualifiers, conjuncts};
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{BinaryOp, Expr, JoinKind, QuerySource, SelectItem};
use crate::sql::ColumnIdentifierPath;
use std::collections::BTreeSet;

#[cfg(test)]
#[path = "cross_joins_tests.rs"]
mod tests;

/// Whether a stored relation has a column, which tells whose a bare name is.
pub(super) type HasColumn<'a> = &'a dyn Fn(&str, &str) -> bool;

/// Copy an equality into the cross join that first brings both of its
/// columns into scope. Keep the entire WHERE as a residual.
/// Outer joins are opaque operands: their nullable rows already exist
/// before any equality on the enclosing cross join is evaluated.
pub(super) fn bind_equalities(plan: &mut LogicalPlan, has_column: HasColumn<'_>) {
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
    let mut relations = Vec::new();
    collect_stored_relations(&plan.source, &mut relations);
    let shared = terms
        .iter()
        .flat_map(|term| shared_conjuncts(term, &relations, has_column))
        .collect::<Vec<_>>();
    terms.extend(shared);
    let qualified = column_equalities(&relations, &terms, has_column);
    if qualified.is_empty() {
        return;
    }
    let qualified = qualified.iter().collect::<Vec<_>>();
    // `*` lists the columns in the order of the relations.
    let has_wildcard = plan
        .projection
        .iter()
        .any(|item| matches!(item, SelectItem::Wildcard));
    if !has_wildcard {
        terms.extend(&qualified);
        connect(&mut plan.source, &qualified, &terms);
    }
    bind(&mut plan.source, &qualified);
}

/// The conditions that every branch of an `OR` repeats, which hold for each row
/// that passes it.
fn shared_conjuncts<'a>(
    term: &'a Expr,
    relations: &[(String, String)],
    has_column: HasColumn<'_>,
) -> Vec<&'a Expr> {
    let Expr::Binary {
        left,
        op: BinaryOp::Or,
        right,
    } = term
    else {
        return Vec::new();
    };
    let of_branch = |branch| {
        let mut terms = Vec::new();
        conjuncts(branch, &mut terms);
        let nested = terms
            .iter()
            .flat_map(|term| shared_conjuncts(term, relations, has_column));
        let nested = nested.collect::<Vec<_>>();
        terms.extend(nested);
        terms
    };
    let others = of_branch(right);
    let mut shared = of_branch(left);
    shared.retain(|term| {
        others.iter().any(|other| {
            match (
                canonical_equality(term, relations, has_column),
                canonical_equality(other, relations, has_column),
            ) {
                (Some(left), Some(right)) => left == right,
                _ => term.structurally_eq(other),
            }
        })
    });
    shared
}

/// Whether `source` has a cross join that an equality could bind.
pub(super) fn has_cross_join(source: &QuerySource) -> bool {
    match source {
        QuerySource::Join {
            left, right, kind, ..
        } => match kind {
            JoinKind::Cross => true,
            JoinKind::Inner => has_cross_join(left) || has_cross_join(right),
            _ => false,
        },
        _ => false,
    }
}

/// The equalities of two columns among `terms`, with the relation of each column.
fn column_equalities(
    relations: &[(String, String)],
    terms: &[&Expr],
    has_column: HasColumn<'_>,
) -> Vec<Expr> {
    terms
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
            Some(Expr::Binary {
                left: Box::new(Expr::Column(qualified_column(left, relations, has_column)?)),
                op: BinaryOp::Eq,
                right: Box::new(Expr::Column(qualified_column(
                    right, relations, has_column,
                )?)),
            })
        })
        .collect()
}

/// The canonical names of the two columns in an equality, independent of the
/// written qualifier form and operand order.
fn canonical_equality(
    term: &Expr,
    relations: &[(String, String)],
    has_column: HasColumn<'_>,
) -> Option<(String, String)> {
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
    let canonical = |name: &str| {
        let qualified = qualified_column(name, relations, has_column)?;
        ColumnIdentifierPath::parse(&qualified)
            .ok()
            .map(|path| path.namespace_key())
    };
    let left = canonical(left)?;
    let right = canonical(right)?;
    Some(if left <= right {
        (left, right)
    } else {
        (right, left)
    })
}

/// Qualify an unqualified column when the catalog identifies one owner.
fn qualified_column(
    name: &str,
    relations: &[(String, String)],
    has_column: HasColumn<'_>,
) -> Option<String> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    if path.is_qualified() {
        return Some(name.to_owned());
    }
    // The binder has refused a name that several relations have.
    let mut owners = relations
        .iter()
        .filter(|(stored, _)| has_column(stored, name));
    let (_, qualifier) = owners.next()?;
    owners
        .next()
        .is_none()
        .then(|| format!("{qualifier}.{name}"))
}

/// The names of the stored relations of `source` and what qualifies their columns.
fn collect_stored_relations(source: &QuerySource, relations: &mut Vec<(String, String)>) {
    match source {
        QuerySource::Join { left, right, .. } => {
            collect_stored_relations(left, relations);
            collect_stored_relations(right, relations);
        }
        QuerySource::Collection(name) => relations.push((name.to_string(), name.to_string())),
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } if column_aliases.is_empty() => {
            if let QuerySource::Collection(name) = &**source {
                relations.push((name.to_string(), cassie_binder::aliases::qualifier(alias)));
            }
        }
        _ => {}
    }
}

/// Join the comma-separated relations that equalities connect before they are
/// multiplied with the others. The relations keep their written order otherwise.
/// `terms` are all the terms of `WHERE`, which earlier steps copy into joins.
fn connect(source: &mut QuerySource, equalities: &[&Expr], terms: &[&Expr]) {
    let mut relations = Vec::new();
    if !independent_relations(source, terms, &mut relations) || relations.len() < 3 {
        return;
    }
    let groups = connected_groups(&relations, equalities);
    let wanted = groups
        .iter()
        .map(|group| {
            group
                .iter()
                .map(ToString::to_string)
                .reduce(|left, right| joined_shape(&left, &right))
                .unwrap_or_default()
        })
        .reduce(|left, right| joined_shape(&left, &right));
    if wanted.as_ref() == Some(&shape(source, &mut 0)) {
        return;
    }
    let cross = |left, right| QuerySource::Join {
        left: Box::new(left),
        right: Box::new(right),
        kind: JoinKind::Cross,
        on: Expr::BoolLiteral(true),
        using: Box::default(),
    };
    let joined = groups
        .into_iter()
        .filter_map(|group| {
            let members = group.into_iter().map(|index| relations[index].clone());
            members.reduce(cross)
        })
        .reduce(cross);
    drop(relations);
    if let Some(joined) = joined {
        *source = joined;
    }
}

/// The positions of the relations, grouped by the equalities that connect them.
fn connected_groups(relations: &[&QuerySource], terms: &[&Expr]) -> Vec<Vec<usize>> {
    let names = relations
        .iter()
        .map(|relation| {
            let mut names = Vec::new();
            collect_qualifiers(&[relation], &mut names);
            names
        })
        .collect::<Vec<_>>();
    let owner = |column: &str| {
        let qualifier = column.rsplit_once('.')?.0;
        let mut owners = names
            .iter()
            .enumerate()
            .filter(|(_, names)| names.iter().any(|name| name == qualifier))
            .map(|(index, _)| index);
        owners.next().filter(|_| owners.next().is_none())
    };
    let mut edges = vec![Vec::new(); relations.len()];
    for term in terms {
        let Expr::Binary { left, right, .. } = term else {
            continue;
        };
        let (Expr::Column(left), Expr::Column(right)) = (&**left, &**right) else {
            continue;
        };
        if let (Some(left), Some(right)) = (owner(left), owner(right)) {
            edges[left].push(right);
            edges[right].push(left);
        }
    }
    let mut is_placed = vec![false; relations.len()];
    let mut groups = Vec::new();
    for first in 0..relations.len() {
        if is_placed[first] {
            continue;
        }
        is_placed[first] = true;
        let mut group = vec![first];
        let mut reachable = edges[first].iter().copied().collect::<BTreeSet<_>>();
        while let Some(next) = reachable.pop_first() {
            if !is_placed[next] {
                is_placed[next] = true;
                group.push(next);
                reachable.extend(&edges[next]);
            }
        }
        groups.push(group);
    }
    groups
}

/// How the joins of `source` are nested, with its relations numbered in order.
fn shape(source: &QuerySource, next: &mut usize) -> String {
    if let QuerySource::Join { left, right, .. } = source {
        let left = shape(left, next);
        return joined_shape(&left, &shape(right, next));
    }
    let position = next.to_string();
    *next += 1;
    position
}

fn joined_shape(left: &str, right: &str) -> String {
    format!("({left} {right})")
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
