use super::{consume_spec, predicate, QueryError, QueryExecutionControls, Spec, TypedBatch};

pub(super) fn consume(
    specs: &mut [Spec],
    batch: &TypedBatch,
    scope: predicate::Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    for spec in specs {
        consume_spec(spec, batch, scope, controls)?;
    }
    Ok(())
}
