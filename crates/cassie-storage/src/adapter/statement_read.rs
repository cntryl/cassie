//! Opaque native snapshots and their per-thread read scope.

use super::{CassieError, Midge, TransactionMode};
use crate::catalog::relation_database_name;
use crate::row_blob::RowSchema;
use cassie_core::catalog::projection::ProjectionSourceGeneration;
use cassie_core::request::{
    DeadlineOrigin, Interruption, InterruptionError, RequestCancellation, RequestMemory,
    RequestMemoryReservation,
};
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::Arc;
use std::time::Instant;

mod materialized_outputs;
mod table_versions;

thread_local! {
    static CURRENT_READ: RefCell<Option<ScopedNativeRead>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct ScopedNativeRead {
    snapshot: Arc<NativeStatementSnapshot>,
    checkpoint_storage: Option<Arc<super::CheckpointStorageSnapshot>>,
    /// The snapshot without the rows that this transaction truncated.
    truncated: Option<Arc<super::AdapterTransaction>>,
    _command_memory: Option<Arc<RequestMemoryReservation>>,
}

/// The concrete request boundary accepted by storage operations.
pub struct StorageRequestContext<'a> {
    snapshot: Option<&'a NativeStatementSnapshot>,
    cancellation: RequestCancellation,
    deadline: Option<Instant>,
    deadline_origin: DeadlineOrigin,
    memory: RequestMemory,
    scan_control: Option<&'a cassie_runtime::controls::scan_control::QueryScanControlScope>,
    retain_heap_decode_refusal: bool,
}

/// Owned request authority retained by the native publication wait scope.
#[derive(Clone)]
#[doc(hidden)]
pub struct NativeRequestControls {
    cancellation: RequestCancellation,
    deadline: Option<Instant>,
    deadline_origin: DeadlineOrigin,
    memory: RequestMemory,
}

impl NativeRequestControls {
    /// Creates owned native request authority from a live core interruption.
    #[doc(hidden)]
    #[must_use]
    pub fn new(interruption: Interruption<'_>, memory: RequestMemory) -> Self {
        Self {
            cancellation: interruption.cancellation().clone(),
            deadline: interruption.deadline(),
            deadline_origin: interruption.deadline_origin(),
            memory,
        }
    }

    /// Creates a request context with the same cancellation and memory owners and no snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn context(&self) -> StorageRequestContext<'static> {
        StorageRequestContext::new(
            None,
            Interruption::new(self.deadline, &self.cancellation)
                .with_deadline_origin(self.deadline_origin),
            &self.memory,
        )
    }

    /// Checks this request's cancellation and deadline.
    #[doc(hidden)]
    pub fn check_interruption(&self) -> Result<(), CassieError> {
        self.context().check_interruption()
    }

    /// Admits memory against the same request budget.
    #[doc(hidden)]
    pub fn reserve_query_memory(
        &self,
        bytes: usize,
    ) -> Result<RequestMemoryReservation, CassieError> {
        self.context().reserve_query_memory(bytes)
    }

    /// Returns the request's configured memory budget.
    #[doc(hidden)]
    #[must_use]
    pub fn query_memory_budget_bytes(&self) -> usize {
        self.memory.budget()
    }
}

impl<'a> StorageRequestContext<'a> {
    #[must_use]
    pub fn new(
        snapshot: Option<&'a NativeStatementSnapshot>,
        interruption: Interruption<'_>,
        memory: &RequestMemory,
    ) -> Self {
        Self {
            snapshot,
            cancellation: interruption.cancellation().clone(),
            deadline: interruption.deadline(),
            deadline_origin: interruption.deadline_origin(),
            memory: memory.clone(),
            scan_control: None,
            retain_heap_decode_refusal: false,
        }
    }

    #[must_use]
    pub const fn with_scan_control(
        mut self,
        scan_control: Option<&'a cassie_runtime::controls::scan_control::QueryScanControlScope>,
    ) -> Self {
        self.scan_control = scan_control;
        self
    }

