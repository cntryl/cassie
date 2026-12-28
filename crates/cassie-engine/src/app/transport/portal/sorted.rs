//! One bounded native ordered owner for the selected physical wire sort.

use crate::app::StatementReadControls;
use std::mem::size_of;
use std::sync::Arc;

use cassie_storage::native::{
    MidgeError, OrderedScratchCancellation, OrderedScratchLimits, OrderedScratchReader,
};
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

use crate::app::{Cassie, CassieSession};
use crate::catalog::collections::CollectionStorageMode;
use crate::executor::batch::BatchRow;
use crate::executor::scan::projected_scan_stream_with_traversal;
use crate::executor::sort::tie;
use crate::planner::physical::PhysicalPlan;
use crate::sql::ast::{
    Expr, NullsOrder, OrderExpr, QuerySource, SelectItem, SortDirection, TransactionIsolation,
};
use crate::types::{DataType, Value};
use cassie_planner::physical::{Operator, ReadAccessPath};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned as owned_memory;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;
use cassie_runtime::ColumnMeta;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::RowTraversal;

#[cfg(test)]
mod accounting_tests;
mod pair;

/// Transport-owned capacity and publication of the native cancellation handle.
#[doc(hidden)]
pub struct SortSpillOffer {
    pub connection_controls: QueryExecutionControls,
    pub connection_slots: Arc<Semaphore>,
    pub native_cancel: oneshot::Sender<SortSpillStageCancellation>,
    pub binary_id: bool,
    pub named_paged: bool,
    pub frame_limit: usize,
}

/// Publishes cancellation and the original Execute's memory before native staging.
#[doc(hidden)]
pub struct SortSpillStageCancellation {
    pub native: SortSpillCancellation,
    pub active: ActiveSortSpillMemory,
    pub deadline: Option<std::time::Instant>,
}

impl SortSpillStageCancellation {
    /// Cancels an abandoned stage on a blocking worker with its request memory held.
    pub fn cancel(self) {
        self.native.cancel();
        drop(self.active);
    }
}

/// Retains transport capacity until a running native cancellation has completed.
#[derive(Clone)]
#[doc(hidden)]
pub struct SortSpillCancellation {
    native: OrderedScratchCancellation,
    _owner: Arc<Ownership>,
}

impl SortSpillCancellation {
    /// Cancels the native operation and waits for its cleanup. Run on a blocking worker.
    pub fn cancel(self) {
        self.native.cancel();
    }
}

struct Ownership {
    allowance: QueryMemoryReservation,
    _instance_permit: OwnedSemaphorePermit,
    _connection_permit: OwnedSemaphorePermit,
}

/// Result of the ordinary prepared execution with a selected spill offer.
#[doc(hidden)]
pub enum PreparedPortalOutput {
    Fitted(QueryResult),
    Spilled(SortedPortal),
    Streamed(usize),
}

impl PreparedPortalOutput {
    pub(crate) fn fitted(self) -> Result<QueryResult, CassieError> {
        match self {
            Self::Fitted(result) => Ok(result),
            Self::Spilled(_) | Self::Streamed(_) => Err(CassieError::Execution(
                "unexpected streaming statement output".into(),
            )),
        }
    }

    pub(crate) fn row_count(&self) -> usize {
        match self {
            Self::Fitted(result) => result.row_count(),
            Self::Spilled(result) => result.remaining(),
            Self::Streamed(rows) => *rows,
        }
    }
}

/// A forward-only reader over one previously pinned and fully staged result.
#[doc(hidden)]
pub struct SortedPortal {
    reader: OrderedScratchReader,
    columns: Vec<ColumnMeta>,
    remaining: usize,
    two_keys: bool,
    ownership: Arc<Ownership>,
    _descriptor_memory: QueryMemoryReservation,
    initial_memory: Option<ActiveSortSpillMemory>,
}

