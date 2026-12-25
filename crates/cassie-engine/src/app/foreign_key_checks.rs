use crate::types::semantic_index::{KeyedMap, KeyedSet};
use std::collections::{BTreeMap, BTreeSet};

use super::{Cassie, CassieSession, FieldConstraint};
use cassie_runtime::CassieError;

const REFERENCE_SCAN_BATCH_SIZE: usize = 1024;

#[derive(Debug, Clone)]
pub(crate) struct RetypedForeignKeyRow {
    pub(crate) table: String,
    pub(crate) field: String,
    pub(crate) data_type: crate::types::DataType,
    pub(crate) payloads: Vec<serde_json::Value>,
}

#[derive(Debug, Clone)]
struct ForeignKeyReference {
    column: String,
    constraint_name: Option<String>,
    referenced_table: String,
    referenced_column: String,
    value: serde_json::Value,
}

/// Distinct FOREIGN KEY references gathered from one or more child payloads.
///
/// Each (referenced table, referenced column, value) is kept once, in the order
/// it was first seen, so a batch of child rows checks every parent key only once.
#[derive(Debug, Default)]
pub(crate) struct ForeignKeyReferences {
    seen: KeyedSet<(String, String, crate::types::semantic::SemanticKey)>,
    references: Vec<ForeignKeyReference>,
}

impl ForeignKeyReferences {
    /// Collects the references `payload`, a row of `collection`, makes. A
    /// self-referencing key equal to the row's own referenced value is
    /// satisfied by the row itself and is not collected.
    pub(crate) fn collect(
        &mut self,
        collection: &str,
        constraints: &[FieldConstraint],
        payload: &serde_json::Value,
        schema: Option<&cassie_catalog::CollectionSchema>,
    ) -> Result<(), CassieError> {
        let object = payload.as_object().ok_or_else(|| {
            CassieError::InvalidVector("document payload must be a JSON object".to_string())
        })?;
        for constraint in constraints {
            let (Some(table), Some(field)) = (
                constraint.references_table.as_deref(),
                constraint.references_field.as_deref(),
            ) else {
                continue;
            };
            let Some(value) = object.get(&constraint.field) else {
                continue;
            };
            if super::field_value_is_sql_null(Some(value), schema, &constraint.field) {
                continue;
            }
            let value_key = column_value_key(schema, &constraint.field, value);
            if crate::catalog::name_matches(table, collection)
                && object
                    .get(field)
                    .is_some_and(|own| column_value_key(schema, field, own) == value_key)
            {
                continue;
            }
            let key = (table.to_string(), field.to_string(), value_key);
            if self.seen.insert(key)? {
                self.references.push(ForeignKeyReference {
                    column: constraint.field.clone(),
                    constraint_name: constraint.foreign_key_name.clone(),
                    referenced_table: table.to_string(),
                    referenced_column: field.to_string(),
                    value: value.clone(),
                });
            }
        }
        Ok(())
    }

    fn len(&self) -> usize {
        self.references.len()
    }

    fn is_empty(&self) -> bool {
        self.references.is_empty()
    }
}

