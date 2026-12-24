use crate::types::semantic_index::{KeyedMap, KeyedSet};
use std::collections::{BTreeMap, BTreeSet};

use super::{Cassie, CassieSession, FieldConstraint};
use crate::types::DataType;
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::canonical_field_value;

const REFERENCE_SCAN_BATCH_SIZE: usize = 1024;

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
        Err(missing_reference_error(collection, missing))
    }
}

/// The FOREIGN KEY violation for `reference`, a child value of `collection`
/// that has no referenced row.
fn missing_reference_error(collection: &str, reference: &ForeignKeyReference) -> CassieError {
    CassieError::ForeignKeyViolation {
        table: collection.to_string(),
        column: reference.column.clone(),
        constraint: reference.constraint_name.clone().unwrap_or_else(|| {
            crate::catalog::generated_constraint_name(collection, &reference.column, "FOREIGN KEY")
        }),
        referenced_table: reference.referenced_table.clone(),
        referenced_column: reference.referenced_column.clone(),
    }
}

impl Cassie {
    /// Proves that an `ALTER COLUMN ... TYPE ... USING` rewrite leaves every
    /// FOREIGN KEY reference that touches `table.field` satisfied.
    ///
    /// `rows` is the complete post-rewrite state of `table`, so it runs before
    /// the rewrite deletes or retypes anything and a refusal leaves the values
    /// unchanged. The rewritten rows replace the stored rows wherever the
    /// referencing or referenced side is `table` itself, and the stored rows of
    /// every other table are read as they are.
    pub(crate) fn validate_foreign_keys_after_column_rewrite(
        &self,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        table: &str,
        field: &str,
        data_type: &DataType,
        rows: &[(Option<String>, serde_json::Value)],
    ) -> Result<(), CassieError> {
        let current = self
            .catalog
            .get_schema(table)
            .ok_or_else(|| CassieError::CollectionNotFound(table.to_owned()))?;
        let mut altered = current;
        for stored in &mut altered.fields {
            if stored.name == field {
                stored.data_type.clone_from(data_type);
            }
        }
        self.validate_rewritten_child_references(session, controls, table, &altered, rows)?;
        self.validate_rewritten_parent_references(
            session, controls, table, field, &altered, rows,
        )
    }

    /// Checks the references `table` makes, from its rewritten rows.
    fn validate_rewritten_child_references(
        &self,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        table: &str,
        altered: &CollectionSchema,
        rows: &[(Option<String>, serde_json::Value)],
    ) -> Result<(), CassieError> {
        let constraints = self.catalog.get_constraints(table);
        if constraints
            .iter()
            .all(|constraint| constraint.references_table.is_none())
        {
            return Ok(());
        }
        let mut references = ForeignKeyReferences::default();
        for (_, payload) in rows {
            controls.check_interruption()?;
            references.collect(table, &constraints, payload, Some(altered))?;
        }
        let self_columns = references
            .references
            .iter()
            .filter(|reference| crate::catalog::name_matches(&reference.referenced_table, table))
            .map(|reference| reference.referenced_column.clone())
            .collect::<BTreeSet<_>>();
        let mut own_keys = KeyedSet::new(Some(controls))?;
        if !self_columns.is_empty() {
            for (_, payload) in rows {
                controls.check_interruption()?;
                for column in &self_columns {
                    let Some(value) = payload.get(column) else {
                        continue;
                    };
                    if !super::field_value_is_sql_null(Some(value), Some(altered), column) {
                        own_keys.insert((
                            column.clone(),
                            column_value_key(Some(altered), column, value),
                        ))?;
                    }
                }
            }
        }
        let mut external = ForeignKeyReferences::default();
        for reference in references.references {
            if !crate::catalog::name_matches(&reference.referenced_table, table) {
                external.references.push(reference);
                continue;
            }
            let value =
                canonical_in_schema(altered, &reference.referenced_column, &reference.value);
            let key = (
                reference.referenced_column.clone(),
                column_value_key(Some(altered), &reference.referenced_column, &value),
            );
            if !own_keys.contains(&key) {
                return Err(missing_reference_error(table, &reference));
            }
        }
        self.validate_foreign_key_references(session, table, &external)
    }

    /// Checks the references other tables make to `table.field`, against the
    /// rewritten values of that column.
    fn validate_rewritten_parent_references(
        &self,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        table: &str,
        field: &str,
        altered: &CollectionSchema,
        rows: &[(Option<String>, serde_json::Value)],
    ) -> Result<(), CassieError> {
        let referencing = self.constraints_referencing_column(table, field);
        if referencing.is_empty() {
            return Ok(());
        }
        let mut parent_keys = KeyedSet::new(Some(controls))?;
        for (_, payload) in rows {
            controls.check_interruption()?;
            let Some(value) = payload.get(field) else {
                continue;
            };
            if !super::field_value_is_sql_null(Some(value), Some(altered), field) {
                parent_keys.insert(column_value_key(Some(altered), field, value))?;
            }
        }
        for (child, constraint) in referencing {
            let self_referencing = crate::catalog::name_matches(&child, table);
            let (child_schema, stored) = if self_referencing {
                (Some(altered.clone()), Vec::new())
            } else {
                let stored = self
                    .scan_documents_batched_for_session(
                        session,
                        &child,
                        REFERENCE_SCAN_BATCH_SIZE,
                    )?
                    .into_iter()
                    .flatten()
                    .map(|document| document.payload)
                    .collect::<Vec<_>>();
                (self.catalog.get_schema(&child), stored)
            };
            let child_payloads: Vec<&serde_json::Value> = if self_referencing {
                rows.iter().map(|(_, payload)| payload).collect()
            } else {
                stored.iter().collect()
            };
            let mut references = ForeignKeyReferences::default();
            for payload in child_payloads {
                controls.check_interruption()?;
                references.collect(
                    &child,
                    std::slice::from_ref(&constraint),
                    payload,
                    child_schema.as_ref(),
                )?;
            }
            for reference in references.references {
                let value = canonical_in_schema(altered, field, &reference.value);
                if !parent_keys.contains(&column_value_key(Some(altered), field, &value)) {
                    return Err(missing_reference_error(&child, &reference));
                }
            }
        }
        Ok(())
    }

    /// Every FOREIGN KEY constraint, on any collection, that references
    /// `table.field`.
    fn constraints_referencing_column(
        &self,
        table: &str,
        field: &str,
    ) -> Vec<(String, FieldConstraint)> {
        let mut out = Vec::new();
        for candidate in self.catalog.list_collections_canonical() {
            for constraint in self.catalog.get_constraints(&candidate.name) {
                let references_column = constraint
                    .references_table
                    .as_deref()
                    .is_some_and(|referenced| crate::catalog::name_matches(referenced, table))
                    && constraint.references_field.as_deref() == Some(field);
                if references_column {
                    out.push((candidate.name.clone(), constraint));
                }
            }
        }
        out
    }
}

/// `value` in the stored form of `column` in `schema`, so it compares equal to
/// the keys the row encoder canonicalized on write.
fn canonical_in_schema(
    schema: &CollectionSchema,
    column: &str,
    value: &serde_json::Value,
) -> serde_json::Value {
    schema
        .fields
        .iter()
        .find(|candidate| candidate.name == column)
        .and_then(|candidate| canonical_field_value(&candidate.data_type, value))
        .unwrap_or_else(|| value.clone())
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
