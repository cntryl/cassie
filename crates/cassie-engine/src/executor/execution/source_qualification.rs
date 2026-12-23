//! Admit new qualification state while retaining every existing row origin.
use std::mem::size_of;
use std::sync::Arc;

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::add;

use super::batch::LeaseAttacher;
use super::source_rows::RowQualifier;
use super::{
    check_timeout, qualify_batches, source_collection, Batch, BatchRow, QueryError,
    SourceExecutionEnv,
};

pub(super) fn qualify_owned(
    env: &SourceExecutionEnv<'_>,
    mut batches: Vec<Batch>,
    qualifier: &str,
) -> Result<Vec<Batch>, QueryError> {
    let owned = |row: &BatchRow| row.query_memory().is_some() || row.operator_memory().is_some();
    if !batches.iter().flatten().any(owned) {
        return Ok(qualify_batches(batches, qualifier));
    }
    check_timeout(env.controls)?;
    let bytes = add(
        size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>(),
        source_collection::rows_qualification_bytes(
            qualifier,
            batches.iter().flatten().filter(|row| owned(row)),
        )?,
    )?;
    let memory = Arc::new(env.controls.reserve_query_memory(bytes)?);
    let _scratch = source_collection::qualification_scratch(env, qualifier)?;
    let mut qualifier = RowQualifier::new(qualifier);
    let mut attacher = LeaseAttacher::new(env.controls, memory);
    for row in batches.iter_mut().flatten() {
        check_timeout(env.controls)?;
        let retain = owned(row);
        let previous = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
        *row = qualifier.qualify(previous);
        if retain {
            attacher.attach(row)?;
        }
    }
    check_timeout(env.controls)?;
    Ok(batches)
}

/// Admit temporary parsing, hexadecimal encoding and formatted carrier backing.
pub(super) fn alias_qualifier(
    env: &SourceExecutionEnv<'_>,
    alias: &str,
) -> Result<(String, QueryMemoryReservation), QueryError> {
    check_timeout(env.controls)?;
    let scratch = source_collection::qualification_scratch(env, alias)?;
    Ok((cassie_binder::aliases::qualifier(alias), scratch))
}
