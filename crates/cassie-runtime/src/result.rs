//! Immutable query results whose physical and requesting-query leases follow their owners.

use std::mem::size_of;
use std::sync::Arc;

use crate::ColumnMeta;
use cassie_core::request::accounted::{allocation, retained, AccountingError};
use cassie_core::request::{RequestMemory, RequestMemoryExposure, RequestMemoryReservation};
use cassie_core::types::extended::temporal::{self, TemporalSession};
use cassie_core::types::{typed::TypedValue, Value};

mod rendering;

/// The request-side policy needed while constructing and exposing a query result.
///
/// This boundary keeps interruption and lease ownership in the engine while result storage and
/// admission remain independent of engine types.
#[doc(hidden)]
pub trait ResultControls {
    /// The engine error type used by result construction.
    type Error: From<AccountingError> + From<ResultRenderError>;

    /// Checks the request's current cancellation and deadline state.
    ///
    /// # Errors
    /// Returns the request interruption error.
    fn check_interruption(&self) -> Result<(), Self::Error>;

    /// Checks cancellation on every lane and the deadline at the configured cadence.
    ///
    /// # Errors
    /// Returns the request interruption error.
    fn check_interruption_at(&self, lane: usize) -> Result<(), Self::Error>;

    /// Checks cancellation without reading the deadline.
    ///
    /// # Errors
    /// Returns the request cancellation error.
    fn check_canceled(&self) -> Result<(), Self::Error>;

    /// Returns the request-local memory budget owner.
    fn request_memory(&self) -> &RequestMemory;

    /// The temporal session installed for the statement, when present.
    fn temporal_session(&self) -> Option<Arc<TemporalSession>>;

    /// Whether the statement reads the rows again, so that a result keeps their
    /// values and not the text that a client gets.
    fn keeps_native_values(&self) -> bool {
        false
    }

    /// Returns the scalar element OID for a built-in array OID.
    fn builtin_array_element_oid(&self, array_oid: u32) -> Option<u32>;
}

/// A resource failure calculated by the runtime's result renderer.
#[doc(hidden)]
#[derive(Debug)]
pub enum ResultRenderError {
    /// Arithmetic or allocation accounting failed.
    Accounting(AccountingError),
    /// A result-specific resource limit was exceeded.
    ResourceLimit(String),
}

impl From<AccountingError> for ResultRenderError {
    fn from(error: AccountingError) -> Self {
        Self::Accounting(error)
    }
}

/// Bounds the text output for a natively represented value without rendering it.
///
/// # Errors
/// Returns a resource-limit failure when the bound cannot be represented.
#[doc(hidden)]
pub fn native_result_text_bound(
    value: &TypedValue,
    session: &TemporalSession,
) -> Result<usize, ResultRenderError> {
    rendering::bound(value, session)
}

#[derive(Debug, serde::Serialize)]
struct QueryResultPayload {
    columns: Vec<ColumnMeta>,
    rows: Vec<Vec<Value>>,
    command: String,
    /// Set for a row-returning statement even when it has no columns
    /// (`SELECT FROM t`), which a command completion cannot be told from.
    #[serde(skip)]
    returns_rows: bool,
    /// Binary metadata for results whose public rows contain rendered text.
    #[serde(skip)]
    binary_metadata: Vec<BinaryMetadata>,
    /// Columns whose direct text protocol output uses PostgreSQL array text.
    #[serde(skip)]
    postgres_array_text_columns: Vec<usize>,
    #[serde(skip)]
    temporal: Option<Arc<TemporalSession>>,
    #[serde(skip)]
    memory: RequestMemoryReservation,
}

#[derive(Debug)]
enum BinaryMetadata {
    ObjectOids {
        column: usize,
        oids: Vec<Option<u32>>,
    },
    // Ordered by row and column. When present this is the first entry.
    RealNaNs(Vec<RealNan>),
}

#[derive(Clone, Copy, Debug)]
struct RealNan {
    row: usize,
    column: usize,
    bits: u32,
}

