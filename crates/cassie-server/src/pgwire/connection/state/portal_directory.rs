use std::collections::HashMap;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes};
use cassie_runtime::CassieError;

pub(super) struct PortalDirectory<T> {
    entries: HashMap<String, T>,
    memory: QueryMemoryReservation,
}

impl<T> PortalDirectory<T> {
    pub(super) fn prepare(
        entries: &HashMap<String, T>,
        name: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, CassieError> {
        if entries.contains_key(name) || entries.len() < entries.capacity() {
            return Ok(None);
        }
        let needed = add(entries.len(), 1)?;
        let bytes = hash_table_bytes::<(String, T)>(needed)?;
        let memory = controls.reserve_query_memory(bytes)?;
        let mut entries = HashMap::new();
        entries.try_reserve(needed).map_err(|error| {
            CassieError::ResourceLimit(format!("portal directory allocation failed: {error}"))
        })?;
        if hash_table_bytes::<(String, T)>(entries.capacity())? > bytes {
            return Err(CassieError::ResourceLimit(
                "portal directory exceeded admission".into(),
            ));
        }
        Ok(Some(Self { entries, memory }))
    }

    pub(super) fn install(
        mut self,
        current: &mut HashMap<String, T>,
        memory: &mut Option<QueryMemoryReservation>,
    ) {
        self.entries.extend(current.drain());
        *current = self.entries;
        *memory = Some(self.memory);
    }
}

pub(super) fn release_empty<T>(
    entries: &mut HashMap<String, T>,
    memory: &mut Option<QueryMemoryReservation>,
) {
    if entries.is_empty() {
        *entries = HashMap::new();
        *memory = None;
    }
}
