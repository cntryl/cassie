use super::expression_keys::Candidates;
use super::{
    accounting, check_timeout, evaluate_scoped_join_on, row_join_key_with_nulls,
    vectorized_join_selection, BatchRow, JoinKind, JoinResult, JoinRetentionContext,
    JoinRetentionPhase, JoinRows, JoinRowsSpec, PendingJoinDiagnostic, QueryError,
    SourceExecutionEnv, VectorizedJoinOutcome, VectorizedJoinSelection, VectorizedJoinSpec,
};
use crate::executor::semantic::SemanticKey;
use crate::types::semantic_index::KeyedMap;
use cassie_runtime::controls::QueryMemoryReservation;

pub(super) fn execute_nested_loop_join(
    env: &SourceExecutionEnv<'_>,
    spec: JoinRowsSpec<'_>,
    retention: &JoinRetentionContext<'_>,
    candidates: Option<&Candidates>,
) -> Result<JoinResult, QueryError> {
    let mut joined = JoinRows::for_join(env)?;
    let _matched_memory = env.controls.reserve_query_memory(spec.right_rows.len())?;
    let mut right_matched = vec![false; spec.right_rows.len()];
    let mut matched_rows = 0usize;
    let output_budget = spec.row_budget.unwrap_or(usize::MAX);

    'left: for (left_index, left_row) in spec.left_rows.iter().enumerate() {
        let mut matched = false;
        check_timeout(env.controls)?;
        let named = candidates.map(|candidates| candidates.of_left(left_index));
        for position in 0..named.map_or(spec.right_rows.len(), <[usize]>::len) {
            let right_index = named.map_or(position, |named| named[position]);
            let right_row = &spec.right_rows[right_index];
            check_timeout(env.controls)?;
            let accepted = joined.try_push_combined(left_row, right_row, |rows| {
                retention.before(JoinRetentionPhase::NestedOutput)?;
                check_timeout(env.controls)?;
                let mut combined = rows.combine(&[left_row, right_row]);
                let passes = matches!(spec.kind, JoinKind::Cross)
                    || evaluate_scoped_join_on(
                        env,
                        spec.predicate_context,
                        &mut combined,
                        spec.on,
                    )?;
                Ok(passes.then_some(combined))
            })?;
            if accepted {
                matched = true;
                matched_rows += 1;
                right_matched[right_index] = true;
                if joined.len() >= output_budget {
                    break 'left;
                }
            }
        }
        if !matched && matches!(spec.kind, JoinKind::Left | JoinKind::Full) {
            joined.try_push_combined(left_row, spec.right_template, |rows| {
                retention.before(JoinRetentionPhase::NestedOutput)?;
                check_timeout(env.controls)?;
                Ok(Some(rows.combine(&[left_row, spec.right_template])))
            })?;
            if joined.len() >= output_budget {
                break;
            }
        }
    }
    if joined.len() < output_budget && matches!(spec.kind, JoinKind::Right | JoinKind::Full) {
        for (right_index, right_row) in spec.right_rows.iter().enumerate() {
            check_timeout(env.controls)?;
            if !right_matched[right_index] {
                joined.try_push_combined(spec.left_template, right_row, |rows| {
                    retention.before(JoinRetentionPhase::NestedOutput)?;
                    check_timeout(env.controls)?;
                    Ok(Some(rows.combine(&[spec.left_template, right_row])))
                })?;
                if joined.len() >= output_budget {
                    break;
                }
            }
        }
    }
    Ok(JoinResult::new(
        joined,
        PendingJoinDiagnostic::Scalar {
            operator: if matches!(spec.kind, JoinKind::Cross) {
                "cross"
            } else if candidates.is_some() {
                "hash"
            } else {
                "nested_loop"
            },
            left_rows: spec.left_rows.len(),
            right_rows: spec.right_rows.len(),
            matched_rows,
        },
    ))
}

