use crate::midge::adapter::PublicationControlScope;
use crate::types::semantic::{JsonbKey, SemanticKey, SemanticValue};
use crate::types::semantic_index::{KeyedMap, KeyedSet};
use std::collections::BTreeMap;
use std::mem::size_of;

use super::{Cassie, CassieSession, FieldConstraint};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;

const REFERENCE_SCAN_BATCH_SIZE: usize = 1024;

#[derive(Debug, Clone)]
struct ForeignKeyReference {
    columns: Vec<String>,
    constraint_name: String,
    referenced_table: String,
    referenced_columns: Vec<String>,
    values: Vec<serde_json::Value>,
}

/// Distinct FOREIGN KEY references gathered from one or more child payloads.
///
/// Each (referenced table, referenced columns, values) is kept once, in the order
/// it was first seen, so a batch of child rows checks every parent key only once.
#[derive(Debug, Default)]
pub(crate) struct ForeignKeyReferences {
    seen: KeyedSet<(String, String, crate::types::semantic::SemanticKey)>,
    references: Vec<ForeignKeyReference>,
    memory: Option<QueryMemoryReservation>,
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
        let controls = PublicationControlScope::current_query_controls();
        if let Some(controls) = &controls {
            controls.check_interruption()?;
            if self.memory.is_none() && self.references.is_empty() {
                self.seen = KeyedSet::new(Some(controls))?;
                self.memory = Some(controls.reserve_query_memory(0)?);
            }
        }
        for constraint in constraints {
            let Some(table) = constraint.references_table.as_deref() else {
                continue;
            };
            let columns = constraint.foreign_key_columns();
            // A key with a NULL in one of its columns refers to nothing.
            let values = columns
                .iter()
                .map(|(field, _)| {
                    let value = object.get(*field);
                    value.filter(|_| !super::field_value_is_sql_null(value, schema, field))
                })
                .collect::<Option<Vec<_>>>();
            let Some(values) = values.filter(|values| !values.is_empty()) else {
                continue;
            };
            if crate::catalog::name_matches(table, collection) {
                let mut matches = true;
                for ((_, field), value) in columns.iter().zip(&values) {
                    let Some(own) = object.get(*field) else {
                        matches = false;
                        break;
                    };
                    if reference_key(schema, field, own, controls.as_ref())?
                        != reference_key(schema, field, value, controls.as_ref())?
                    {
                        matches = false;
                        break;
                    }
                }
                if matches {
                    continue;
                }
            }
            let value_key = SemanticKey::joined(
                columns
                    .iter()
                    .zip(&values)
                    .map(|((field, _), value)| {
                        reference_key(schema, field, value, controls.as_ref())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            );
            let targets = columns
                .iter()
                .map(|(_, field)| (*field).to_string())
                .collect::<Vec<_>>();
            let key = (table.to_string(), targets.join("\0"), value_key);
            if !self.seen.contains(&key) {
                let constraint_name = constraint.foreign_key_constraint_name(collection);
                if let Some(memory) = &mut self.memory {
                    let mut bytes = add(key.0.capacity(), key.1.capacity())?;
                    bytes = add(bytes, key.2.estimated_bytes())?;
                    bytes = add(bytes, constraint_name.capacity())?;
                    bytes = add(bytes, table.len())?;
                    bytes = add(bytes, mul(columns.len(), 2 * size_of::<String>())?)?;
                    for (child, parent) in &columns {
                        bytes = add(add(bytes, child.len())?, parent.len())?;
                    }
                    for value in &values {
                        bytes = add(
                            bytes,
                            cassie_runtime::accounted::json::retained_bytes(value)?,
                        )?;
                    }
                    memory.try_grow(bytes)?;
                    cassie_runtime::memory::owned::grow_vec(&mut self.references, 1, memory)?;
                    super::foreign_key_lookup::record_retained(memory.bytes());
                }
                self.seen.insert(key)?;
                self.references.push(ForeignKeyReference {
                    columns: columns
                        .iter()
                        .map(|(field, _)| (*field).to_string())
                        .collect(),
                    constraint_name,
                    referenced_table: table.to_string(),
                    referenced_columns: targets,
                    values: values.into_iter().cloned().collect(),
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

/// JSONB comparison must keep the exact decimal and object equality of the
/// parent's scalar reservation, even before probing it. A rounded float key
/// could suppress a distinct missing reference in the same statement.
fn reference_key(
    schema: Option<&cassie_catalog::CollectionSchema>,
    column: &str,
    value: &serde_json::Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<SemanticKey, CassieError> {
    let data_type = schema
        .and_then(|schema| schema.fields.iter().find(|field| field.name == column))
        .map(|field| &field.data_type);
    key_for_type_with_controls(data_type, value, controls)
}

impl Cassie {
    /// Validates existing rows against newly added FOREIGN KEY constraints.
    pub(crate) fn validate_existing_foreign_key_rows(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        self.validate_existing_foreign_key_rows_after_added_column(
            session,
            collection,
            constraints,
            None,
        )
    }

    /// Validates the rows that `session` sees against FOREIGN KEY constraints
    /// that are not `NOT VALID`,
    /// treating `added` as the value each row will hold for a column being added.
    pub(crate) fn validate_existing_foreign_key_rows_after_added_column(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        constraints: &[FieldConstraint],
        added: Option<super::existing_constraint_checks::AddedColumnDefault<'_>>,
    ) -> Result<(), CassieError> {
        let constraints = constraints
            .iter()
            .filter(|constraint| {
                constraint.references_table.is_some() && !constraint.foreign_key_not_valid()
            })
            .cloned()
            .collect::<Vec<_>>();
        if constraints.is_empty() {
            return Ok(());
        }
        let constraints = constraints.as_slice();

        let mut references = ForeignKeyReferences::default();
        let schema = self.catalog.get_schema(collection);
        for document in self
            .scan_documents_batched_for_session(session, collection, REFERENCE_SCAN_BATCH_SIZE)?
            .into_iter()
            .flatten()
        {
            let value = added.and_then(|default| {
                let value = default.values.of_row(&document.id)?;
                Some((default.field, value))
            });
            if let (Some((field, value)), Some(object)) = (value, document.payload.as_object()) {
                let mut payload = object.clone();
                payload.insert(field.to_string(), value.clone());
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
        self.validate_foreign_key_references(session, collection, &references)
    }

    /// The child's values in the stored form of the referenced columns, so they
    /// compare equal to parent keys the row encoder canonicalized on write
    /// (for example TIMESTAMP text or a whole-number FLOAT). `None` when no
    /// value of a referenced column equals the child's.
    fn canonical_referenced_values_in(
        reference: &ForeignKeyReference,
        schema: Option<&cassie_catalog::CollectionSchema>,
    ) -> Option<Vec<serde_json::Value>> {
        reference
            .referenced_columns
            .iter()
            .zip(&reference.values)
            .map(|(column, value)| {
                let field = schema
                    .and_then(|schema| schema.fields.iter().find(|field| field.name == *column));
                let Some(field) = field else {
                    return Some(value.clone());
                };
                match referenced_form(&field.data_type, value) {
                    Referenced::Value(value) => Some(value),
                    Referenced::NoKey => None,
                    Referenced::Unchanged => Some(
                        cassie_storage::adapter::canonical_field_value(&field.data_type, value)
                            .unwrap_or_else(|| value.clone()),
                    ),
                }
            })
            .collect()
    }

    /// Checks that every collected reference has a matching referenced row.
    ///
    /// A reference to the columns of a unique index is proved by one exact
    /// lookup. The rest are grouped by referenced table and keyed by (referenced
    /// columns, values), so each parent row costs one lookup per distinct list of
    /// referenced columns. Each referenced table is scanned at most once.
    /// The fallback consumes one accounted row at a time and can stop when
    /// every key is found. Report the first missing reference in child order.
    pub(crate) fn validate_foreign_key_references(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        references: &ForeignKeyReferences,
    ) -> Result<(), CassieError> {
        self.validate_foreign_key_references_with_rows(session, collection, references, &[], None)
    }

    pub(crate) fn validate_foreign_key_references_with_rows(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        references: &ForeignKeyReferences,
        extra_rows: &[(String, serde_json::Value)],
        extra_schema: Option<(&cassie_catalog::CollectionSchema, &QueryExecutionControls)>,
    ) -> Result<(), CassieError> {
        if references.is_empty() {
            return Ok(());
        }
        let parents = references
            .references
            .iter()
            .map(|reference| reference.referenced_table.as_str());
        crate::executor::schema_row_reads::record_parents_of_new_table(
            self, session, collection, parents,
        )
        .map_err(CassieError::from)?;
        let controls = PublicationControlScope::current_query_controls()
            .or_else(|| {
                session
                    .and_then(CassieSession::statement_execution_controls)
                    .cloned()
            })
            .unwrap_or_else(|| self.runtime.query_controls(std::time::Instant::now()));
        let mut memory = controls.reserve_query_memory(references.len())?;
        let mut schemas = BTreeMap::new();
        let mut pending_by_table = BTreeMap::<&str, PendingReferences<'_>>::new();
        let mut found = vec![false; references.len()];
        let mut lookups = super::foreign_key_lookup::ReferenceLookups::new(self, session);
        for (index, reference) in references.references.iter().enumerate() {
            controls.check_interruption()?;
            let latest_schema = extra_schema.filter(|(schema, _)| {
                crate::catalog::name_matches(&schema.collection, &reference.referenced_table)
            });
            let table = reference.referenced_table.as_str();
            let schema = if let Some((schema, _)) = latest_schema {
                Some(schema)
            } else {
                let entry = match schemas.entry(table) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(self.catalog.clone_schema_with_controls(table, &controls)?)
                    }
                };
                entry.0.as_ref()
            };
            let mut value_bytes = mul(reference.values.len(), size_of::<serde_json::Value>())?;
            for value in &reference.values {
                value_bytes = add(
                    value_bytes,
                    cassie_runtime::accounted::json::retained_bytes(value)?,
                )?;
            }
            let _values_memory = controls.reserve_query_memory(value_bytes)?;
            let Some(values) = Self::canonical_referenced_values_in(reference, schema) else {
                continue;
            };
            if Self::extra_rows_hold_reference(reference, &values, extra_rows, schema, &controls)? {
                found[index] = true;
                continue;
            }
            let authoritative_replacement = latest_schema.is_some()
                || extra_rows.iter().any(|(table, _)| {
                    crate::catalog::name_matches(table, &reference.referenced_table)
                });
            if authoritative_replacement {
                continue;
            }
            if let Some(held) = lookups.holds(
                &reference.referenced_table,
                &reference.referenced_columns,
                &values,
            )? {
                found[index] = held;
                continue;
            }
            let pending = match pending_by_table.entry(table) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(PendingReferences {
                        columns: Vec::new(),
                        keys: KeyedMap::new(Some(&controls))?,
                    })
                }
            };
            let columns = pending.position_of(&reference.referenced_columns);
            let key = SemanticKey::joined(
                reference
                    .referenced_columns
                    .iter()
                    .zip(&values)
                    .map(|(column, value)| reference_key(schema, column, value, Some(&controls)))
                    .collect::<Result<Vec<_>, _>>()?,
            );
            memory.try_grow(key.estimated_bytes())?;
            let hits = pending.keys.entry((columns, key))?.or_default();
            cassie_runtime::memory::owned::grow_vec(hits, 1, &mut memory)?;
            hits.push(index);
        }

        for (table, mut pending) in pending_by_table {
            let schema = schemas.get(table).and_then(|(schema, _)| schema.as_ref());
            pending.check_table(self, session, table, schema, &mut found, &controls)?;
        }

        Self::check_missing_reference(collection, references, &found)
    }

    fn extra_rows_hold_reference(
        reference: &ForeignKeyReference,
        values: &[serde_json::Value],
        extra_rows: &[(String, serde_json::Value)],
        schema: Option<&cassie_catalog::CollectionSchema>,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        for (table, payload) in extra_rows {
            controls.check_interruption()?;
            if !crate::catalog::name_matches(table, &reference.referenced_table) {
                continue;
            }
            let mut holds = true;
            for (column, value) in reference.referenced_columns.iter().zip(values) {
                let Some(held) = payload.get(column) else {
                    holds = false;
                    break;
                };
                if reference_key(schema, column, held, Some(controls))?
                    != reference_key(schema, column, value, Some(controls))?
                {
                    holds = false;
                    break;
                }
            }
            if holds {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn check_missing_reference(
        collection: &str,
        references: &ForeignKeyReferences,
        found: &[bool],
    ) -> Result<(), CassieError> {
        let Some(missing) = references
            .references
            .iter()
            .zip(found)
            .find_map(|(reference, found)| (!found).then_some(reference))
        else {
            return Ok(());
        };
        let columns = missing.columns.join(", ");
        Err(CassieError::ForeignKeyViolation {
            table: collection.to_string(),
            constraint: missing.constraint_name.clone(),
            referenced_table: missing.referenced_table.as_str().into(),
            referenced_column: missing.referenced_columns.join(", ").into(),
            detail: Some(
                format!(
                    "{} is not present in table \"{}\".",
                    cassie_runtime::key_text(&columns, &missing.values.iter().collect::<Vec<_>>()),
                    crate::catalog::local_name(&missing.referenced_table)
                )
                .into_boxed_str(),
            ),
            column: columns,
        })
    }
}

/// References to one table that no index can prove.
struct PendingReferences<'a> {
    /// The lists of columns that they refer to.
    columns: Vec<&'a [String]>,
    /// The references by the position of their columns and their values.
    keys: KeyedMap<(usize, crate::types::semantic::SemanticKey), Vec<usize>>,
}

impl<'a> PendingReferences<'a> {
    /// Check both halves of the same view as a unique-key lookup. A staged
    /// replacement or delete hides the persisted row with that identifier.
    fn check_table(
        &mut self,
        cassie: &Cassie,
        session: Option<&CassieSession>,
        table: &str,
        schema: Option<&cassie_catalog::CollectionSchema>,
        found: &mut [bool],
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let Some(mut cursor) =
            cassie.open_session_row_cursor(session, table, super::RowDecode::Full, controls)?
        else {
            return Err(CassieError::Execution(
                "parent row cursor unavailable".to_owned(),
            ));
        };
        super::foreign_key_lookup::record_scan();
        while !self.keys.is_empty() {
            let Some(document) = cursor.next_accounted_document(&cassie.midge, controls)? else {
                break;
            };
            super::foreign_key_lookup::record_row();
            self.match_row(schema, &document.document().payload, found, controls)?;
        }
        Ok(())
    }

    fn match_row(
        &mut self,
        schema: Option<&cassie_catalog::CollectionSchema>,
        payload: &serde_json::Value,
        found: &mut [bool],
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        for (position, columns) in self.columns.iter().enumerate() {
            controls.check_interruption()?;
            let mut parts = Vec::with_capacity(columns.len());
            for field in *columns {
                let Some(value) = payload.get(field) else {
                    break;
                };
                parts.push(reference_key(schema, field, value, Some(controls))?);
            }
            if parts.len() != columns.len() {
                continue;
            }
            let key = SemanticKey::joined(parts);
            if let Some(hits) = self.keys.remove(&(position, key)) {
                for index in hits {
                    found[index] = true;
                }
            }
        }
        Ok(())
    }

    fn position_of(&mut self, columns: &'a [String]) -> usize {
        let known = self.columns.iter().position(|known| *known == columns);
        known.unwrap_or_else(|| {
            self.columns.push(columns);
            self.columns.len() - 1
        })
    }
}

/// The match key of what `row` holds in `columns`. `None` when it lacks one.
pub(crate) fn row_key(
    schema: Option<&cassie_catalog::CollectionSchema>,
    columns: &[impl AsRef<str>],
    row: &serde_json::Value,
) -> Result<Option<SemanticKey>, CassieError> {
    let mut keys = Vec::with_capacity(columns.len());
    for column in columns {
        let column = column.as_ref();
        let Some(value) = row.get(column) else {
            return Ok(None);
        };
        keys.push(column_value_key(schema, column, value)?);
    }
    Ok(Some(SemanticKey::joined(keys)))
}

/// The match key of a value stored in `column`: `numeric`, `real` and
/// `interval` carriers compare by value, so a child `1` matches a parent
/// `1.00`, and `24 hours` matches `1 day`.
pub(crate) fn column_value_key(
    schema: Option<&cassie_catalog::CollectionSchema>,
    column: &str,
    value: &serde_json::Value,
) -> Result<SemanticKey, CassieError> {
    reference_key(
        schema,
        column,
        value,
        PublicationControlScope::current_query_controls().as_ref(),
    )
}

/// Constraint metadata already holds the declared names, including embedded
/// dots and capitals. It is not a SQL expression to parse again.
pub(crate) fn stored_field_type(
    catalog: &crate::catalog::Catalog,
    table: &str,
    field: &str,
) -> Option<crate::types::DataType> {
    catalog
        .get_schema(table)?
        .fields
        .into_iter()
        .find(|entry| entry.name == field)
        .map(|entry| entry.data_type)
}

pub(crate) fn stored_field_types(
    catalog: &crate::catalog::Catalog,
    table: &str,
    fields: &[impl AsRef<str>],
) -> Vec<Option<crate::types::DataType>> {
    fields
        .iter()
        .map(|field| stored_field_type(catalog, table, field.as_ref()))
        .collect()
}

/// The match key of what a referencing `row` holds in `fields`, in the `types`
/// of the referenced columns. `None` when it lacks one of them.
pub(crate) fn typed_row_key(
    types: &[Option<crate::types::DataType>],
    fields: &[impl AsRef<str>],
    row: &serde_json::Value,
) -> Result<Option<SemanticKey>, CassieError> {
    let mut keys = Vec::with_capacity(fields.len());
    for (data_type, field) in types.iter().zip(fields) {
        let Some(value) = row.get(field.as_ref()) else {
            return Ok(None);
        };
        keys.push(key_for_type(data_type.as_ref(), value)?);
    }
    Ok(Some(SemanticKey::joined(keys)))
}

/// What a child's value is in the type of the column it refers to.
enum Referenced {
    Value(serde_json::Value),
    /// The general conversion applies.
    Unchanged,
    /// No value of that type equals it.
    NoKey,
}

/// The child's `value` for a `DOUBLE PRECISION` or `DATE` key, when its own
/// type stores another form. A time stamp with a time zone counts in UTC.
fn referenced_form(parent: &crate::types::DataType, value: &serde_json::Value) -> Referenced {
    use crate::types::extended::ExtendedType;
    match parent.flattened() {
        crate::types::DataType::Float => {
            let number = match value {
                serde_json::Value::Number(number) => number.as_f64(),
                serde_json::Value::String(text) => crate::types::float_input::parse(text).ok(),
                _ => None,
            };
            // Zero has one key, whatever its sign.
            number.map_or(Referenced::Unchanged, |number| {
                Referenced::Value(crate::types::float_input::to_json(number + 0.0))
            })
        }
        crate::types::DataType::Date | crate::types::DataType::Extended(ExtendedType::Date) => {
            let Some((date, time)) = value
                .as_str()
                .and_then(|text| text.split_once([' ', 'T']))
                .filter(|(_, time)| time.contains(':'))
            else {
                return Referenced::Unchanged;
            };
            let (time, era) = time
                .strip_suffix(" BC")
                .map_or((time, ""), |time| (time, " BC"));
            let time = time.trim_end_matches("+00").trim_end_matches('Z');
            if time.chars().all(|c| matches!(c, '0' | ':' | '.')) {
                Referenced::Value(serde_json::Value::String(format!("{date}{era}")))
            } else {
                Referenced::NoKey
            }
        }
        _ => Referenced::Unchanged,
    }
}

/// Child values must be compared in the referenced column's representation:
/// an integer can name a numeric key and a date can name a midnight timestamp.
pub(crate) fn key_for_type(
    data_type: Option<&crate::types::DataType>,
    value: &serde_json::Value,
) -> Result<SemanticKey, CassieError> {
    key_for_type_with_controls(
        data_type,
        value,
        PublicationControlScope::current_query_controls().as_ref(),
    )
}

fn key_for_type_with_controls(
    data_type: Option<&crate::types::DataType>,
    value: &serde_json::Value,
    controls: Option<&QueryExecutionControls>,
) -> Result<SemanticKey, CassieError> {
    use crate::types::extended::{index_key, ExtendedType};
    if data_type.is_some_and(|kind| kind.flattened() == &crate::types::DataType::Jsonb) {
        let key = JsonbKey::from_json(value, controls)?;
        return Ok(SemanticKey::from_semantic_values(vec![
            SemanticValue::Jsonb(key),
        ]));
    }
    let carrier = data_type.and_then(|data_type| match data_type.flattened() {
        crate::types::DataType::Timestamp => {
            cassie_storage::adapter::canonical_field_value(data_type, value)
        }
        crate::types::DataType::Extended(ExtendedType::Interval { .. }) => {
            index_key::interval_index_carrier(value)
        }
        crate::types::DataType::Extended(ExtendedType::Numeric(_)) => {
            index_key::numeric_index_carrier(value)
        }
        crate::types::DataType::Extended(ExtendedType::Real) => {
            index_key::real_stored_index_carrier(value)
        }
        crate::types::DataType::Extended(kind) if *kind != ExtendedType::Date => {
            cassie_storage::adapter::canonical_field_value(data_type, value)
        }
        _ => match referenced_form(data_type, value) {
            Referenced::Value(value) => Some(value),
            Referenced::Unchanged | Referenced::NoKey => None,
        },
    });
    Ok(foreign_key_value_key(carrier.as_ref().unwrap_or(value)))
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
    use super::{Cassie, ForeignKeyReferences};
    use crate::catalog::FieldConstraint;
    use crate::config::CassieRuntimeLimits;
    use crate::midge::adapter::PublicationControlScope;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;

    fn controls(budget: usize) -> QueryExecutionControls {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                ..CassieRuntimeLimits::default()
            },
            std::time::Instant::now(),
        )
    }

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

    /// Refs #1872.
    #[test]
    fn should_bound_wide_parent_key_memory_at_admission() {
        // Arrange
        let constraints = [reference_constraint()];
        let payload = serde_json::json!({"parent_pid": "x".repeat(4096)});
        let collect = |budget| {
            let controls = controls(budget);
            let _scope = PublicationControlScope::enter(Some(&controls));
            let mut references = ForeignKeyReferences::default();
            let result = references.collect("children", &constraints, &payload, None);
            let retained = controls.current_query_memory_bytes();
            let peak = controls.peak_query_memory_bytes();
            drop(references);
            (
                result,
                retained,
                peak,
                controls.current_query_memory_bytes(),
            )
        };
        let (first, retained, peak, released) = collect(128 * 1024);

        // Act
        let (denied, _, _, after_denial) = collect(peak.saturating_sub(1));
        let (fitting, _, _, after_success) = collect(peak);

        // Assert
        assert!(first.is_ok());
        assert!(retained >= 4096);
        assert!(matches!(denied, Err(CassieError::ResourceLimit(_))));
        assert!(fitting.is_ok());
        assert_eq!((released, after_denial, after_success), (0, 0, 0));
    }

    /// Refs #1872. An unproved reservation can arise during a private schema
    /// change. Exercise this fallback directly without weakening SQL binding.
    #[test]
    fn should_scan_an_unproved_parent_once_with_staged_replacements() {
        // Arrange
        let cassie = crate::app::Cassie::new_in_memory_with_config(
            crate::config::CassieRuntimeConfig::default(),
        )
        .unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE parents (pid INT, note TEXT)",
            "INSERT INTO parents VALUES (1, repeat('a', 8192)), (2, repeat('b', 8192))",
            "BEGIN",
            "UPDATE parents SET pid = 3 WHERE pid = 1",
        ] {
            cassie.execute_sql(&session, sql, vec![]).unwrap();
        }
        let mut constraint = reference_constraint();
        constraint.references_table = Some(cassie.midge.canonical_collection_name("parents"));
        let mut references = ForeignKeyReferences::default();
        for parent_pid in [2, 3, 2, 1] {
            references
                .collect(
                    "children",
                    std::slice::from_ref(&constraint),
                    &serde_json::json!({"parent_pid": parent_pid}),
                    None,
                )
                .unwrap();
        }
        let controls = controls(128 * 1024);
        let _scope = PublicationControlScope::enter(Some(&controls));
        let before = cassie.midge.query_scan_entries_for_diagnostics();

        // Act
        let (result, [probes, scans, decoded, _]) = Cassie::observe_foreign_key_work(|| {
            cassie.validate_foreign_key_references(Some(&session), "children", &references)
        });
        let entries = cassie.midge.query_scan_entries_for_diagnostics() - before;

        // Assert
        let Err(CassieError::ForeignKeyViolation {
            detail: Some(detail),
            ..
        }) = result
        else {
            panic!("expected the replaced key to be absent: {result:?}");
        };
        assert!(detail.contains("(parent_pid)=(1)"), "{detail}");
        // A single logical scan can open several native read-ahead pages.
        assert_eq!((probes, scans, decoded, entries), (0, 1, 2, 2));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