/// One active Execute's budget view over the retained native backing.
#[derive(Clone)]
#[doc(hidden)]
pub struct ActiveSortSpillMemory {
    _lease: Arc<ActiveSortSpillBacking>,
}

struct ActiveSortSpillBacking {
    _exposure: Exposure,
    _ownership: Arc<Ownership>,
    _memory: QueryMemoryReservation,
}

impl ActiveSortSpillMemory {
    fn reserve(
        controls: &QueryExecutionControls,
        ownership: &Arc<Ownership>,
    ) -> Result<Self, CassieError> {
        let memory = controls
            .reserve_query_memory(size_of::<ActiveSortSpillBacking>() + 2 * size_of::<usize>())?;
        let exposure = Exposure::reserve(controls, &ownership.allowance)?;
        Ok(Self {
            _lease: Arc::new(ActiveSortSpillBacking {
                _exposure: exposure,
                _ownership: Arc::clone(ownership),
                _memory: memory,
            }),
        })
    }
}

impl SortedPortal {
    /// The count of still unread records, known before the first `DataRow`.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.remaining
    }

    /// Transfers the stage's existing active request exposure to the initial Execute.
    #[must_use]
    pub fn take_initial_request_memory(&mut self) -> Option<ActiveSortSpillMemory> {
        self.initial_memory.take()
    }

    /// Admits the native backing on this Execute's request budget.
    ///
    /// # Errors
    /// Returns a resource error if the page request cannot view this backing.
    pub fn expose_request_memory(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<ActiveSortSpillMemory, CassieError> {
        ActiveSortSpillMemory::reserve(controls, &self.ownership)
    }

    /// Reads a bounded page under the current wire operation admission.
    ///
    /// # Errors
    /// Returns authorization, resource, native read and interruption errors.
    pub fn read_admitted_page(
        &mut self,
        cassie: &Cassie,
        session: &CassieSession,
        (cancellation, active): (
            &cassie_runtime::controls::QueryCancellationHandle,
            &QueryExecutionControls,
        ),
        rows: usize,
    ) -> Result<QueryResult, CassieError> {
        cassie.execute_pgwire_operation(
            session,
            cancellation,
            QueryResult::row_count,
            |_, authority| {
                cassie.check_storage_recovery_required()?;
                let operation = session.with_operation_failure_authority(authority);
                cassie.ensure_session_database_access(&operation)?;
                self.read_page(rows, active)
            },
        )
    }

    /// Reads at most one requested internal page. Run on a blocking worker.
    ///
    /// # Errors
    /// Returns native read, interruption, and page memory errors.
    fn read_page(
        &mut self,
        rows: usize,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        let mut result = QueryResult::try_builder(controls)?;
        for column in &self.columns {
            result.try_push_column(column)?;
        }
        for _ in 0..rows.min(self.remaining) {
            controls.check_interruption()?;
            let record = self
                .reader
                .next_record()
                .map_err(|error| native_error(error, controls))?
                .ok_or_else(|| {
                    CassieError::Execution(
                        "ordered scratch ended before its staged row count".into(),
                    )
                })?;
            let mut value = record.value();
            let flags = if self.two_keys {
                let (flags, rest) = value.split_first().ok_or_else(|| {
                    CassieError::Execution("missing ordered scratch null flags".into())
                })?;
                value = rest;
                *flags
            } else {
                0
            };
            let (id, payload) = value
                .split_at_checked(8)
                .ok_or_else(|| CassieError::Execution("invalid ordered scratch row".into()))?;
            let id = i64::from_be_bytes(id.try_into().expect("eight byte sort payload header"));
            let payload = std::str::from_utf8(payload)
                .map_err(|_| CassieError::Execution("invalid ordered scratch text".into()))?;
            let memory = controls.reserve_query_memory(0)?;
            let (mut text, _text_memory) = owned_memory::try_reserve_vec(payload.len(), &memory)?;
            text.extend_from_slice(payload.as_bytes());
            let payload = String::from_utf8(text).expect("validated ordered scratch text");
            let id = if flags & 1 == 0 {
                Value::Int64(id)
            } else {
                Value::Null
            };
            let payload = if flags & 2 == 0 {
                Value::String(payload)
            } else {
                Value::Null
            };
            result.try_push_row(&[id, payload])?;
            self.remaining -= 1;
        }
        if self.remaining == 0
            && self
                .reader
                .next_record()
                .map_err(|error| native_error(error, controls))?
                .is_some()
        {
            return Err(CassieError::Execution(
                "ordered scratch exceeded its staged row count".into(),
            ));
        }
        controls.check_interruption()?;
        result.finish()
    }
}

