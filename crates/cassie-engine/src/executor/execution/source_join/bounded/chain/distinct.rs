//! A linear join whose final DISTINCT can observe only the terminal row.
//!
//! Each step has already applied its own predicates before descending. Equal
//! input keys then visit identical suffixes in this statement snapshot. The
//! first visit still checks every hit, including nonunique terminal payloads.

use crate::app::CassieError;
use crate::runtime::{accounted::Accounted, owned_memory::try_reserve_vec, QueryMemoryReservation};
use crate::sql::ast::SelectItem;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::semantic_index::KeyedSet;

use super::{
    combine_output, integer_predicate, reserve_probe_key, scan, BatchRow, ChainOutput,
    ColumnIdentifierPath, Expr, JoinRows, LogicalPlan, Probe, QueryError, ReadCounts,
    SourceExecutionEnv, Value,
};

/// The caller also verifies that all output fields belong to the final relation.
pub(super) fn eligible(plan: &LogicalPlan, probes: &[Probe<'_>]) -> bool {
    plan.distinct
        && plan.distinct_on.is_empty()
        && plan.group_by.is_empty()
        && !plan.grouping_subtotal
        && plan.having.is_none()
        && plan
            .projection
            .iter()
            .all(|item| matches!(item, SelectItem::Column { .. }))
        && plan
            .order
            .iter()
            .all(|order| matches!(order.expr, Expr::Column(_)))
        && probes
            .iter()
            .enumerate()
            .all(|(at, probe)| probe.source == at)
}

pub(super) struct Step {
    expanded: KeyedSet<i64>,
    required: Option<i64>,
    suffix: Option<i64>,
}

pub(super) fn steps(
    env: &SourceExecutionEnv<'_>,
    probes: &[Probe<'_>],
    admission: &QueryMemoryReservation,
) -> Result<Accounted<Vec<Step>>, CassieError> {
    #[cfg(test)]
    let _pressure =
        super::control_tests::at(env.controls, super::control_tests::Step::Directories)?;
    let (mut steps, memory) = try_reserve_vec(probes.len(), admission)?;
    for _ in probes {
        steps.push(Step {
            expanded: KeyedSet::new(Some(env.controls))?,
            required: None,
            suffix: None,
        });
    }
    // ON t.k = s.v AND t.k = literal implies s.v = literal. An exact
    // (join_key, v) index on s can seek both fields. The ordinary join
    // still checks t.k and the predicate on t's authoritative row.
    let (terminal, earlier) = probes.split_last().expect("chain has a probe");
    if let Some(literal) = terminal
        .relation
        .predicates
        .iter()
        .filter(|(_, reference)| *reference == terminal.right)
        .find_map(|(term, _)| integer_predicate(term)?.1)
    {
        let (last, prior) = steps.split_last_mut().expect("one step per probe");
        last.required = Some(literal);
        if let (Some(step), Some(previous)) = (prior.last_mut(), earlier.last()) {
            if let [_, field] = previous.index.fields.as_slice() {
                let _scratch =
                    env.controls
                        .reserve_query_memory(scan::identifier_scratch_bytes(
                            terminal.left.len(),
                            Some(&previous.relation.schema),
                        )?)?;
                if ColumnIdentifierPath::reference_matches_stored(terminal.left, field) {
                    step.suffix = Some(literal);
                }
            }
        }
    }
    Ok(Accounted::from_admitted(steps, memory))
}

/// The recursion needs only the previous row. Earlier rows cannot supply
/// another key or output field, so they never enter the combined row.
pub(super) fn visit(
    env: &SourceExecutionEnv<'_>,
    (probes, kept): (&[Probe<'_>], Option<&ChainOutput>),
    steps: &mut [Step],
    source: &BatchRow,
    output: &mut JoinRows,
    counts: &mut ReadCounts,
) -> Result<(), QueryError> {
    let (probe, remaining) = probes.split_first().expect("chain has a probe");
    let (step, tail) = steps.split_first_mut().expect("one step per probe");
    let _key_memory = reserve_probe_key(env, source, probe.left, NumericComparisonDomain::Exact)?;
    let Some(&Value::Int64(key)) = source.get(probe.left) else {
        return Ok(());
    };
    if step.required.is_some_and(|required| key != required) {
        return Ok(());
    }
    #[cfg(test)]
    let _pressure =
        super::control_tests::at(env.controls, super::control_tests::Step::Remember(key))?;
    env.controls.check_canceled()?;
    if !step.expanded.insert(key)? {
        return Ok(());
    }
    let entries = probe.visit(env, key, step.suffix, None, |right| {
        if remaining.is_empty() {
            output.try_push_joined(&[right], || combine_output(&[right], kept).map(Some))?;
        } else {
            visit(env, (remaining, kept), tail, right, output, counts)?;
        }
        Ok(())
    })?;
    counts.probes += entries;
    Ok(())
}