fn real_nan_bits(value: &Value) -> Option<u32> {
    let Value::Typed(TypedValue::Real(real)) = value else {
        return None;
    };
    real.is_nan().then(|| real.to_bits())
}

struct PendingRow {
    values: Vec<Value>,
    slots: RequestMemoryReservation,
    heap: RequestMemoryReservation,
}

#[derive(Debug)]
struct QueryResultExposure {
    admission: RequestMemoryReservation,
    _local_payload: Option<RequestMemoryExposure>,
}

/// An immutable result. Clones share admitted storage and its lifetime.
#[derive(Debug, Clone)]
pub struct QueryResult {
    payload: Arc<QueryResultPayload>,
    exposure: Option<Arc<QueryResultExposure>>,
}

impl serde::Serialize for QueryResult {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.payload.serialize(serializer)
    }
}

/// The rows that a command tag counts, such as 2 for `INSERT 0 2`.
#[must_use]
pub fn tag_rows(tag: &str) -> u64 {
    tag.rsplit(' ')
        .next()
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

impl QueryResult {
    /// The retained result-column metadata.
    #[must_use]
    pub fn columns(&self) -> &[ColumnMeta] {
        &self.payload.columns
    }

    /// The retained rows. Natively represented values are rendered as text, unless
    /// the statement reads the rows again.
    #[must_use]
    pub fn rows(&self) -> &[Vec<Value>] {
        &self.payload.rows
    }

    /// Whether the statement returns a row set, which has a `RowDescription`
    /// even when it declares no columns.
    #[must_use]
    pub fn returns_rows(&self) -> bool {
        self.payload.returns_rows || !self.payload.columns.is_empty()
    }

    /// The OID a rendered `reg*` value in `row`/`column` names, for binary output.
    #[doc(hidden)]
    #[must_use]
    pub fn object_oid(&self, row: usize, column: usize) -> Option<u32> {
        self.payload
            .binary_metadata
            .iter()
            .find_map(|entry| match entry {
                BinaryMetadata::ObjectOids {
                    column: index,
                    oids,
                } if *index == column => Some(oids),
                _ => None,
            })
            .and_then(|oids| oids.get(row).copied().flatten())
    }

    /// The original binary payload for a REAL result rendered as NaN.
    #[doc(hidden)]
    #[must_use]
    pub fn real_nan_bits(&self, row: usize, column: usize) -> Option<u32> {
        let BinaryMetadata::RealNaNs(bits) = self.payload.binary_metadata.first()? else {
            return None;
        };
        bits.binary_search_by_key(&(row, column), |value| (value.row, value.column))
            .ok()
            .map(|index| bits[index].bits)
    }

    /// Returns result columns that require PostgreSQL array text encoding.
    #[doc(hidden)]
    #[must_use]
    pub fn postgres_array_text_columns(&self) -> &[usize] {
        &self.payload.postgres_array_text_columns
    }

    /// Returns the temporal session used to render this result.
    #[doc(hidden)]
    #[must_use]
    pub fn temporal_context(&self) -> &TemporalSession {
        self.payload
            .temporal
            .as_deref()
            .unwrap_or_else(|| temporal::default_session())
    }

    /// The command tag associated with this result.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.payload.command
    }

    /// The rows that the statement returned, or else those its tag counts.
    #[must_use]
    pub fn affected_rows(&self) -> u64 {
        let returned = u64::try_from(self.row_count()).unwrap_or(u64::MAX);
        tag_rows(self.command()).max(returned)
    }

    /// The number of rows retained by this result.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.payload.rows.len()
    }

    /// # Errors
    /// Returns cancellation, deadline or resource errors before allocating retained storage.
    pub fn try_builder<C: ResultControls>(
        controls: &C,
    ) -> Result<QueryResultBuilder<'_, C>, C::Error> {
        controls.check_interruption()?;
        let memory = controls
            .request_memory()
            .reserve(retained::add(
                size_of::<QueryResultPayload>(),
                2 * size_of::<usize>(),
            )?)
            .map_err(AccountingError::from)?;
        Ok(QueryResultBuilder {
            columns: Vec::new(),
            rows: Vec::new(),
            command: String::new(),
            returns_rows: false,
            binary_metadata: Vec::new(),
            postgres_array_text_columns: Vec::new(),
            memory,
            controls,
        })
    }

    /// Admits exposure against a distinct requesting query before publishing a shared view.
    ///
    /// # Errors
    /// Returns cancellation, deadline or resource errors without affecting the source result.
    pub fn try_clone_for_query<C: ResultControls>(&self, controls: &C) -> Result<Self, C::Error> {
        controls.check_interruption()?;
        if self.admission().belongs_to(controls.request_memory()) {
            return Ok(self.clone());
        }
        if self.payload.memory.belongs_to(controls.request_memory()) {
            return Ok(Self {
                payload: Arc::clone(&self.payload),
                exposure: None,
            });
        }
        let local_payload = controls
            .request_memory()
            .reserve_shared_exposure(&self.payload.memory)
            .map_err(AccountingError::from)?;
        let charged_bytes = if local_payload.is_some() {
            Self::exposure_header_bytes()
        } else {
            retained::add(self.retained_bytes(), Self::exposure_header_bytes())?
        };
        let admission = controls
            .request_memory()
            .reserve(charged_bytes)
            .map_err(AccountingError::from)?;
        controls.check_interruption()?;
        Ok(Self {
            payload: Arc::clone(&self.payload),
            exposure: Some(Arc::new(QueryResultExposure {
                admission,
                _local_payload: local_payload,
            })),
        })
    }

    /// # Errors
    /// Returns an admission or interruption error while preserving the original result.
    pub fn try_with_columns<C: ResultControls>(
        &self,
        controls: &C,
        columns: &[ColumnMeta],
    ) -> Result<Self, C::Error> {
        if columns == self.columns() {
            return self.try_clone_for_query(controls);
        }
        Self::try_rebuild(
            controls,
            columns,
            self.rows(),
            (self.command(), self.payload.returns_rows),
            &self.payload.binary_metadata,
            &self.payload.postgres_array_text_columns,
        )
    }

    /// # Errors
    /// Returns an admission or interruption error while preserving the original result.
    pub fn try_with_rows<C: ResultControls>(
        &self,
        controls: &C,
        rows: &[Vec<Value>],
    ) -> Result<Self, C::Error> {
        Self::try_rebuild(
            controls,
            self.columns(),
            rows,
            (self.command(), self.payload.returns_rows),
            &[],
            &self.payload.postgres_array_text_columns,
        )
    }

    /// # Errors
    /// Returns an admission or interruption error while preserving the original result.
    pub fn try_with_command<C: ResultControls>(
        &self,
        controls: &C,
        command: &str,
    ) -> Result<Self, C::Error> {
        if command == self.command() {
            return self.try_clone_for_query(controls);
        }
        Self::try_rebuild(
            controls,
            self.columns(),
            self.rows(),
            (command, self.payload.returns_rows),
            &self.payload.binary_metadata,
            &self.payload.postgres_array_text_columns,
        )
    }

    /// Transfers rows without detaching their physical or requesting-query owners.
    #[must_use]
    pub fn into_owned_rows(self) -> OwnedQueryRows {
        OwnedQueryRows { result: self }
    }

    #[doc(hidden)]
    #[must_use]
    /// Borrows the lease that admits this result for its current owner.
    pub fn admission(&self) -> &RequestMemoryReservation {
        self.exposure
            .as_ref()
            .map_or(&self.payload.memory, |exposure| &exposure.admission)
    }

    #[doc(hidden)]
    #[must_use]
    /// Returns bytes retained by the physical payload owner.
    pub fn retained_bytes(&self) -> usize {
        self.payload.memory.bytes()
    }

    #[doc(hidden)]
    #[must_use]
    /// Whether both results share the same immutable payload allocation.
    pub fn shares_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.payload, &other.payload)
    }

    #[doc(hidden)]
    #[must_use]
    /// Returns bytes used by a local exposure header, if present.
    pub fn exposure_storage_bytes(&self) -> usize {
        if self.exposure.is_some() {
            Self::exposure_header_bytes()
        } else {
            0
        }
    }

    #[doc(hidden)]
    #[must_use]
    /// Whether both results share the same requesting-query exposure.
    pub fn shares_exposure(&self, other: &Self) -> bool {
        match (&self.exposure, &other.exposure) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }

    pub(crate) const fn exposure_header_bytes() -> usize {
        size_of::<QueryResultExposure>() + 2 * size_of::<usize>()
    }

    /// Rebuilds the result, retaining binary metadata when rows are unchanged.
    fn try_rebuild<C: ResultControls>(
        controls: &C,
        columns: &[ColumnMeta],
        rows: &[Vec<Value>],
        (command, returns_rows): (&str, bool),
        binary_metadata: &[BinaryMetadata],
        postgres_array_text_columns: &[usize],
    ) -> Result<Self, C::Error> {
        let mut builder = Self::try_builder(controls)?;
        builder.returns_rows = returns_rows;
        for column in columns {
            builder.try_push_column(column)?;
        }
        for row in rows {
            builder.try_push_row(row)?;
        }
        for entry in binary_metadata {
            match entry {
                BinaryMetadata::ObjectOids { column, oids } => {
                    let (mut retained, memory) =
                        allocation::try_reserve_vec(oids.len(), &builder.memory)?;
                    retained.extend_from_slice(oids);
                    builder.push_object_oids(*column, retained, memory)?;
                }
                BinaryMetadata::RealNaNs(bits) => {
                    builder.try_extend_real_nan_bits(bits.len(), bits.iter().copied())?;
                }
            }
        }
        builder.try_set_postgres_array_text_columns(postgres_array_text_columns)?;
        builder.try_set_command(command)?;
        builder.finish()
    }
}

