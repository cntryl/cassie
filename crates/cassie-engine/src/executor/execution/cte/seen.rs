//! Existing recursive UNION identity, with admitted candidate and retained key backing.
use crate::types::semantic_index::KeyedSet;
use crate::types::ColumnName;
use std::mem::size_of;

#[cfg(test)]
use super::retention_tests;
use super::{check_timeout, row_signature, QueryError, RetainedRows, SemanticKey, Value};
use crate::executor::semantic::SemanticValue;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul, serialized_json_bytes};

pub(super) struct SeenRows<'fields> {
    fields: &'fields [crate::types::FieldSchema],
    keys: KeyedSet<SemanticKey>,
    memory: QueryMemoryReservation,
}

impl<'fields> SeenRows<'fields> {
    #[cfg(test)]
    pub(super) fn capacity_probe(&self) -> (usize, usize, usize) {
        let actual = self.keys.index_storage_bytes()
            + self
                .keys
                .iter()
                .map(SemanticKey::actual_retained_bytes_for_test)
                .sum::<usize>();
        (
            self.keys.capacity(),
            self.memory.bytes() + self.keys.index_storage_bytes(),
            actual,
        )
    }

    #[cfg(test)]
    pub(super) fn new(controls: &QueryExecutionControls) -> Result<Self, QueryError> {
        Self::new_typed(controls, &[])
    }

    pub(super) fn new_typed(
        controls: &QueryExecutionControls,
        fields: &'fields [crate::types::FieldSchema],
    ) -> Result<Self, QueryError> {
        Ok(Self {
            fields,
            keys: KeyedSet::new(Some(controls))?,
            memory: controls.reserve_query_memory(0)?,
        })
    }

    pub(super) fn insert(
        &mut self,
        row: &Vec<(ColumnName, Value)>,
        controls: &QueryExecutionControls,
    ) -> Result<bool, QueryError> {
        check_timeout(controls)?;
        let key_bytes = row.iter().try_fold(
            mul(row.len(), size_of::<SemanticValue>())?,
            |bytes, (_, value)| {
                let heap = match value {
                    Value::String(text) => text.len().max(27),
                    Value::Vector(vector) => mul(vector.values.len(), size_of::<u32>())?,
                    Value::Json(value) => mul(serialized_json_bytes(value)?, 2)?.max(128),
                    Value::Null | Value::Bool(_) | Value::Int64(_) | Value::Float64(_) => 0,
                    Value::Typed(typed) => typed.heap_bytes(),
                    Value::Array(_) => cassie_runtime::memory::retained::value_clone_bytes(value)?,
                };
                add(bytes, heap)
            },
        )?;
        // Integral FLOAT canonicalization/comparison can create a sequential formatter temporary.
        let _candidate_memory = controls.reserve_query_memory(add(key_bytes, 64)?)?;
        let key = row_signature(
            &TypedCteRow {
                row,
                fields: self.fields,
            },
            controls,
        )?;
        if self.keys.contains(&key) {
            return Ok(false);
        }
        self.memory.try_grow(key_bytes)?;
        self.keys.insert(key)?;
        check_timeout(controls)?;
        Ok(true)
    }

    pub(super) fn retain_unique(
        &mut self,
        rows: &mut RetainedRows,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        let mut failure = None;
        rows.rows.retain(|row| {
            if failure.is_some() {
                return false;
            }
            #[cfg(test)]
            let before = controls.current_query_memory_bytes();
            match self.insert(row, controls) {
                Ok(inserted) => {
                    #[cfg(test)]
                    if inserted {
                        retention_tests::observe_seen(
                            before,
                            controls.current_query_memory_bytes(),
                        );
                    }
                    inserted
                }
                Err(error) => {
                    failure = Some(error);
                    false
                }
            }
        });
        failure.map_or(Ok(()), Err)
    }
}

// Plain recursive working rows retain their declared fields in the CTE context.
// Borrow those fields for identity; do not copy or reinterpret document-looking TEXT.
struct TypedCteRow<'a> {
    row: &'a Vec<(ColumnName, Value)>,
    fields: &'a [crate::types::FieldSchema],
}
impl crate::executor::batch::RowAccess for TypedCteRow<'_> {
    fn get(&self, name: &str) -> Option<&Value> {
        crate::executor::batch::RowAccess::get(self.row, name)
    }
    fn entries(&self) -> &[(ColumnName, Value)] {
        self.row
    }
    fn entry_type(&self, index: usize) -> Option<&crate::types::DataType> {
        self.fields.get(index).map(|field| &field.data_type)
    }
}
