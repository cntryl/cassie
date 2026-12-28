//! Pull one charged match batch at a time. A build is shared across probes;
//! an edge retains its current input batch only while that probe is active.
use super::{Demand, ExecutionBreakdownDurations, Operator, QueryError, TypedBatch};
use crate::executor::batch::DEFAULT_BATCH_SIZE;
use crate::executor::typed_batch::join::{HashJoinBuild, ProbeCursor};

pub(crate) struct InnerJoin<'a, 'dimension, I> {
    input: I,
    build: &'a HashJoinBuild<'dimension>,
    key: &'a str,
    probe: Option<(TypedBatch, usize, ProbeCursor)>,
}

impl<'a, 'dimension, I> InnerJoin<'a, 'dimension, I> {
    pub(crate) fn new(input: I, build: &'a HashJoinBuild<'dimension>, key: &'a str) -> Self {
        Self {
            input,
            build,
            key,
            probe: None,
        }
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
