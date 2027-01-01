//! Inner-join costing, dependency analysis, ordering, and source diagnostics.

use cassie_core::catalog::scope::local_name;
use cassie_core::catalog::storage_metadata::CollectionCardinalityStats;
use cassie_sql::ast::{BinaryOp, Expr, JoinKind, QuerySource};
use std::collections::{BTreeSet, HashMap};
use std::hash::BuildHasher;

#[path = "optimizer/cost.rs"]
mod cost;
#[path = "optimizer/inputs.rs"]
mod inputs;
#[cfg(test)]
#[path = "optimizer/test_support.rs"]
mod test_support;
#[cfg(test)]
#[path = "optimizer/tests.rs"]
mod tests;

/// Reorders eligible inner joins using collection and column statistics.
///
/// Only a tree of three or more unaliased collection sources, each named once,
/// connected by ordinary inner joins is considered. Other source shapes are
/// returned unchanged. The source's `ON` expressions remain intact and WHERE clauses
/// are outside this operation.
#[must_use]
pub fn optimize_inner_joins<A: Clone, S: BuildHasher>(
    mut source: QuerySource<A>,
    cardinality_stats: &HashMap<String, CollectionCardinalityStats, S>,
) -> QuerySource<A> {
    if let Some(terms) = InnerJoinTerms::from_source(&source) {
        if terms.relations.len() >= 3 {
            let inputs = inputs::resolve(&terms.relations, &terms.predicates, cardinality_stats);
            let order = enumerate_join_order(&inputs);
            source = terms.rebuild(&order, &inputs);
        }
        return source;
    }
    // The sides of a cross join keep their places, and each has its own order.
    if let QuerySource::Join {
        left,
        right,
        kind: JoinKind::Cross,
        ..
    } = &mut source
    {
        for side in [left, right] {
            let joined = std::mem::replace(&mut **side, QuerySource::SingleRow);
            **side = optimize_inner_joins(joined, cardinality_stats);
        }
    }
    source
}

/// Whether [`optimize_inner_joins`] may change the order of the relations of
/// `source`, also once its cross joins have been bound to their equalities.
/// The order of the columns of `*` must not depend on it.
#[must_use]
pub fn join_order_may_change<A>(source: &QuerySource<A>) -> bool {
    let mut relations = Vec::new();
    collect_reorderable_relations(source, &mut relations)
        && relations.len() >= 3
        && !repeats_a_relation(&relations)
}

fn collect_reorderable_relations<'a, A>(
    source: &'a QuerySource<A>,
    relations: &mut Vec<&'a QuerySource<A>>,
) -> bool {
    match source {
        QuerySource::Join {
            left,
            right,
            kind: JoinKind::Inner | JoinKind::Cross,
            using,
            ..
        } if using.is_empty() => {
            collect_reorderable_relations(left, relations)
                && collect_reorderable_relations(right, relations)
        }
        QuerySource::Collection(_) => {
            relations.push(source);
            true
        }
        _ => false,
    }
}

/// Two uses of one name cannot be told apart, so their order is kept.
fn repeats_a_relation<A>(relations: &[impl std::borrow::Borrow<QuerySource<A>>]) -> bool {
    let mut names = BTreeSet::new();
    relations.iter().any(|relation| {
        matches!(relation.borrow(), QuerySource::Collection(name) if !names.insert(name.to_string()))
    })
}

