//! Ordered conflict retry proposals owned by statement and transaction snapshots.

mod memory;
#[cfg(test)]
#[path = "conflict_intents/rename_tests.rs"]
mod rename_tests;

use std::mem::size_of;
use std::ops::Deref;
use std::sync::Arc;

use crate::catalog::FunctionMeta;
use crate::sql::ast::{IdentifierPath, InsertSource, InsertStatement};
use crate::types::Value;
use cassie_catalog::CollectionSchema;
use cassie_runtime::accounted::json_arena::{
    parse_value_in_reserved_memory, parse_value_with_optional_controls, ValueParseError,
};
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

use super::shared_list::SharedList;
use super::{
    rename_expression_column, rename_payload_field, rename_stored_column, replace_owned_name,
};
use cassie_runtime::CassieError;

type Functions = std::collections::HashMap<String, FunctionMeta>;

/// What every row that one INSERT proposes needs to retry its conflict action.
#[derive(Debug, Clone)]
pub(crate) struct ConflictSource {
    pub(crate) statement: InsertStatement,
    pub(crate) params: Vec<Value>,
    pub(crate) user_functions: Functions,
    pub(crate) schema: CollectionSchema,
}

/// One statement's [`ConflictSource`], shared by the intents of its rows.
#[derive(Debug)]
pub(crate) struct SharedConflictSource {
    source: ConflictSource,
    /// A later statement can use the provisional result of this upsert.
    returned: bool,
    memory: QueryMemoryReservation,
}

impl Deref for SharedConflictSource {
    type Target = ConflictSource;

    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

impl SharedConflictSource {
    pub(crate) fn new(
        statement: &InsertStatement,
        params: &[Value],
        user_functions: &Functions,
        schema: &CollectionSchema,
        controls: &QueryExecutionControls,
    ) -> Result<Arc<Self>, CassieError> {
        let memory = controls.reserve_query_memory(memory::source_bytes(
            statement,
            params,
            user_functions,
            schema,
            controls,
        )?)?;
        // Retry needs only the target, conflict clause and target alias. The
        // source and RETURNING have already executed.
        let returned = !statement.returning.is_empty();
        let statement = InsertStatement {
            table: statement.table.clone(),
            on_conflict: statement.on_conflict.clone(),
            alias: statement.alias.clone(),
            columns: Vec::new(),
            array_targets: Vec::new(),
            source: InsertSource::Values(Vec::new()),
            returning: Vec::new(),
            overriding: None,
            returning_aliases: None,
            ctes: Vec::new(),
            casts: Vec::new(),
        };
        Ok(Arc::new(Self {
            returned,
            source: ConflictSource {
                statement,
                params: params.to_vec(),
                user_functions: user_functions.clone(),
                schema: schema.clone(),
            },
            memory,
        }))
    }

    fn remap(
        &self,
        extra_bytes: usize,
        controls: Option<&QueryExecutionControls>,
        edit: impl FnOnce(&mut ConflictSource) -> Result<(), CassieError>,
    ) -> Result<Arc<Self>, CassieError> {
        let mut memory = remap_memory(&self.memory, extra_bytes, controls)?;
        let mut source = self.source.clone();
        edit(&mut source)?;
        if let Some(controls) = controls {
            let retained = memory::source_bytes(
                &source.statement,
                &source.params,
                &source.user_functions,
                &source.schema,
                controls,
            )?;
            settle_remap(&mut memory, retained)?;
        }
        Ok(Arc::new(Self {
            source,
            returned: self.returned,
            memory,
        }))
    }
}

/// One upsert of a proposed row, which a later conflict can still retarget.
#[derive(Debug)]
pub(crate) struct OwnedConflictIntent {
    pub(crate) provisional_id: String,
    /// The proposed row as JSON text. Few intents are ever retried, and the
    /// staged write already holds the row as a tree.
    payload: String,
    /// How often the row had been staged before this upsert, and after it. A
    /// gap between two intents of a row is a change that no intent repeats.
    pub(crate) versions: std::ops::Range<u64>,
    /// The version of the catalog that the transaction had changed for itself
    /// before this upsert, if any.
    pub(crate) catalog_version: Option<u64>,
    pub(crate) source: Arc<SharedConflictSource>,
    memory: QueryMemoryReservation,
}

impl OwnedConflictIntent {
    fn new(
        source: &Arc<SharedConflictSource>,
        provisional_id: &str,
        payload: &serde_json::Value,
        versions: std::ops::Range<u64>,
        catalog_version: Option<u64>,
        controls: &QueryExecutionControls,
    ) -> Result<Arc<Self>, CassieError> {
        let memory =
            controls.reserve_query_memory(memory::intent_bytes(provisional_id, payload)?)?;
        Ok(Arc::new(Self {
            provisional_id: provisional_id.to_owned(),
            payload: payload_text(payload)?,
            versions,
            catalog_version,
            source: Arc::clone(source),
            memory,
        }))
    }

