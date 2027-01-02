//! Decides which rows duplicate each other under a unique constraint or index.
//!
//! Storage reserves a key for every row a rule covers, in the commit that
//! writes the row. The same key decides here, so a value means the same thing
//! whether its row is being checked, is staged in the transaction, or is
//! stored. That also makes each check one lookup instead of a scan.

use std::borrow::Cow;
use std::sync::Arc;

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;
use cassie_sql::catalog_declarations::UniqueViolationDetails;
use cassie_storage::adapter::{
    scalar_index_canonical_payload, unique_constraint_key_value, QueryStorageRequest,
};
use cassie_storage::row_blob::RowSchema;

use super::{
    Cassie, CassieSession, CollectionChanges, FieldConstraint, RowDecode, StagedWriteSnapshot,
    TransactionRowChange,
};
use crate::catalog::{CatalogQueryIndexes, IndexKind, IndexMeta, UniqueNullPolicy};
use crate::executor::filter::EvaluationMemory;
use crate::midge::adapter::PublicationControlScope;
use crate::midge::scalar_expression;
use crate::sql::binder::{unique_index_without_keys, unique_keys_of_another_form};
use crate::types::DataType;

/// How a rule derives a row's key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeyDefinition {
    source: KeySource,
    row_schema: Arc<RowSchema>,
}

#[derive(Debug, Clone, PartialEq)]
enum KeySource {
    /// One plain column, whether a constraint or an index covers it.
    Column {
        field: String,
        nulls_are_equal: bool,
    },
    Index(IndexMeta),
}

impl KeySource {
    fn of_index(index: &IndexMeta, has_jsonb_keys: bool) -> Self {
        match plain_column(index) {
            Some(field) if !has_jsonb_keys => Self::Column {
                field,
                nulls_are_equal: index.nulls_not_distinct(),
            },
            _ => Self::Index(index.clone()),
        }
    }
}

/// The key of one row under one rule, in the form storage reserves.
#[derive(Debug, Clone)]
pub(crate) struct UniqueKey {
    values: Vec<serde_json::Value>,
    encoded: Vec<u8>,
    held_memory: Option<Arc<QueryMemoryReservation>>,
}

/// The key as claims compare it: its value, or a list of them.
impl std::fmt::Display for UniqueKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let [value] = self.values.as_slice() {
            return write!(formatter, "{value}");
        }
        formatter.write_str("[")?;
        for (position, value) in self.values.iter().enumerate() {
            let separator = if position == 0 { "" } else { "," };
            write!(formatter, "{separator}{value}")?;
        }
        formatter.write_str("]")
    }
}

impl PartialEq for UniqueKey {
    fn eq(&self, other: &Self) -> bool {
        self.encoded == other.encoded
    }
}

impl Eq for UniqueKey {}

impl UniqueKey {
    fn new(
        values: Vec<serde_json::Value>,
        memory: Option<&EvaluationMemory>,
    ) -> Result<Self, CassieError> {
        let encoded_bytes = encoded_key_work_bytes(&values)?;
        if let Some(memory) = memory {
            memory.grow(encoded_bytes)?;
        }
        let mut encoded = Vec::new();
        encoded.try_reserve_exact(encoded_bytes).map_err(|error| {
            CassieError::ResourceLimit(format!("unable to allocate unique key encoding: {error}"))
        })?;
        for value in &values {
            cassie_storage::key_codec::append_scalar_value(&mut encoded, value)
                .map_err(cassie_storage::StorageError::from)?;
        }
        Ok(Self {
            values,
            encoded,
            held_memory: None,
        })
    }

    /// Keeps the part of `memory` that the key itself needs.
    fn holding(self, memory: EvaluationMemory) -> Result<Self, CassieError> {
        let bytes = self
            .values
            .iter()
            .try_fold(self.encoded.capacity(), |total, value| {
                cassie_runtime::memory::retained::add(
                    total,
                    cassie_runtime::accounted::json::retained_bytes(value)?,
                )
            })?;
        let mut memory = memory.into_reservation();
        if let Some(missing) = bytes.checked_sub(memory.bytes()) {
            memory.try_grow(missing)?;
        }
        memory.shrink_to(bytes);
        Ok(Self {
            held_memory: Some(Arc::new(memory)),
            ..self
        })
    }

