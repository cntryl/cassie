//! Private lease links preserve origin and all prior operator reservations.
use std::mem::size_of;
use std::sync::Arc;

use super::BatchRow;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

#[derive(Debug)]
pub struct OperatorMemory {
    _parents: [Option<Arc<Self>>; 2],
    /// The origin lease a row attaches; a merge of two nodes has none of its own.
    _reservation: Option<Arc<QueryMemoryReservation>>,
    _metadata: QueryMemoryReservation,
    /// Shared by every node an operator attaches, so a node costs one reference.
    controls: Arc<QueryExecutionControls>,
}

impl OperatorMemory {
    /// Attaches one row lease to an operator memory root.
    ///
    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn hold_rows(
        controls: &QueryExecutionControls,
        rows: &[BatchRow],
    ) -> Result<AccountedVec<Arc<Self>>, CassieError> {
        let mut parents = AccountedVec::try_new(controls)?;
        for row in rows {
            if let Some(parent) = row.operator_memory() {
                parents.try_push_with(0, || parent)?;
            }
        }
        Ok(parents)
    }

    fn new(
        controls: &Arc<QueryExecutionControls>,
        reservation: Option<Arc<QueryMemoryReservation>>,
        parents: [Option<Arc<Self>>; 2],
    ) -> Result<Arc<Self>, CassieError> {
        // One merge per combined row: the join loop checks the deadline.
        if controls.is_canceled() {
            return Err(CassieError::QueryCanceled);
        }
        let metadata = controls.reserve_query_memory(size_of::<Self>() + 2 * size_of::<usize>())?;
        Ok(Arc::new(Self {
            _parents: parents,
            _reservation: reservation,
            _metadata: metadata,
            controls: Arc::clone(controls),
        }))
    }

    /// Merges two operator-memory roots while preserving their prior owners.
    ///
    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn merge(
        left: Option<Arc<Self>>,
        right: Option<Arc<Self>>,
    ) -> Result<Option<Arc<Self>>, CassieError> {
        match (left, right) {
            (Some(left), Some(right)) if !Arc::ptr_eq(&left, &right) => {
                let controls = Arc::clone(&left.controls);
                Self::new(&controls, None, [Some(left), Some(right)]).map(Some)
            }
            (Some(left), _) => Ok(Some(left)),
            (_, right) => Ok(right),
        }
    }
}

impl BatchRow {
    pub fn alias_capacity(&self) -> usize {
        self.aliases.capacity()
    }

