//! Fully validate the explicit retention source before admitting any delete.

use time::OffsetDateTime;

use super::{parse_timestamp, Cassie, QueryError, RetentionPolicyMeta};
use crate::executor::{batch::BatchRow, scan::visit_complete_full_rows};
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned as owned_memory;

pub(super) struct EligibleRows {
    pub(super) ids: Vec<String>,
    pub(super) skipped: u64,
    memory: QueryMemoryReservation,
}

impl EligibleRows {
    fn admit(&mut self, id: &str) -> Result<(), QueryError> {
        let (mut bytes, id_memory) = owned_memory::try_reserve_vec(id.len(), &self.memory)?;
        bytes.extend_from_slice(id.as_bytes());
        let owned = String::from_utf8(bytes).expect("the retained identity was copied from UTF-8");

        owned_memory::grow_vec(&mut self.ids, 1, &mut self.memory)?;
        self.ids.push(owned);
        self.memory.absorb(id_memory);
        Ok(())
    }

    pub(super) fn consume(
        mut self,
        mut visit: impl FnMut(&str) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        for id in self.ids {
            visit(&id)?;
            let capacity = id.capacity();
            drop(id);
            // The iterator still owns the directory and all later IDs.
            self.memory.shrink_to(self.memory.bytes() - capacity);
        }
        Ok(())
    }
}

pub(super) fn collect_eligible_rows(
    cassie: &Cassie,
    metadata: &RetentionPolicyMeta,
    cutoff: OffsetDateTime,
    controls: &QueryExecutionControls,
) -> Result<EligibleRows, QueryError> {
    let mut eligible = EligibleRows {
        ids: Vec::new(),
        skipped: 0,
        memory: controls.reserve_query_memory(0)?,
    };
    visit_complete_full_rows(cassie, &metadata.collection, controls, |row| {
        // The old full scan validated row identity even when the timestamp
        // was absent or the row fell outside the cutoff.
        let id = row_id(row)?;
        match row
            .get(&metadata.timestamp_field)
            .and_then(|value| retention_value_before(value, cutoff))
        {
            Some(true) => {
                #[cfg(test)]
                let _probe = super::explicit_admission_tests::before_eligible_id(
                    eligible.ids.len(),
                    controls,
                );
                eligible.admit(id)?;
            }
            None => eligible.skipped += 1,
            Some(false) => {}
        }
        Ok(())
    })?;
    controls.check_interruption()?;
    Ok(eligible)
}

fn row_id(row: &BatchRow) -> Result<&str, QueryError> {
    match row.get(crate::types::row_identity::ROW_IDENTITY_COLUMN) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value),
        _ => Err(QueryError::General(
            "scanned row is missing internal row id".to_string(),
        )),
    }
}

pub(super) fn retention_value_before(value: &Value, cutoff: OffsetDateTime) -> Option<bool> {
    let raw = match value {
        Value::Typed(typed) => crate::types::extended::temporal_legacy_text(typed)?,
        other => other.as_str()?.to_owned(),
    };
    retention_text_before(&raw, cutoff)
}

pub(super) fn retention_json_before(
    value: &serde_json::Value,
    cutoff: OffsetDateTime,
) -> Option<bool> {
    retention_text_before(value.as_str()?, cutoff)
}

fn retention_text_before(raw: &str, cutoff: OffsetDateTime) -> Option<bool> {
    match raw {
        "-infinity" => Some(true),
        "infinity" => Some(false),
        _ => parse_timestamp(raw)
            .ok()
            .map(|timestamp| timestamp < cutoff),
    }
}
