//! What every row of one scan has in common, resolved once instead of per row:
//! the column names, their types, and how each column finds its stored value.

use std::mem::size_of;
use std::sync::Arc;

use super::conversion::accounting::{add, has_semantic_metadata, mul, value_heap};
use super::{field_data_type, json_to_typed_value, json_to_value};
use crate::executor::batch::{BatchRow, SharedShape};
use crate::types::row_identity::{is_identity_reference, ROW_IDENTITY_COLUMN};
use crate::types::{ColumnName, DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::memory::retained::data_type_clone_bytes;
use cassie_runtime::CassieError;
use cassie_storage::adapter::DocumentRef;

type Object = serde_json::Map<String, serde_json::Value>;

struct TemplateField {
    name: ColumnName,
    data_type: Option<DataType>,
    /// Stored spellings to try after `name`; none for a declared field.
    candidates: Vec<String>,
    /// A reference that does not parse reads as NULL.
    readable: bool,
}

pub(crate) struct RowTemplate {
    identity: ColumnName,
    fields: Vec<TemplateField>,
    /// A whole row follows its declared fields with every other stored key.
    whole: bool,
    declares_id: bool,
    shape: SharedShape,
    types: Option<Arc<Vec<DataType>>>,
    /// Resolves the type of an undeclared key when rows carry types.
    typed_schema: Option<CollectionSchema>,
}

impl RowTemplate {
    /// Rows with every declared field, then any other stored key.
    pub(crate) fn whole(schema: Option<&CollectionSchema>) -> Self {
        let fields = schema
            .into_iter()
            .flat_map(|schema| &schema.fields)
            // Schema names are already stored spellings. A quoted "_ID" is a
            // declared field, distinct from the exact physical key "_id".
            .filter(|field| field.name != ROW_IDENTITY_COLUMN)
            .map(|field| TemplateField {
                name: ColumnName::from(field.name.as_str()),
                data_type: Some(field.data_type.clone()),
                candidates: Vec::new(),
                readable: true,
            })
            .collect();
        Self::new(fields, true, schema)
    }

    /// USING reads the old columns by their stored slots. Reinterpreting a
    /// stored name as SQL can give it another column's type before hydration.
    pub(crate) fn for_using(schema: &CollectionSchema) -> Self {
        let mut rows = Self::whole(Some(schema));
        if let Some(types) = &mut rows.types {
            for (kind, field) in Arc::make_mut(types)[1..].iter_mut().zip(&rows.fields) {
                if let Some(declared) = &field.data_type {
                    kind.clone_from(declared);
                }
            }
        }
        rows
    }

    /// Rows with the declared fields `reads` accepts and no other stored key.
    pub(crate) fn declared(schema: &CollectionSchema, reads: impl Fn(&str) -> bool) -> Self {
        let mut rows = Self::whole(Some(schema));
        let mut keep = Vec::with_capacity(rows.fields.len() + 1);
        // The row's identity is its first slot.
        keep.push(true);
        keep.extend(rows.fields.iter().map(|field| reads(&field.name)));
        let mut slots = keep[1..].iter();
        rows.fields.retain(|_| slots.next() == Some(&true));
        if let Some(types) = &mut rows.types {
            let mut slots = keep.iter();
            Arc::make_mut(types).retain(|_| slots.next() == Some(&true));
        }
        rows.whole = false;
        rows
    }

    /// The stored names of the row's fields.
    pub(crate) fn stored_fields(&self) -> Vec<String> {
        std::iter::once(ROW_IDENTITY_COLUMN.to_owned())
            .chain(
                self.fields
                    .iter()
                    .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name)),
            )
            .collect()
    }

    /// The types of the row identity and then of each field, if rows carry types.
    pub(crate) fn data_types(&self) -> Option<&[DataType]> {
        self.types.as_deref().map(Vec::as_slice)
    }

    /// Rows with only the referenced `fields`, in that order.
    pub(crate) fn projected(fields: &[String], schema: Option<&CollectionSchema>) -> Self {
        let declares_id = schema.is_some_and(CollectionSchema::declares_id);
        let fields = fields
            .iter()
            .filter(|field| !is_identity_reference(field, declares_id))
            .map(|field| {
                let column = crate::sql::ColumnIdentifierPath::parse(field).ok();
                TemplateField {
                    name: ColumnName::from(field.as_str()),
                    data_type: field_data_type(schema, field).cloned(),
                    readable: column.is_some(),
                    candidates: column.map_or_else(Vec::new, |column| {
                        let mut candidates = column.row_lookup_candidates();
                        candidates.retain(|candidate| candidate != field);
                        candidates
                    }),
                }
            })
            .collect();
        Self::new(fields, false, schema)
    }

    fn new(fields: Vec<TemplateField>, whole: bool, schema: Option<&CollectionSchema>) -> Self {
        let typed_schema = schema.filter(|_| has_semantic_metadata(schema)).cloned();
        let types = typed_schema.as_ref().map(|_| {
            std::iter::once(ROW_IDENTITY_COLUMN)
                .chain(fields.iter().map(|field| field.name.as_str()))
                .map(|name| {
                    field_data_type(schema, name)
                        .cloned()
                        .unwrap_or(DataType::Null)
                })
                .collect::<Vec<_>>()
                .into()
        });
        Self {
            identity: ColumnName::from(ROW_IDENTITY_COLUMN),
            fields,
            whole,
            declares_id: schema.is_some_and(CollectionSchema::declares_id),
            shape: SharedShape::default(),
            types,
            typed_schema,
        }
    }

    /// The names, types and lookup that the rows share.
    pub(crate) fn shared_bytes(&self) -> Result<usize, CassieError> {
        let slots = add(self.fields.len(), 1)?;
        let mut bytes = add(
            size_of::<Self>(),
            add(
                SharedShape::bytes(slots)?,
                ColumnName::text_bytes(self.identity.len()),
            )?,
        )?;
        bytes = add(
            bytes,
            mul(self.fields.capacity(), size_of::<TemplateField>())?,
        )?;
        for field in &self.fields {
            bytes = add(bytes, ColumnName::text_bytes(field.name.len()))?;
            bytes = add(
                bytes,
                field
                    .data_type
                    .as_ref()
                    .map_or(Ok(0), data_type_clone_bytes)?,
            )?;
            for candidate in &field.candidates {
                bytes = add(bytes, add(size_of::<String>(), candidate.len())?)?;
            }
        }
        if let Some(types) = &self.types {
            bytes = add(bytes, type_list_bytes(types)?)?;
        }
        Ok(bytes)
    }

    /// Heap and inline bytes of the row [`Self::row`] builds, without what rows share.
    pub(crate) fn row_bytes(
        &self,
        id: &str,
        payload: &serde_json::Value,
    ) -> Result<usize, CassieError> {
        let mut slots = 1;
        let mut bytes = add(size_of::<BatchRow>(), id.len())?;
        let object = payload.as_object();
        if object.is_some() || !self.whole {
            slots = add(slots, self.fields.len())?;
        }
        let mut found = 0;
        for field in &self.fields {
            if let Some(value) = object.and_then(|object| field.stored(object)) {
                found += 1;
                bytes = add(bytes, value_heap(value, field.data_type.as_ref())?)?;
            }
        }
        if let Some(object) = object.filter(|object| self.whole && found < object.len()) {
            let mut undeclared = 0;
            for (name, value) in self.undeclared(object) {
                undeclared = add(undeclared, 1)?;
                bytes = add(bytes, ColumnName::text_bytes(name.len()))?;
                bytes = add(bytes, value_heap(value, None)?)?;
            }
            slots = add(slots, undeclared)?;
            if undeclared > 0 {
                bytes = add(bytes, SharedShape::bytes(slots)?)?;
                if let Some(schema) = &self.typed_schema {
                    let widest = schema.fields.iter().try_fold(0, |widest: usize, field| {
                        Ok::<_, CassieError>(widest.max(data_type_clone_bytes(&field.data_type)?))
                    })?;
                    let slot = add(size_of::<DataType>(), widest)?;
                    bytes = add(bytes, add(mul(slots, slot)?, TYPE_LIST_HEADER)?)?;
                }
            }
        }
        add(bytes, mul(slots, size_of::<(ColumnName, Value)>())?)
    }

    pub(crate) fn document_bytes(&self, document: &DocumentRef) -> Result<usize, CassieError> {
        self.row_bytes(&document.id, &document.payload)
    }

    pub(crate) fn document_row(&self, document: &DocumentRef) -> BatchRow {
        self.row(&document.id, &document.payload)
    }

    pub(crate) fn row(&self, id: &str, payload: &serde_json::Value) -> BatchRow {
        let identity = (self.identity.clone(), Value::String(id.to_owned()));
        let object = payload.as_object();
        if self.whole && object.is_none() {
            let mut row = BatchRow::from_projected_values(vec![identity]);
            if let Some(types) = &self.types {
                row.set_data_types(Arc::new(types[..1].to_vec()));
            }
            return row;
        }
        let mut found = 0;
        let mut values = Vec::with_capacity(self.fields.len() + 1);
        values.push(identity);
        for field in &self.fields {
            let stored = object.and_then(|object| field.stored(object));
            found += usize::from(stored.is_some());
            let value = stored.map_or(Value::Null, |value| match &field.data_type {
                Some(data_type) => json_to_typed_value(value, data_type),
                None => json_to_value(value),
            });
            values.push((field.name.clone(), value));
        }
        let declared = values.len();
        if let Some(object) = object.filter(|object| self.whole && found < object.len()) {
            values.reserve_exact(self.undeclared(object).count());
            for (name, value) in self.undeclared(object) {
                values.push((ColumnName::from(name), json_to_value(value)));
            }
        }
        self.finish(values, declared)
    }

    /// [`Self::row_bytes`] of a [`Self::declared_row`] whose values own `heap` bytes.
    pub(crate) fn declared_row_bytes(&self, id: &str, heap: usize) -> Result<usize, CassieError> {
        let slots = add(self.fields.len(), 1)?;
        add(
            add(size_of::<BatchRow>(), add(id.len(), heap)?)?,
            mul(slots, size_of::<(ColumnName, Value)>())?,
        )
    }

    /// A whole row from its declared fields' values, in declaration order.
    pub(crate) fn declared_row(&self, id: &str, values: impl Iterator<Item = Value>) -> BatchRow {
        let mut entries = Vec::with_capacity(self.fields.len() + 1);
        entries.push((self.identity.clone(), Value::String(id.to_owned())));
        entries.extend(
            self.fields
                .iter()
                .zip(values)
                .map(|(field, value)| (field.name.clone(), value)),
        );
        let declared = entries.len();
        self.finish(entries, declared)
    }

    fn finish(&self, values: Vec<(ColumnName, Value)>, declared: usize) -> BatchRow {
        if values.len() == declared {
            return self
                .shape
                .row(values)
                .with_optional_data_types(self.types.clone());
        }
        // Undeclared names belong to this row alone, so it shares nothing.
        let types = self.types.as_ref().map(|types| {
            let undeclared = values[declared..].iter().map(|(name, _)| {
                field_data_type(self.typed_schema.as_ref(), name)
                    .cloned()
                    .unwrap_or(DataType::Null)
            });
            Arc::new(types.iter().cloned().chain(undeclared).collect::<Vec<_>>())
        });
        BatchRow::from_projected_values(values).with_optional_data_types(types)
    }

    /// Stored keys that are neither declared nor the row's identity.
    fn undeclared<'a>(
        &'a self,
        object: &'a Object,
    ) -> impl Iterator<Item = (&'a str, &'a serde_json::Value)> {
        object
            .iter()
            .filter(|(key, _)| {
                !is_identity_reference(key, self.declares_id)
                    && !self.fields.iter().any(|field| field.name == **key)
            })
            .map(|(key, value)| (key.as_str(), value))
    }
}

impl TemplateField {
    fn stored<'a>(&self, object: &'a Object) -> Option<&'a serde_json::Value> {
        if !self.readable {
            return None;
        }
        object.get(self.name.as_str()).or_else(|| {
            self.candidates
                .iter()
                .find_map(|candidate| object.get(candidate))
        })
    }
}

const TYPE_LIST_HEADER: usize = size_of::<Vec<DataType>>() + 2 * size_of::<usize>();

fn type_list_bytes(types: &[DataType]) -> Result<usize, CassieError> {
    types.iter().try_fold(
        add(TYPE_LIST_HEADER, mul(types.len(), size_of::<DataType>())?)?,
        |bytes, data_type| add(bytes, data_type_clone_bytes(data_type)?),
    )
}

#[cfg(test)]
#[path = "row_template_tests.rs"]
mod tests;