    /// The proposed row.
    pub(crate) fn payload(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<Accounted<serde_json::Value>, CassieError> {
        let memory = controls.reserve_query_memory(memory::payload_decode_bytes(&self.payload)?)?;
        let payload = parse_value_in_reserved_memory(self.payload.as_bytes(), controls)
            .map_err(payload_error)?;
        Ok(Accounted::from_admitted(payload, memory))
    }

    /// This row under `source`, with its payload changed by `edit`.
    fn remap(
        &self,
        source: Arc<SharedConflictSource>,
        longer_name: usize,
        controls: Option<&QueryExecutionControls>,
        edit: Option<&dyn Fn(&mut serde_json::Value)>,
    ) -> Result<Arc<Self>, CassieError> {
        let extra = if edit.is_some() {
            add(memory::payload_decode_bytes(&self.payload)?, longer_name)?
        } else {
            0
        };
        let mut memory = remap_memory(&self.memory, extra, controls)?;
        let payload = match edit {
            Some(edit) => {
                let mut payload = parse_value_with_optional_controls(self.payload.as_bytes(), None)
                    .map_err(payload_error)?
                    .get()
                    .clone();
                edit(&mut payload);
                let retained = memory::intent_bytes(&self.provisional_id, &payload)?;
                let payload = payload_text(&payload)?;
                settle_remap(&mut memory, retained)?;
                payload
            }
            None => self.payload.clone(),
        };
        Ok(Arc::new(Self {
            provisional_id: self.provisional_id.clone(),
            payload,
            versions: self.versions.clone(),
            catalog_version: self.catalog_version,
            source,
            memory,
        }))
    }
}

fn payload_text(payload: &serde_json::Value) -> Result<String, CassieError> {
    serde_json::to_string(payload).map_err(|error| {
        CassieError::Execution(format!("unable to keep a proposed row for retry: {error}"))
    })
}

fn payload_error(error: ValueParseError) -> CassieError {
    match error {
        ValueParseError::Controlled(error) => error,
        ValueParseError::Invalid => {
            CassieError::Execution("a proposed row kept for retry is not valid JSON".to_owned())
        }
    }
}

fn remap_memory(
    current: &QueryMemoryReservation,
    extra_bytes: usize,
    controls: Option<&QueryExecutionControls>,
) -> Result<QueryMemoryReservation, CassieError> {
    let bytes = add(current.bytes(), extra_bytes)?;
    match controls {
        Some(controls) => controls.reserve_query_memory(bytes),
        None => Ok(current.try_sibling(bytes)?),
    }
}

fn settle_remap(memory: &mut QueryMemoryReservation, retained: usize) -> Result<(), CassieError> {
    if retained > memory.bytes() {
        return Err(CassieError::ResourceLimit(
            "conflict intent remap exceeded admitted capacity".to_owned(),
        ));
    }
    memory.shrink_to(retained);
    Ok(())
}

/// Whether a later statement relied on a proposal belongs to the particular
/// transaction version. Savepoints still share the payload of the intent.
#[derive(Debug, Clone)]
struct Entry {
    intent: Arc<OwnedConflictIntent>,
    dependent_write: bool,
}

/// One version of the list. The versions that savepoints and statements keep
/// share all parts of `entries` that were full when they parted.
#[derive(Debug)]
struct IntentDirectory {
    entries: SharedList<Entry>,
    memory: QueryMemoryReservation,
}

impl IntentDirectory {
    /// What a version with this many intents keeps alive besides them.
    const fn bytes(intents: usize) -> usize {
        size_of::<Self>() + 2 * size_of::<usize>() + SharedList::<Entry>::pushed_bytes(intents)
    }
}

/// The upserts of proposed rows, in the order in which they ran.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConflictIntents(Option<Arc<IntentDirectory>>);

impl super::CassieSession {
    /// Record dependencies only on the working statement fork. A failed write
    /// drops its fork, and a savepoint keeps the preceding directory.
    pub(crate) fn note_later_write(
        &self,
        row_target: Option<&str>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        transaction
            .conflict_intents
            .note_later_write(row_target, controls)
    }
}

impl ConflictIntents {
    pub(crate) fn len(&self) -> usize {
        self.0
            .as_ref()
            .map_or(0, |directory| directory.entries.len())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> + '_ {
        self.0.iter().flat_map(|directory| directory.entries.iter())
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Arc<OwnedConflictIntent>> + '_ {
        self.entries().map(|entry| &entry.intent)
    }

