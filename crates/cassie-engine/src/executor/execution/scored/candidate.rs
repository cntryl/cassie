use super::{BatchRow, BinaryHeap, QueryError, Value};
use crate::types::ColumnName;
use cassie_executor::retrieval::ranked_candidate::{compare_ranked_candidates, RankedCandidate};
use cassie_runtime::controls::QueryExecutionControls;

type Reservation = cassie_runtime::controls::QueryMemoryReservation;

pub(super) fn scored_candidates_to_rows(
    top: BinaryHeap<RankedCandidate>,
    offset: usize,
    limit: usize,
    id_column: &str,
    score_column: &str,
    controls: &QueryExecutionControls,
) -> Result<AccountedScoredRows, QueryError> {
    let mut ranked = top.into_vec();
    ranked.sort_by(compare_ranked_candidates);
    let selected = ranked.iter().skip(offset).take(limit);
    let output_bytes = selected.fold(0usize, |total, candidate| {
        total.saturating_add(scored_row_retained_bytes(
            candidate,
            id_column,
            score_column,
        ))
    });
    let memory = controls.reserve_query_memory(output_bytes)?;
    let mut rows = Vec::with_capacity(limit.min(ranked.len().saturating_sub(offset)));
    for candidate in ranked.into_iter().skip(offset).take(limit) {
        rows.push(BatchRow::from_projected_values(vec![
            (id_column.to_string().into(), Value::String(candidate.id)),
            (
                score_column.to_string().into(),
                Value::Float64(candidate.score),
            ),
        ]));
    }
    Ok(AccountedScoredRows { rows, memory })
}

pub(super) struct AccountedScoredRows {
    rows: Vec<BatchRow>,
    memory: Reservation,
}

impl AccountedScoredRows {
    pub(super) fn into_parts(self) -> (Vec<BatchRow>, Reservation) {
        (self.rows, self.memory)
    }
}

fn scored_row_retained_bytes(
    candidate: &RankedCandidate,
    id_column: &str,
    score_column: &str,
) -> usize {
    let entry_bytes = 2usize.saturating_mul(std::mem::size_of::<(ColumnName, Value)>());
    std::mem::size_of::<BatchRow>()
        .saturating_add(entry_bytes)
        .saturating_add(candidate.id.len())
        .saturating_add(id_column.len().saturating_add(score_column.len()))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crate::config::CassieRuntimeLimits;

    use super::{scored_candidates_to_rows, BinaryHeap, RankedCandidate};
    use cassie_runtime::controls::QueryExecutionControls;

    #[test]
    fn should_reject_scored_rows_before_output_construction_given_a_late_stage_budget() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 64,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        );
        let earlier_stage = controls
            .reserve_query_memory(64)
            .expect("earlier-stage reservation");
        let top = BinaryHeap::from([RankedCandidate {
            sort_value: -1.0,
            score: 1.0,
            id: "row-0001".to_string(),
        }]);

        // Act
        let Err(error) = scored_candidates_to_rows(top, 0, 1, "id", "score", &controls) else {
            panic!("final rows must reserve before allocation");
        };

        // Assert
        assert!(error.to_string().contains("memory"));
        assert_eq!(controls.current_query_memory_bytes(), 64);
        drop(earlier_stage);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
