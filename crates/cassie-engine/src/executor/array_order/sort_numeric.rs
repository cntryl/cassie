//! Engine adapter for the normalized finite NUMERIC sort key builder in `cassie-executor`.
use crate::app::CassieError;
use crate::executor::semantic::SemanticValue;
use crate::runtime::QueryExecutionControls;
use crate::types::{DataType, Value};
use cassie_executor::ordering::sort_numeric::{self, NumericProgress};

#[cfg(test)]
#[path = "sort_numeric_tests.rs"]
mod tests;

pub(in crate::executor) fn bound(
    value: &Value,
    data_type: Option<&DataType>,
) -> Result<Option<usize>, CassieError> {
    sort_numeric::bound(value, data_type).map_err(Into::into)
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
    observe: impl FnMut(NumericProgress),
) -> Result<(SemanticValue, usize), CassieError> {
    sort_numeric::build_observing(value, controls, observe)
}