    pub(crate) fn with_dependencies(&self) -> impl Iterator<Item = (&OwnedConflictIntent, bool)> {
        self.entries()
            .map(|entry| (entry.intent.as_ref(), entry.dependent_write))
    }

    fn note_later_write(
        &mut self,
        row_target: Option<&str>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        // A client may feed a returned value into an ordinary write. An UPDATE
        // or DELETE can also miss the concurrent winner on the same table,
        // so its dependency exists even when the statement matched no rows.
        let affected = |entry: &Entry| {
            let source = &entry.intent.source;
            source.returned
                || row_target == Some(source.statement.table.as_str())
                || row_target == Some(source.schema.collection.as_str())
        };
        if !self
            .entries()
            .any(|entry| !entry.dependent_write && affected(entry))
        {
            return Ok(());
        }
        let mut marked = Self::default();
        for entry in self.entries() {
            controls.check_interruption()?;
            let mut entry = entry.clone();
            entry.dependent_write |= affected(&entry);
            marked.push(entry, Some(controls))?;
        }
        *self = marked;
        Ok(())
    }

    pub(super) fn clear(&mut self) {
        self.0 = None;
    }

    pub(super) fn stage(
        &mut self,
        source: &Arc<SharedConflictSource>,
        provisional_id: &str,
        payload: &serde_json::Value,
        versions: std::ops::Range<u64>,
        catalog_version: Option<u64>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let intent = OwnedConflictIntent::new(
            source,
            provisional_id,
            payload,
            versions,
            catalog_version,
            controls,
        )?;
        self.push(
            Entry {
                intent,
                dependent_write: false,
            },
            Some(controls),
        )
    }

    pub(super) fn published(
        &self,
        base: &Self,
        working: Self,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        if self.same_directory(base) {
            return Ok(working);
        }
        if working.same_directory(base) {
            return Ok(self.clone());
        }
        if !base.is_prefix_of(self) || !base.is_prefix_of(&working) {
            return Err(changed_intents());
        }
        let mut merged = self.clone();
        for entry in working.entries().skip(base.len()) {
            merged.push(entry.clone(), controls)?;
        }
        Ok(merged)
    }

    fn is_prefix_of(&self, longer: &Self) -> bool {
        self.len() <= longer.len()
            && self.entries().zip(longer.entries()).all(|(one, other)| {
                Arc::ptr_eq(&one.intent, &other.intent)
                    && one.dependent_write == other.dependent_write
            })
    }

    fn same_directory(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }

    /// Adds an intent behind the others. If another version shares this list,
    /// only its last part is copied.
    fn push(
        &mut self,
        entry: Entry,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        let bytes = IntentDirectory::bytes(self.len() + 1);
        if let Some(owner) = self.0.as_mut().and_then(Arc::get_mut) {
            let added = bytes.saturating_sub(owner.memory.bytes());
            owner.memory.try_grow(added)?;
            owner.entries.push(entry);
            return Ok(());
        }
        let memory = match controls {
            Some(controls) => controls.reserve_query_memory(bytes)?,
            None => entry.intent.memory.try_sibling(bytes)?,
        };
        let mut entries = self
            .0
            .as_ref()
            .map_or_else(SharedList::default, |shared| shared.entries.clone());
        entries.push(entry);
        self.0 = Some(Arc::new(IntentDirectory { entries, memory }));
        Ok(())
    }

    pub(super) fn without_collection(
        &self,
        collection: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        let keep = |intent: &OwnedConflictIntent| {
            !crate::catalog::name_matches(&intent.source.schema.collection, collection)
        };
        let mut surviving = 0;
        for intent in self.iter() {
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            surviving += usize::from(keep(intent));
        }
        if surviving == self.len() {
            return Ok(self.clone());
        }
        let mut filtered = Self::default();
        for entry in self.entries().filter(|entry| keep(&entry.intent)) {
            filtered.push(entry.clone(), controls)?;
        }
        Ok(filtered)
    }

