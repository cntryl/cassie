//! Keep a bounded window of leased rows from a controlled source.
use std::collections::BinaryHeap;
use std::mem::size_of;
use std::num::NonZeroUsize;

use super::{
    compare_top_candidates, push_top_candidate, ranks_below_worst, sort_allocation_error, typed,
    EvalInput, SortRetentionContext, TopCandidate,
};
use crate::executor::batch::BatchRow;
use crate::executor::typed_batch::relational_diagnostics;
use crate::executor::QueryError;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned as owned_memory;
use cassie_runtime::memory::retained::mul;
use cassie_runtime::CassieError;

pub(crate) struct StreamingTopK<'a> {
    candidates: BinaryHeap<TopCandidate>,
    heap_slots: QueryMemoryReservation,
    max_candidates: NonZeroUsize,
    eval: EvalInput<'a>,
    controls: &'a QueryExecutionControls,
}

impl<'a> StreamingTopK<'a> {
    pub(crate) fn new(
        max_candidates: NonZeroUsize,
        eval: EvalInput<'a>,
        controls: &'a QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            candidates: BinaryHeap::new(),
            heap_slots: controls.reserve_query_memory(0)?,
            max_candidates,
            eval,
            controls,
        })
    }

    pub(crate) fn push(&mut self, row: BatchRow) -> Result<(), QueryError> {
        if let Some(candidate) = self.admit_candidate(row)? {
            push_top_candidate(&mut self.candidates, self.max_candidates.get(), candidate);
        }
        Ok(())
    }

    /// `None` for a row that ranks below every one of a full window's.
    fn admit_candidate(&mut self, row: BatchRow) -> Result<Option<TopCandidate>, QueryError> {
        self.controls.check_interruption()?;
        let key = typed::streaming_direct_key(&row, &self.eval, self.controls)?;
        if self.candidates.len() == self.max_candidates.get()
            && ranks_below_worst(&self.candidates, &key)
        {
            return Ok(None);
        }
        let candidate = TopCandidate {
            key: key.with_tie(&row, self.controls, &SortRetentionContext::default())?,
            row,
        };
        if self.candidates.len() < self.max_candidates.get()
            && self.candidates.len() == self.candidates.capacity()
        {
            self.grow_heap()?;
        }
        Ok(Some(candidate))
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.candidates.len()
    }

    fn grow_heap(&mut self) -> Result<(), QueryError> {
        let capacity = self
            .candidates
            .capacity()
            .saturating_mul(2)
            .max(1)
            .min(self.max_candidates.get());
        // Reallocation may hold both old and replacement directories. Keep
        // the existing reservation until the replacement has been installed.
        let slots = self
            .controls
            .reserve_query_memory(mul(capacity, size_of::<TopCandidate>())?)?;
        self.candidates
            .try_reserve_exact(capacity - self.candidates.len())
            .map_err(|error| sort_allocation_error(&error))?;
        if self.candidates.capacity() > capacity {
            self.candidates = BinaryHeap::new();
            return Err(CassieError::ResourceLimit(
                "allocator exceeded admitted top-k heap capacity".into(),
            )
            .into());
        }
        self.heap_slots = slots;
        Ok(())
    }

    pub(crate) fn into_rows(
        mut self,
    ) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
        let ranked = self.rank()?;
        self.take_rows(ranked)
    }

    fn rank(&mut self) -> Result<Vec<TopCandidate>, QueryError> {
        self.controls.check_interruption()?;
        let mut ranked = std::mem::take(&mut self.candidates).into_vec();
        let scratch = self
            .controls
            .reserve_query_memory(mul(ranked.len(), size_of::<TopCandidate>())?)?;
        // Preserve the existing heap's stable final ordering when ties compare equal.
        ranked.sort_by(compare_top_candidates);
        drop(scratch);
        self.controls.check_interruption()?;
        Ok(ranked)
    }

    fn take_rows(
        self,
        ranked: Vec<TopCandidate>,
    ) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
        let (rows, slots) = owned_memory::try_reserve_vec(ranked.len(), &self.heap_slots)?;
        let mut rows = rows;
        for candidate in ranked {
            self.controls.check_interruption()?;
            rows.push(candidate.row);
        }
        relational_diagnostics::publish("top_k", "bounded_semantic_keys");
        Ok((rows, slots))
    }
}