pub(crate) fn eligible(
    cassie: &Cassie,
    session: &CassieSession,
    plan: &PhysicalPlan,
    controls: &QueryExecutionControls,
    offer: &SortSpillOffer,
) -> bool {
    let logical = &plan.logical;
    let [SelectItem::Column {
        name: first,
        alias: None,
    }, SelectItem::Column {
        name: second,
        alias: None,
    }] = logical.projection.as_slice()
    else {
        return false;
    };
    let iso = session
        .transaction_characteristics()
        .0
        .unwrap_or(TransactionIsolation::ReadCommitted);
    iso == TransactionIsolation::ReadCommitted
        && controls.statement_read().is_some()
        && session.transaction_catalog_overlay().is_none()
        && !session.has_collection_changes(&plan.collection)
        && session
            .transaction_storage_overlay()
            .is_ok_and(|overlay| !overlay.lock().has_changes())
        && matches!(logical.source, QuerySource::Collection(_))
        && logical.command.is_none()
        && logical.ctes.is_empty()
        && logical.filter.is_none()
        && logical.limit.is_none()
        && logical.offset.is_none()
        && logical.set.is_none()
        && plan.operators == [Operator::Scan, Operator::Sort, Operator::Project]
        && plan.read.access_path == ReadAccessPath::CollectionScan
        && plan.read.selected_index.is_none()
        && plan.read.column_batch_index.is_none()
        && plan.read.scan_limit.is_none()
        && !plan.top_k.enabled
        && cassie.catalog.collection_storage_mode(&plan.collection)
            == Some(CollectionStorageMode::RowStore)
        && (pair::eligible(cassie, plan, first, second)
            || (offer.named_paged && single_key(cassie, plan, first, second)))
}

fn single_key(cassie: &Cassie, plan: &PhysicalPlan, first: &str, second: &str) -> bool {
    let logical = &plan.logical;
    let [id, payload, score] = plan.read.projected_scan_fields.as_slice() else {
        return false;
    };
    let [OrderExpr {
        expr: Expr::Column(order),
        ..
    }] = logical.order.as_slice()
    else {
        return false;
    };
    first == id
        && second == payload
        && order == score
        && id != payload
        && id != score
        && payload != score
        && declared_shape(cassie, &plan.collection, [id, payload, score])
}

fn declared_shape(cassie: &Cassie, collection: &str, fields: [&str; 3]) -> bool {
    let types = [DataType::BigInt, DataType::Text, DataType::BigInt];
    let direct = cassie
        .catalog
        .inspect_collection_schema(collection, |schema| {
            fields.iter().zip(&types).all(|(name, expected)| {
                schema
                    .field(name)
                    .is_some_and(|field| field.domain.is_none() && &field.data_type == expected)
            })
        });
    direct == Some(true)
        && fields.iter().enumerate().all(|(index, name)| {
            let required = cassie
                .catalog
                .get_constraint(collection, name)
                .is_some_and(|field| field.not_null || field.primary_key);
            required == (index < 2)
        })
}

