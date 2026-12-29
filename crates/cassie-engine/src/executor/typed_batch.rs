//! Private typed transport for the selected scan/filter/projection contract.

use std::mem::size_of;
use std::sync::Arc;

use super::QueryError;
use crate::types::{ColumnName, DataType, Value};
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
use cassie_runtime::CassieError;

mod aggregate_inputs;
mod bound;
pub(super) use aggregate_inputs::IntegerMemo;
pub(crate) use cassie_executor::typed_batch::capability;
mod column;
pub(crate) mod dimension;

mod integer_filter;
mod integer_lanes;
pub(crate) mod join;
mod native_scalar;
mod operations;
pub(crate) use operations::ChunkVisit;
pub(crate) use operations::Program;
pub(crate) mod relational;
pub(crate) use cassie_executor::typed_batch::relational_diagnostics;
#[cfg(test)]
pub(crate) mod input_work;
pub(crate) mod row_bridge;
#[cfg(test)]
mod row_bridge_tests;
pub(crate) mod scalar;
#[cfg(test)]
mod tests;

pub(crate) use column::{Cell, Column, Lanes};

type Schema = Vec<(ColumnName, DataType)>;

#[derive(Debug, Clone)]
pub(crate) struct TypedBatch {
    schema: Arc<Accounted<Schema>>,
    columns: Arc<Accounted<Vec<Column>>>,
    domain: usize,
    selection: Option<Arc<Accounted<Vec<usize>>>>,
}

impl TypedBatch {
    /// Only complete, owned columns are eligible for retention. Slices,
    /// gathered rows and encoded backing can outlive the input's own charge.
    pub(crate) fn finished_bytes(
        &self,
        controls: &QueryExecutionControls,
    ) -> Option<(usize, usize)> {
        if self.selection.is_some()
            || !self.schema.shares_tracker(controls)
            || !self.columns.shares_tracker(controls)
        {
            return None;
        }
        let initial = self
            .schema
            .accounted_bytes()
            .checked_add(self.columns.accounted_bytes())?;
        let names = self.schema().len().checked_mul(2 * size_of::<usize>())?;
        self.columns
            .get()
            .iter()
            .try_fold((initial, names), |(bytes, spare), column| {
                let (owned, extra) = column.finished_bytes(controls)?;
                Some((bytes.checked_add(owned)?, spare.checked_add(extra)?))
            })
    }

    /// The charge still borrowed by a qualified view after dropping the
    /// original batch's name and column directories.
    pub(crate) fn retained_column_bytes(&self, finished_bytes: usize) -> usize {
        finished_bytes - self.schema.accounted_bytes() - self.columns.accounted_bytes()
    }

    pub(crate) fn from_columns(
        controls: &QueryExecutionControls,
        schema: &[(ColumnName, DataType)],
        values: &[Vec<Value>],
        domain: usize,
        selection: Option<&[usize]>,
    ) -> Result<Self, QueryError> {
        if schema.len() != values.len() || values.iter().any(|values| values.len() != domain) {
            return Err(invalid("schema, column count and domain disagree"));
        }
        check_selection(domain, selection)?;
        let _memory = controls.reserve_query_memory(mul(values.len(), size_of::<Column>())?)?;
        let mut columns = Vec::with_capacity(values.len());
        for ((_, data_type), values) in schema.iter().zip(values) {
            // `from_views` checks the deadline once for the whole batch.
            check_cancellation(controls)?;
            columns.push(Column::from_batch_values(controls, data_type, values)?);
        }
        Self::from_views(controls, schema, &columns, domain, selection)
    }

    pub(crate) fn from_views(
        controls: &QueryExecutionControls,
        schema: &[(ColumnName, DataType)],
        columns: &[Column],
        domain: usize,
        selection: Option<&[usize]>,
    ) -> Result<Self, QueryError> {
        check_controls(controls)?;
        check_selection(domain, selection)?;
        if schema.len() != columns.len()
            || schema.iter().zip(columns).any(|((_, data_type), column)| {
                column.len() != domain || column.data_type() != data_type
            })
        {
            return Err(invalid("schema, column type and domain disagree"));
        }
        let schema_bytes = schema.iter().try_fold(
            owner_bytes::<Schema>(mul(schema.len(), size_of::<(ColumnName, DataType)>())?)?,
            |bytes, (name, data_type)| {
                add(bytes, add(name.len(), data_type_clone_bytes(data_type)?)?)
            },
        )?;
        let schema = Arc::new(Accounted::try_new(controls, schema_bytes, || {
            schema.to_vec()
        })?);
        let columns = Arc::new(Accounted::try_new(
            controls,
            owner_bytes::<Vec<Column>>(mul(columns.len(), size_of::<Column>())?)?,
            || columns.to_vec(),
        )?);
        let selection = selection
            .map(|selection| shared_map(controls, selection))
            .transpose()?;
        check_controls(controls)?;
        Ok(Self {
            schema,
            columns,
            domain,
            selection,
        })
    }

    /// The same lanes under new column names, given in column order.
    pub(crate) fn renamed(
        &self,
        controls: &QueryExecutionControls,
        names: Vec<String>,
    ) -> Result<Self, QueryError> {
        if names.len() != self.schema().len() {
            return Err(invalid("renamed schema width differs from the batch"));
        }
        let schema = names
            .into_iter()
            .zip(self.schema())
            .map(|(name, (_, data_type))| (name.into(), data_type.clone()))
            .collect::<Vec<_>>();
        Self::from_views(
            controls,
            &schema,
            self.columns.get(),
            self.domain,
            self.selection
                .as_ref()
                .map(|selection| selection.get().as_slice()),
        )
    }

