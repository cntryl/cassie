use super::{
    accounting, check_timeout, check_timeout_at, evaluate_scoped_join_on,
    keys::{left_key, right_key, EqualColumns},
    BatchRow, JoinKind, JoinResult, JoinRetentionContext, JoinRetentionPhase, JoinRows,
    JoinRowsSpec, PendingJoinDiagnostic, QueryError, SourceExecutionEnv,
};
use crate::executor::semantic::SemanticKey;
use cassie_executor::join::merge_plan::{next_step, MergeStep};

struct KeyedRow<'a> {
    key: Option<SemanticKey>,
    row: &'a BatchRow,
}

/// Joins rows whose values in all of the `equal` columns are equal and that pass
/// the whole `ON` condition.
pub(super) fn execute_merge_join_with_context(
    env: &SourceExecutionEnv<'_>,
    equal: &EqualColumns,
    spec: JoinRowsSpec<'_>,
    keyed_probe: impl FnOnce(),
    retention: &JoinRetentionContext<'_>,
) -> Result<JoinResult, QueryError> {
    let keys = equal.keys.as_slice();
    let _keyed_memory = env
        .controls
        .reserve_query_memory(accounting::keyed_rows_bytes::<KeyedRow>(
            spec.left_rows,
            spec.right_rows,
            keys,
        )?)?;
    let mut left_keyed = keyed_rows(env, spec.left_rows, |row| left_key(row, keys), retention)?;
    let mut right_keyed = keyed_rows(env, spec.right_rows, |row| right_key(row, keys), retention)?;
    keyed_probe();
    check_timeout(env.controls)?;
    // Preserve stable equal-key order; admission includes the native sort scratch.
    left_keyed.sort_by(|left, right| left.key.cmp(&right.key));
    right_keyed.sort_by(|left, right| left.key.cmp(&right.key));
    check_timeout(env.controls)?;
    let mut state = MergeJoinState {
        joined: JoinRows::for_join(env)?,
        matched_rows: 0,
        left_index: 0,
        right_index: 0,
        output_budget: spec.row_budget.unwrap_or(usize::MAX),
        keys_decide: equal.decide_condition(),
    };
    state.join_keyed_rows(env, spec, &left_keyed, &right_keyed, retention)?;
    append_unmatched(
        &mut state.joined,
        spec,
        &UnmatchedRows::Left(&left_keyed[state.left_index..]),
        state.output_budget,
        retention,
    )?;
    append_unmatched(
        &mut state.joined,
        spec,
        &UnmatchedRows::Right(&right_keyed[state.right_index..]),
        state.output_budget,
        retention,
    )?;
    Ok(JoinResult::new(
        state.joined,
        PendingJoinDiagnostic::Scalar {
            operator: "merge",
            left_rows: spec.left_rows.len(),
            right_rows: spec.right_rows.len(),
            matched_rows: state.matched_rows,
        },
    ))
}

struct MergeJoinState {
    joined: JoinRows,
    matched_rows: usize,
    left_index: usize,
    right_index: usize,
    output_budget: usize,
    /// Whether rows with equal keys always pass the `ON` condition.
    keys_decide: bool,
}

impl MergeJoinState {
    fn join_keyed_rows(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        spec: JoinRowsSpec<'_>,
        left: &[KeyedRow<'_>],
        right: &[KeyedRow<'_>],
        retention: &JoinRetentionContext<'_>,
    ) -> Result<(), QueryError> {
        while self.joined.len() < self.output_budget
            && self.left_index < left.len()
            && self.right_index < right.len()
        {
            self.joined.check_step()?;
            match next_step(left, self.left_index, right, self.right_index, |row| {
                &row.key
            }) {
                MergeStep::LeftOnly { end } => {
                    append_unmatched(
                        &mut self.joined,
                        spec,
                        &UnmatchedRows::Left(&left[self.left_index..end]),
                        self.output_budget,
                        retention,
                    )?;
                    self.left_index = end;
                }
                MergeStep::RightOnly { end } => {
                    append_unmatched(
                        &mut self.joined,
                        spec,
                        &UnmatchedRows::Right(&right[self.right_index..end]),
                        self.output_budget,
                        retention,
                    )?;
                    self.right_index = end;
                }
                MergeStep::Matched {
                    left_end,
                    right_end,
                } => {
                    let left_group = &left[self.left_index..left_end];
                    let right_group = &right[self.right_index..right_end];
                    if left[self.left_index].key.is_some() {
                        self.matched_rows += merge_equal_key_groups(
                            env,
                            &mut self.joined,
                            &MergeGroupsSpec {
                                rows: spec,
                                left: left_group,
                                right: right_group,
                                output_budget: self.output_budget,
                                keys_decide: self.keys_decide,
                            },
                            retention,
                        )?;
                    } else {
                        append_unmatched(
                            &mut self.joined,
                            spec,
                            &UnmatchedRows::Left(left_group),
                            self.output_budget,
                            retention,
                        )?;
                        append_unmatched(
                            &mut self.joined,
                            spec,
                            &UnmatchedRows::Right(right_group),
                            self.output_budget,
                            retention,
                        )?;
                    }
                    self.left_index = left_end;
                    self.right_index = right_end;
                }
            }
        }
        Ok(())
    }
}

fn keyed_rows<'a>(
    env: &SourceExecutionEnv<'_>,
    rows: &'a [BatchRow],
    key: impl Fn(&BatchRow) -> Result<Option<SemanticKey>, QueryError>,
    retention: &JoinRetentionContext<'_>,
) -> Result<Vec<KeyedRow<'a>>, QueryError> {
    let mut keyed = Vec::new();
    keyed
        .try_reserve_exact(rows.len())
        .map_err(|error| allocation_error(&error))?;
    for (lane, row) in rows.iter().enumerate() {
        check_timeout_at(env.controls, lane)?;
        retention.before(JoinRetentionPhase::MergeKeyed)?;
        keyed.push(KeyedRow {
            key: key(row)?,
            row,
        });
    }
    Ok(keyed)
}