/// Bind qualified equality filters to the cross join that first owns both sides.
///
/// The engine supplies qualifier names because its binder owns the encoded
/// alias identity used by bound expressions.
pub fn bind_cross_join_equalities<A: Clone>(
    kind: &mut JoinKind,
    on: &mut Expr<A>,
    terms: &[&Expr<A>],
    left_names: &[String],
    right_names: &[String],
) {
    if *kind != JoinKind::Cross || !matches!(on, Expr::BoolLiteral(true)) {
        return;
    }
    let own = |names: &[String], qualifier: &str| names.iter().any(|name| name == qualifier);
    let opposite = |left: &str, right: &str| {
        own(left_names, left)
            && !own(right_names, left)
            && own(right_names, right)
            && !own(left_names, right)
    };
    let mut equalities = Vec::new();
    for term in terms {
        let Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } = term
        else {
            continue;
        };
        let (Expr::Column(left), Expr::Column(right)) = (&**left, &**right) else {
            continue;
        };
        let (Some((left, _)), Some((right, _))) = (left.rsplit_once('.'), right.rsplit_once('.'))
        else {
            continue;
        };
        if opposite(left, right) || opposite(right, left) {
            equalities.push((*term).clone());
        }
    }
    if !equalities.is_empty() {
        *kind = JoinKind::Inner;
        *on = combine_predicates(equalities);
    }
}

struct InnerJoinTerms<A = ()> {
    relations: Vec<QuerySource<A>>,
    predicates: Vec<Expr<A>>,
}

impl<A: Clone> InnerJoinTerms<A> {
    fn from_source(source: &QuerySource<A>) -> Option<Self> {
        let mut relations = Vec::new();
        let mut predicates = Vec::new();
        if !flatten_inner_joins(source, &mut relations, &mut predicates)
            || relations.iter().any(relation_name_from_source_is_none)
            || repeats_a_relation(&relations)
        {
            return None;
        }
        Some(Self {
            relations,
            predicates,
        })
    }

    fn rebuild(self, order: &[usize], inputs: &inputs::JoinInputs) -> QuerySource<A> {
        let mut unused = self.predicates.into_iter().enumerate().collect::<Vec<_>>();
        // A complete order visits each input once. Keep its original index
        // stable while moving its owned relation into the reordered tree.
        let mut relations = self.relations;
        let mut take_relation = |index: usize| {
            let relation = std::mem::replace(&mut relations[index], QuerySource::SingleRow);
            debug_assert!(matches!(relation, QuerySource::Collection(_)));
            relation
        };
        let mut source = take_relation(order[0]);

        for (position, index) in order.iter().copied().enumerate().skip(1) {
            let last = position + 1 == order.len();
            let mut selected = Vec::new();
            let mut remaining = Vec::new();
            for (predicate_index, predicate) in unused {
                let ready = inputs.predicates[predicate_index]
                    .ready(&order[..position], index, last)
                    // Keep an unknown whole ON intact until all inputs exist.
                    .unwrap_or(last);
                if ready {
                    selected.push(predicate);
                } else {
                    remaining.push((predicate_index, predicate));
                }
            }
            unused = remaining;
            source = QuerySource::Join {
                left: Box::new(source),
                right: Box::new(take_relation(index)),
                kind: JoinKind::Inner,
                on: combine_predicates(selected),
                using: Box::default(),
            };
        }
        source
    }
}

fn relation_name_from_source_is_none<A>(source: &QuerySource<A>) -> bool {
    !matches!(source, QuerySource::Collection(_))
}

fn flatten_inner_joins<A: Clone>(
    source: &QuerySource<A>,
    relations: &mut Vec<QuerySource<A>>,
    predicates: &mut Vec<Expr<A>>,
) -> bool {
    match source {
        QuerySource::Join {
            left,
            right,
            kind: JoinKind::Inner,
            on,
            using,
        } if using.is_empty() => {
            if !flatten_inner_joins(left, relations, predicates)
                || !flatten_inner_joins(right, relations, predicates)
            {
                return false;
            }
            predicates.push(on.clone());
            true
        }
        QuerySource::Join { .. } => false,
        relation => {
            relations.push(relation.clone());
            true
        }
    }
}

