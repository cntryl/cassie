//! Pull-based operators over typed batches.
//!
//! A query plan runs as a tree of operators. The consumer pulls a batch from
//! the root with [`Operator::next_batch`], and each operator pulls from its
//! input as it needs to. `docs/query-execution-architecture.md` describes the
//! target tree and its migration; this module holds the single-table
//! operators: scan, filter, offset and limit, and projection.
//!
//! Operators keep the controls contract of `runtime/controls/lane_checks.rs`:
//! the typed batch kernels they call check cancellation and the deadline.

use std::collections::HashMap;
use std::time::Instant;

use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::execution::ExecutionBreakdownDurations;
use crate::executor::scan::TypedScanStream;
use crate::executor::typed_batch::TypedBatch;
use crate::executor::QueryError;
use crate::sql::ast::{Expr, SelectItem};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;

#[cfg(test)]
#[path = "operator/inner_join.rs"]
mod inner_join;
#[cfg(test)]
pub(crate) use inner_join::InnerJoin;

#[cfg(test)]
#[path = "operator/testing.rs"]
pub(crate) mod testing;
#[cfg(test)]
#[path = "operator_tests.rs"]
mod tests;

/// How many rows the consumer can use from the next batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Demand {
    /// At most this many rows are useful. The bound limits how much a source
    /// reads, not how many rows an operator may return.
    pub(crate) rows: usize,
    /// Whether a LIMIT above may stop the query early, so a selective
    /// operator below asks its input for one row at a time.
    pub(crate) limited: bool,
}

impl Demand {
    /// Demand without a LIMIT above, bounded by `rows`.
    pub(crate) const fn up_to(rows: usize) -> Self {
        Self {
            rows,
            limited: false,
        }
    }
}

/// A pull-based operator over typed batches.
pub(crate) trait Operator {
    /// The next batch, or `None` when the input is exhausted. A batch may be
    /// empty; consumers pull again.
    ///
    /// # Errors
    /// Returns the query's cancellation, deadline, memory or evaluation error.
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError>;

    /// Adds the time this operator and its inputs spent to `breakdown`.
    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations);

    /// Rows read from the sources beneath this operator so far.
    fn source_rows(&self) -> usize;
}

impl<O: Operator + ?Sized> Operator for Box<O> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        (**self).next_batch(demand)
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        (**self).add_breakdown(breakdown);
    }

    fn source_rows(&self) -> usize {
        (**self).source_rows()
    }
}

/// Everything an expression needs to evaluate over a batch.
#[derive(Clone, Copy)]
pub(crate) struct Evaluation<'a> {
    pub(crate) controls: &'a QueryExecutionControls,
    pub(crate) params: &'a [Value],
    pub(crate) functions: &'a HashMap<String, FunctionMeta>,
    pub(crate) session: Option<&'a CassieSession>,
}

/// Reads a typed scan stream.
pub(crate) struct Scan<'a> {
    stream: TypedScanStream<'a>,
    scanned_rows: usize,
    elapsed: std::time::Duration,
}

impl<'a> Scan<'a> {
    pub(crate) fn new(stream: TypedScanStream<'a>) -> Self {
        Self {
            stream,
            scanned_rows: 0,
            elapsed: std::time::Duration::ZERO,
        }
    }
}

impl Operator for Scan<'_> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        let started = Instant::now();
        let batch = self.stream.next_batch_bounded(demand.rows)?;
        self.elapsed += started.elapsed();
        if let Some(batch) = &batch {
            self.scanned_rows = self.scanned_rows.saturating_add(batch.len());
        }
        Ok(batch)
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        breakdown.scan += self.elapsed;
    }

    fn source_rows(&self) -> usize {
        self.scanned_rows
    }
}

/// Keeps the rows of each input batch that satisfy a predicate.
pub(crate) struct Filter<'a, I> {
    input: I,
    predicate: &'a Expr,
    evaluation: Evaluation<'a>,
    elapsed: std::time::Duration,
}

impl<'a, I: Operator> Filter<'a, I> {
    pub(crate) fn new(input: I, predicate: &'a Expr, evaluation: Evaluation<'a>) -> Self {
        Self {
            input,
            predicate,
            evaluation,
            elapsed: std::time::Duration::ZERO,
        }
    }
}

impl<I: Operator> Operator for Filter<'_, I> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        // Under a LIMIT the next row may be the last one needed, and the
        // filter cannot know how many input rows that takes.
        let input_demand = if demand.limited {
            Demand {
                rows: demand.rows.min(1),
                limited: true,
            }
        } else {
            demand
        };
        let Some(batch) = self.input.next_batch(input_demand)? else {
            return Ok(None);
        };
        let started = Instant::now();
        let Evaluation {
            controls,
            params,
            functions,
            session,
        } = self.evaluation;
        let batch = batch.filter(controls, self.predicate, params, functions, session)?;
        self.elapsed += started.elapsed();
        Ok(Some(batch))
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        self.input.add_breakdown(breakdown);
        breakdown.filter += self.elapsed;
    }

    fn source_rows(&self) -> usize {
        self.input.source_rows()
    }
}

/// Skips `offset` rows and then returns at most `limit` rows.
pub(crate) struct Limit<'a, I> {
    input: I,
    offset: usize,
    remaining: usize,
    limited: bool,
    controls: &'a QueryExecutionControls,
}

impl<'a, I: Operator> Limit<'a, I> {
    /// `limit` is `None` for OFFSET alone or for neither clause.
    pub(crate) fn new(
        input: I,
        offset: usize,
        limit: Option<usize>,
        controls: &'a QueryExecutionControls,
    ) -> Self {
        Self {
            input,
            offset,
            remaining: limit.unwrap_or(usize::MAX),
            limited: limit.is_some(),
            controls,
        }
    }
}

impl<I: Operator> Operator for Limit<'_, I> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        while self.remaining > 0 {
            let input_demand = Demand {
                rows: self.remaining.saturating_add(self.offset).min(demand.rows),
                limited: self.limited,
            };
            let Some(batch) = self.input.next_batch(input_demand)? else {
                return Ok(None);
            };
            let skip = self.offset.min(batch.len());
            self.offset -= skip;
            let count = (batch.len() - skip).min(self.remaining);
            if count == 0 {
                continue;
            }
            self.remaining -= count;
            return batch.slice(self.controls, skip, count).map(Some);
        }
        Ok(None)
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        self.input.add_breakdown(breakdown);
    }

    fn source_rows(&self) -> usize {
        self.input.source_rows()
    }
}

/// Evaluates a select list over each input batch.
pub(crate) struct Project<'a, I> {
    input: I,
    projection: &'a [SelectItem],
    evaluation: Evaluation<'a>,
    elapsed: std::time::Duration,
}

impl<'a, I: Operator> Project<'a, I> {
    pub(crate) fn new(input: I, projection: &'a [SelectItem], evaluation: Evaluation<'a>) -> Self {
        Self {
            input,
            projection,
            evaluation,
            elapsed: std::time::Duration::ZERO,
        }
    }
}

impl<I: Operator> Operator for Project<'_, I> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        let Some(batch) = self.input.next_batch(demand)? else {
            return Ok(None);
        };
        let started = Instant::now();
        let Evaluation {
            controls,
            params,
            functions,
            session,
        } = self.evaluation;
        let batch = batch.project(controls, self.projection, params, functions, session)?;
        self.elapsed += started.elapsed();
        Ok(Some(batch))
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        self.input.add_breakdown(breakdown);
        breakdown.projection += self.elapsed;
    }

    fn source_rows(&self) -> usize {
        self.input.source_rows()
    }
}