/// The two-key scan can reach the local query cap while collecting input or
/// keys. Only retry the actual failed local lease, never a shared refusal,
/// result cap, unrelated resource error or an interrupted statement.
pub(crate) fn fitting_attempt(
    controls: &QueryExecutionControls,
    two_keys: bool,
    fit: impl FnOnce() -> Result<QueryResult, crate::executor::QueryError>,
) -> Result<QueryResult, crate::executor::QueryError> {
    use crate::executor::QueryError;
    let denial = two_keys.then(|| {
        let observation = Arc::new(cassie_core::request::MemoryDenialObservation::default());
        controls.request_memory().observe_denials(&observation);
        observation
    });
    let result = crate::executor::sort::workspace::classify(controls, fit);
    if let (Err(error), Some(denial)) = (&result, denial.and_then(|d| d.snapshot())) {
        if denial.current.is_some() {
            let expected = cassie_runtime::controls::memory_budget_error(denial.error);
            let refused = match (error, expected) {
                (
                    QueryError::Cassie(CassieError::ResourceLimit(actual))
                    | QueryError::General(actual),
                    CassieError::ResourceLimit(expected),
                ) => actual == &expected,
                _ => false,
            };
            if refused {
                return Err(QueryError::SortRunWorkspaceRefused(denial.error));
            }
        }
    }
    result
}

pub(crate) fn matches_pinned_source(
    cassie: &Cassie,
    plan: &PhysicalPlan,
) -> Result<bool, CassieError> {
    let storage_id = cassie.catalog.collection_storage_id(&plan.collection);
    Ok(cassie
        .midge
        .statement_projection_source_generation(&plan.collection)?
        .is_some_and(|source| Some(source.relation_id) == storage_id))
}

pub(crate) fn stage(
    cassie: &Cassie,
    session: &CassieSession,
    plan: &PhysicalPlan,
    controls: &QueryExecutionControls,
    columns: Vec<ColumnMeta>,
    offer: SortSpillOffer,
) -> Result<SortedPortal, CassieError> {
    controls.check_interruption()?;
    let limits =
        cassie.runtime().limits().pgwire_sort_spill.ok_or_else(|| {
            CassieError::Execution("ordered scratch policy is unavailable".into())
        })?;
    let connection_permit = offer
        .connection_slots
        .try_acquire_owned()
        .map_err(|_| CassieError::ResourceLimit("connection already owns a sorted spill".into()))?;
    let instance_permit = cassie
        .runtime()
        .try_acquire_pgwire_sort_spill()?
        .ok_or_else(|| CassieError::Execution("ordered scratch admission is unavailable".into()))?;
    let allowance = offer.connection_controls.reserve_query_memory(add(
        limits.memory_bytes.get(),
        size_of::<Ownership>() + 2 * size_of::<usize>(),
    )?)?;
    let descriptor_bytes = columns.iter().try_fold(
        mul(columns.capacity(), size_of::<ColumnMeta>())?,
        |bytes, column| {
            add(
                add(bytes, column.name.capacity())?,
                column.data_type.capacity(),
            )
        },
    )?;
    let descriptor = offer
        .connection_controls
        .reserve_query_memory(descriptor_bytes)?;
    let owner = Arc::new(Ownership {
        allowance,
        _instance_permit: instance_permit,
        _connection_permit: connection_permit,
    });
    let active = ActiveSortSpillMemory::reserve(controls, &owner)?;
    controls.check_interruption()?;
    let mut writer = cassie
        .midge
        .open_local_ordered_scratch(OrderedScratchLimits {
            memory_bytes: limits.memory_bytes.get(),
            disk_bytes: limits.disk_bytes.get(),
        })
        .map_err(|error| match error {
            cassie_storage::StorageError::Native(error) => native_error(error, controls),
            other => CassieError::from(other),
        })?;
    let cancellation = SortSpillStageCancellation {
        native: SortSpillCancellation {
            native: writer.cancellation_handle(),
            _owner: Arc::clone(&owner),
        },
        active: active.clone(),
        deadline: controls.deadline,
    };
    if offer.native_cancel.send(cancellation).is_err() {
        return Err(CassieError::QueryCanceled);
    }

    let binary_id_bytes =
        if offer.binary_id {
            Some(usize::try_from(columns[0].typlen).map_err(|_| {
                CassieError::Execution("invalid ordered scratch integer width".into())
            })?)
        } else {
            None
        };
    let rows = stage_rows(
        cassie,
        session,
        plan,
        controls,
        &mut writer,
        (
            &offer.connection_controls,
            binary_id_bytes,
            offer.frame_limit,
        ),
    )?;
    controls.check_interruption()?;
    let reader = writer
        .finish()
        .map_err(|error| native_error(error, controls))?;
    controls.check_interruption()?;
    Ok(SortedPortal {
        reader,
        columns,
        remaining: rows,
        two_keys: plan.logical.order.len() == 2,
        ownership: owner,
        _descriptor_memory: descriptor,
        initial_memory: Some(active),
    })
}

