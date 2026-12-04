//! Reserve durable object identities from the shared schema-family counter.

use super::{key_encoding, CassieError, Midge};
use crate::adapter::{AdapterTransaction, StorageRetryKind};

#[cfg(test)]
#[path = "object_ids/tests.rs"]
mod tests;

impl Midge {
    pub(in crate::adapter) fn allocate_object_id_to_tx(
        tx: &mut AdapterTransaction,
    ) -> Result<u64, CassieError> {
        Self::allocate_object_ids_to_tx(tx, 0).map(|[id]| id)
    }

    fn allocate_object_ids_to_tx<const COUNT: usize>(
        tx: &mut AdapterTransaction,
        floor: u64,
    ) -> Result<[u64; COUNT], CassieError> {
        let mut current = load_object_id_counter(tx)?.max(floor);
        let mut ids = [0; COUNT];
        for id in &mut ids {
            current = next_catalog_object_id(current)?;
            *id = current;
        }
        save_object_id_counter(tx, current)?;
        Ok(ids)
    }

    pub(in crate::adapter) fn reserve_imported_object_ids(
        tx: &mut AdapterTransaction,
        floor: u64,
    ) -> Result<(), CassieError> {
        if floor != 0 && floor > load_object_id_counter(tx)? {
            save_object_id_counter(tx, floor)?;
        }
        Ok(())
    }

    /// Allocates one stable catalog object identity from the persistent counter.
    ///
    /// # Errors
    /// Returns an error when the counter cannot be read or committed.
    pub fn allocate_object_id(&self) -> Result<u64, CassieError> {
        self.allocate_object_ids().map(|[id]| id)
    }

    pub(in crate::adapter) fn allocate_object_ids<const COUNT: usize>(
        &self,
    ) -> Result<[u64; COUNT], CassieError> {
        self.allocate_object_ids_above(0)
    }

    pub(in crate::adapter) fn allocate_object_ids_above<const COUNT: usize>(
        &self,
        floor: u64,
    ) -> Result<[u64; COUNT], CassieError> {
        const MAX_ATTEMPTS: usize = 64;
        for _ in 1..MAX_ATTEMPTS {
            match self.allocate_object_ids_once(floor) {
                Err(error)
                    if error.storage_retry_kind() == Some(StorageRetryKind::WriteConflict) => {}
                outcome => return outcome,
            }
        }
        self.allocate_object_ids_once(floor)
    }

    fn allocate_object_ids_once<const COUNT: usize>(
        &self,
        floor: u64,
    ) -> Result<[u64; COUNT], CassieError> {
        let mut tx = self.begin_schema_rw_tx()?;
        let ids = Self::allocate_object_ids_to_tx(&mut tx, floor)?;
        if floor != 0
            && ids
                .iter()
                .any(|id| cassie_core::catalog::object_identity::normal_oid(*id).is_none())
        {
            return Err(CassieError::Execution(
                "restored object ID space exhausted".to_owned(),
            ));
        }
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok(ids)
    }
}

fn load_object_id_counter(tx: &AdapterTransaction) -> Result<u64, CassieError> {
    tx.get(&key_encoding::object_id_counter_key())
        .map_err(CassieError::from)?
        .map_or(Ok(0), |raw| {
            serde_json::from_slice(&raw)
                .map_err(|error| CassieError::Parse(format!("invalid object id counter: {error}")))
        })
}

fn save_object_id_counter(tx: &mut AdapterTransaction, current: u64) -> Result<(), CassieError> {
    tx.put(
        key_encoding::object_id_counter_key(),
        serde_json::to_vec(&current).map_err(|error| CassieError::Parse(error.to_string()))?,
        None,
    )
    .map_err(CassieError::from)
}

fn next_catalog_object_id(current: u64) -> Result<u64, CassieError> {
    const LEGACY_VECTOR_OID_RANGE: std::ops::RangeInclusive<u64> = 100_001..=132_767;
    let next = current
        .checked_add(1)
        .ok_or_else(|| CassieError::Execution("object id space exhausted".to_string()))?;
    let oid = u64::from(cassie_core::types::object_id::FIRST_NORMAL_OBJECT_ID)
        .checked_add(next)
        .ok_or_else(|| CassieError::Execution("object id space exhausted".to_string()))?;
    if LEGACY_VECTOR_OID_RANGE.contains(&oid) {
        return Ok(132_767 - u64::from(cassie_core::types::object_id::FIRST_NORMAL_OBJECT_ID) + 1);
    }
    Ok(next)
}