    #[cfg(test)]
    pub(crate) fn retained_by_consumer(&self) -> bool {
        Arc::strong_count(&self.columns) > 1
    }

    pub(crate) fn len(&self) -> usize {
        self.selection
            .as_ref()
            .map_or(self.domain, |selection| selection.get().len())
    }

    pub(crate) fn schema(&self) -> &[(ColumnName, DataType)] {
        self.schema.get()
    }

    pub(crate) fn slice(
        &self,
        controls: &QueryExecutionControls,
        start: usize,
        len: usize,
    ) -> Result<Self, QueryError> {
        if start.checked_add(len).is_none_or(|end| end > self.len()) {
            return Err(invalid("batch slice is outside logical domain"));
        }
        if start == 0 && len == self.len() {
            check_controls(controls)?;
            return Ok(self.clone());
        }
        if let Some(selection) = &self.selection {
            return Self::from_views(
                controls,
                self.schema(),
                self.columns.get(),
                self.domain,
                Some(&selection.get()[start..start + len]),
            );
        }
        let _memory =
            controls.reserve_query_memory(mul(self.columns.get().len(), size_of::<Column>())?)?;
        let columns = self
            .columns
            .get()
            .iter()
            .map(|column| column.slice(controls, start, len))
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_views(controls, self.schema(), &columns, len, None)
    }

    // Joins resolve each input for every match. Inlining lets the caller hoist batch invariants.
    #[inline]
    pub(crate) fn position(&self, lane: usize) -> Result<usize, QueryError> {
        if lane >= self.len() {
            return Err(invalid("logical lane is outside batch"));
        }
        Ok(self
            .selection
            .as_ref()
            .map_or(lane, |selection| selection.get()[lane]))
    }

    /// Direct lanes for stored column `column`, when it has a resolvable
    /// shape; read them at [`Self::position`] of a lane.
    pub(crate) fn lanes(&self, column: usize) -> Option<Lanes<'_>> {
        self.columns.get().get(column)?.lanes()
    }

    pub(crate) fn cell(&self, column: usize, lane: usize) -> Result<Cell<'_>, QueryError> {
        self.columns
            .get()
            .get(column)
            .ok_or_else(|| invalid("column is outside schema"))?
            .cell(self.position(lane)?)
    }

    #[cfg(test)]
    pub(crate) fn value(&self, column: usize, lane: usize) -> Result<Value, QueryError> {
        self.cell(column, lane).map(Cell::to_owned)
    }
}

fn check_selection(domain: usize, selection: Option<&[usize]>) -> Result<(), QueryError> {
    if selection.is_some_and(|selection| selection.iter().any(|position| *position >= domain)) {
        return Err(invalid("selection is outside base domain"));
    }
    Ok(())
}

pub(super) fn shared_map(
    controls: &QueryExecutionControls,
    positions: &[usize],
) -> Result<Arc<Accounted<Vec<usize>>>, QueryError> {
    Ok(Arc::new(Accounted::try_new(
        controls,
        owner_bytes::<Vec<usize>>(mul(positions.len(), size_of::<usize>())?)?,
        || positions.to_vec(),
    )?))
}

pub(super) fn owner_bytes<T>(heap: usize) -> Result<usize, CassieError> {
    add(
        add(size_of::<Accounted<T>>(), 2 * size_of::<usize>())?,
        heap,
    )
}

pub(super) fn invalid(message: &str) -> QueryError {
    QueryError::General(format!("invalid typed batch: {message}"))
}

/// Per-lane interruption check for typed operator loops: cancellation on
/// every lane, the deadline when [`QueryExecutionControls::deadline_due`].
/// Inlined so that a lane with nothing signaled and no deadline due costs one
/// atomic load and a compare.
#[inline]
pub(super) fn check_lane_controls(
    controls: &QueryExecutionControls,
    lane: usize,
) -> Result<(), QueryError> {
    if controls.cancellation_signaled() || controls.deadline_due(lane) {
        lane_interruption(controls, lane)
    } else {
        Ok(())
    }
}

#[cold]
fn lane_interruption(controls: &QueryExecutionControls, lane: usize) -> Result<(), QueryError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled.into());
    }
    #[cfg(test)]
    if controls.deadline_due(lane) {
        row_bridge_tests::record_clock();
    }
    if controls.deadline_due(lane) && controls.is_timed_out() {
        Err(CassieError::DeadlineExceeded.into())
    } else {
        Ok(())
    }
}

/// Cancellation only, for work bounded by one batch whose operator checks the
/// deadline for the batch.
pub(super) fn check_cancellation(controls: &QueryExecutionControls) -> Result<(), QueryError> {
    if controls.is_canceled() {
        Err(CassieError::QueryCanceled.into())
    } else {
        Ok(())
    }
}

pub(super) fn check_controls(controls: &QueryExecutionControls) -> Result<(), QueryError> {
    if controls.is_canceled() {
        return Err(CassieError::QueryCanceled.into());
    }
    #[cfg(test)]
    row_bridge_tests::record_clock();
    if controls.is_timed_out() {
        Err(CassieError::DeadlineExceeded.into())
    } else {
        Ok(())
    }
}

impl TypedBatch {
    pub(crate) fn column_index(&self, name: &str) -> Option<usize> {
        self.schema()
            .iter()
            .position(|(column, _)| column == name)
            .or_else(|| {
                let reference = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
                let candidates = reference.row_lookup_candidates();
                self.schema()
                    .iter()
                    .position(|(column, _)| candidates.iter().any(|candidate| candidate == column))
            })
    }
}

pub(super) fn admitted<T>(
    value: T,
    memory: cassie_runtime::controls::QueryMemoryReservation,
) -> Accounted<T> {
    Accounted::from_admitted(value, memory)
}