    /// The encoded form and the memory that it is counted in.
    pub(crate) fn into_encoded(self) -> (Vec<u8>, Option<Arc<QueryMemoryReservation>>) {
        (self.encoded, self.held_memory)
    }

    /// The heap bytes of the key's encoded form.
    pub(crate) fn encoded_bytes(&self) -> usize {
        self.encoded.capacity()
    }

    /// The key as an index entry of row `id` stores it.
    pub(crate) fn into_index_entry(self, id: &str) -> Vec<u8> {
        let mut entry = self.encoded;
        cassie_storage::key_codec::append_index_entry_id(&mut entry, id);
        entry
    }

    /// What the index entry of every row with this key starts with, and the
    /// entries of no other row.
    pub(crate) fn index_entry_prefix(
        &self,
        memory: Option<&EvaluationMemory>,
    ) -> Result<Vec<u8>, CassieError> {
        if let Some(memory) = memory {
            memory.grow(cassie_runtime::memory::retained::add(
                self.encoded.capacity(),
                16,
            )?)?;
        }
        let mut prefix = self.encoded.clone();
        cassie_storage::key_codec::append_index_entry_id(&mut prefix, "");
        prefix.pop();
        Ok(prefix)
    }
}

impl KeyDefinition {
    pub(crate) fn is(self: &Arc<Self>, other: &Arc<Self>) -> bool {
        Arc::ptr_eq(self, other) || self == other
    }

    /// Whether both describe the table as it is at one point in time.
    pub(crate) fn shares_row_schema(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.row_schema, &other.row_schema) || self.row_schema == other.row_schema
    }

    /// `None` when no other row can duplicate `payload` under this rule.
    pub(crate) fn key_of(
        &self,
        payload: &serde_json::Value,
    ) -> Result<Option<UniqueKey>, CassieError> {
        let controls = PublicationControlScope::current_query_controls();
        let controls = controls.as_ref();
        let memory = controls.map(EvaluationMemory::new).transpose()?;
        let key = self.key_of_with_memory(payload, controls, memory.as_ref())?;
        hold(key, memory)
    }

    fn key_of_with_memory(
        &self,
        payload: &serde_json::Value,
        controls: Option<&QueryExecutionControls>,
        memory: Option<&EvaluationMemory>,
    ) -> Result<Option<UniqueKey>, CassieError> {
        let values = match &self.source {
            KeySource::Column {
                field,
                nulls_are_equal,
            } => {
                if let (Some(memory), Some(value)) = (memory, payload.get(field)) {
                    memory.grow(cassie_runtime::accounted::json::retained_bytes(value)?)?;
                }
                unique_constraint_key_value(field, *nulls_are_equal, &self.row_schema, payload)
                    .map(|value| vec![value])
            }
            KeySource::Index(index) => {
                let copy_bytes = cassie_runtime::accounted::json::retained_bytes(payload)?;
                let mut copy = memory.map(|memory| memory.scope(copy_bytes)).transpose()?;
                let payload = scalar_index_canonical_payload(&self.row_schema, payload);
                if let (Some(copy), Cow::Owned(_)) = (copy.as_mut(), &payload) {
                    copy.retain(copy_bytes);
                }
                drop(copy);
                if !scalar_expression::matches_predicate(
                    index,
                    &payload,
                    &self.row_schema,
                    controls,
                    memory,
                )? {
                    return Ok(None);
                }
                scalar_expression::key_values(index, &payload, &self.row_schema, controls, memory)?
            }
        };
        values
            .map(|values| UniqueKey::new(values, memory))
            .transpose()
    }

    pub(crate) fn key_of_change_with_controls(
        &self,
        change: &TransactionRowChange,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Option<UniqueKey>, CassieError> {
        let memory = controls.map(EvaluationMemory::new).transpose()?;
        let key = self.key_of_change_with_memory(change, controls, memory.as_ref())?;
        hold(key, memory)
    }

    pub(crate) fn key_of_change_with_memory(
        &self,
        change: &TransactionRowChange,
        controls: Option<&QueryExecutionControls>,
        memory: Option<&EvaluationMemory>,
    ) -> Result<Option<UniqueKey>, CassieError> {
        match change {
            TransactionRowChange::Upsert(payload) => {
                if let Some(memory) = memory {
                    memory.grow(payload.unpacking_bytes())?;
                }
                let unpacked = payload.unpack();
                self.key_of_with_memory(&unpacked, controls, memory)
            }
            TransactionRowChange::Delete => Ok(None),
        }
    }
}

