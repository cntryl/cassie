//! Loading the two sides of a join, the smaller one first.

use super::inputs::KeysForSide;
use super::{
    equal_columns, execute_query_source_in_scope, filter, prepare_join_rows, BatchRow, CteContext,
    ExplainPhase, JoinExecutionSpec, JoinKind, MatchingKeys, QueryError, QueryMemoryReservation,
    QuerySource, SourceExecutionEnv, SourceRowScope,
};
use crate::executor::execution::index_read::named_rows::RowSelection;

/// The rows of one side of a join and the memory they take.
type JoinSide = (Vec<BatchRow>, QueryMemoryReservation);

/// The rows of `side` that can find a match, when `keys` are the only ones of
/// the other sides.
pub(super) fn rows_of_side(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    side: &QuerySource,
    keys: Option<&MatchingKeys<'_>>,
) -> Result<RowSelection, QueryError> {
    match spec.scope.inputs {
        Some(inputs) => inputs.rows_of(env, side, keys, spec.traversal),
        None => Ok(RowSelection::every(spec.traversal)),
    }
}

fn load_join_side(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    cte_context: &mut CteContext,
    (side, row_budget, phase): (&QuerySource, Option<usize>, ExplainPhase),
    keys: Option<&MatchingKeys<'_>>,
) -> Result<JoinSide, QueryError> {
    let rows = rows_of_side(env, spec, side, keys)?;
    let scope = SourceRowScope { keys, ..spec.scope };
    let (mut batches, _text) = execute_query_source_in_scope(
        env,
        side,
        cte_context,
        true,
        scope,
        row_budget,
        rows.traversal(),
    )?;
    // A budget counts the rows before the check.
    let inputs = spec.scope.inputs.filter(|_| row_budget.is_none());
    if let Some(condition) = inputs.and_then(|inputs| inputs.checked_early(side)) {
        batches = filter::filter_batches(
            batches,
            condition,
            env.params,
            None,
            env.user_functions,
            env.session,
            env.controls,
        )?;
    }
    prepare_join_rows(env, batches, phase)
}

/// Loads both sides of a join. The first one tells which rows of the second
/// one can find a match.
pub(super) fn load_join_sides(
    env: &SourceExecutionEnv<'_>,
    spec: &JoinExecutionSpec<'_>,
    cte_context: &mut CteContext,
    (left_columns, right_columns): (&[String], &[String]),
) -> Result<(JoinSide, JoinSide), QueryError> {
    let budget = |has_budget: bool| has_budget.then_some(spec.row_budget).flatten();
    let is_cross = matches!(spec.kind, JoinKind::Cross);
    let left_budget = budget(is_cross || matches!(spec.kind, JoinKind::Left));
    let left = (spec.left, left_budget, ExplainPhase::JoinPrepareLeft);
    let right = (spec.right, budget(is_cross), ExplainPhase::JoinPrepareRight);
    let (kind, starts_with_right) = match spec.scope.inputs {
        Some(inputs) => {
            let sides = (spec.left, spec.right);
            let kind = inputs.kind_of_kept_rows(sides, spec.kind);
            (kind, inputs.starts_with_right(env, sides, kind)?)
        }
        None => (spec.kind, false),
    };
    let (first, second) = if starts_with_right {
        (right, left)
    } else {
        (left, right)
    };
    let first_side = load_join_side(env, spec, cte_context, first, spec.scope.keys)?;
    #[cfg(test)]
    crate::executor::execution::statement_visibility::after_left_source_read();
    let decides_matches = match kind {
        JoinKind::Inner => true,
        JoinKind::Left => !starts_with_right,
        JoinKind::Right => starts_with_right,
        JoinKind::Full | JoinKind::Cross => false,
    };
    let found = match spec.scope.inputs {
        Some(inputs) if decides_matches => inputs.keys_of(
            env,
            &first_side.0,
            &equal_columns(spec.on, left_columns, right_columns),
            (!starts_with_right, second.0),
        )?,
        _ => Vec::new(),
    };
    let second_side = with_keys(&found, spec.scope.keys, |keys| {
        load_join_side(env, spec, cte_context, second, keys)
    })?;
    Ok(if starts_with_right {
        (second_side, first_side)
    } else {
        (first_side, second_side)
    })
}

/// Calls `load` with all of `found` in front of `keys`.
fn with_keys<T>(
    found: &[KeysForSide],
    keys: Option<&MatchingKeys<'_>>,
    load: impl FnOnce(Option<&MatchingKeys<'_>>) -> T,
) -> T {
    match found.split_first() {
        Some((first, rest)) => with_keys(rest, Some(&first.and(keys)), load),
        None => load(keys),
    }
}
