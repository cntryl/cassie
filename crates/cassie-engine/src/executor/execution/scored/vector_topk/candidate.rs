use std::collections::BinaryHeap;

use cassie_executor::retrieval::ranked_candidate::{compare_ranked_candidates, RankedCandidate};

use crate::executor::batch::BatchRow;
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

use super::{SortDirection, VectorDistanceTopKSpec};

pub(super) struct AccountedVectorTopK {
    top: BinaryHeap<RankedCandidate>,
    memory: QueryMemoryReservation,
}

impl AccountedVectorTopK {
    pub(super) fn try_new(controls: &QueryExecutionControls) -> Result<Self, CassieError> {
        Ok(Self {
            top: BinaryHeap::new(),
            memory: controls.reserve_query_memory(0)?,
        })
    }

    pub(super) fn try_push(
        &mut self,
        candidate: RankedCandidate,
        top_needed: usize,
    ) -> Result<(), CassieError> {
        if self.top.len() < top_needed {
            let previous_bytes = self.memory.bytes();
            self.memory.try_grow(candidate_retained_bytes(&candidate))?;
            if let Err(error) = self.top.try_reserve_exact(1) {
                self.memory.shrink_to(previous_bytes);
                return Err(CassieError::ResourceLimit(format!(
                    "unable to retain vector top-k candidate: {error}"
                )));
            }
            self.top.push(candidate);
        } else if self
            .top
            .peek()
            .is_some_and(|worst| candidate.is_better_than(worst))
        {
            let previous_bytes = self.top.peek().map_or(0, candidate_retained_bytes);
            let next_bytes = candidate_retained_bytes(&candidate);
            if next_bytes > previous_bytes {
                self.memory.try_grow(next_bytes - previous_bytes)?;
            }
            self.top.pop();
            self.top.push(candidate);
            if next_bytes < previous_bytes {
                self.memory
                    .shrink_to(self.memory.bytes() - (previous_bytes - next_bytes));
            }
        }
        Ok(())
    }

    pub(super) fn into_parts(self) -> (BinaryHeap<RankedCandidate>, QueryMemoryReservation) {
        (self.top, self.memory)
    }
}

fn candidate_retained_bytes(candidate: &RankedCandidate) -> usize {
    std::mem::size_of::<RankedCandidate>().saturating_add(candidate.id.len())
}

pub(super) fn candidate_sort_value(direction: &SortDirection, score: f64) -> f64 {
    match direction {
        SortDirection::Asc => score,
        SortDirection::Desc => -score,
    }
}

pub(super) fn vector_rows_from_top(
    top: BinaryHeap<RankedCandidate>,
    spec: &VectorDistanceTopKSpec,
) -> Vec<BatchRow> {
    let mut ranked = top.into_vec();
    ranked.sort_by(compare_ranked_candidates);
    vector_rows_from_ranked(ranked, spec)
}

pub(super) fn vector_rows_from_ranked(
    ranked: Vec<RankedCandidate>,
    spec: &VectorDistanceTopKSpec,
) -> Vec<BatchRow> {
    ranked
        .into_iter()
        .skip(spec.offset)
        .take(spec.limit)
        .map(|candidate| {
            BatchRow::new(vec![
                (spec.id_column.clone().into(), Value::String(candidate.id)),
                (
                    spec.score_column.clone().into(),
                    Value::Float64(candidate.score),
                ),
            ])
        })
        .collect()
}
