//! Ordered conflict retry proposals owned by statement and transaction snapshots.

mod memory;

use std::mem::size_of;
use std::ops::Deref;
use std::sync::Arc;

use crate::catalog::FunctionMeta;
use crate::sql::ast::{IdentifierPath, InsertSource, InsertStatement};
use crate::types::Value;
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned as owned_memory;
use cassie_runtime::memory::retained::{add, mul};

use super::{
    rename_column_reference, rename_expression_column, rename_payload_field, replace_owned_name,
};
use cassie_runtime::CassieError;

type Functions = std::collections::HashMap<String, FunctionMeta>;

pub(crate) struct ConflictIntentInput<'a, P = serde_json::Value> {
    pub(crate) provisional_id: &'a str,
    pub(crate) statement: &'a InsertStatement,
    pub(crate) payload: P,
    pub(crate) params: &'a [Value],
    pub(crate) user_functions: &'a Functions,
    pub(crate) schema: &'a CollectionSchema,
}

#[derive(Debug, Clone)]
pub(crate) struct TransactionConflictIntent {
    pub(crate) provisional_id: String,
    pub(crate) statement: InsertStatement,
    pub(crate) payload: serde_json::Value,
    pub(crate) params: Vec<Value>,
    pub(crate) user_functions: Functions,
    pub(crate) schema: CollectionSchema,
}

#[derive(Debug)]
pub(crate) struct OwnedConflictIntent {
    intent: TransactionConflictIntent,
    memory: QueryMemoryReservation,
}

impl Deref for OwnedConflictIntent {
    type Target = TransactionConflictIntent;

    fn deref(&self) -> &Self::Target {
        &self.intent
    }
}

impl OwnedConflictIntent {
    fn new(
        input: ConflictIntentInput<'_>,
        controls: &QueryExecutionControls,
    ) -> Result<Arc<Self>, CassieError> {
        let memory = controls.reserve_query_memory(memory::intent_bytes(&input, controls)?)?;
        // Retry needs only the target, conflict clause and target alias. The
        // source and RETURNING have already executed.
        let statement = InsertStatement {
            table: input.statement.table.clone(),
            on_conflict: input.statement.on_conflict.clone(),
            alias: input.statement.alias.clone(),
            columns: Vec::new(),
            source: InsertSource::Values(Vec::new()),
            returning: Vec::new(),
            overriding: None,
            returning_aliases: None,
            ctes: Vec::new(),
        };
        Ok(Arc::new(Self {
            intent: TransactionConflictIntent {
                provisional_id: input.provisional_id.to_owned(),
                statement,
                payload: input.payload,
                params: input.params.to_vec(),
                user_functions: input.user_functions.clone(),
                schema: input.schema.clone(),
            },
            memory,
        }))
    }

    fn remap(
        &self,
        extra_bytes: usize,
        controls: Option<&QueryExecutionControls>,
        edit: impl FnOnce(&mut TransactionConflictIntent) -> Result<(), CassieError>,
    ) -> Result<Arc<Self>, CassieError> {
        let bytes = add(self.memory.bytes(), extra_bytes)?;
        let mut memory = match controls {
            Some(controls) => controls.reserve_query_memory(bytes)?,
            None => self.memory.try_sibling(bytes)?,
        };
        let mut intent = self.intent.clone();
        edit(&mut intent)?;
        if let Some(controls) = controls {
            let retained = memory::intent_bytes(
                &ConflictIntentInput {
                    provisional_id: &intent.provisional_id,
                    statement: &intent.statement,
                    payload: &intent.payload,
                    params: &intent.params,
                    user_functions: &intent.user_functions,
                    schema: &intent.schema,
                },
                controls,
            )?;
            if retained > memory.bytes() {
                return Err(CassieError::ResourceLimit(
                    "conflict intent remap exceeded admitted capacity".to_owned(),
                ));
            }
            memory.shrink_to(retained);
        }
        Ok(Arc::new(Self { intent, memory }))
    }
}

#[derive(Debug)]
struct IntentDirectory {
    entries: Vec<Arc<OwnedConflictIntent>>,
    memory: QueryMemoryReservation,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ConflictIntents(Option<Arc<IntentDirectory>>);

impl Deref for ConflictIntents {
    type Target = [Arc<OwnedConflictIntent>];

    fn deref(&self) -> &Self::Target {
        self.0.as_deref().map_or(&[], |owner| &owner.entries)
    }
}

impl ConflictIntents {
    pub(super) fn clear(&mut self) {
        self.0 = None;
    }