#[cfg(test)]
impl KeyDefinition {
    /// The key of one column, for tests that have no table.
    pub(crate) fn of_column(field: &str, data_type: DataType) -> Arc<Self> {
        let schema = crate::types::Schema {
            fields: vec![crate::types::FieldSchema {
                name: field.to_owned(),
                data_type,
                nullable: true,
            }],
        };
        Arc::new(Self {
            source: KeySource::Column {
                field: field.to_owned(),
                nulls_are_equal: false,
            },
            row_schema: Arc::new(RowSchema::from_schema(&schema)),
        })
    }
}

/// A unique constraint or index of one table, and where its keys are reserved.
#[derive(Debug)]
pub(crate) struct UniqueRule {
    definition: Arc<KeyDefinition>,
    reservations: Reservations,
    violation: UniqueViolationDetails,
    /// The constraint this rule enforces. Concurrent transactions claim its
    /// keys, and the second one waits for the first to end.
    constraint: Option<ConstraintName>,
}

#[derive(Debug)]
enum Reservations {
    Constraint(String),
    Index(IndexMeta),
    /// Nothing is reserved because no row is stored.
    NoStoredRows,
    /// The rule is new in this transaction, so only the rows can answer.
    NotReserved,
}

/// How transactions name a constraint when they claim its keys.
#[derive(Debug, Clone)]
pub(crate) struct ConstraintName {
    pub(crate) name: String,
    pub(crate) column: String,
}

impl UniqueRule {
    pub(crate) fn definition(&self) -> &Arc<KeyDefinition> {
        &self.definition
    }

    pub(crate) fn constraint(&self) -> Option<&ConstraintName> {
        self.constraint.as_ref()
    }