    /// Owned plain entries survive materialization after the row's source owners drop.
    /// Counts plain row entries without inherited owners.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn plain_entries_bytes(&self) -> Result<usize, CassieError> {
        use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
        let mut bytes = mul(
            self.values.capacity(),
            size_of::<(String, cassie_core::types::Value)>(),
        )?;
        for (name, value) in &self.values {
            bytes = add(bytes, add(name.capacity(), value_clone_bytes(value)?)?)?;
        }
        Ok(bytes)
    }

    /// Admission for an existing body that arrived without any retained source/operator owner.
    /// Counts row body allocations with no existing inherited lease.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn unleased_body_bytes(&self) -> Result<usize, CassieError> {
        if self.query_memory.is_some() || self.operator_memory.is_some() {
            return Ok(0);
        }
        let mut bytes = self.owned_body_bytes()?;
        if let Some(outer) = &self.outer_scope {
            bytes = cassie_runtime::memory::retained::add(bytes, outer.unleased_body_bytes()?)?;
        }
        Ok(bytes)
    }

    /// Actual allocations owned by this row, independently of its inherited lease roots.
    /// Counts actual row-owned allocations independently of inherited roots.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn owned_body_bytes(&self) -> Result<usize, CassieError> {
        use cassie_core::types::{DataType, Value};
        use cassie_runtime::memory::retained::{
            add, data_type_clone_bytes, hash_table_bytes, mul, value_clone_bytes,
        };
        let mut bytes = add(
            mul(self.values.capacity(), size_of::<(String, Value)>())?,
            mul(self.aliases.capacity(), size_of::<(String, usize)>())?,
        )?;
        for (name, value) in &self.values {
            bytes = add(bytes, add(name.capacity(), value_clone_bytes(value)?)?)?;
        }
        for (name, _) in &self.aliases {
            bytes = add(bytes, name.capacity())?;
        }
        if let Some(lookup) = self.lookup.get() {
            bytes = add(
                bytes,
                hash_table_bytes::<(String, usize)>(lookup.capacity())?,
            )?;
            for name in lookup.keys() {
                bytes = add(bytes, name.capacity())?;
            }
        }
        if let Some(types) = &self.data_types {
            bytes = add(
                bytes,
                add(
                    size_of::<Vec<DataType>>() + 2 * size_of::<usize>(),
                    mul(types.capacity(), size_of::<DataType>())?,
                )?,
            )?;
            for data_type in types.iter() {
                bytes = add(bytes, data_type_clone_bytes(data_type)?)?;
            }
        }
        Ok(bytes)
    }

    /// Projected rows build their lookup lazily; retain admission for that future cache.
    /// Counts a future projected-name lookup cache.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn pending_lookup_bytes(&self) -> Result<usize, CassieError> {
        use cassie_runtime::memory::retained::{add, lookup_bytes};
        if self.lookup.get().is_some() {
            return Ok(0);
        }
        let names = self
            .values
            .iter()
            .map(|(name, _)| name)
            .chain(self.aliases.iter().map(|(name, _)| name))
            .try_fold(0, |bytes, name| add(bytes, name.len()))?;
        lookup_bytes(add(self.values.len(), self.aliases.len())?, names)
    }

    /// Counts backing storage needed for one more append slot.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn append_slot_backing_bytes(&self) -> Result<usize, CassieError> {
        if self.values.len() < self.values.capacity() {
            return Ok(0);
        }
        cassie_runtime::memory::retained::mul(
            cassie_runtime::memory::retained::add(self.values.len(), 1)?,
            size_of::<(String, cassie_core::types::Value)>(),
        )
    }

    /// Reserves a row append slot in the existing buffer.
    ///
    /// # Errors
    /// Returns a resource-limit error when the allocation fails.
    pub fn reserve_append_slot(&mut self) -> Result<(), CassieError> {
        self.values.try_reserve_exact(1).map_err(|error| {
            CassieError::ResourceLimit(format!("unable to retain window output slot: {error}"))
        })
    }

    /// Retains an operator-memory root for this row.
    ///
    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn retain_operator_memory(
        mut self,
        controls: &QueryExecutionControls,
        reservation: Arc<QueryMemoryReservation>,
    ) -> Result<Self, CassieError> {
        self.attach_operator_memory(controls, reservation)?;
        Ok(self)
    }

    /// As [`Self::retain_operator_memory`], with controls an operator shares across its rows.
    /// Retains a shared operator-memory root for this row.
    ///
    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn retain_operator_memory_shared(
        mut self,
        controls: &Arc<QueryExecutionControls>,
        reservation: Arc<QueryMemoryReservation>,
    ) -> Result<Self, CassieError> {
        self.attach_operator_memory_shared(controls, reservation)?;
        Ok(self)
    }

    /// Attaches an operator-memory root to this row.
    ///
    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn attach_operator_memory(
        &mut self,
        controls: &QueryExecutionControls,
        reservation: Arc<QueryMemoryReservation>,
    ) -> Result<(), CassieError> {
        self.attach_operator_memory_shared(&Arc::new(controls.clone()), reservation)
    }

    /// As [`Self::attach_operator_memory`], with controls an operator shares across its rows.
    /// Attaches a shared operator-memory root to this row.
    ///
    /// # Errors
    /// Returns cancellation or query-memory admission errors.
    pub fn attach_operator_memory_shared(
        &mut self,
        controls: &Arc<QueryExecutionControls>,
        reservation: Arc<QueryMemoryReservation>,
    ) -> Result<(), CassieError> {
        let previous = self.operator_memory.clone();
        // A reconstruction may replace the current origin while keeping an older operator root.
        // Retain that current owner independently, without silently overwriting either origin.
        let origin = self
            .query_memory()
            .map(|origin| OperatorMemory::new(controls, Some(origin), [None, None]))
            .transpose()?;
        self.operator_memory = Some(OperatorMemory::new(
            controls,
            Some(reservation),
            [previous, origin],
        )?);
        Ok(())
    }

    pub fn operator_memory(&self) -> Option<Arc<OperatorMemory>> {
        self.operator_memory.clone()
    }

    #[must_use]
    pub fn with_operator_memory(mut self, memory: Option<Arc<OperatorMemory>>) -> Self {
        self.operator_memory = memory;
        self
    }
}

#[cfg(test)]
#[path = "operator_memory_sharing_tests.rs"]
mod tests;
