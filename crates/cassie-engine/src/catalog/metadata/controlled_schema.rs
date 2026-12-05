use std::{cell::RefCell, collections::HashMap, mem::size_of, sync::Arc};

use parking_lot::RwLock;

use crate::catalog::FieldMeta;
use crate::types::Schema;

use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};

use super::{name_matches, CassieError, Catalog, CollectionSchema, DataType};

struct AnalyticalOutputSchema {
    schemas: *const RwLock<HashMap<String, CollectionSchema>>,
    schema: CollectionSchema,
}

thread_local! {
    static ANALYTICAL_OUTPUT_SCHEMA: RefCell<Option<AnalyticalOutputSchema>> = const { RefCell::new(None) };
}

struct RestoreAnalyticalOutputSchema(Option<AnalyticalOutputSchema>);

impl Drop for RestoreAnalyticalOutputSchema {
    fn drop(&mut self) {
        let previous = self.0.take();
        ANALYTICAL_OUTPUT_SCHEMA.with(|slot| slot.replace(previous));
    }
}

impl Catalog {
    /// Installs one verified physical descriptor for synchronous analytical dispatch.
    /// Catalog aliases share the schema store identity. Lookup is restricted to
    /// the exact internal collection key and never updates the shared catalog.
    pub(crate) fn with_analytical_output_schema<T, E>(
        &self,
        collection: String,
        schema: Schema,
        controls: &QueryExecutionControls,
        execute: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<CassieError>,
    {
        let bytes = schema_bytes(
            &collection,
            schema.fields.len(),
            schema
                .fields
                .iter()
                .map(|field| (field.name.as_str(), &field.data_type)),
        )?;
        let _memory = controls.reserve_query_memory(bytes)?;
        let schema = CollectionSchema {
            collection,
            fields: schema
                .fields
                .into_iter()
                .map(|field| FieldMeta::declared(field.name, field.data_type, true, Some(1.0)))
                .collect(),
        };
        let previous = ANALYTICAL_OUTPUT_SCHEMA.with(|slot| {
            slot.replace(Some(AnalyticalOutputSchema {
                schemas: Arc::as_ptr(&self.schemas),
                schema,
            }))
        });
        let _restore = RestoreAnalyticalOutputSchema(previous);
        execute()
    }

    pub(in crate::catalog) fn inspect_analytical_output_schema<T>(
        &self,
        collection: &str,
        inspect: impl FnOnce(&CollectionSchema) -> T,
    ) -> Option<T> {
        ANALYTICAL_OUTPUT_SCHEMA.with(|slot| {
            let selected = slot.borrow();
            let selected = selected.as_ref().filter(|selected| {
                std::ptr::eq(selected.schemas, Arc::as_ptr(&self.schemas))
                    && selected.schema.collection == collection
            })?;
            Some(inspect(&selected.schema))
        })
    }

    pub(crate) fn contains_declared_stored_field(&self, collection: &str, field: &str) -> bool {
        if let Some(contains) = self.inspect_analytical_output_schema(collection, |schema| {
            schema.fields.iter().any(|entry| entry.name == field)
        }) {
            return contains;
        }
        let schemas = self.schemas.read();
        schemas
            .get(collection)
            .or_else(|| {
                schemas
                    .iter()
                    .find(|(stored, _)| name_matches(stored, collection))
                    .map(|(_, schema)| schema)
            })
            .is_some_and(|schema| schema.fields.iter().any(|entry| entry.name == field))
    }

    pub(crate) fn clone_schema_with_controls(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(Option<CollectionSchema>, Option<QueryMemoryReservation>), CassieError> {
        if let Some(schema) = self.inspect_analytical_output_schema(collection, |schema| {
            retain_schema_clone(schema, controls)
        }) {
            return schema;
        }
        let schemas = self.schemas.read();
        if let Some(schema) = schemas.get(collection).or_else(|| {
            schemas
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, schema)| schema)
        }) {
            return retain_schema_clone(schema, controls);
        }
        drop(schemas);
        let views = self.views.read();
        let Some(view) = views.get(collection).or_else(|| {
            views
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, view)| view)
        }) else {
            return Ok((None, None));
        };
        let bytes = schema_bytes(
            &view.name,
            view.schema.fields.len(),
            view.schema
                .fields
                .iter()
                .map(|field| (field.name.as_str(), &field.data_type)),
        )?;
        let memory = controls.reserve_query_memory(bytes)?;
        Ok((
            Some(view_schema_to_collection_schema(&view.name, &view.schema)),
            Some(memory),
        ))
    }
}

fn retain_schema_clone(
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<(Option<CollectionSchema>, Option<QueryMemoryReservation>), CassieError> {
    let bytes = schema_bytes(
        &schema.collection,
        schema.fields.len(),
        schema
            .fields
            .iter()
            .map(|field| (field.name.as_str(), &field.data_type)),
    )?;
    let memory = controls.reserve_query_memory(bytes)?;
    Ok((Some(schema.clone()), Some(memory)))
}

fn schema_bytes<'a>(
    collection: &str,
    field_count: usize,
    mut fields: impl Iterator<Item = (&'a str, &'a DataType)>,
) -> Result<usize, CassieError> {
    let inline = field_count
        .checked_mul(size_of::<FieldMeta>())
        .and_then(|bytes| bytes.checked_add(size_of::<CollectionSchema>()))
        .and_then(|bytes| bytes.checked_add(collection.len()))
        .ok_or_else(overflow)?;
    fields.try_fold(inline, |bytes, (name, data_type)| {
        let type_bytes = data_type_heap_bytes(data_type)?;
        bytes
            .checked_add(name.len())
            .and_then(|bytes| bytes.checked_add(type_bytes))
            .ok_or_else(overflow)
    })
}

fn data_type_heap_bytes(data_type: &DataType) -> Result<usize, CassieError> {
    match data_type {
        DataType::Array(inner) => size_of::<DataType>()
            .checked_add(data_type_heap_bytes(inner)?)
            .ok_or_else(overflow),
        _ => Ok(0),
    }
}

fn overflow() -> CassieError {
    CassieError::ResourceLimit("controlled catalog schema accounting overflow".to_owned())
}

pub(super) fn view_schema_to_collection_schema(name: &str, schema: &Schema) -> CollectionSchema {
    CollectionSchema {
        collection: name.to_string(),
        fields: schema
            .fields
            .iter()
            .map(|field| FieldMeta {
                name: field.name.clone(),
                data_type: field.data_type.clone(),
                domain: None,
                is_indexed: false,
                boost: None,
            })
            .collect(),
    }
}