    pub(crate) fn violation(&self, key: &UniqueKey) -> CassieError {
        if let KeySource::Index(index) = &self.definition.source {
            let expressions = index.normalized_expressions();
            if !expressions.is_empty() {
                // A key holds the columns first and the expressions after them.
                let labels = index
                    .normalized_fields()
                    .iter()
                    .map(|field| cassie_catalog::object_identity::quote_identifier(field))
                    .chain(expressions.iter().map(|expression| {
                        crate::catalog::virtual_views::format_stored_expression(expression)
                    }))
                    .collect::<Vec<_>>()
                    .join(", ");
                let values = key
                    .values
                    .iter()
                    .map(|value| {
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let name = &self.violation.constraint;
                return cassie_runtime::DiagnosticError::new(
                    "23505",
                    format!("duplicate key value violates unique constraint \"{name}\""),
                )
                .with_detail(format!("Key ({labels})=({values}) already exists."))
                .with_constraint(&self.violation.table, name)
                .into();
            }
        }
        let UniqueViolationDetails {
            table,
            column,
            constraint,
        } = self.violation.clone();
        let key = cassie_runtime::key_text(&column, &key.values.iter().collect::<Vec<_>>());
        CassieError::UniqueViolation {
            table,
            column,
            constraint,
            detail: Some(format!("{key} already exists.")),
        }
    }

    /// The row's key when a duplicate of it would violate the rule.
    pub(crate) fn key_of(
        &self,
        payload: &serde_json::Value,
    ) -> Result<Option<UniqueKey>, CassieError> {
        self.definition.key_of(payload)
    }

    /// Whether the rule compares exactly the columns in `fields`, in any order.
    pub(crate) fn compares_columns(&self, fields: &[String]) -> bool {
        match &self.definition.source {
            KeySource::Column { field, .. } => fields == std::slice::from_ref(field),
            KeySource::Index(index) => {
                let columns = index.normalized_fields();
                index.predicate.is_none()
                    && index.expressions.is_empty()
                    && columns.len() == fields.len()
                    && columns.iter().all(|column| fields.contains(column))
            }
        }
    }

    /// A foreign-key probe needs a complete reservation or proof that the
    /// stored table is empty. A scan-only rule would otherwise rescan the
    /// parent for every distinct reference.
    pub(crate) fn proves_reference(&self, columns: &[String]) -> bool {
        !matches!(self.reservations, Reservations::NotReserved) && self.compares_columns(columns)
    }

    /// Whether a new value in `column` can change a row's key under this rule.
    pub(crate) fn may_read_column(&self, column: &str) -> bool {
        match &self.definition.source {
            KeySource::Column { field, .. } => field.eq_ignore_ascii_case(column),
            KeySource::Index(index) => {
                index
                    .predicate
                    .iter()
                    .chain(&index.expressions)
                    .any(|expression| may_name_column(expression, column))
                    || index
                        .normalized_fields()
                        .iter()
                        .any(|field| field.eq_ignore_ascii_case(column))
            }
        }
    }

    /// Whether this is the index that an `ON CONFLICT` clause resolved to.
    pub(crate) fn is_index(&self, name: &str) -> bool {
        matches!(&self.definition.source, KeySource::Index(index) if index.name.eq_ignore_ascii_case(name))
    }

    /// The name violations are reported under.
    pub(crate) fn name(&self) -> &str {
        &self.violation.constraint
    }
}

/// Whether the text of an index expression can name `column`. A word that is a
/// function, a keyword or part of a string counts too, which is only careful.
fn may_name_column(expression: &str, column: &str) -> bool {
    let is_word = |character: char| character.is_alphanumeric() || matches!(character, '_' | '$');
    !column.chars().all(is_word)
        || expression
            .split(|character| !is_word(character))
            .any(|word| word.eq_ignore_ascii_case(column))
}

/// Every unique rule of one table, resolved once for the rows of a statement.
#[derive(Debug, Default)]
pub(crate) struct UniqueRules {
    rules: Vec<UniqueRule>,
    /// A unique index that startup could not rebuild. It has no keys, so that
    /// nothing tells whether a new row repeats one.
    without_keys: Option<IndexMeta>,
}

impl UniqueRules {
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, UniqueRule> {
        self.rules.iter()
    }

    /// Fails while the table has a unique index without keys.
    fn check_keys(&self) -> Result<(), CassieError> {
        self.without_keys
            .as_ref()
            .map_or(Ok(()), |index| Err(unique_index_without_keys(index)))
    }
}

impl Cassie {
    pub(crate) fn validate_unique_indexes_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        indexes: &[IndexMeta],
    ) -> Result<(), CassieError> {
        let rows = self.scan_documents_batched_for_session(session, collection, 1024)?;
        for index in indexes.iter().filter(|index| index.unique) {
            let mut index = index.clone();
            if self.catalog.index_has_jsonb_keys(&index) {
                // Storage gives every new index exact JSONB keys when it builds it.
                index.use_exact_jsonb_keys();
            }
            let definition = self.index_key_definition(collection, &index)?;
            let mut keys = std::collections::HashSet::<Vec<u8>>::new();
            for document in rows.iter().flatten() {
                let Some(key) = definition.key_of(&document.payload)? else {
                    continue;
                };
                if !keys.insert(key.encoded) {
                    let details = index.unique_violation_details(collection);
                    return Err(CassieError::UniqueViolation {
                        detail: cassie_runtime::row_key_text(&details.column, &document.payload)
                            .map(|key| format!("{key} is duplicated.")),
                        table: details.table,
                        column: details.column,
                        constraint: details.constraint,
                    });
                }
            }
        }
        Ok(())
    }

    /// How the rows of `collection` get their keys in `index`.
    pub(crate) fn index_key_definition(
        &self,
        collection: &str,
        index: &IndexMeta,
    ) -> Result<Arc<KeyDefinition>, CassieError> {
        Ok(Arc::new(KeyDefinition {
            source: KeySource::of_index(index, self.catalog.index_has_jsonb_keys(index)),
            row_schema: Arc::new(self.midge.row_schema(collection)?),
        }))
    }

    /// [`Self::index_key_definition`] once the column `field` is a `data_type`.
    pub(crate) fn index_key_definition_with_type(
        &self,
        collection: &str,
        index: &IndexMeta,
        field: &str,
        data_type: &DataType,
    ) -> Result<KeyDefinition, CassieError> {
        let mut row_schema = self.midge.row_schema(collection)?;
        for stored in &mut row_schema.fields {
            if !stored.retired && stored.name == field {
                stored.data_type.clone_from(data_type);
            }
        }
        if self.midge.legacy_jsonb_unique_index(index, &row_schema)? {
            return Err(unique_keys_of_another_form(index, field));
        }
        Ok(KeyDefinition {
            source: KeySource::of_index(index, self.catalog.index_has_jsonb_keys(index)),
            row_schema: Arc::new(row_schema),
        })
    }

    /// The rules that a write to `collection` has to keep.
    pub(crate) fn unique_rules(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
    ) -> Result<Arc<UniqueRules>, CassieError> {
        let resolve = || self.resolve_unique_rules(collection).map(Arc::new);
        match session {
            Some(session) => {
                session.unique_rules_of_statement(collection, self.catalog.version(), resolve)
            }
            None => resolve(),
        }
    }

    /// Fails while `collection` has a unique index without keys, for a writer
    /// that leaves the check of its rows to storage.
    pub(crate) fn check_unique_index_keys(&self, collection: &str) -> Result<(), CassieError> {
        let indexes = self.catalog.list_indexes(collection);
        indexes
            .iter()
            .find(|index| index.unique && index.is_outdated())
            .map_or(Ok(()), |index| Err(unique_index_without_keys(index)))
    }

    fn resolve_unique_rules(&self, collection: &str) -> Result<UniqueRules, CassieError> {
        let constraints = self.catalog.get_constraints(collection);
        let mut indexes = self.catalog.list_indexes(collection);
        indexes.retain(|index| index.unique && index.kind == IndexKind::Scalar);
        if let Some(at) = indexes.iter().position(IndexMeta::is_outdated) {
            return Ok(UniqueRules {
                rules: Vec::new(),
                without_keys: Some(indexes.swap_remove(at)),
            });
        }
        let enforced = crate::catalog::single_column_keys(&constraints);
        if enforced.is_empty() && indexes.is_empty() {
            return Ok(UniqueRules::default());
        }
        let stored = self.midge.load_constraints(collection)?;
        let table = RuledTable {
            cassie: self,
            collection,
            row_schema: Arc::new(self.midge.row_schema(collection)?),
            reserved_columns: stored
                .iter()
                .filter(|constraint| {
                    crate::catalog::enforces_single_column_uniqueness(constraint, &stored)
                })
                .map(|constraint| constraint.field.clone())
                .collect(),
        };
        let mut rules = Vec::with_capacity(enforced.len() + indexes.len());
        for constraint in &enforced {
            let nulls_are_equal = nulls_are_equal(constraint);
            // Exact JSONB keys exist only in the index that backs the constraint.
            let backing = indexes
                .iter()
                .position(|index| index.backs_exact_jsonb_field(&constraint.field, nulls_are_equal))
                .filter(|_| table.is_jsonb(&constraint.field));
            let mut rule = match backing {
                Some(at) => table.index_rule(&indexes.remove(at))?,
                None => table.constraint_rule(constraint)?,
            };
            rule.constraint = Some(ConstraintName {
                name: constraint.unique_constraint_name(collection),
                column: constraint.field.clone(),
            });
            rules.push(rule);
        }
        for index in &indexes {
            let rule = table.index_rule(index)?;
            // An index with the same keys as a constraint has the same duplicates.
            if !rules
                .iter()
                .any(|known| known.definition.is(&rule.definition))
            {
                rules.push(rule);
            }
        }
        // A row that breaks several rules names the primary key, as in PostgreSQL.
        if let Some(key) = constraints.iter().find(|constraint| constraint.primary_key) {
            let name = key
                .primary_key_name
                .clone()
                .unwrap_or_else(|| format!("{}_pkey", crate::catalog::local_name(collection)));
            rules.sort_by_key(|rule| rule.name() != name);
        }
        Ok(UniqueRules {
            rules,
            without_keys: None,
        })
    }

    /// Fails when another row already holds one of `payload`'s keys.
    pub(crate) fn validate_unique_rules(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &serde_json::Value,
        except: Option<&str>,
    ) -> Result<(), CassieError> {
        let rules = self.unique_rules(session, collection)?;
        rules.check_keys()?;
        for rule in rules.iter() {
            let Some(key) = rule.key_of(payload)? else {
                continue;
            };
            if self
                .unique_key_owner(session, collection, rule, &key, except)?
                .is_some()
                && !self.is_unique_key_contended(session, collection, rule, &key)
            {
                return Err(rule.violation(&key));
            }
        }
        Ok(())
    }

    /// The row that holds `key` in `collection` as `session` sees it, other
    /// than `except`.
    pub(crate) fn unique_key_owner(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        rule: &UniqueRule,
        key: &UniqueKey,
        except: Option<&str>,
    ) -> Result<Option<String>, CassieError> {
        let snapshot = session.map_or_else(StagedWriteSnapshot::default, |session| {
            session.staged_write_snapshot(collection)
        });
        let staged = snapshot.ordered_changes();
        if let Some(owner) = self.stored_key_owner(collection, rule, key, staged)? {
            if except != Some(owner.as_str()) {
                let still_holds_key = match staged.get(&owner) {
                    Some(change) => {
                        let controls =
                            PublicationControlScope::current_query_controls().or_else(|| {
                                session
                                    .and_then(CassieSession::statement_execution_controls)
                                    .cloned()
                            });
                        rule.definition
                            .key_of_change_with_controls(change, controls.as_ref())?
                            .as_ref()
                            == Some(key)
                    }
                    None => true,
                };
                if still_holds_key {
                    return Ok(Some(owner));
                }
            }
        }
        staged.row_with_key(&rule.definition, key, except)
    }

    fn stored_key_owner(
        &self,
        collection: &str,
        rule: &UniqueRule,
        key: &UniqueKey,
        staged: &CollectionChanges,
    ) -> Result<Option<String>, CassieError> {
        match &rule.reservations {
            Reservations::Constraint(field) => {
                let value = &key.values[0];
                let owner = self
                    .midge
                    .unique_constraint_reservation_owner(collection, field, value)?;
                if owner.is_none() && value.is_null() {
                    // Earlier versions reserved nothing for some NULLs that a
                    // NULLS NOT DISTINCT constraint compares.
                    return self.scan_stored_rows_for_key(collection, rule, key, staged);
                }
                Ok(owner)
            }
            Reservations::Index(index) => Ok(self.midge.unique_scalar_index_reservation_owner(
                collection,
                index,
                &key.values,
            )?),
            Reservations::NoStoredRows => Ok(None),
            Reservations::NotReserved => {
                self.scan_stored_rows_for_key(collection, rule, key, staged)
            }
        }
    }

    /// Compares every stored row that `staged` neither replaces nor deletes.
    fn scan_stored_rows_for_key(
        &self,
        collection: &str,
        rule: &UniqueRule,
        key: &UniqueKey,
        staged: &CollectionChanges,
    ) -> Result<Option<String>, CassieError> {
        let controls = PublicationControlScope::current_query_controls()
            .unwrap_or_else(|| self.runtime.query_controls(std::time::Instant::now()));
        let mut owner = None;
        self.midge.scan_rows_until::<CassieError, _>(
            collection,
            RowDecode::Full,
            &controls.storage_request(),
            |row| {
                if !staged.contains_key(&row.id) && rule.key_of(&row.payload)?.as_ref() == Some(key)
                {
                    owner = Some(row.id);
                }
                Ok(owner.is_none())
            },
        )?;
        Ok(owner)
    }
}

/// A table whose rules are being resolved.
struct RuledTable<'a> {
    cassie: &'a Cassie,
    collection: &'a str,
    row_schema: Arc<RowSchema>,
    /// The columns whose constraint has its keys in storage.
    reserved_columns: Vec<String>,
}