fn enumerate_join_order(inputs: &inputs::JoinInputs) -> Vec<usize> {
    let count = inputs.rows.len();
    if count <= 8 {
        if count >= 5
            && inputs
                .predicates
                .iter()
                .all(|predicate| predicate.equalities.is_empty())
        {
            return row_count_order(inputs);
        }
        // The orders that cost more than a good one are left early.
        let mut best = (count >= 5).then(|| {
            let first = greedy_order(inputs);
            (join_order_cost(&first, inputs), first)
        });
        enumerate_permutations(
            &mut Vec::with_capacity(count),
            &mut vec![false; count],
            inputs,
            Some(cost::CheckedPrefix::empty()),
            &mut best,
        );
        best.map_or_else(Vec::new, |(_, order)| order)
    } else {
        greedy_order(inputs)
    }
}

fn row_count_order(inputs: &inputs::JoinInputs) -> Vec<usize> {
    let mut order: Vec<_> = (0..inputs.rows.len()).collect();
    let by_label = |left: &usize, right: &usize| {
        inputs.labels[*left]
            .cmp(&inputs.labels[*right])
            .then_with(|| left.cmp(right))
    };
    // Every divisor is one, and resolved row counts are positive. Swapping
    // adjacent descending counts lowers the first affected prefix product.
    // Later products contain the same factors. Equal counts give equal costs.
    order.sort_unstable_by(|left, right| {
        inputs.rows[*left]
            .cmp(&inputs.rows[*right])
            .then_with(|| by_label(left, right))
    });
    if cost::legacy_cost(&order, &inputs.rows) == u128::MAX {
        // The minimum reaches MAX. Every complete order ties under the
        // saturating cost, so labels and original index determine the order.
        order.sort_unstable_by(by_label);
    }
    order
}

fn enumerate_permutations(
    current: &mut Vec<usize>,
    used: &mut [bool],
    inputs: &inputs::JoinInputs,
    score: Option<cost::CheckedPrefix>,
    best: &mut Option<(u128, Vec<usize>)>,
) {
    if current.len() == inputs.rows.len() {
        // A failed checked step requires the legacy score for the whole order.
        let cost = score.map_or_else(
            || cost::legacy_cost(current, &inputs.rows),
            |score| score.total,
        );
        if best.as_ref().is_none_or(|(best_cost, best_order)| {
            cost < *best_cost
                || (cost == *best_cost
                    && current
                        .iter()
                        .map(|index| &inputs.labels[*index])
                        .cmp(best_order.iter().map(|index| &inputs.labels[*index]))
                        .is_lt())
        }) {
            *best = Some((cost, current.clone()));
        }
        return;
    }
    for index in 0..inputs.rows.len() {
        if used[index] {
            continue;
        }
        used[index] = true;
        let next_score = score.and_then(|score| score.extend(current, index, inputs));
        let is_worse = next_score
            .zip(best.as_ref())
            .is_some_and(|(score, (best_cost, _))| score.total > *best_cost);
        if is_worse {
            used[index] = false;
            continue;
        }
        current.push(index);
        enumerate_permutations(current, used, inputs, next_score, best);
        current.pop();
        used[index] = false;
    }
}

fn join_order_cost(order: &[usize], inputs: &inputs::JoinInputs) -> u128 {
    cost::order_cost(order, inputs)
}

fn greedy_order(inputs: &inputs::JoinInputs) -> Vec<usize> {
    let mut order = Vec::with_capacity(inputs.rows.len());
    let mut used = vec![false; inputs.rows.len()];
    while order.len() < inputs.rows.len() {
        let mut best: Option<(u128, usize)> = None;
        for (index, is_used) in used.iter().enumerate() {
            if *is_used {
                continue;
            }
            order.push(index);
            let cost = join_order_cost(&order, inputs);
            order.pop();
            if best.is_none_or(|(best_cost, best_index)| {
                (cost, &inputs.labels[index]) < (best_cost, &inputs.labels[best_index])
            }) {
                best = Some((cost, index));
            }
        }
        let index = best.expect("one unused relation remains").1;
        used[index] = true;
        order.push(index);
    }
    order
}