    pub(super) fn stage(
        &mut self,
        input: ConflictIntentInput<'_>,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let intent = OwnedConflictIntent::new(input, controls)?;
        self.extend(std::slice::from_ref(&intent), Some(controls))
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
        let (Some(parent_prefix), Some(working_prefix)) =
            (self.get(..base.len()), working.get(..base.len()))
        else {
            return Err(changed_intents());
        };
        if !base
            .iter()
            .zip(parent_prefix.iter().zip(working_prefix))
            .all(|(original, (parent, staged))| {
                Arc::ptr_eq(original, parent) && Arc::ptr_eq(original, staged)
            })
        {
            return Err(changed_intents());
        }
        let mut merged = self.clone();
        merged.extend(&working[base.len()..], controls)?;
        Ok(merged)
    }

    fn same_directory(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }

    fn extend(
        &mut self,
        suffix: &[Arc<OwnedConflictIntent>],
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        let Some(first) = suffix.first() else {
            return Ok(());
        };
        if let Some(owner) = self.0.as_mut().and_then(Arc::get_mut) {
            owned_memory::grow_vec(&mut owner.entries, suffix.len(), &mut owner.memory)?;
            owner.entries.extend(suffix.iter().cloned());
        } else {
            let mut directory =
                Self::new_directory(add(self.len(), suffix.len())?, &first.memory, controls)?;
            directory.entries.extend(self.iter().cloned());
            directory.entries.extend(suffix.iter().cloned());
            self.0 = Some(Arc::new(directory));
        }
        Ok(())
    }

    fn new_directory(
        capacity: usize,
        admission: &QueryMemoryReservation,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<IntentDirectory, CassieError> {
        let header = size_of::<IntentDirectory>() + 2 * size_of::<usize>();
        let mut memory = match controls {
            Some(controls) => controls.reserve_query_memory(header)?,
            None => admission.try_sibling(header)?,
        };
        let (entries, buffer) = owned_memory::try_reserve_vec(capacity, &memory)?;
        memory.absorb(buffer);
        Ok(IntentDirectory { entries, memory })
    }

    pub(super) fn without_collection(
        &self,
        collection: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        let keep = |intent: &OwnedConflictIntent| {
            !crate::catalog::name_matches(&intent.schema.collection, collection)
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
        if surviving == 0 {
            return Ok(Self::default());
        }
        let mut filtered = Self::new_directory(surviving, &self[0].memory, controls)?;
        for intent in self.iter().filter(|intent| keep(intent)) {
            filtered.entries.push(Arc::clone(intent));
        }
        Ok(Self(Some(Arc::new(filtered))))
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
        self.remap(current, controls, |owned| {
            owned.remap(extra, controls, |intent| {
                replace_owned_name(&mut intent.schema.collection, next);
                intent.statement.table = IdentifierPath::parse(next).map_err(CassieError::Parse)?;
                Ok(())
            })
        })
    }

    pub(super) fn rename_column(
        &mut self,
        collection: &str,
        current_key: &str,
        next: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<(), CassieError> {
        self.remap(collection, controls, |owned| {
            let extra = memory::column_rename_bytes(owned, current_key, next)?;
            owned.remap(extra, controls, |intent| {
                rename_column(intent, current_key, next);
                Ok(())
            })
        })
    }

    fn remap(
        &mut self,
        collection: &str,
        controls: Option<&QueryExecutionControls>,
        edit: impl Fn(&OwnedConflictIntent) -> Result<Arc<OwnedConflictIntent>, CassieError>,
    ) -> Result<(), CassieError> {
        let matches = |intent: &OwnedConflictIntent| {
            crate::catalog::name_matches(&intent.schema.collection, collection)
        };
        let Some(first) = self.iter().find(|intent| matches(intent)) else {
            return Ok(());
        };
        let mut remapped = Self::new_directory(self.len(), &first.memory, controls)?;
        for old in self.iter() {
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            let entry = if matches(old) {
                edit(old)?
            } else {
                Arc::clone(old)
            };
            remapped.entries.push(entry);
        }
        self.0 = Some(Arc::new(remapped));
        Ok(())
    }
}

fn changed_intents() -> CassieError {
    CassieError::Execution("session transaction changed while statement was executing".to_owned())
}

fn rename_column(intent: &mut TransactionConflictIntent, current_key: &str, next: &str) {
    use crate::sql::ast::InsertConflictAction;

    rename_payload_field(&mut intent.payload, current_key, next);
    for field in &mut intent.schema.fields {
        if crate::sql::ColumnIdentifierPath::stored_field_key(&field.name) == current_key {
            replace_owned_name(&mut field.name, next);
        }
    }
    if let Some(conflict) = &mut intent.statement.on_conflict {
        for field in &mut conflict.target_fields {
            rename_column_reference(field, current_key, next);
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
                rename_column_reference(field, current_key, next);
                rename_expression_column(expression, current_key, next);
            }
            if let Some(filter) = filter {
                rename_expression_column(filter, current_key, next);
            }
        }
    }
}