impl RuledTable<'_> {
    fn is_jsonb(&self, field: &str) -> bool {
        self.row_schema
            .active_field(field)
            .is_some_and(|field| field.data_type.flattened() == &DataType::Jsonb)
    }

    fn constraint_rule(&self, constraint: &FieldConstraint) -> Result<UniqueRule, CassieError> {
        let nulls_are_equal = nulls_are_equal(constraint);
        Ok(UniqueRule {
            definition: self.definition(KeySource::Column {
                field: constraint.field.clone(),
                nulls_are_equal,
            }),
            reservations: if self.reserved_columns.contains(&constraint.field) {
                Reservations::Constraint(constraint.field.clone())
            } else {
                self.without_reservations()?
            },
            violation: UniqueViolationDetails {
                table: self.collection.to_owned(),
                column: constraint.field.clone(),
                constraint: constraint.unique_constraint_name(self.collection),
            },
            constraint: None,
        })
    }

    fn index_rule(&self, index: &IndexMeta) -> Result<UniqueRule, CassieError> {
        let midge = &self.cassie.midge;
        let stored = midge.get_index(self.collection, &index.name)?;
        let has_jsonb_keys = self.cassie.catalog.index_has_jsonb_keys(index);
        // Stored JSONB keys say which format they are in.
        let index = match &stored {
            Some(stored) if has_jsonb_keys => stored,
            _ => index,
        };
        if has_jsonb_keys && midge.legacy_jsonb_unique_index(index, &self.row_schema)? {
            return Err(cassie_storage::StorageError::LegacyJsonbIndex(index.name.clone()).into());
        }
        Ok(UniqueRule {
            definition: self.definition(KeySource::of_index(index, has_jsonb_keys)),
            violation: index.unique_violation_details(self.collection),
            reservations: match &stored {
                Some(stored) if reserves_keys_of(stored, index) => {
                    Reservations::Index(stored.clone())
                }
                _ => self.without_reservations()?,
            },
            constraint: None,
        })
    }

    fn definition(&self, source: KeySource) -> Arc<KeyDefinition> {
        Arc::new(KeyDefinition {
            source,
            row_schema: Arc::clone(&self.row_schema),
        })
    }

    /// A statement sees one version of the stored rows, so a table that starts
    /// without any keeps none until the statement ends.
    fn without_reservations(&self) -> Result<Reservations, CassieError> {
        let first = self.cassie.midge.scan_rows_batched_limit(
            self.collection,
            1,
            RowDecode::Full,
            Some(1),
        )?;
        Ok(if first.iter().all(Vec::is_empty) {
            Reservations::NoStoredRows
        } else {
            Reservations::NotReserved
        })
    }
}

