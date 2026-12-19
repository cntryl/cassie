//! Typed semantic keys for RECORD and JSONB-element values, shared by the executor.

use cassie_core::types::{composite, DataType};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

/// Builds a semantic record key from a composite value.
///
/// # Errors
/// Returns a resource limit, interruption, or record-key construction error.
pub fn record_value_key(
    record: &composite::RecordValue,
    controls: Option<&QueryExecutionControls>,
) -> Result<composite::RecordKey, CassieError> {
    let mut memory = controls
        .filter(|_| composite::RecordKey::needs_jsonb_key_admission(record))
        .map(|controls| {
            let bytes = cassie_runtime::memory::retained::add(
                composite::RecordKey::allocation_bound_with_check(record, &|| {
                    controls.check_interruption()
                })?,
                composite::RecordKey::owner_bytes(),
            )?;
            controls.reserve_query_memory(bytes)
        })
        .transpose()?;
    let key = composite::record_key_with_check(record, &|| {
        controls.map_or(Ok(()), QueryExecutionControls::check_interruption)
    })?;
    if let Some(lease) = memory.as_mut() {
        let retained = cassie_runtime::memory::retained::add(
            key.retained_bytes(),
            composite::RecordKey::owner_bytes(),
        )?;
        if retained > lease.bytes() {
            return Err(CassieError::ResourceLimit(
                "JSONB record key exceeded its admitted shape".into(),
            ));
        }
        lease.shrink_to(retained);
    }
    Ok(match memory {
        Some(lease) => key.with_reservation(lease.into_core()),
        None => key,
    })
}

#[must_use]
pub fn jsonb_type(data_type: &DataType) -> bool {
    match data_type {
        DataType::Jsonb => true,
        DataType::Array(element) => jsonb_type(element),
        _ => false,
    }
}
