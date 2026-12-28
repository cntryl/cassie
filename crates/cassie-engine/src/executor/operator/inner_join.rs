//! Pull one charged match batch at a time. A build is shared across probes;
//! an edge retains its current input batch only while that probe is active.
use super::{Demand, ExecutionBreakdownDurations, Operator, QueryError, TypedBatch};
use crate::executor::batch::DEFAULT_BATCH_SIZE;
use crate::executor::typed_batch::join::{HashJoinBuild, ProbeCursor};
use crate::types::semantic_index::KeyedSet;
use cassie_runtime::controls::QueryExecutionControls;

pub(crate) struct InnerJoin<'a, 'dimension, I> {
    input: I,
    build: &'a HashJoinBuild<'dimension>,
    key: &'a str,
    probe: Option<(TypedBatch, usize, ProbeCursor)>,
    seen: Option<(&'a QueryExecutionControls, &'a mut KeyedSet<i64>)>,
}

impl<'a, 'dimension, I> InnerJoin<'a, 'dimension, I> {
    pub(crate) fn new(input: I, build: &'a HashJoinBuild<'dimension>, key: &'a str) -> Self {
        Self {
            input,
            build,
            key,
            probe: None,
            seen: None,
        }
    }

    /// A terminal DISTINCT can suppress a repeated probe, but must still
    /// emit every matching dimension payload on that first probe.
    pub(crate) fn distinct(
        mut self,
        controls: &'a QueryExecutionControls,
        seen: &'a mut KeyedSet<i64>,
    ) -> Self {
        self.seen = Some((controls, seen));
        self
    }
}

impl<I: Operator> Operator for InnerJoin<'_, '_, I> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        if demand.rows == 0 {
            return Ok(None);
        }
        loop {
            if let Some((batch, index, cursor)) = self.probe.as_mut() {
                let mut probe = self
                    .build
                    .probe_batch(batch, *index, false, DEFAULT_BATCH_SIZE)?;
                if let Some(matched) = probe.pull(cursor, demand.rows)? {
                    return Ok(Some(matched.batch));
                }
                self.probe = None;
            }
            let requested = Demand {
                rows: if demand.limited {
                    1
                } else {
                    demand.rows.min(DEFAULT_BATCH_SIZE)
                },
                limited: demand.limited,
            };
            let Some(batch) = self.input.next_batch(requested)? else {
                return Ok(None);
            };
            let index = batch
                .column_index(self.key)
                .ok_or_else(|| QueryError::General("missing typed join probe key".to_owned()))?;
            let batch = if let Some((controls, seen)) = &mut self.seen {
                batch.first_integer_keys(controls, index, seen)?
            } else {
                batch
            };
            self.probe = Some((batch, index, ProbeCursor::default()));
        }
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        self.input.add_breakdown(breakdown);
    }

    fn source_rows(&self) -> usize {
        self.input.source_rows()
    }
}