pub(super) fn execute_vectorized_join(
    env: &SourceExecutionEnv<'_>,
    spec: VectorizedJoinSpec<'_>,
    retention: &JoinRetentionContext<'_>,
) -> Result<VectorizedJoinOutcome, QueryError> {
    let batch_size =
        match vectorized_join_selection(env, spec.kind, spec.left_rows, spec.right_rows)? {
            VectorizedJoinSelection::Execute(batch_size) => batch_size,
            VectorizedJoinSelection::Fallback => {
                return Ok(VectorizedJoinOutcome::fallback());
            }
            VectorizedJoinSelection::SwitchToMerge(state) => {
                return Ok(VectorizedJoinOutcome::switch_to_merge(state));
            }
        };
    let output_budget = spec.row_budget.unwrap_or(usize::MAX);
    let mut joined = JoinRows::for_join(env)?;
    if output_budget == 0 {
        return Ok(empty_vectorized_join(joined, batch_size));
    }
    if let Some(joined) = super::typed::try_execute(env, spec, retention, batch_size)? {
        return Ok(VectorizedJoinOutcome::executed(joined));
    }
    let _build_memory = reserve_hash_build_memory(env, &spec)?;
    let build = build_hash_table(env, &spec, retention)?;

    let mut probe_rows = 0usize;
    let build_rows = build.values().map(Vec::len).sum::<usize>();
    let mut batches = 0usize;
    let mut matched_rows = 0usize;
    'probe: for left_batch in spec.left_rows.chunks(batch_size) {
        check_timeout(env.controls)?;
        batches += 1;
        for left in left_batch {
            check_timeout(env.controls)?;
            probe_rows += 1;
            let _probe_memory = env.controls.reserve_query_memory(
                accounting::join_key_bytes_with_nulls(
                    left,
                    &spec.keys.left,
                    spec.keys.domain,
                    spec.keys.nulls_equal,
                )?
                .checked_add(accounting::key_lookup_scratch_bytes(
                    std::slice::from_ref(left),
                    &spec.keys.left,
                )?)
                .ok_or_else(|| {
                    cassie_runtime::CassieError::ResourceLimit(
                        "join probe accounting overflow".to_owned(),
                    )
                })?,
            )?;
            let key = row_join_key_with_nulls(
                left,
                &spec.keys.left,
                spec.keys.domain,
                spec.keys.nulls_equal,
                spec.keys.temporal.as_ref(),
            )?;
            let right_group = key.as_ref().and_then(|key| build.get(key));
            if let Some(right_group) = right_group {
                for right in right_group {
                    check_timeout(env.controls)?;
                    joined.try_push_combined(left, right, |rows| {
                        retention.before(JoinRetentionPhase::HashOutput)?;
                        check_timeout(env.controls)?;
                        Ok(Some(rows.combine(&[left, right])))
                    })?;
                    matched_rows += 1;
                    if joined.len() >= output_budget {
                        break 'probe;
                    }
                }
            } else if matches!(spec.kind, JoinKind::Left) {
                joined.try_push_combined(left, spec.right_template, |rows| {
                    retention.before(JoinRetentionPhase::HashOutput)?;
                    check_timeout(env.controls)?;
                    Ok(Some(rows.combine(&[left, spec.right_template])))
                })?;
                if joined.len() >= output_budget {
                    break 'probe;
                }
            }
        }
    }
    Ok(VectorizedJoinOutcome::executed(JoinResult::new(
        joined,
        PendingJoinDiagnostic::Vectorized {
            probe_rows,
            build_rows,
            matched_rows,
            batch_size,
            batches,
        },
    )))
}

fn build_hash_table<'a>(
    env: &SourceExecutionEnv<'_>,
    spec: &VectorizedJoinSpec<'a>,
    retention: &JoinRetentionContext<'_>,
) -> Result<KeyedMap<SemanticKey, Vec<&'a BatchRow>>, QueryError> {
    let mut build = KeyedMap::<SemanticKey, Vec<&BatchRow>>::with_prepaid_capacity(
        env.controls,
        accounting::hash_build_capacity_with_nulls(
            spec.right_rows,
            &spec.keys.right,
            spec.keys.nulls_equal,
        ),
    )?;
    for right in spec.right_rows {
        check_timeout(env.controls)?;
        retention.before(JoinRetentionPhase::HashBuild)?;
        if let Some(key) = row_join_key_with_nulls(
            right,
            &spec.keys.right,
            spec.keys.domain,
            spec.keys.nulls_equal,
            spec.keys.temporal.as_ref(),
        )? {
            build.entry(key)?.or_default().push(right);
        }
    }
    Ok(build)
}

fn empty_vectorized_join(joined: JoinRows, batch_size: usize) -> VectorizedJoinOutcome {
    VectorizedJoinOutcome::executed(JoinResult::new(
        joined,
        PendingJoinDiagnostic::Vectorized {
            probe_rows: 0,
            build_rows: 0,
            matched_rows: 0,
            batch_size,
            batches: 0,
        },
    ))
}

fn reserve_hash_build_memory(
    env: &SourceExecutionEnv<'_>,
    spec: &VectorizedJoinSpec<'_>,
) -> Result<QueryMemoryReservation, QueryError> {
    Ok(env.controls.reserve_query_memory(
        accounting::hash_build_bytes_with_nulls::<&BatchRow>(
            spec.right_rows,
            &spec.keys.right,
            spec.keys.domain,
            spec.keys.nulls_equal,
        )? - KeyedMap::<SemanticKey, Vec<&BatchRow>>::build_storage_bytes(
            accounting::hash_build_capacity_with_nulls(
                spec.right_rows,
                &spec.keys.right,
                spec.keys.nulls_equal,
            ),
        )?,
    )?)
}
