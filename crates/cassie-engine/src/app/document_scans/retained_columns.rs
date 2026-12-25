//! Reads across an ALTER TABLE that changed the visible descriptor after
//! the transaction captured its repeatable-read heap snapshot.

use super::super::Cassie;
use crate::types::DataType;
use cassie_runtime::accounted::json;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{AccountedDocument, QueryStorageRequest, RowDecode};
use std::mem::size_of;

pub(super) struct AddedColumns {
    values: Vec<(String, serde_json::Value)>,
    memory: QueryMemoryReservation,
}

impl AddedColumns {
    pub(super) fn for_snapshot(
        cassie: &Cassie,
        collection: &str,
        decode: &RowDecode,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, CassieError> {
        let Some(old) = cassie.midge.retained_row_schema(collection)? else {
            return Ok(None);
        };
        let current = cassie.midge.row_schema(collection)?;
        if old.relation_id != current.relation_id || old.schema_version == current.schema_version {
            return Ok(None);
        }
        let mut values = Vec::new();
        let mut memory = controls.reserve_query_memory(0)?;
        for field in current.fields.iter().filter(|field| !field.retired) {
            controls.check_interruption()?;
            if let Some(previous) = old.fields.iter().find(|old| old.field_id == field.field_id) {
                if !same_storage_type(&previous.data_type, &field.data_type) {
                    return Err(CassieError::Transaction {
                        kind: TransactionErrorKind::SerializationFailure,
                        message: format!(
                            "column '{}' changed type during REPEATABLE READ",
                            field.name
                        ),
                    });
                }
                continue;
            }
            if !reads_field(decode, &field.name) {
                continue;
            }
            let name = crate::sql::ColumnIdentifierPath::stored_field_key(&field.name);
            let Some(value) = cassie
                .catalog
                .get_constraint(collection, &name)
                .and_then(|constraint| constraint.default_value)
            else {
                continue;
            };
            memory.try_grow(add(
                size_of::<(String, serde_json::Value)>(),
                add(field.name.len(), json::retained_bytes(&value)?)?,
            )?)?;
            values
                .try_reserve_exact(1)
                .map_err(|error| CassieError::ResourceLimit(error.to_string()))?;
            values.push((field.name.clone(), value));
        }
        Ok((!values.is_empty()).then_some(Self { values, memory }))
    }

    pub(super) fn fill_missing(&self, payload: &mut serde_json::Value) {
        if let Some(object) = payload.as_object_mut() {
            for (column, value) in &self.values {
                if !object.contains_key(column) {
                    object.insert(column.clone(), value.clone());
                }
            }
        }
    }

    pub(super) fn restore(
        &self,
        document: &AccountedDocument,
        controls: &QueryExecutionControls,
    ) -> Result<AccountedDocument, CassieError> {
        let bytes = add(document.accounted_bytes(), mul(self.memory.bytes(), 2)?)?;
        AccountedDocument::try_build(&controls.storage_request(), bytes, || {
            let mut row = document.document().clone();
            self.fill_missing(&mut row.payload);
            Ok(row)
        })
        .map_err(CassieError::from)
    }
}

fn same_storage_type(previous: &DataType, current: &DataType) -> bool {
    match (previous, current) {
        // Enum labels can change while rows still store the same member IDs.
        (DataType::Enum(old), DataType::Enum(new)) => old.oid == new.oid,
        (DataType::Array(old), DataType::Array(new)) => same_storage_type(old, new),
        _ => previous == current,
    }
}

fn reads_field(decode: &RowDecode, field: &str) -> bool {
    match decode {
        RowDecode::Full => true,
        RowDecode::Projected(fields) | RowDecode::ProjectedHistorical(fields) => fields
            .iter()
            .any(|name| crate::sql::ColumnIdentifierPath::reference_matches_stored(name, field)),
    }
}