    pub(super) fn rename_collection(
        &mut self,
        current: &str,
        next: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        // Parsing retains the rendered path and up to three components.
        let extra = add(
            mul(next.len(), 8)?,
            4 * size_of::<crate::sql::ast::IdentifierComponent>(),
        )?;
        self.remap(
            current,
            controls,
            |source| {
                source.remap(extra, controls, |source| {
                    replace_owned_name(&mut source.schema.collection, next);
                    source.statement.table =
                        IdentifierPath::parse(next).map_err(CassieError::Parse)?;
                    Ok(())
                })
            },
            |intent, source| intent.remap(source, 0, controls, None),
        )
    }

    pub(super) fn rename_column(
        &mut self,
        collection: &str,
        current_key: &str,
        next: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        self.remap(
            collection,
            controls,
            |source| {
                let extra = memory::column_rename_bytes(source, current_key, next)?;
                source.remap(extra, controls, |source| {
                    rename_column(source, current_key, next);
                    Ok(())
                })
            },
            |intent, source| {
                let rename = |payload: &mut serde_json::Value| {
                    rename_payload_field(payload, current_key, next);
                };
                intent.remap(source, next.len(), controls, Some(&rename))
            },
        )
    }

    fn remap(
        &mut self,
        collection: &str,
        controls: Option<&QueryExecutionControls>,
        edit_source: impl Fn(&SharedConflictSource) -> Result<Arc<SharedConflictSource>, CassieError>,
        edit: impl Fn(
            &OwnedConflictIntent,
            Arc<SharedConflictSource>,
        ) -> Result<Arc<OwnedConflictIntent>, CassieError>,
    ) -> Result<(), CassieError> {
        let matches = |intent: &OwnedConflictIntent| {
            crate::catalog::name_matches(&intent.source.schema.collection, collection)
        };
        if !self.iter().any(|intent| matches(intent)) {
            return Ok(());
        }
        let mut remapped = Self::default();
        // The rows of one statement are neighbours and go on sharing one source.
        let mut latest: Option<(&Arc<SharedConflictSource>, Arc<SharedConflictSource>)> = None;
        for prior in self.entries() {
            let old = &prior.intent;
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            let entry = if matches(old) {
                let source = match &latest {
                    Some((before, after)) if Arc::ptr_eq(before, &old.source) => Arc::clone(after),
                    _ => {
                        let after = edit_source(&old.source)?;
                        latest = Some((&old.source, Arc::clone(&after)));
                        after
                    }
                };
                edit(old, source)?
            } else {
                Arc::clone(old)
            };
            remapped.push(
                Entry {
                    intent: entry,
                    dependent_write: prior.dependent_write,
                },
                controls,
            )?;
        }
        *self = remapped;
        Ok(())
    }
}

fn changed_intents() -> CassieError {
    CassieError::Execution("session transaction changed while statement was executing".to_owned())
}

fn rename_column(source: &mut ConflictSource, current_key: &str, next: &str) {
    use crate::sql::ast::InsertConflictAction;

    for field in &mut source.schema.fields {
        if crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == current_key {
            replace_owned_name(&mut field.name, next);
        }
    }
    if let Some(conflict) = &mut source.statement.on_conflict {
        // Binding stored the targets as exact column names.
        for field in &mut conflict.target_fields {
            rename_stored_column(field, current_key, next);
        }
        for assignment in &mut conflict.update_row_subqueries {
            for column in &mut assignment.columns {
                rename_stored_column(column, current_key, next);
            }
        }
        for expression in &mut conflict.target_expressions {
            rename_expression_column(expression, current_key, next);
        }
        if let Some(predicate) = &mut conflict.target_predicate {
            rename_expression_column(predicate, current_key, next);
        }
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut conflict.action
        {
            for (field, expression) in assignments {
                rename_stored_column(field, current_key, next);
                rename_expression_column(expression, current_key, next);
            }
            if let Some(filter) = filter {
                rename_expression_column(filter, current_key, next);
            }
        }
    }
}

#[cfg(test)]
#[path = "conflict_intents_tests.rs"]
mod tests;