    pub(super) fn should_cancel_controlled_query_scan(&self) -> bool {
        self.scan_control.is_some_and(
            cassie_runtime::controls::scan_control::QueryScanControlScope::should_cancel,
        )
    }

    /// A controlled cursor must still visit each entry even when a cached
    /// threshold could otherwise decide the answer.
    pub(super) const fn has_scan_control(&self) -> bool {
        self.scan_control.is_some()
    }

    pub(super) const fn with_heap_decode_refusal(mut self, enabled: bool) -> Self {
        self.retain_heap_decode_refusal = enabled;
        self
    }

    /// Keeps the actual lease error typed across the heap decode boundary.
    pub(super) fn reserve_heap_decode(
        &self,
        bytes: usize,
    ) -> Result<RequestMemoryReservation, CassieError> {
        self.memory.reserve(bytes).map_err(|error| {
            if self.retain_heap_decode_refusal {
                CassieError::HeapDecodeMemoryBudget {
                    requested: error.requested,
                    budget: error.budget,
                }
            } else {
                CassieError::from(error)
            }
        })
    }

    #[must_use]
    pub const fn snapshot(&self) -> Option<&'a NativeStatementSnapshot> {
        self.snapshot
    }

    #[must_use]
    pub const fn memory(&self) -> &RequestMemory {
        &self.memory
    }

    #[must_use]
    pub fn interruption(&self) -> Interruption<'_> {
        Interruption::new(self.deadline, &self.cancellation)
            .with_deadline_origin(self.deadline_origin)
    }

    #[must_use]
    pub const fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    #[must_use]
    pub fn is_canceled(&self) -> bool {
        self.cancellation.is_canceled()
    }

    #[must_use]
    pub fn is_timed_out(&self) -> bool {
        self.deadline()
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    #[must_use]
    pub fn current_query_memory_bytes(&self) -> usize {
        self.memory.current_bytes()
    }

    #[must_use]
    pub fn query_memory_budget_bytes(&self) -> usize {
        self.memory.budget()
    }

    ///
    /// # Errors
    /// Returns the cancellation or originating deadline error when request execution is interrupted.
    pub fn check_interruption(&self) -> Result<(), CassieError> {
        self.interruption().check().map_err(|error| match error {
            InterruptionError::Canceled => CassieError::QueryCanceled,
            InterruptionError::DeadlineExceeded if self.deadline_origin == DeadlineOrigin::Rest => {
                CassieError::RestDeadlineExceeded
            }
            InterruptionError::DeadlineExceeded => CassieError::DeadlineExceeded,
        })
    }

    ///
    /// # Errors
    /// Returns an error when the request memory budget cannot admit the reservation.
    pub fn reserve(&self, bytes: usize) -> Result<RequestMemoryReservation, CassieError> {
        self.memory.reserve(bytes).map_err(CassieError::from)
    }

    ///
    /// # Errors
    /// Returns an error when the request memory budget cannot admit the reservation.
    pub fn reserve_query_memory(
        &self,
        bytes: usize,
    ) -> Result<RequestMemoryReservation, CassieError> {
        self.reserve(bytes)
    }

    /// The bytes that the caller may take for work that it can do without, or
    /// `None` when the request or a pool it draws on uses more than half of its
    /// budget. See [`RequestMemory::optional_room`].
    pub(super) fn optional_query_memory_room(&self, share: usize) -> Option<usize> {
        self.memory.optional_room(share)
    }

    /// Whether `bytes` more appear to fit at this moment. This reserves nothing.
    pub(super) fn has_query_memory_headroom(&self, bytes: usize) -> bool {
        self.memory.has_headroom(bytes)
    }

    /// Reserves memory that the caller can do without. It evicts no other
    /// owner, and a refusal is not reported as one.
    pub(super) fn reserve_optional_query_memory(
        &self,
        bytes: usize,
    ) -> Option<RequestMemoryReservation> {
        self.memory.reserve_optional(bytes)
    }

    ///
    /// # Errors
    /// Returns an error when the request memory budget cannot admit the growth.
    pub fn grow(
        &self,
        reservation: &mut RequestMemoryReservation,
        bytes: usize,
    ) -> Result<(), CassieError> {
        reservation.try_grow(bytes).map_err(CassieError::from)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DescriptorAuthority {
    StatementSnapshot,
    CurrentCatalog,
}

/// Opaque native read authority retained independently from engine session state.
pub struct NativeStatementSnapshot {
    tx: super::AdapterTransaction,
    midge: Arc<Midge>,
    database: String,
    family_id: cntryl_midge::ColumnFamilyId,
    data_epoch: u64,
    descriptor_authority: DescriptorAuthority,
    memory: RequestMemoryReservation,
}

impl NativeStatementSnapshot {
    /// Reads the projection descriptor from this fixture's pinned transaction.
    ///
    /// # Errors
    /// Returns the original transaction or projection decoding error.
    #[cfg(any(test, feature = "storage-test-hooks"))]
    #[doc(hidden)]
    pub fn projection_metadata_for_test(
        &self,
        projection: &str,
    ) -> Result<Option<super::ProjectionMeta>, CassieError> {
        Midge::load_projection_metadata_from_tx(&self.tx, projection)
    }

    ///
    /// # Errors
    /// Returns an error if capture is interrupted or the database snapshot cannot be opened.
    pub fn capture(
        midge: &Arc<Midge>,
        database: &str,
        context: &StorageRequestContext<'_>,
        current_catalog: bool,
    ) -> Result<Arc<Self>, CassieError> {
        context.check_interruption()?;
        let bytes = size_of::<Self>()
            .checked_add(2 * size_of::<usize>())
            .and_then(|bytes| bytes.checked_add(database.len()))
            .ok_or_else(|| {
                CassieError::ResourceLimit("statement read owner size overflow".to_string())
            })?;
        let memory = context.reserve(bytes)?;
        let family = midge.database_family(database)?;
        let family_id = family.id();
        let tx = if current_catalog {
            midge.begin_committed_read_adapter_tx(family_id)?
        } else {
            midge.begin_adapter_tx(family_id, TransactionMode::ReadOnly)?
        };
        drop(family);
        let epoch_scratch = context.reserve(super::key_encoding::data_epoch_key_scratch_bytes())?;
        let data_epoch = Midge::load_data_epoch_from_tx(&tx)?;
        drop(epoch_scratch);
        Ok(Arc::new(Self {
            tx,
            midge: Arc::clone(midge),
            database: database.to_owned(),
            family_id,
            data_epoch,
            descriptor_authority: if current_catalog {
                DescriptorAuthority::CurrentCatalog
            } else {
                DescriptorAuthority::StatementSnapshot
            },
            memory,
        }))
    }

    #[must_use]
    pub fn data_epoch(&self) -> u64 {
        self.data_epoch
    }

    #[doc(hidden)]
    #[must_use]
    pub fn matches_family_id(&self, family_id: u32) -> bool {
        self.family_id == family_id
    }

    #[must_use]
    pub fn matches(&self, midge: &Arc<Midge>, database: &str) -> bool {
        Arc::ptr_eq(&self.midge, midge) && self.database.eq_ignore_ascii_case(database)
    }

    ///
    /// # Errors
    /// Returns an error if the current database family cannot be resolved.
    pub fn matches_current_family(
        &self,
        midge: &Arc<Midge>,
        database: &str,
    ) -> Result<bool, CassieError> {
        Ok(
            self.matches(midge, database)
                && midge.database_family(database)?.id() == self.family_id,
        )
    }

    #[must_use]
    pub fn accounted_bytes(&self) -> usize {
        self.memory.bytes()
    }

    pub(super) fn transaction(&self) -> &super::AdapterTransaction {
        &self.tx
    }
}

/// Installs a native snapshot in the current thread for existing storage reads.
pub struct NativeStatementReadScope {
    previous: Option<ScopedNativeRead>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl NativeStatementReadScope {
    #[must_use]
    pub fn enter(
        snapshot: Option<&Arc<NativeStatementSnapshot>>,
        checkpoint_storage: Option<Arc<super::CheckpointStorageSnapshot>>,
    ) -> Self {
        Self::enter_with_command_memory(snapshot, checkpoint_storage, None)
    }

    /// Installs a snapshot and an optional per-command lease retained by reads.
    #[must_use]
    pub fn enter_with_command_memory(
        snapshot: Option<&Arc<NativeStatementSnapshot>>,
        checkpoint_storage: Option<Arc<super::CheckpointStorageSnapshot>>,
        command_memory: Option<Arc<RequestMemoryReservation>>,
    ) -> Self {
        let next = snapshot.map(|snapshot| ScopedNativeRead {
            snapshot: Arc::clone(snapshot),
            truncated: checkpoint_storage
                .as_ref()
                .and_then(|staged| {
                    super::AdapterTransaction::without_truncated_rows(snapshot, staged)
                })
                .map(Arc::new),
            checkpoint_storage,
            _command_memory: command_memory,
        });
        let previous = CURRENT_READ.with(|current| current.replace(next));
        Self {
            previous,
            _thread: std::marker::PhantomData,
        }
    }
}

impl Drop for NativeStatementReadScope {
    fn drop(&mut self) {
        CURRENT_READ.with(|current| current.replace(self.previous.take()));
    }
}

/// A read transaction is either freshly owned or shares an installed snapshot.
pub struct DataReadTransaction {
    fresh: Option<super::AdapterTransaction>,
    shared: Option<ScopedNativeRead>,
}

impl DataReadTransaction {
    pub(super) fn heap_input_version(&self, relation: u64) -> Option<(u32, u64)> {
        let owner = self.shared.as_ref()?;
        if owner.truncated.is_some() || owner.checkpoint_storage.is_some() || relation == 0 {
            return None;
        }
        Some((
            owner.snapshot.family_id,
            owner.snapshot.table_version(&[relation])?,
        ))
    }

    pub(super) fn checkpoint_storage(&self) -> Option<&Arc<super::CheckpointStorageSnapshot>> {
        self.shared.as_ref()?.checkpoint_storage.as_ref()
    }

    pub(super) fn fresh(tx: super::AdapterTransaction) -> Self {
        Self {
            fresh: Some(tx),
            shared: None,
        }
    }

    /// Whether this read shares the statement's installed snapshot.
    pub(super) const fn is_statement_snapshot(&self) -> bool {
        self.shared.is_some()
    }

    pub(super) fn uses_current_descriptors(&self) -> bool {
        self.shared.as_ref().is_some_and(|owner| {
            owner.snapshot.descriptor_authority == DescriptorAuthority::CurrentCatalog
        })
    }

    fn shared(context: ScopedNativeRead) -> Self {
        Self {
            fresh: None,
            shared: Some(context),
        }
    }
}

impl std::ops::Deref for DataReadTransaction {
    type Target = super::AdapterTransaction;

    fn deref(&self) -> &Self::Target {
        if let Some(owner) = &self.shared {
            owner.truncated.as_deref().unwrap_or(&owner.snapshot.tx)
        } else {
            self.fresh
                .as_ref()
                .expect("private constructor provides a readonly owner")
        }
    }
}

impl Midge {
    /// Reads the projection descriptor from the statement snapshot. Retained
    /// reads that resolve current row descriptors cannot use this output.
    /// # Errors
    /// Returns an error if the pinned projection metadata cannot be read or decoded.
    pub fn statement_projection_metadata(
        &self,
        projection: &str,
    ) -> Result<Option<super::ProjectionMeta>, CassieError> {
        let projection = self.canonical_collection_name(projection);
        let Some(tx) = self
            .statement_data_read_for_collection(&projection)
            .filter(|tx| !tx.uses_current_descriptors())
        else {
            return Ok(None);
        };
        Self::load_projection_metadata_from_tx(&tx, &projection)
    }

    /// Loads the planning row descriptor from the installed ordinary statement snapshot.
    /// An execution owner must admit its own schema before retaining it.
    /// There is no fresh read fallback or retained view with current descriptors.
    /// # Errors
    /// Returns an error if the pinned row descriptor cannot be read or decoded.
    pub fn statement_projection_output_row_schema(
        &self,
        output: &str,
    ) -> Result<Option<RowSchema>, CassieError> {
        let output = self.canonical_collection_name(output);
        let Some(tx) = self
            .statement_data_read_for_collection(&output)
            .filter(|tx| !tx.uses_current_descriptors())
        else {
            return Ok(None);
        };
        Ok(Self::load_row_schema_from_tx(&tx, &output)?.filter(|schema| schema.relation_id != 0))
    }

    /// The row schema of `collection` as the installed REPEATABLE READ view
    /// holds it, where [`Self::row_schema`] reads the current one. `None`
    /// outside such a view and for a table that it does not hold.
    /// # Errors
    /// Returns an error if the retained row schema cannot be read or decoded.
    pub fn retained_row_schema(&self, collection: &str) -> Result<Option<RowSchema>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let Some(tx) = self
            .statement_data_read_for_collection(&collection)
            .filter(DataReadTransaction::uses_current_descriptors)
        else {
            return Ok(None);
        };
        match Self::row_schema_from_descriptor_tx(&tx, &collection) {
            Ok(schema) => Ok(Some(schema)),
            Err(CassieError::CollectionNotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Reads physical identity and generation from the installed statement
    /// snapshot, if it covers this collection and identifies its owner.
    /// # Errors
    /// Returns an error if a pinned source descriptor or generation cannot be read or decoded.
    pub fn statement_projection_source_generation(
        &self,
        collection: &str,
    ) -> Result<Option<ProjectionSourceGeneration>, CassieError> {
        let collection = self.canonical_collection_name(collection);
        let Some(tx) = self.statement_data_read_for_collection(&collection) else {
            return Ok(None);
        };
        let Some(schema) = Self::load_row_schema_from_tx(&tx, &collection)? else {
            return Ok(None);
        };
        if schema.relation_id == 0 {
            return Ok(None);
        }
        let generation = Self::load_collection_generation_from_tx(&tx, &collection)?;
        Ok(Some(ProjectionSourceGeneration {
            relation_id: schema.relation_id,
            generation,
        }))
    }

    fn statement_data_read_for_collection(&self, collection: &str) -> Option<DataReadTransaction> {
        let database =
            relation_database_name(collection).unwrap_or_else(|| self.default_database.clone());
        self.statement_data_read(&database)
    }

    pub(super) fn statement_data_read_for_family(
        &self,
        family_id: cntryl_midge::ColumnFamilyId,
    ) -> Option<DataReadTransaction> {
        CURRENT_READ.with(|current| {
            current
                .borrow()
                .as_ref()
                .filter(|owner| {
                    std::ptr::eq(self, Arc::as_ptr(&owner.snapshot.midge))
                        && owner.snapshot.family_id == family_id
                })
                .map(|owner| DataReadTransaction::shared(owner.clone()))
        })
    }

    pub(super) fn statement_data_read(&self, database: &str) -> Option<DataReadTransaction> {
        CURRENT_READ.with(|current| {
            current
                .borrow()
                .as_ref()
                .filter(|owner| {
                    std::ptr::eq(self, Arc::as_ptr(&owner.snapshot.midge))
                        && owner.snapshot.database.eq_ignore_ascii_case(database)
                })
                .map(|owner| DataReadTransaction::shared(owner.clone()))
        })
    }
}
