//! A scripted operator input for operator tests.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use super::{Demand, Operator};
use crate::executor::execution::ExecutionBreakdownDurations;
use crate::executor::typed_batch::TypedBatch;
use crate::executor::QueryError;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;

/// A source that returns scripted batches and records each demand it receives.
pub(crate) struct Scripted {
    batches: VecDeque<TypedBatch>,
    demands: Rc<RefCell<Vec<Demand>>>,
}

impl Operator for Scripted {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        self.demands.borrow_mut().push(demand);
        Ok(self.batches.pop_front())
    }

    fn add_breakdown(&self, _breakdown: &mut ExecutionBreakdownDurations) {}

    fn source_rows(&self) -> usize {
        0
    }
}

pub(crate) fn batch(controls: &QueryExecutionControls, values: &[i64]) -> TypedBatch {
    let column = values.iter().copied().map(Value::Int64).collect::<Vec<_>>();
    TypedBatch::from_columns(
        controls,
        &[("n".to_owned(), DataType::BigInt)],
        &[column],
        values.len(),
        None,
    )
    .expect("typed batch")
}

/// A source returning one BIGINT column `n` per batch, and its recorded demands.
pub(crate) fn scripted(
    controls: &QueryExecutionControls,
    batches: &[&[i64]],
) -> (Scripted, Rc<RefCell<Vec<Demand>>>) {
    let demands = Rc::new(RefCell::new(Vec::new()));
    let source = Scripted {
        batches: batches
            .iter()
            .map(|values| batch(controls, values))
            .collect(),
        demands: Rc::clone(&demands),
    };
    (source, demands)
}
