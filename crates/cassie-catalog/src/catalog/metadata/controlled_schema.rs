use std::{cell::RefCell, mem::size_of};

use crate::FieldMeta;
use cassie_core::types::Schema;

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

use super::{name_matches, Catalog, CollectionSchema, DataType};
use cassie_runtime::CassieError;

pub struct AnalyticalOutputSchema {
    schemas: *const (),
    schema: CollectionSchema,
    _memory: QueryMemoryReservation,
}

impl AnalyticalOutputSchema {
    #[must_use]
    pub fn collection(&self) -> &str {
        &self.schema.collection
    }

    /// Makes this admitted descriptor available to synchronous dispatch.
    pub fn dispatch<T>(self, execute: impl FnOnce() -> T) -> T {
        let previous = ANALYTICAL_OUTPUT_SCHEMA.with(|slot| slot.replace(Some(self)));
        let _restore = RestoreAnalyticalOutputSchema(previous);
        execute()
    }
}

thread_local! {
    static ANALYTICAL_OUTPUT_SCHEMA: RefCell<Option<AnalyticalOutputSchema>> = const { RefCell::new(None) };
}

struct RestoreAnalyticalOutputSchema(Option<AnalyticalOutputSchema>);

impl Drop for RestoreAnalyticalOutputSchema {
    fn drop(&mut self) {
        let previous = self.0.take();
        drop(ANALYTICAL_OUTPUT_SCHEMA.with(|slot| slot.replace(previous)));
    }
}

impl Catalog {
    /// Admits the existing catalog schema once its exact internal key and fields match
    /// the physical descriptor in the statement snapshot. Named type metadata remains
    /// catalog-owned; the query owns and charges the normal controlled schema clone.
    ///
    /// # Errors
    /// Returns interruption or resource-limit errors while admitting the controlled clone.
    pub fn admit_analytical_output_schema<'a>(
        &self,
        collection: &str,
        fields: impl Iterator<Item = (&'a str, &'a DataType)>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<AnalyticalOutputSchema>, CassieError> {
        controls.check_interruption()?;
        let captured = self
            .inspect_matching_analytical_schema(collection, fields, |schema| {
                clone_admitted_schema(schema, controls)
            })
            .transpose()?;
        controls.check_interruption()?;
        Ok(captured.map(|(schema, memory)| AnalyticalOutputSchema {
            schemas: self.state.schemas().backing_identity(),
            schema,
            _memory: memory,
        }))
    }

    pub fn analytical_output_schema_matches<'a>(
        &self,
        collection: &str,
        fields: impl Iterator<Item = (&'a str, &'a DataType)>,
    ) -> bool {
        self.inspect_matching_analytical_schema(collection, fields, |_| ())
            .is_some()
    }

    fn inspect_matching_analytical_schema<'a, T>(
        &self,
        collection: &str,
        fields: impl Iterator<Item = (&'a str, &'a DataType)>,
        inspect: impl FnOnce(&CollectionSchema) -> T,
    ) -> Option<T> {
        let schemas = self.state.schemas().read();
        let schema = schemas.get(collection)?;
        let mut active = fields;
        let matches = schema.fields.iter().all(|field| {
            active.next().is_some_and(|(name, data_type)| {
                name == field.name && matches_declared_field(field, data_type)
            })
        }) && active.next().is_none();
        matches.then(|| inspect(schema))
    }

    pub(in crate::catalog) fn inspect_analytical_output_schema<T>(
        &self,
        collection: &str,
        inspect: impl FnOnce(&CollectionSchema) -> T,
    ) -> Option<T> {
        ANALYTICAL_OUTPUT_SCHEMA.with(|slot| {
            let selected = slot.borrow();
            let selected = selected.as_ref().filter(|selected| {
                std::ptr::eq(selected.schemas, self.state.schemas().backing_identity())
                    && selected.schema.collection == collection
            })?;
            Some(inspect(&selected.schema))
        })
    }

    #[must_use]
    pub fn contains_declared_stored_field(&self, collection: &str, field: &str) -> bool {
        self.inspect_collection_schema(collection, |schema| {
            schema.fields.iter().any(|entry| entry.name == field)
        })
        .unwrap_or(false)
    }

    /// Inspect a declared schema without allocating a snapshot or admitting a clone.
    /// The callback returns before this method releases the catalog read guard.
    pub fn inspect_collection_schema<T>(
        &self,
        collection: &str,
        inspect: impl Fn(&CollectionSchema) -> T,
    ) -> Option<T> {
        if let Some(selected) = self.inspect_analytical_output_schema(collection, &inspect) {
            return Some(selected);
        }
        let schemas = self.state.schemas().read();
        schemas
            .get(collection)
            .or_else(|| {
                schemas
                    .iter()
                    .find(|(stored, _)| name_matches(stored, collection))
                    .map(|(_, schema)| schema)
            })
            .map(inspect)
    }

    /// Clones a collection schema under query accounting controls.
    ///
    /// # Errors
    /// Returns interruption or resource-limit errors while admitting the clone.
    pub fn clone_schema_with_controls(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(Option<CollectionSchema>, Option<QueryMemoryReservation>), CassieError> {
        if let Some(schema) = self.inspect_analytical_output_schema(collection, |schema| {
            retain_schema_clone(schema, controls)
        }) {
            return schema;
        }
        let schemas = self.state.schemas().read();
        if let Some(schema) = schemas.get(collection).or_else(|| {
            schemas
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, schema)| schema)
        }) {
            return retain_schema_clone(schema, controls);
        }
        drop(schemas);
        let views = self.state.objects().views.read();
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

// Reuse the catalog's already normalized type instead of constructing another
// domain or composite descriptor from newly decoded storage metadata.
fn matches_declared_field(field: &FieldMeta, declared: &DataType) -> bool {
    match (declared, &field.data_type) {
        (DataType::Domain(domain), published) => {
            field.domain.as_ref() == Some(domain) && published == declared.flattened()
        }
        (DataType::Composite(stored), DataType::Composite(published))
            if stored
                .fields
                .iter()
                .any(|entry| entry.data_type.domain().is_some()) =>
        {
            field.domain.is_none()
                && stored.oid == published.oid
                && stored.array_oid == published.array_oid
                && stored.revision == published.revision
                && stored.name == published.name
                && stored.qualified_name == published.qualified_name
                && stored.dropped_positions == published.dropped_positions
                && stored.fields.len() == published.fields.len()
                && stored
                    .fields
                    .iter()
                    .zip(&published.fields)
                    .all(|(stored, published)| {
                        stored.name == published.name
                            && stored.data_type.flattened() == &published.data_type
                    })
        }
        (stored, published) => field.domain.is_none() && stored == published,
    }
}

fn retain_schema_clone(
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<(Option<CollectionSchema>, Option<QueryMemoryReservation>), CassieError> {
    let (schema, memory) = clone_admitted_schema(schema, controls)?;
    Ok((Some(schema), Some(memory)))
}

fn clone_admitted_schema(
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<(CollectionSchema, QueryMemoryReservation), CassieError> {
    let bytes = schema_bytes(
        &schema.collection,
        schema.fields.len(),
        schema
            .fields
            .iter()
            .map(|field| (field.name.as_str(), &field.data_type)),
    )?;
    let memory = controls.reserve_query_memory(bytes)?;
    Ok((schema.clone(), memory))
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