fn stage_rows(
    cassie: &Cassie,
    session: &CassieSession,
    plan: &PhysicalPlan,
    controls: &QueryExecutionControls,
    writer: &mut cassie_storage::native::OrderedScratchWriter,
    (connection, binary_id_bytes, frame_limit): (&QueryExecutionControls, Option<usize>, usize),
) -> Result<usize, CassieError> {
    let mut source = projected_scan_stream_with_traversal(
        cassie,
        Some(session),
        &plan.collection,
        &plan.read.projected_scan_fields,
        None,
        RowTraversal::CompleteSource,
        controls,
    )
    .map_err(CassieError::from)?
    .ok_or_else(|| CassieError::Execution("ordered scratch row cursor is unavailable".into()))?;
    let mut rows = 0;
    let transfer = controls.reserve_query_memory(0)?;
    let wire = Encoding {
        order: &plan.logical.order,
        fields: &plan.read.projected_scan_fields,
        connection,
        binary_id_bytes,
        frame_limit,
    };
    while let Some(row) = source.next_retained_row().map_err(CassieError::from)? {
        controls.check_interruption()?;
        if rows == controls.max_result_rows {
            return Err(CassieError::ResourceLimit(format!(
                "query result row limit exceeded: more than {rows} rows"
            )));
        }
        let record = wire.encode(&row, controls, &transfer)?;
        let (key, value) = record.bytes.split_at(record.key_bytes);
        writer
            .push(key, value)
            .map_err(|error| native_error(error, controls))?;
        rows += 1;
    }
    Ok(rows)
}

enum Exposure {
    Shared {
        _lease: cassie_core::request::RequestMemoryExposure,
    },
    Independent {
        _lease: QueryMemoryReservation,
    },
}

impl Exposure {
    fn reserve(
        local: &QueryExecutionControls,
        backing: &QueryMemoryReservation,
    ) -> Result<Self, CassieError> {
        if let Some(exposure) = local.reserve_shared_result_exposure(backing)? {
            Ok(Self::Shared { _lease: exposure })
        } else {
            local
                .reserve_query_memory(backing.bytes())
                .map(|lease| Self::Independent { _lease: lease })
        }
    }
}

struct TransferAdmission {
    _connection: Exposure,
    request: QueryMemoryReservation,
}

impl TransferAdmission {
    fn reserve(
        bytes: usize,
        request: &QueryMemoryReservation,
        connection: &QueryExecutionControls,
    ) -> Result<Self, CassieError> {
        let request = request.try_sibling(bytes)?;
        let connection = Exposure::reserve(connection, &request)?;
        Ok(Self {
            _connection: connection,
            request,
        })
    }

    fn allocate(&self) -> Result<Vec<u8>, CassieError> {
        let mut buffer = Vec::new();
        let admitted = self.request.bytes();
        buffer
            .try_reserve_exact(admitted)
            .map_err(|error| owned_memory::allocation_error(&error))?;
        if buffer.capacity() > admitted {
            return Err(CassieError::ResourceLimit(
                "allocator capacity exceeds ordered scratch transfer admission".into(),
            ));
        }
        Ok(buffer)
    }
}