impl Cassie {
    /// Validates existing FOREIGN KEY references against the rows that
    /// `ALTER COLUMN ... TYPE ... USING` will publish.
    pub(crate) fn validate_retyped_foreign_keys(
        &self,
        session: Option<&CassieSession>,
        retypes: &[RetypedForeignKeyRow],
    ) -> Result<(), CassieError> {
        if retypes.is_empty() {
            return Ok(());
        }
        for collection in self.catalog.list_collections_canonical() {
            let child = &collection.name;
            for constraint in self.catalog.get_constraints(child) {
                let (Some(parent), Some(parent_field)) = (
                    constraint.references_table.as_deref(),
                    constraint.references_field.as_deref(),
                ) else {
                    continue;
                };
                let parent = self
                    .catalog
                    .get_schema(parent)
                    .map_or_else(|| parent.to_string(), |schema| schema.collection);
                let child_type = retypes
                    .iter()
                    .find(|retype| {
                        crate::catalog::name_matches(&retype.table, child)
                            && crate::sql::ColumnIdentifierPath::same_stored_field(
                                &retype.field,
                                &constraint.field,
                            )
                    })
                    .map(|retype| retype.data_type.clone())
                    .or_else(|| {
                        self.catalog
                            .get_schema(child)?
                            .fields
                            .into_iter()
                            .find(|field| {
                                crate::sql::ColumnIdentifierPath::same_stored_field(
                                    &field.name,
                                    &constraint.field,
                                )
                            })
                            .map(|field| field.data_type)
                    });
                let parent_type = retypes
                    .iter()
                    .find(|retype| {
                        crate::catalog::name_matches(&retype.table, &parent)
                            && crate::sql::ColumnIdentifierPath::same_stored_field(
                                &retype.field,
                                parent_field,
                            )
                    })
                    .map(|retype| retype.data_type.clone())
                    .or_else(|| {
                        self.catalog
                            .get_schema(&parent)?
                            .fields
                            .into_iter()
                            .find(|field| {
                                crate::sql::ColumnIdentifierPath::same_stored_field(
                                    &field.name,
                                    parent_field,
                                )
                            })
                            .map(|field| field.data_type)
                    });
                let (Some(child_type), Some(parent_type)) = (child_type, parent_type) else {
                    continue;
                };

                let child_payloads = retypes
                    .iter()
                    .find(|retype| {
                        crate::catalog::name_matches(&retype.table, child)
                            && crate::sql::ColumnIdentifierPath::same_stored_field(
                                &retype.field,
                                &constraint.field,
                            )
                    })
                    .map(|retype| retype.payloads.clone())
                    .map(Ok)
                    .unwrap_or_else(|| {
                        self.scan_documents_batched_for_session(
                            session,
                            child,
                            REFERENCE_SCAN_BATCH_SIZE,
                        )
                        .map(|batches| {
                            batches
                                .into_iter()
                                .flatten()
                                .map(|document| document.payload)
                                .collect::<Vec<_>>()
                        })
                    })?;
                let parent_payloads = retypes
                    .iter()
                    .find(|retype| {
                        crate::catalog::name_matches(&retype.table, &parent)
                            && crate::sql::ColumnIdentifierPath::same_stored_field(
                                &retype.field,
                                parent_field,
                            )
                    })
                    .map(|retype| retype.payloads.clone())
                    .map(Ok)
                    .unwrap_or_else(|| {
                        self.scan_documents_batched_for_session(
                            session,
                            &parent,
                            REFERENCE_SCAN_BATCH_SIZE,
                        )
                        .map(|batches| {
                            batches
                                .into_iter()
                                .flatten()
                                .map(|document| document.payload)
                                .collect::<Vec<_>>()
                        })
                    })?;

                let mut parent_keys =
                    std::collections::BTreeSet::<crate::types::semantic::SemanticKey>::new();
                for payload in &parent_payloads {
                    let Some(value) = payload
                        .as_object()
                        .and_then(|object| object.get(parent_field))
                        .filter(|value| !value.is_null())
                    else {
                        continue;
                    };
                    parent_keys.insert(retyped_foreign_key_key(&parent_type, value));
                }
                for payload in &child_payloads {
                    let Some(value) = payload
                        .as_object()
                        .and_then(|object| object.get(&constraint.field))
                        .filter(|value| !value.is_null())
                    else {
                        continue;
                    };
                    if !parent_keys.contains(&retyped_foreign_key_key(&child_type, value)) {
                        return Err(CassieError::ForeignKeyViolation {
                            constraint: constraint.foreign_key_constraint_name(child),
                            table: child.to_string(),
                            column: constraint.field.clone(),
                            referenced_table: parent.clone(),
                            referenced_column: parent_field.to_string(),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Validates existing rows against newly added FOREIGN KEY constraints.
    pub(crate) fn validate_existing_foreign_key_rows(
        &self,
        collection: &str,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        self.validate_existing_foreign_key_rows_after_added_column(collection, constraints, None)
    }

    /// Validates existing rows against FOREIGN KEY constraints, treating
    /// `added` as the value each row will hold for a column being added.
    pub(crate) fn validate_existing_foreign_key_rows_after_added_column(
        &self,
        collection: &str,
        constraints: &[FieldConstraint],
        added: Option<super::existing_constraint_checks::AddedColumnDefault<'_>>,
    ) -> Result<(), CassieError> {
        if constraints
            .iter()
            .all(|constraint| constraint.references_table.is_none())
        {
            return Ok(());
        }

        let mut references = ForeignKeyReferences::default();
        let schema = self.catalog.get_schema(collection);
        for document in self
            .scan_documents_batched_for_session(None, collection, REFERENCE_SCAN_BATCH_SIZE)?
            .into_iter()
            .flatten()
        {
            if let (Some(default), Some(object)) = (added, document.payload.as_object()) {
                let mut payload = object.clone();
                payload.insert(default.field.to_string(), default.value.clone());
                references.collect(
                    collection,
                    constraints,
                    &serde_json::Value::Object(payload),
                    schema.as_ref(),
                )?;
            } else {
                references.collect(collection, constraints, &document.payload, schema.as_ref())?;
            }
        }
        self.validate_foreign_key_references(None, collection, &references)
    }

    /// The child's value in the stored form of the referenced column, so it
    /// compares equal to parent keys the row encoder canonicalized on write
    /// (for example TIMESTAMP text or a whole-number FLOAT).
    fn canonical_referenced_value(&self, reference: &ForeignKeyReference) -> serde_json::Value {
        self.catalog
            .get_schema(&reference.referenced_table)
            .and_then(|schema| {
                schema
                    .fields
                    .into_iter()
                    .find(|field| field.name == reference.referenced_column)
            })
            .and_then(|field| {
                cassie_storage::adapter::canonical_field_value(&field.data_type, &reference.value)
            })
            .unwrap_or_else(|| reference.value.clone())
    }

    /// Checks that every collected reference has a matching referenced row.
    ///
    /// A reference to a column that is a unique index's whole key is proved by
    /// one exact lookup. The rest are grouped by referenced table and keyed by
    /// (referenced column, value), so each parent row costs one lookup per
    /// distinct referenced column. Each referenced table is scanned at most once.
    /// The scan loads the whole table, so stopping once every key is found only
    /// saves comparisons, not I/O. The first missing reference, in collection
    /// order, is reported.
    pub(crate) fn validate_foreign_key_references(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        references: &ForeignKeyReferences,
    ) -> Result<(), CassieError> {
        if references.is_empty() {
            return Ok(());
        }
        let mut pending_by_table = BTreeMap::<
            &str,
            KeyedMap<(&str, crate::types::semantic::SemanticKey), Vec<usize>>,
        >::new();
        let mut found = vec![false; references.len()];
        let mut lookups = super::foreign_key_lookup::ReferenceLookups::new(self, session);
        for (index, reference) in references.references.iter().enumerate() {
            let value = self.canonical_referenced_value(reference);
            if let Some(held) = lookups.holds(
                &reference.referenced_table,
                &reference.referenced_column,
                &value,
            )? {
                found[index] = held;
                continue;
            }
            let referenced_schema = self.catalog.get_schema(&reference.referenced_table);
            let pending = match pending_by_table.entry(reference.referenced_table.as_str()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => entry.insert(KeyedMap::new(
                    session.and_then(CassieSession::statement_execution_controls),
                )?),
            };
            pending
                .entry((
                    reference.referenced_column.as_str(),
                    column_value_key(
                        referenced_schema.as_ref(),
                        &reference.referenced_column,
                        &value,
                    ),
                ))?
                .or_default()
                .push(index);
        }

        for (table, mut pending) in pending_by_table {
            let columns = pending
                .keys()
                .map(|(column, _)| *column)
                .collect::<BTreeSet<_>>();
            let table_schema = self.catalog.get_schema(table);
            let batches =
                self.scan_documents_batched_for_session(session, table, REFERENCE_SCAN_BATCH_SIZE)?;
            'documents: for document in batches.into_iter().flatten() {
                for column in &columns {
                    let Some(value) = document.payload.get(*column) else {
                        continue;
                    };
                    if let Some(hits) = pending.remove(&(
                        *column,
                        column_value_key(table_schema.as_ref(), column, value),
                    )) {
                        for index in hits {
                            found[index] = true;
                        }
                        if pending.is_empty() {
                            break 'documents;
                        }
                    }
                }
            }
        }

        let Some(missing) = references
            .references
            .iter()
            .zip(&found)
            .find_map(|(reference, found)| (!found).then_some(reference))
        else {
            return Ok(());
        };
        Err(CassieError::ForeignKeyViolation {
            table: collection.to_string(),
            column: missing.column.clone(),
            constraint: missing.constraint_name.clone().unwrap_or_else(|| {
                crate::catalog::generated_constraint_name(
                    collection,
                    &missing.column,
                    "FOREIGN KEY",
                )
            }),
            referenced_table: missing.referenced_table.clone(),
            referenced_column: missing.referenced_column.clone(),
        })
    }
}

/// The match key of a value stored in `column`: `numeric`, `real` and
/// `interval` carriers compare by value, so a child `1` matches a parent
/// `1.00`, and `24 hours` matches `1 day`.
pub(crate) fn column_value_key(
    schema: Option<&cassie_catalog::CollectionSchema>,
    column: &str,
    value: &serde_json::Value,
) -> crate::types::semantic::SemanticKey {
    use crate::types::extended::{index_key, ExtendedType};
    let carrier = schema
        .and_then(|schema| schema.fields.iter().find(|field| field.name == column))
        .and_then(|field| match field.data_type.flattened() {
            crate::types::DataType::Extended(ExtendedType::Interval { .. }) => {
                index_key::interval_index_carrier(value)
            }
            crate::types::DataType::Extended(ExtendedType::Numeric(_)) => {
                index_key::numeric_index_carrier(value)
            }
            crate::types::DataType::Extended(ExtendedType::Real) => {
                index_key::real_stored_index_carrier(value)
            }
            _ => None,
        });
    foreign_key_value_key(carrier.as_ref().unwrap_or(value))
}

pub(super) fn foreign_key_value_key(
    value: &serde_json::Value,
) -> crate::types::semantic::SemanticKey {
    let value = match value {
        serde_json::Value::Null => crate::types::Value::Null,
        serde_json::Value::Bool(value) => crate::types::Value::Bool(*value),
        serde_json::Value::Number(value) => value
            .as_i64()
            .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
            .map_or_else(
                || {
                    value.as_f64().map_or_else(
                        || crate::types::Value::Json(serde_json::Value::Number(value.clone())),
                        crate::types::Value::Float64,
                    )
                },
                crate::types::Value::Int64,
            ),
        serde_json::Value::String(value) => crate::types::Value::String(value.clone()),
        value => crate::types::Value::Json(value.clone()),
    };
    crate::types::semantic::SemanticKey::single(&value)
}

fn retyped_foreign_key_key(
    data_type: &crate::types::DataType,
    value: &serde_json::Value,
) -> crate::types::semantic::SemanticKey {
    use crate::types::extended::{index_key, ExtendedType};

    let canonical = cassie_storage::adapter::canonical_field_value(data_type, value)
        .unwrap_or_else(|| value.clone());
    let carrier = match data_type.flattened() {
        crate::types::DataType::Extended(ExtendedType::Interval { .. }) => {
            index_key::interval_index_carrier(&canonical)
        }
        crate::types::DataType::Extended(ExtendedType::Numeric(_)) => {
            index_key::numeric_index_carrier(&canonical)
        }
        crate::types::DataType::Extended(ExtendedType::Real) => {
            index_key::real_stored_index_carrier(&canonical)
        }
        _ => None,
    };
    foreign_key_value_key(carrier.as_ref().unwrap_or(&canonical))
}

#[cfg(test)]
mod tests {
    use super::ForeignKeyReferences;
    use crate::catalog::FieldConstraint;

    fn reference_constraint() -> FieldConstraint {
        serde_json::from_value(serde_json::json!({
            "field": "parent_pid",
            "references_table": "parents",
            "references_field": "pid"
        }))
        .expect("foreign key constraint")
    }

    #[test]
    fn should_collect_each_referenced_parent_key_once() {
        // Arrange
        let constraints = vec![reference_constraint()];
        let payloads = [
            serde_json::json!({"parent_pid": 1}),
            serde_json::json!({"parent_pid": 1}),
            serde_json::json!({"parent_pid": 2}),
            serde_json::json!({"parent_pid": null}),
        ];
        let mut references = ForeignKeyReferences::default();

        // Act
        for payload in &payloads {
            references
                .collect("children", &constraints, payload, None)
                .expect("collect references");
        }

        // Assert
        assert_eq!(references.len(), 2);
    }
}