fn nulls_are_equal(constraint: &FieldConstraint) -> bool {
    constraint.unique_null_policy == UniqueNullPolicy::NotDistinct
}

fn hold(
    key: Option<UniqueKey>,
    memory: Option<EvaluationMemory>,
) -> Result<Option<UniqueKey>, CassieError> {
    match (key, memory) {
        (Some(key), Some(memory)) => key.holding(memory).map(Some),
        (key, _) => Ok(key),
    }
}

/// The bytes that encoding `values` needs at most, with its temporary copies.
fn encoded_key_work_bytes(values: &[serde_json::Value]) -> Result<usize, CassieError> {
    values.iter().try_fold(0, |total, value| {
        let bytes = match value {
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
                32
            }
            serde_json::Value::String(value) => {
                // Only a zero byte is escaped, with a second one.
                let escapes = value.bytes().filter(|byte| *byte == 0).count();
                cassie_runtime::memory::retained::add(
                    value.len(),
                    cassie_runtime::memory::retained::add(escapes, 8)?,
                )?
            }
            serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                let retained = cassie_runtime::accounted::json::retained_bytes(value)?;
                let serialized = cassie_runtime::memory::retained::serialized_json_bytes(value)?;
                cassie_runtime::memory::retained::add(
                    cassie_runtime::memory::retained::mul(retained, 2)?,
                    cassie_runtime::memory::retained::mul(serialized, 3)?,
                )?
            }
        };
        cassie_runtime::memory::retained::add(total, bytes)
    })
}

/// The only column of an index that has neither expressions nor a predicate.
fn plain_column(index: &IndexMeta) -> Option<String> {
    if index.predicate.is_some() || !index.expressions.is_empty() {
        return None;
    }
    let mut fields = index.normalized_fields();
    if fields.len() == 1 {
        fields.pop()
    } else {
        None
    }
}

/// Whether the keys storage reserves for `stored` are the ones `index` defines.
fn reserves_keys_of(stored: &IndexMeta, index: &IndexMeta) -> bool {
    stored.unique
        && stored.kind == IndexKind::Scalar
        && stored.nulls_not_distinct() == index.nulls_not_distinct()
        && stored.normalized_fields() == index.normalized_fields()
        && stored.expressions == index.expressions
        && stored.predicate == index.predicate
        && index
            .storage_id()
            .is_none_or(|identity| stored.storage_id() == Some(identity))
        && index
            .relation_id()
            .is_none_or(|identity| stored.relation_id() == Some(identity))
}

#[cfg(test)]
#[path = "unique_rules_tests.rs"]
mod tests;