struct Encoded {
    bytes: Vec<u8>,
    key_bytes: usize,
    _admission: TransferAdmission,
}

struct Encoding<'a> {
    order: &'a [OrderExpr],
    fields: &'a [String],
    connection: &'a QueryExecutionControls,
    binary_id_bytes: Option<usize>,
    frame_limit: usize,
}

impl Encoding<'_> {
    fn encode(
        &self,
        row: &BatchRow,
        controls: &QueryExecutionControls,
        transfer: &QueryMemoryReservation,
    ) -> Result<Encoded, CassieError> {
        if self.order.len() == 2 {
            return pair::encode(self, row, controls, transfer);
        }
        let [(identity, _), (id_name, Value::Int64(id)), (payload_name, Value::String(payload)), (score_name, score)] =
            row.entries()
        else {
            return Err(CassieError::Execution(
                "unexpected ordered scratch row shape".into(),
            ));
        };
        if identity != crate::types::row_identity::ROW_IDENTITY_COLUMN
            || [id_name, payload_name, score_name]
                .into_iter()
                .ne(self.fields)
        {
            return Err(CassieError::Execution(
                "unexpected ordered scratch fields".into(),
            ));
        }
        let score = match score {
            Value::Int64(score) => Some(*score),
            Value::Null => None,
            _ => {
                return Err(CassieError::Execution(
                    "unexpected ordered scratch key type".into(),
                ))
            }
        };
        self.check_frame(Some(*id), payload)?;
        let (tie, _tie_memory) = tie::serialize(row, controls)
            .map_err(CassieError::from)?
            .into_parts();
        let header = key_header(score, &self.order[0]);
        let key_bytes = add(header.len(), tie.len())?;
        let bytes = add(key_bytes, add(8, payload.len())?)?;
        let admission = TransferAdmission::reserve(bytes, transfer, self.connection)?;
        let mut buffer = admission.allocate()?;
        buffer.extend_from_slice(&header);
        buffer.extend_from_slice(tie.as_bytes());
        buffer.extend_from_slice(&id.to_be_bytes());
        buffer.extend_from_slice(payload.as_bytes());
        Ok(Encoded {
            bytes: buffer,
            key_bytes,
            _admission: admission,
        })
    }

    fn check_frame(&self, id: Option<i64>, payload: &str) -> Result<(), CassieError> {
        let id_bytes = id.map_or(0, |id| {
            self.binary_id_bytes.unwrap_or_else(|| {
                id.unsigned_abs().checked_ilog10().unwrap_or(0) as usize + 1 + usize::from(id < 0)
            })
        });
        // The length word, field count and two field lengths are included.
        if add(14 + id_bytes, payload.len())? > self.frame_limit {
            return Err(CassieError::ResourceLimit(format!(
                "pgwire backend frame exceeds {} bytes",
                self.frame_limit
            )));
        }
        Ok(())
    }
}

fn key_header(score: Option<i64>, order: &OrderExpr) -> [u8; 9] {
    let descending = matches!(order.direction, SortDirection::Desc);
    let nulls_first = order
        .nulls
        .map_or(descending, |nulls| matches!(nulls, NullsOrder::First));
    let mut header = [0_u8; 9];
    header[0] = u8::from(score.is_none() != nulls_first);
    if let Some(score) = score {
        let signed = u64::from_be_bytes(score.to_be_bytes()) ^ (1 << 63);
        let ordered = if descending { !signed } else { signed };
        header[1..].copy_from_slice(&ordered.to_be_bytes());
    }
    header
}

fn native_error(error: MidgeError, controls: &QueryExecutionControls) -> CassieError {
    match error {
        MidgeError::NoSpace(message) => CassieError::ResourceLimit(message),
        MidgeError::Aborted(_) => controls
            .check_interruption()
            .err()
            .unwrap_or_else(|| cassie_storage::runtime_error::midge_error(error)),
        error => cassie_storage::runtime_error::midge_error(error),
    }
}