struct MergeGroupsSpec<'a> {
    rows: JoinRowsSpec<'a>,
    left: &'a [KeyedRow<'a>],
    right: &'a [KeyedRow<'a>],
    output_budget: usize,
    keys_decide: bool,
}

fn merge_equal_key_groups(
    env: &SourceExecutionEnv<'_>,
    joined: &mut JoinRows,
    spec: &MergeGroupsSpec<'_>,
    retention: &JoinRetentionContext<'_>,
) -> Result<usize, QueryError> {
    let bitmap_bytes = cassie_runtime::memory::retained::add(spec.left.len(), spec.right.len())?;
    let _bitmap_memory = env.controls.reserve_query_memory(bitmap_bytes)?;
    let mut left_matched = vec![false; spec.left.len()];
    let mut right_matched = vec![false; spec.right.len()];
    let mut matched_rows = 0;
    'left: for (left_index, left_row) in spec.left.iter().enumerate() {
        for (right_index, right_row) in spec.right.iter().enumerate() {
            let accepted = joined.try_push_combined(left_row.row, right_row.row, |rows| {
                retention.before(JoinRetentionPhase::MergeOutput)?;
                let mut combined = rows.combine(&[left_row.row, right_row.row]);
                let passes = spec.keys_decide
                    || evaluate_scoped_join_on(
                        env,
                        spec.rows.predicate_context,
                        &mut combined,
                        spec.rows.on,
                    )?;
                Ok(passes.then_some(combined))
            })?;
            if accepted {
                left_matched[left_index] = true;
                right_matched[right_index] = true;
                matched_rows += 1;
                if joined.len() >= spec.output_budget {
                    break 'left;
                }
            }
        }
    }
    if matches!(spec.rows.kind, JoinKind::Left | JoinKind::Full) {
        for (index, row) in spec.left.iter().enumerate() {
            if !left_matched[index] && joined.len() < spec.output_budget {
                append_unmatched(
                    joined,
                    spec.rows,
                    &UnmatchedRows::Left(std::slice::from_ref(row)),
                    spec.output_budget,
                    retention,
                )?;
            }
        }
    }
    if matches!(spec.rows.kind, JoinKind::Right | JoinKind::Full) {
        for (index, row) in spec.right.iter().enumerate() {
            if !right_matched[index] && joined.len() < spec.output_budget {
                append_unmatched(
                    joined,
                    spec.rows,
                    &UnmatchedRows::Right(std::slice::from_ref(row)),
                    spec.output_budget,
                    retention,
                )?;
            }
        }
    }
    Ok(matched_rows)
}

enum UnmatchedRows<'a> {
    Left(&'a [KeyedRow<'a>]),
    Right(&'a [KeyedRow<'a>]),
}

fn append_unmatched(
    joined: &mut JoinRows,
    spec: JoinRowsSpec<'_>,
    rows: &UnmatchedRows<'_>,
    output_budget: usize,
    retention: &JoinRetentionContext<'_>,
) -> Result<(), QueryError> {
    let (rows, is_left) = match rows {
        UnmatchedRows::Left(rows) if matches!(spec.kind, JoinKind::Left | JoinKind::Full) => {
            (*rows, true)
        }
        UnmatchedRows::Right(rows) if matches!(spec.kind, JoinKind::Right | JoinKind::Full) => {
            (*rows, false)
        }
        _ => return Ok(()),
    };
    for row in rows {
        if joined.len() >= output_budget {
            break;
        }
        let (left, right) = if is_left {
            (row.row, spec.right_template)
        } else {
            (spec.left_template, row.row)
        };
        joined.try_push_combined(left, right, |rows| {
            retention.before(JoinRetentionPhase::MergeOutput)?;
            Ok(Some(rows.combine(&[left, right])))
        })?;
    }
    Ok(())
}

fn allocation_error(error: &std::collections::TryReserveError) -> QueryError {
    cassie_runtime::CassieError::ResourceLimit(format!(
        "unable to retain merge join state: {error}"
    ))
    .into()
}