fn combine_predicates<A>(mut predicates: Vec<Expr<A>>) -> Expr<A> {
    let Some(first) = predicates.pop() else {
        return Expr::BoolLiteral(true);
    };
    predicates
        .into_iter()
        .fold(first, |left, right| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        })
}

/// Return relation names in their current join-tree order.
#[must_use]
pub fn join_order<A>(source: &QuerySource<A>) -> Vec<String> {
    let mut order = Vec::new();
    collect_join_order(source, &mut order);
    order
}

fn collect_join_order<A>(source: &QuerySource<A>, order: &mut Vec<String>) {
    match source {
        QuerySource::Join { left, right, .. } => {
            collect_join_order(left, order);
            collect_join_order(right, order);
        }
        QuerySource::Collection(name) => order.push(local_name(name.as_str())),
        _ => order.push("derived".to_string()),
    }
}

/// Report which join-order search the current source shape makes available.
#[must_use]
pub fn join_enumeration<A>(source: &QuerySource<A>) -> &'static str {
    let count = join_order(source).len();
    if count >= 3 && all_inner_joins(source) {
        if count <= 8 {
            "exhaustive"
        } else {
            "greedy"
        }
    } else {
        "none"
    }
}

fn all_inner_joins<A>(source: &QuerySource<A>) -> bool {
    match source {
        QuerySource::Join {
            left,
            right,
            kind: JoinKind::Inner,
            ..
        } => all_inner_joins(left) && all_inner_joins(right),
        QuerySource::Join { .. } => false,
        _ => true,
    }
}

/// Describe outer and cross joins that prevent unrestricted reordering.
#[must_use]
pub fn join_legality_barriers<A>(source: &QuerySource<A>) -> Vec<String> {
    let mut barriers = BTreeSet::new();
    collect_join_legality_barriers(source, &mut barriers);
    barriers.into_iter().collect()
}

/// List column references present in join predicates.
#[must_use]
pub fn join_required_columns<A>(source: &QuerySource<A>) -> Vec<String> {
    let mut columns = BTreeSet::new();
    collect_join_required_columns(source, &mut columns);
    columns.into_iter().collect()
}

fn collect_join_required_columns<A>(source: &QuerySource<A>, columns: &mut BTreeSet<String>) {
    if let QuerySource::Join {
        left, right, on, ..
    } = source
    {
        collect_expression_columns(on, columns);
        collect_join_required_columns(left, columns);
        collect_join_required_columns(right, columns);
    }
}

fn collect_expression_columns<A>(expr: &Expr<A>, columns: &mut BTreeSet<String>) {
    if let Expr::Column(column) = expr {
        columns.insert(column.clone());
    }
    expr.for_each_child(|child| collect_expression_columns(child, columns));
}

/// Report whether this source needs values from an enclosing row.
#[must_use]
pub fn join_is_parameterized<A>(source: &QuerySource<A>) -> bool {
    match source {
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            join_is_parameterized(source)
        }
        QuerySource::Join { left, right, .. } => {
            join_is_parameterized(left) || join_is_parameterized(right)
        }
        QuerySource::Subquery { lateral, .. } | QuerySource::TableFunction { lateral, .. } => {
            *lateral
        }
        QuerySource::Collection(_)
        | QuerySource::Cte(_)
        | QuerySource::Values { .. }
        | QuerySource::SingleRow => false,
    }
}

fn collect_join_legality_barriers<A>(source: &QuerySource<A>, barriers: &mut BTreeSet<String>) {
    if let QuerySource::Join {
        left, right, kind, ..
    } = source
    {
        match kind {
            JoinKind::Inner => {}
            JoinKind::Left => {
                barriers.insert("left_outer".to_string());
            }
            JoinKind::Right => {
                barriers.insert("right_outer".to_string());
            }
            JoinKind::Full => {
                barriers.insert("full_outer".to_string());
            }
            JoinKind::Cross => {
                barriers.insert("cross".to_string());
            }
        }
        collect_join_legality_barriers(left, barriers);
        collect_join_legality_barriers(right, barriers);
    }
}
