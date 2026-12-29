//! Result descriptions of prepared statements, and when one can be reused.

use super::{
    check_prepared_storage_admission, current_catalog_version, describe_prepared,
    reject_result_describe_in_failed_transaction, Arc, Cassie, CassieError, CassieSession,
    ColumnMeta, ExtendedQueryError, PgWireError, PgWireSeverity, PreparedStatement, SessionState,
};
use crate::app::ResultShapeContext;
use crate::pgwire::protocol::PreparedResultDescriptor;

/// The context that determines the result columns of `prepared` now.
pub(super) fn shape_context(
    cassie: &Cassie,
    session: &CassieSession,
    prepared: &PreparedStatement,
) -> Option<ResultShapeContext> {
    cassie.result_shape_context(session, prepared.parsed.as_deref()?)
}

/// The retained descriptor of `prepared`, while deriving it again would give
/// the same columns.
pub(super) fn reusable(
    cassie: &Cassie,
    session: &CassieSession,
    state: &SessionState,
    prepared: &PreparedStatement,
) -> Option<Arc<PreparedResultDescriptor>> {
    let descriptor = state.prepared_result_descriptors.get(&prepared.id)?;
    descriptor
        .holds_in(shape_context(cassie, session, prepared))
        .then(|| Arc::clone(descriptor))
}

/// Answers a Describe: the retained descriptor where it still holds, or else a
/// new derivation, which must keep the result type of an earlier one.
pub(super) async fn describe(
    cassie: &Arc<Cassie>,
    session: &CassieSession,
    state: &SessionState,
    prepared: &PreparedStatement,
) -> Result<Arc<PreparedResultDescriptor>, ExtendedQueryError> {
    // The derivation refuses an operation whose transaction ended under it.
    let retained =
        reusable(cassie, session, state, prepared).filter(|_| session.operation_is_current());
    if let Some(descriptor) = retained {
        check_prepared_storage_admission(cassie, prepared)?;
        reject_result_describe_in_failed_transaction(session, &descriptor.columns)?;
        return Ok(descriptor);
    }
    // Read before the derivation: a concurrent catalog change then leaves the
    // columns under the older context, which no later lookup produces.
    let shape = shape_context(cassie, session, prepared);
    let catalog_version = current_catalog_version(cassie, session);
    let columns = describe_prepared(Arc::clone(cassie), session.clone(), prepared.clone()).await?;
    reject_result_describe_in_failed_transaction(session, &columns)?;
    let previous = state.prepared_result_descriptors.get(&prepared.id).cloned();
    validate_prepared_result_types(previous.as_deref(), &columns)?;
    if let Some(descriptor) = previous {
        descriptor.confirm(catalog_version, shape);
        return Ok(descriptor);
    }
    retain_prepared_result_descriptor(state, columns, catalog_version, shape)
}

pub(super) fn validate_prepared_result_types(
    previous: Option<&PreparedResultDescriptor>,
    columns: &[ColumnMeta],
) -> Result<(), ExtendedQueryError> {
    let Some(previous) = previous else {
        return Ok(());
    };
    let unchanged = previous.columns.len() == columns.len()
        && previous
            .columns
            .iter()
            .zip(columns)
            .all(|(previous, current)| {
                previous.name == current.name
                    && previous.type_oid == current.type_oid
                    && previous.typlen == current.typlen
                    && previous.atttypmod == current.atttypmod
            });
    if unchanged {
        return Ok(());
    }
    Err(ExtendedQueryError {
        pg_error: Box::new(PgWireError::new(
            PgWireSeverity::Error,
            "0A000",
            "cached plan must not change result type",
        )),
        record_protocol_error: false,
    })
}

pub(super) fn retain_prepared_result_descriptor(
    state: &SessionState,
    columns: Vec<ColumnMeta>,
    catalog_version: u64,
    shape: Option<ResultShapeContext>,
) -> Result<Arc<PreparedResultDescriptor>, ExtendedQueryError> {
    let retained_bytes = columns
        .capacity()
        .checked_mul(std::mem::size_of::<ColumnMeta>())
        .and_then(|bytes| {
            columns.iter().try_fold(bytes, |total, column| {
                total
                    .checked_add(column.name.capacity())
                    .and_then(|total| total.checked_add(column.data_type.capacity()))
            })
        })
        .and_then(|bytes| bytes.checked_add(std::mem::size_of::<PreparedResultDescriptor>()))
        .and_then(|bytes| {
            bytes.checked_add(std::mem::size_of::<(u64, Arc<PreparedResultDescriptor>)>())
        })
        .and_then(|bytes| bytes.checked_add(2 * std::mem::size_of::<usize>()))
        .ok_or_else(|| {
            ExtendedQueryError::cassie(&CassieError::ResourceLimit(
                "prepared result descriptor memory estimate overflowed".to_owned(),
            ))
        })?;
    let memory = state
        .portal_memory_controls
        .reserve_query_memory(retained_bytes)
        .map_err(|error| ExtendedQueryError::cassie(&error))?;
    Ok(Arc::new(PreparedResultDescriptor {
        columns,
        catalog_version: std::sync::atomic::AtomicU64::new(catalog_version),
        shape: parking_lot::Mutex::new(shape),
        _memory: memory,
    }))
}
