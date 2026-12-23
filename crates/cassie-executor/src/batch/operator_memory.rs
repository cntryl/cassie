//! Private lease links preserve origin and all prior operator reservations.
use std::mem::size_of;
use std::sync::Arc;

use super::{BatchRow, LINEAR_LOOKUP_NAMES};
use cassie_core::types::{ColumnName, Value};
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

#[derive(Debug)]
pub struct OperatorMemory {
    parents: [Option<Arc<Self>>; 2],
    /// The origin lease a row attaches; a merge of two nodes has none of its own.
    reservation: Option<Arc<QueryMemoryReservation>>,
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

    /// What this node kept alive, once nothing else refers to it.
    pub(super) fn into_leases(
        self,
    ) -> ([Option<Arc<Self>>; 2], Option<Arc<QueryMemoryReservation>>) {
        (self.parents, self.reservation)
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
            parents,
            reservation,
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
    /// Owned plain entries survive materialization after the row's source owners drop.
    /// Counts plain row entries without inherited owners.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn plain_entries_bytes(&self) -> Result<usize, CassieError> {
        use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
        let mut bytes = mul(self.values.capacity(), size_of::<(ColumnName, Value)>())?;
        for (_, value) in &self.values {
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
        Ok(bytes)
    }

    /// Whether a reservation covers what this row holds.
    pub fn has_lease(&self) -> bool {
        self.query_memory.is_some() || self.operator_memory.is_some()
    }

    /// Whether an operator, rather than a scan, produced this row.
    pub fn is_operator_row(&self) -> bool {
        self.operator_memory.is_some()
    }

    /// Counts row body allocations with no existing inherited lease.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn unleased_body_bytes(&self) -> Result<usize, CassieError> {
        if self.has_lease() {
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
        let bytes = self.untyped_body_bytes()?;
        match &self.data_types {
            Some(types) => {
                cassie_runtime::memory::retained::add(bytes, super::lease::type_list_bytes(types)?)
            }
            None => Ok(bytes),
        }
    }

    /// [`Self::owned_body_bytes`] without the type list, which rows may share.
    pub(super) fn untyped_body_bytes(&self) -> Result<usize, CassieError> {
        use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
        let mut bytes = mul(self.values.capacity(), size_of::<(ColumnName, Value)>())?;
        for (_, value) in &self.values {
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
        if let Some(shape) = self.shape.get().filter(|shape| !shape.is_shared()) {
            bytes = add(bytes, shape.heap_bytes()?)?;
        }
        Ok(bytes)
    }

    /// Bytes of the lookup this row may still build for itself. Rows searched in
    /// place never build one, and rows that share a shape build one between them.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn pending_lookup_bytes(&self) -> Result<usize, CassieError> {
        use cassie_runtime::memory::retained::{add, hash_table_bytes};
        let names = add(self.values.len(), self.aliases().len())?;
        if names <= LINEAR_LOOKUP_NAMES {
            return Ok(0);
        }
        match self.shape.get() {
            Some(shape) if shape.lookup_initialized() || shape.is_shared() => Ok(0),
            _ => hash_table_bytes::<(ColumnName, usize)>(names),
        }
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
            size_of::<(ColumnName, Value)>(),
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
