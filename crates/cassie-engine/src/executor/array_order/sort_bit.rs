//! Engine adapter for the native BIT/VARBIT sort key builder in `cassie-executor`.
use crate::executor::semantic::SemanticValue;
use crate::types::{DataType, Value};
use cassie_executor::ordering::sort_bit;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "sort_bit_tests.rs"]
mod tests;

pub(in crate::executor) fn eligible(value: &Value, data_type: Option<&DataType>) -> bool {
    sort_bit::eligible(value, data_type)
}

pub(super) fn build(
    value: &Value,
    controls: &QueryExecutionControls,
) -> Result<(SemanticValue, usize), CassieError> {
    build_observing(value, controls, |_| {})
}

fn build_observing(
    value: &Value,
    controls: &QueryExecutionControls,
    observe_chunk: impl FnMut(usize),
) -> Result<(SemanticValue, usize), CassieError> {
    sort_bit::build_observing(value, controls, observe_chunk)
}