/// A fallible construction scope borrowing live controls; finished results retain only memory.
#[derive(Debug)]
pub struct QueryResultBuilder<'a, C: ResultControls> {
    columns: Vec<ColumnMeta>,
    rows: Vec<Vec<Value>>,
    command: String,
    returns_rows: bool,
    binary_metadata: Vec<BinaryMetadata>,
    postgres_array_text_columns: Vec<usize>,
    memory: RequestMemoryReservation,
    controls: &'a C,
}

impl<C: ResultControls> QueryResultBuilder<'_, C> {
    /// Marks the result as a row set even when it declares no columns.
    pub fn set_returns_rows(&mut self) {
        self.returns_rows = true;
    }

    /// # Errors
    /// Returns an interruption or resource error before cloning a new column.
    pub fn try_push_column(&mut self, column: &ColumnMeta) -> Result<(), C::Error> {
        self.controls.check_interruption()?;
        let memory = self
            .memory
            .try_sibling(retained::add(
                column.name.capacity(),
                column.data_type.capacity(),
            )?)
            .map_err(AccountingError::from)?;
        allocation::grow_vec(&mut self.columns, 1, &mut self.memory)?;
        self.columns.push(column.clone());
        self.memory.absorb(memory);
        Ok(())
    }

    /// # Errors
    /// Returns an interruption or resource error before cloning a new row.
    pub fn try_push_row(&mut self, row: &[Value]) -> Result<(), C::Error> {
        self.try_push_values(row.iter())
    }

    #[doc(hidden)]
    /// Appends values from a clonable iterator while observing controls per lane and value.
    ///
    /// # Errors
    /// Returns an interruption or resource error without publishing a partial row.
    pub fn try_push_values<'v, I>(&mut self, values: I) -> Result<(), C::Error>
    where
        I: Iterator<Item = &'v Value> + Clone,
    {
        // Output rows are lanes: the deadline once per `DEADLINE_CHECK_LANES`
        // rows, cancellation on every row and value.
        self.controls.check_interruption_at(self.rows.len())?;
        let temporal = self.controls.temporal_session();
        let temporal = temporal
            .as_deref()
            .unwrap_or_else(|| temporal::default_session());
        let renders = !self.controls.keeps_native_values();
        let _rendering_memory = renders
            .then(|| rendering::admit(values.clone(), self.controls, temporal))
            .transpose()?;
        let (count, variable_bytes, real_nans) =
            values
                .clone()
                .try_fold((0, 0, 0), |(count, bytes, real_nans), value| {
                    self.controls.check_canceled()?;
                    let value_bytes = match value {
                        Value::Typed(typed) if renders => {
                            rendering::format(typed, temporal).capacity()
                        }
                        other => retained::value_clone_bytes(other)?,
                    };
                    Ok::<_, C::Error>((
                        retained::add(count, 1)?,
                        retained::add(bytes, value_bytes)?,
                        retained::add(real_nans, usize::from(real_nan_bits(value).is_some()))?,
                    ))
                })?;
        let variable_memory = self
            .memory
            .try_sibling(variable_bytes)
            .map_err(AccountingError::from)?;
        allocation::grow_vec(&mut self.rows, 1, &mut self.memory)?;
        let (row, row_memory) = allocation::try_reserve_vec(count, &self.memory)?;
        let mut pending = PendingRow {
            values: row,
            slots: row_memory,
            heap: variable_memory,
        };
        for value in values.clone() {
            self.controls.check_canceled()?;
            // Natively represented types publish their PostgreSQL text output.
            pending.values.push(match value {
                Value::Typed(typed) if renders => Value::String(rendering::format(typed, temporal)),
                other => other.clone(),
            });
        }
        let actual_heap = pending.values.iter().try_fold(0, |bytes, value| {
            retained::add(bytes, retained::value_clone_bytes(value)?)
        })?;
        if actual_heap > pending.heap.bytes() {
            pending
                .heap
                .try_grow(actual_heap - pending.heap.bytes())
                .map_err(AccountingError::from)?;
        }
        let row = self.rows.len();
        self.try_extend_real_nan_bits(
            real_nans,
            values.enumerate().filter_map(|(column, value)| {
                real_nan_bits(value).map(|bits| RealNan { row, column, bits })
            }),
        )?;
        self.rows.push(pending.values);
        self.memory.absorb(pending.slots);
        self.memory.absorb(pending.heap);
        Ok(())
    }

    /// # Errors
    /// Returns an interruption or resource error without replacing the previous command.
    pub fn try_set_command(&mut self, command: &str) -> Result<(), C::Error> {
        self.controls.check_interruption()?;
        if command.len() <= self.command.capacity() {
            self.command.clear();
            self.command.push_str(command);
            return Ok(());
        }
        let memory = self
            .memory
            .try_sibling(command.len())
            .map_err(AccountingError::from)?;
        let mut replacement = String::new();
        replacement
            .try_reserve_exact(command.len())
            .map_err(AccountingError::Allocation)?;
        if replacement.capacity() > command.len() {
            return Err(ResultRenderError::ResourceLimit(
                "allocator exceeded admitted command capacity".to_owned(),
            )
            .into());
        }
        let old_bytes = self.command.capacity();
        replacement.push_str(command);
        let old = std::mem::replace(&mut self.command, replacement);
        drop(old);
        self.memory.shrink_to(self.memory.bytes() - old_bytes);
        self.memory.absorb(memory);
        Ok(())
    }

    #[doc(hidden)]
    /// Records the object identifiers behind a rendered result column.
    ///
    /// # Errors
    /// Returns a resource error if the identities cannot be admitted.
    pub fn try_set_object_oids(
        &mut self,
        column: usize,
        oids: Vec<Option<u32>>,
    ) -> Result<(), C::Error> {
        let bytes = retained::mul(oids.capacity(), size_of::<Option<u32>>())?;
        let memory = self
            .memory
            .try_sibling(bytes)
            .map_err(AccountingError::from)?;
        self.push_object_oids(column, oids, memory)
    }

    fn push_object_oids(
        &mut self,
        column: usize,
        oids: Vec<Option<u32>>,
        memory: RequestMemoryReservation,
    ) -> Result<(), C::Error> {
        self.reserve_binary_metadata_slot()?;
        self.binary_metadata
            .push(BinaryMetadata::ObjectOids { column, oids });
        self.memory.absorb(memory);
        Ok(())
    }

    fn reserve_binary_metadata_slot(&mut self) -> Result<(), C::Error> {
        if self.binary_metadata.capacity() == 0 {
            let (metadata, memory) = allocation::try_reserve_vec(1, &self.memory)?;
            self.binary_metadata = metadata;
            self.memory.absorb(memory);
            return Ok(());
        }
        allocation::grow_vec(&mut self.binary_metadata, 1, &mut self.memory).map_err(Into::into)
    }

    fn try_extend_real_nan_bits(
        &mut self,
        count: usize,
        bits: impl Iterator<Item = RealNan>,
    ) -> Result<(), C::Error> {
        if count == 0 {
            return Ok(());
        }
        if let Some(BinaryMetadata::RealNaNs(retained)) = self.binary_metadata.first_mut() {
            allocation::grow_vec(retained, count, &mut self.memory)?;
            retained.extend(bits);
        } else {
            let (mut retained, memory) = allocation::try_reserve_vec(count, &self.memory)?;
            self.reserve_binary_metadata_slot()?;
            retained.extend(bits);
            self.binary_metadata
                .insert(0, BinaryMetadata::RealNaNs(retained));
            self.memory.absorb(memory);
        }
        Ok(())
    }

    #[doc(hidden)]
    /// Records columns whose evaluator carrier needs PostgreSQL array text output.
    ///
    /// # Errors
    /// Returns a resource error when the column directory cannot be admitted.
    pub fn try_set_postgres_array_text_columns(
        &mut self,
        columns: &[usize],
    ) -> Result<(), C::Error> {
        if columns.is_empty() {
            return Ok(());
        }
        let (mut retained, memory) = allocation::try_reserve_vec(columns.len(), &self.memory)?;
        retained.extend_from_slice(columns);
        self.postgres_array_text_columns = retained;
        self.memory.absorb(memory);
        Ok(())
    }

    /// # Errors
    /// Returns cancellation or a deadline error without publishing a result.
    pub fn finish(mut self) -> Result<QueryResult, C::Error> {
        self.controls.check_interruption()?;
        let temporal = if self.columns.iter().any(|column| {
            u32::try_from(column.type_oid)
                .ok()
                .and_then(|array_oid| self.controls.builtin_array_element_oid(array_oid))
                .is_some()
        }) {
            let temporal = self.controls.temporal_session();
            if let Some(snapshot) = &temporal {
                self.memory
                    .try_grow(rendering::context_bytes(snapshot)?)
                    .map_err(AccountingError::from)?;
            }
            temporal
        } else {
            None
        };
        Ok(QueryResult {
            payload: Arc::new(QueryResultPayload {
                columns: self.columns,
                rows: self.rows,
                command: self.command,
                returns_rows: self.returns_rows,
                binary_metadata: self.binary_metadata,
                postgres_array_text_columns: self.postgres_array_text_columns,
                temporal,
                memory: self.memory,
            }),
            exposure: None,
        })
    }
}

/// An owner-preserving row transfer. Borrowed rows remain admitted through its last clone.
#[derive(Debug, Clone)]
pub struct OwnedQueryRows {
    result: QueryResult,
}

impl OwnedQueryRows {
    /// Borrows the retained rows.
    #[must_use]
    pub fn as_slice(&self) -> &[Vec<Value>] {
        self.result.rows()
    }

    /// The number of retained rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.result.row_count()
    }

    /// Whether this owner retains no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.result.rows().is_empty()
    }
}
