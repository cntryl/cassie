//! Engine adapter for the proven ARRAY(Vector) sort key bound and builder in `cassie-executor`.
use crate::app::CassieError;
use crate::executor::semantic::SemanticValue;
use crate::runtime::QueryExecutionControls;
use crate::types::{DataType, Value};
use cassie_executor::ordering::sort_vector;

#[cfg(test)]
#[path = "sort_vector_tests.rs"]
mod tests;

pub(in crate::executor) fn bound(
    value: &Value,
    data_type: Option<&DataType>,
    controls: &QueryExecutionControls,
) -> Result<Option<usize>, CassieError> {
    sort_vector::bound(value, data_type, controls)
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
    observe_component: impl FnMut(usize),
) -> Result<(SemanticValue, usize), CassieError> {
    sort_vector::build_observing(value, controls, observe_component)
}
