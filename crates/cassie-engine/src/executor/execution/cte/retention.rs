//! Retained plain CTE rows and independently admitted copies.
use crate::types::ColumnName;
use std::mem::size_of;
use std::ops::{Deref, DerefMut};

#[cfg(test)]
use super::retention_tests;
use super::{check_timeout, BatchRow, CteRows, QueryError, Value};
use crate::types::FieldSchema;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};

pub(super) fn allocation(error: &std::collections::TryReserveError) -> QueryError {
    cassie_runtime::CassieError::ResourceLimit(format!("unable to retain CTE backing: {error}"))
        .into()
}

pub(super) fn row_bytes(row: &Vec<(ColumnName, Value)>) -> Result<usize, QueryError> {
    row.iter().try_fold(
        mul(row.capacity(), size_of::<(ColumnName, Value)>())?,
        |bytes, (_, value)| Ok(add(bytes, value_clone_bytes(value)?)?),
    )
}

pub(super) fn rows_bytes(rows: &CteRows) -> Result<usize, QueryError> {
    rows.iter().try_fold(
        mul(rows.capacity(), size_of::<Vec<(ColumnName, Value)>>())?,
        |bytes, row| Ok(add(bytes, row_bytes(row)?)?),
    )
}

pub(super) fn fields_bytes(fields: &Vec<FieldSchema>) -> Result<usize, QueryError> {
    fields.iter().try_fold(
        mul(fields.capacity(), size_of::<FieldSchema>())?,
        |bytes, field| {
            Ok(add(
                bytes,
                add(
                    field.name.capacity(),
                    data_type_clone_bytes(&field.data_type)?,
                )?,
            )?)
        },
    )
}

pub(super) struct RetainedRows {
    pub(super) rows: CteRows,
    pub(super) memory: QueryMemoryReservation,
    /// The column names that [`Self::rename`] made, which the rows share.
    name_bytes: usize,
}

impl Deref for RetainedRows {
    type Target = CteRows;
    fn deref(&self) -> &CteRows {
        &self.rows
    }
}
impl DerefMut for RetainedRows {
    fn deref_mut(&mut self) -> &mut CteRows {
        &mut self.rows
    }
}

impl RetainedRows {
    pub(super) fn from_output(
        rows: Vec<BatchRow>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        check_timeout(controls)?;
        let _input_slots =
            controls.reserve_query_memory(mul(rows.capacity(), size_of::<BatchRow>())?)?;
        let mut retained = AccountedVec::try_new(controls)?;
        for row in rows {
            check_timeout(controls)?;
            let bytes = row.plain_entries_bytes()?;
            retained.try_push_with(bytes, || row.into_entries())?;
        }
        check_timeout(controls)?;
        let (rows, memory) = retained.into_parts();
        Ok(Self {
            rows,
            memory,
            name_bytes: 0,
        })
    }

    pub(super) fn copy(
        rows: &CteRows,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        check_timeout(controls)?;
        let memory = controls.reserve_query_memory(rows_bytes(rows)?)?;
        let mut copied = Vec::new();
        copied
            .try_reserve_exact(rows.len())
            .map_err(|error| allocation(&error))?;
        for row in rows {
            check_timeout(controls)?;
            copied.push(row.clone());
            #[cfg(test)]
            retention_tests::after_copy_row();
        }
        check_timeout(controls)?;
        Ok(Self {
            rows: copied,
            memory,
            name_bytes: 0,
        })
    }

    pub(super) fn append(
        &mut self,
        new: &CteRows,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        check_timeout(controls)?;
        let slot = size_of::<Vec<(ColumnName, Value)>>();
        let added = new.iter().try_fold(0, |bytes, row| {
            Ok::<_, QueryError>(add(bytes, row_bytes(row)?)?)
        })?;
        self.memory.try_grow(added)?;
        let needed = add(self.rows.len(), new.len())?;
        let old = self.rows.capacity();
        if needed > old {
            // The capacity grows by a share of itself, so that a recursion of many
            // small steps does not move its rows in each one. The old and the new
            // slots exist at the same time until the rows have moved.
            let grown = needed.max(add(old, old / 2)?);
            self.memory.try_grow(mul(grown, slot)?)?;
            self.rows
                .try_reserve_exact(grown - self.rows.len())
                .map_err(|error| allocation(&error))?;
            let released = add(old, grown.saturating_sub(self.rows.capacity()))?;
            self.memory
                .shrink_to(self.memory.bytes().saturating_sub(mul(released, slot)?));
        }
        for row in new {
            check_timeout(controls)?;
            self.rows.push(row.clone());
            #[cfg(test)]
            retention_tests::after_copy_row();
        }
        Ok(())
    }

    pub(super) fn rename(
        mut self,
        aliases: &[String],
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        if aliases.is_empty() || aliases.iter().any(|alias| alias == "*") {
            return Ok(self);
        }
        let name_bytes = aliases.iter().try_fold(0, |bytes, alias| {
            add(bytes, ColumnName::text_bytes(alias.len()))
        })?;
        self.memory.try_grow(name_bytes)?;
        self.name_bytes = name_bytes;
        let names = aliases.iter().map(ColumnName::from).collect::<Vec<_>>();
        for row in &mut self.rows {
            check_timeout(controls)?;
            for ((name, _), alias) in row.iter_mut().zip(&names) {
                name.clone_from(alias);
            }
        }
        self.release_spare()?;
        Ok(self)
    }

    fn release_spare(&mut self) -> Result<(), QueryError> {
        self.memory
            .shrink_to(add(rows_bytes(&self.rows)?, self.name_bytes)?);
        Ok(())
    }
}

pub(super) fn serialization_scratch(rows: &CteRows) -> Result<usize, QueryError> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("CTE serializer byte overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    rows.iter().try_fold(0, |maximum, row| {
        let mut counter = Counter(0);
        serde_json::to_writer(&mut counter, row).map_err(|error| {
            cassie_runtime::CassieError::ResourceLimit(format!(
                "unable to estimate CTE serialization: {error}"
            ))
        })?;
        Ok(maximum.max(mul(counter.0, 2)?.max(128)))
    })
}

/// Existing initial row bodies plus backing/scratch still live at source handoff.
pub(super) fn source_backing_bytes(
    rows: &Vec<BatchRow>,
    fields: &Vec<FieldSchema>,
    serializer: usize,
) -> Result<usize, QueryError> {
    let count = rows.len();
    let mut bytes = add(
        mul(add(rows.capacity(), count)?, size_of::<BatchRow>())?,
        add(
            mul(
                count.div_ceil(crate::executor::batch::DEFAULT_BATCH_SIZE),
                2 * size_of::<super::super::Batch>(),
            )?,
            add(
                fields_bytes(fields)?,
                add(
                    serializer,
                    size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>(),
                )?,
            )?,
        )?,
    )?;
    let mut names = 0;
    for row in rows {
        bytes = add(bytes, row.unleased_body_bytes()?)?;
        names = names.max(name_scratch_bytes(row.entries())?);
    }
    bytes = add(bytes, names)?;
    Ok(bytes)
}

/// Parsing one row's names for a lookup or for text-field inference. The rows
/// of a CTE share their names, so the widest row bounds every row.
pub(super) fn name_scratch_bytes(row: &[(ColumnName, Value)]) -> Result<usize, QueryError> {
    let names = row
        .iter()
        .try_fold(0, |bytes, (name, _)| add(bytes, name.len()))?;
    Ok(add(
        512,
        add(
            mul(names, 64)?,
            mul(row.len(), 16 * size_of::<(String, usize)>())?,
        )?,
    )?)
}
