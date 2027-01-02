//! What becomes of the rows that `INSERT ... ON CONFLICT` proposes when another
//! transaction commits the same key first. COMMIT under READ COMMITTED repeats
//! the upserts of such a row; REPEATABLE READ never does.

use std::collections::BTreeMap;
use std::mem::size_of;
use std::ops::Range;

use super::conflict::{find_insert_conflict_row_id, is_arbiter, reserve_key_workspace};
use super::conflict_update::execute_insert_conflict_update;
use super::{Cassie, CassieSession, Expr, InsertExecutionContext, QueryError};
use crate::app::{ConflictIntents, OwnedConflictIntent, TransactionRowChange, UniqueRule};
use crate::sql::ast::{InsertConflictAction, InsertStatement};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;

/// Runs `DO UPDATE` on an existing row. COMMIT may have to repeat the action on
/// another row if this transaction had proposed a row with the same key.
pub(super) fn update_conflicting_row(
    context: &InsertExecutionContext<'_>,
    payload: &serde_json::Value,
    conflict_id: &str,
    assignments: &[(String, Expr)],
    conflict_filter: Option<&Expr>,
) -> Result<Option<String>, QueryError> {
    let table = &context.statement.table;
    let resolvable = context.session.and_then(|session| {
        let before = session.proposal_version(table, conflict_id)?;
        Some((session, before))
    });
    let updated =
        execute_insert_conflict_update(context, payload, conflict_id, assignments, conflict_filter);
    let Some((session, before)) = resolvable else {
        return updated;
    };
    let repeat_at_commit = |id: &str, versions: Range<u64>| -> Result<(), QueryError> {
        let source = context.conflict_source()?;
        Ok(session.stage_conflict_intent(source, id, payload, versions, context.controls)?)
    };
    if before > 0 {
        let updated = updated?;
        let after = session.proposal_version(table, conflict_id).unwrap_or(0);
        repeat_at_commit(conflict_id, before..after)?;
        return Ok(updated);
    }
    let may_miss_proposal = match &updated {
        Ok(None) | Err(QueryError::Cassie(CassieError::UniqueViolation { .. })) => true,
        // An update that leaves the key alone collides with the proposed row.
        Ok(Some(_)) => may_change_key(context, session, assignments)?,
        Err(_) => false,
    };
    if !may_miss_proposal {
        return updated;
    }
    let Some((proposed, version)) = lost_proposal(context, session, payload, conflict_id)? else {
        return updated;
    };
    if matches!(updated, Ok(None)) {
        // The condition is false for the committed row as it is now. COMMIT
        // tests it again after the earlier upserts have changed that row.
        repeat_at_commit(&proposed, version..version)?;
        return Ok(None);
    }
    Err(concurrent_insert(table).into())
}

/// Whether the action assigns a column of the conflict target's key.
fn may_change_key(
    context: &InsertExecutionContext<'_>,
    session: &CassieSession,
    assignments: &[(String, Expr)],
) -> Result<bool, QueryError> {
    let Some(on_conflict) = context.statement.on_conflict.as_ref() else {
        return Ok(false);
    };
    let from_subqueries = on_conflict
        .update_row_subqueries
        .iter()
        .flat_map(|assignment| &assignment.columns);
    let mut assigned = assignments
        .iter()
        .map(|(column, _)| column)
        .chain(from_subqueries);
    let rules = context
        .cassie
        .unique_rules(Some(session), &context.statement.table)?;
    Ok(assigned.any(|column| {
        rules
            .iter()
            .any(|rule| is_arbiter(on_conflict, rule) && rule.may_read_column(column))
    }))
}

/// The row with the key of `payload` that this transaction had proposed before
/// another one committed `conflict_id` with it, and that row's version.
fn lost_proposal(
    context: &InsertExecutionContext<'_>,
    session: &CassieSession,
    payload: &serde_json::Value,
    conflict_id: &str,
) -> Result<Option<(String, u64)>, QueryError> {
    let table = &context.statement.table;
    let Some(on_conflict) = context.statement.on_conflict.as_ref() else {
        return Ok(None);
    };
    let staged = session.staged_write_snapshot(table);
    let changes = staged.ordered_changes();
    let rules = context.cassie.unique_rules(Some(session), table)?;
    for rule in rules.iter().filter(|rule| is_arbiter(on_conflict, rule)) {
        let Some(key) = rule.key_of(payload)? else {
            continue;
        };
        if let Some(id) = changes.row_with_key(rule.definition(), &key, Some(conflict_id))? {
            let version = changes.proposal_version(&id);
            if version > 0 {
                return Ok(Some((id, version)));
            }
        }
    }
    Ok(None)
}

/// Called after storage refused to commit the staged rows with `original`, and
/// under the same write gates. Rows whose key another transaction committed
/// first are resolved against its rows; all others stay as they were staged.
/// Fails when no proposed row is a duplicate, or when no serial order of both
/// transactions gives the result.
pub(crate) fn resolve_transaction_conflict_intents(
    cassie: &Cassie,
    session: &CassieSession,
    original: CassieError,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    let fallback_controls = controls
        .is_none()
        .then(|| cassie.runtime.query_controls(std::time::Instant::now()));
    let controls = controls
        .or(fallback_controls.as_ref())
        .expect("fallback controls are present when caller controls are absent");
    // Current data decides, whatever the last statement could read.
    let _read = crate::app::StatementReadScope::enter(None);
    let _overlay = crate::app::SessionReadScope::enter(None);
    let session = &session.remembering_unique_rules();
    let resolution = ConflictResolution {
        cassie,
        session,
        controls,
    };
    let intents = session.transaction_conflict_intents();
    let (rows, _memory) = resolution.proposed_rows(&intents)?;
    if !rows.values().any(|row| row.is_duplicate) {
        return Err(original);
    }
    resolution.refuse_unrepeatable_rows(&intents, &rows)?;
    for ((table, id), _) in rows.iter().filter(|(_, row)| row.is_duplicate) {
        session.remove_document_change(table, id)?;
    }
    for intent in intents.iter() {
        if rows
            .get(&row_of(intent))
            .is_some_and(|row| row.is_duplicate)
        {
            resolution.repeat(intent)?;
        }
    }
    resolution.validate_references()?;
    session.clear_conflict_intents();
    Ok(())
}

/// The table and the id of a proposed row.
type RowKey<'a> = (&'a str, &'a str);

type ProposedRows<'a> = BTreeMap<RowKey<'a>, ProposedRow>;

fn row_of(intent: &OwnedConflictIntent) -> RowKey<'_> {
    (
        intent.source.statement.table.as_str(),
        intent.provisional_id.as_str(),
    )
}

/// A proposed row at COMMIT.
struct ProposedRow {
    /// Whether another row holds one of its keys.
    is_duplicate: bool,
    /// How often the transaction staged it.
    version: u64,
    /// The version that its upserts led to, unless another statement changed
    /// the row between two of them.
    upserted: Option<u64>,
}

impl ProposedRow {
    /// Whether repeating the upserts repeats everything that happened to the row.
    fn is_repeatable(&self) -> bool {
        self.upserted == Some(self.version)
    }
}

struct ConflictResolution<'a> {
    cassie: &'a Cassie,
    session: &'a CassieSession,
    controls: &'a QueryExecutionControls,
}

impl ConflictResolution<'_> {
    /// The proposed rows that another row duplicates or that the transaction
    /// changed later. COMMIT writes every other one as it was proposed.
    fn proposed_rows<'a>(
        &self,
        intents: &'a ConflictIntents,
    ) -> Result<(ProposedRows<'a>, QueryMemoryReservation), QueryError> {
        let mut memory = self.controls.reserve_query_memory(0)?;
        let mut rows = ProposedRows::new();
        for intent in intents.iter() {
            let key = row_of(intent);
            if intent.versions.start == 0 {
                let row = ProposedRow {
                    is_duplicate: self.duplicate_key(intent)?.is_some(),
                    version: self.session.proposal_version(key.0, key.1).unwrap_or(0),
                    upserted: Some(intent.versions.end),
                };
                if row.is_duplicate || !row.is_repeatable() {
                    memory.try_grow(2 * size_of::<(RowKey<'_>, ProposedRow)>())?;
                    rows.insert(key, row);
                }
            } else if let Some(row) = rows.get_mut(&key) {
                row.upserted = row
                    .upserted
                    .filter(|version| *version == intent.versions.start)
                    .map(|_| intent.versions.end);
            }
        }
        Ok((rows, memory))
    }

    /// The violation that committing the row as it is staged now would cause.
    fn duplicate_key(
        &self,
        intent: &OwnedConflictIntent,
    ) -> Result<Option<CassieError>, QueryError> {
        let (table, id) = row_of(intent);
        let staged = self.session.staged_write_snapshot(table);
        match staged.ordered_changes().get(id) {
            Some(TransactionRowChange::Upsert(payload)) => {
                self.taken_key(intent, &payload.unpack(), |_, _| Ok(true))
            }
            _ => Ok(None),
        }
    }

    /// The violation of the first unique rule under which another row holds the
    /// key of `payload`, if `counts` accepts that rule and row.
    fn taken_key(
        &self,
        intent: &OwnedConflictIntent,
        payload: &serde_json::Value,
        counts: impl Fn(&UniqueRule, &str) -> Result<bool, QueryError>,
    ) -> Result<Option<CassieError>, QueryError> {
        let (table, id) = row_of(intent);
        let session = Some(self.session);
        let _workspace = reserve_key_workspace(payload, &intent.source.schema, self.controls)?;
        let rules = self.cassie.unique_rules(session, table)?;
        for rule in rules.iter() {
            let Some(key) = rule.key_of(payload)? else {
                continue;
            };
            let owner = self
                .cassie
                .unique_key_owner(session, table, rule, &key, Some(id))?;
            if let Some(owner) = owner {
                if counts(rule, &owner)? {
                    return Ok(Some(rule.violation(&key)));
                }
            }
        }
        Ok(None)
    }

    /// Repeating an upsert puts the whole transaction after the one that
    /// committed the row. No row may then need the opposite order: neither a
    /// duplicate that another statement changed, nor a row that the transaction
    /// deleted or gave another key while its first key was taken. The upsert
    /// must also still mean what it meant when it ran.
    fn refuse_unrepeatable_rows(
        &self,
        intents: &ConflictIntents,
        rows: &ProposedRows<'_>,
    ) -> Result<(), QueryError> {
        let mut moved = None;
        for (intent, dependent_write) in intents.with_dependencies() {
            let Some(row) = rows.get(&row_of(intent)) else {
                continue;
            };
            let is_repeated = row.is_duplicate && row.is_repeatable();
            if is_repeated && !dependent_write && !self.subquery_may_have_changed(intent) {
                continue;
            }
            if is_repeated || self.meets_committed_row(intent)? {
                return Err(concurrent_insert(row_of(intent).0).into());
            }
            if row.is_duplicate && moved.is_none() {
                moved = Some(intent);
            }
        }
        // No upsert proposed the key that is taken: a later statement gave it
        // to the row, or the ON CONFLICT clause does not watch it.
        let violation = match moved {
            Some(intent) => self.duplicate_key(intent)?,
            None => None,
        };
        violation.map_or(Ok(()), |violation| Err(violation.into()))
    }

    /// Whether the transaction changed the catalog after an upsert whose action
    /// has a subquery. A rename does not reach the names in the subquery, so
    /// they can stand for other columns or tables by now.
    fn subquery_may_have_changed(&self, intent: &OwnedConflictIntent) -> bool {
        action_has_subquery(&intent.source.statement, &intent.source.user_functions)
            && intent.catalog_version != self.session.transaction_catalog_version()
    }

    /// Whether the upsert would find a committed row if it ran now.
    fn meets_committed_row(&self, intent: &OwnedConflictIntent) -> Result<bool, QueryError> {
        let Some(on_conflict) = intent.source.statement.on_conflict.as_ref() else {
            return Ok(false);
        };
        let table = row_of(intent).0;
        let payload = intent.payload(self.controls)?;
        let taken = self.taken_key(intent, payload.get(), |rule, owner| {
            Ok(is_arbiter(on_conflict, rule)
                && self.cassie.midge.get_document(table, owner)?.is_some())
        })?;
        Ok(taken.is_some())
    }

    /// Runs one upsert of a row that is no longer staged.
    fn repeat(&self, intent: &OwnedConflictIntent) -> Result<(), QueryError> {
        let source = &intent.source;
        let table = row_of(intent).0;
        let payload = intent.payload(self.controls)?;
        let conflict_id = find_insert_conflict_row_id(
            self.cassie,
            Some(self.session),
            &source.statement,
            payload.get(),
            &source.schema,
            self.controls,
        )?;
        let Some(conflict_id) = conflict_id else {
            let (row, _memory) = payload.into_parts();
            let row = self.cassie.prepare_document_write_for_session(
                Some(self.session),
                table,
                row,
                false,
                None,
            )?;
            let id = uuid::Uuid::now_v7().to_string();
            self.session.stage_document_write(table, id, &row)?;
            return Ok(());
        };
        let action = source.statement.on_conflict.as_ref().map(|on| &on.action);
        let Some(InsertConflictAction::DoUpdate {
            assignments,
            filter,
            ..
        }) = action
        else {
            return Ok(());
        };
        // The write gates are held, so this cannot wait for another owner.
        let owner = self.session.transaction_unique_owner_id();
        let claim_row = |id: &str| -> Result<(), QueryError> {
            let waits = &self.cassie.transaction_unique_waits;
            Ok(waits.claim_row_without_wait(owner, table, id)?)
        };
        let context = InsertExecutionContext {
            cassie: self.cassie,
            session: Some(self.session),
            statement: &source.statement,
            params: &source.params,
            user_functions: &source.user_functions,
            schema: &source.schema,
            controls: self.controls,
            expression_controls: self.controls,
            apply_defaults: false,
            conflict_images: None,
            conflict_source: std::cell::OnceCell::new(),
            claim_row: Some(&claim_row),
            run_once: super::RunOnce::default(),
        };
        execute_insert_conflict_update(
            &context,
            payload.get(),
            &conflict_id,
            assignments,
            filter.as_ref(),
        )?;
        Ok(())
    }

    /// COMMIT checked the references of the rows as they were before. A child of
    /// a proposed row can have lost its parent to the committed row since.
    fn validate_references(&self) -> Result<(), CassieError> {
        self.cassie
            .validate_staged_foreign_keys(self.session)
            .and_then(|()| self.cassie.validate_staged_parent_references(self.session))
            .map_err(|error| match error {
                CassieError::ForeignKeyViolation {
                    referenced_table, ..
                } => concurrent_insert(&referenced_table),
                error => error,
            })
    }
}

fn action_has_subquery(
    statement: &InsertStatement,
    user_functions: &std::collections::HashMap<String, crate::catalog::FunctionMeta>,
) -> bool {
    let Some(on_conflict) = statement.on_conflict.as_ref() else {
        return false;
    };
    let InsertConflictAction::DoUpdate {
        assignments,
        filter,
    } = &on_conflict.action
    else {
        return false;
    };
    !on_conflict.update_row_subqueries.is_empty()
        || assignments
            .iter()
            .map(|(_, value)| value)
            .chain(filter)
            .any(|expr| super::super::dml_table_routines::runs_subqueries(expr, user_functions))
}

fn concurrent_insert(table: &str) -> CassieError {
    CassieError::Transaction {
        kind: TransactionErrorKind::SerializationFailure,
        message: format!("could not serialize access due to concurrent insert into '{table}'"),
    }
}

/// Called only after a known failed native publication. The enclosing RR
/// COMMIT retires the entire transaction, so removing provisional own rows is
/// diagnostic lookup preparation, never a second publication attempt.
pub(crate) fn repeatable_conflict_failure(
    cassie: &Cassie,
    session: &CassieSession,
    original: CassieError,
    controls: Option<&QueryExecutionControls>,
) -> CassieError {
    let fallback = controls
        .is_none()
        .then(|| cassie.runtime.query_controls(std::time::Instant::now()));
    let controls = controls
        .or(fallback.as_ref())
        .expect("current commit controls");
    let diagnosed: Result<(), QueryError> = (|| {
        for intent in session.transaction_conflict_intents().iter() {
            session
                .remove_document_change(&intent.source.statement.table, &intent.provisional_id)?;
            let payload = intent.payload(controls)?;
            if let Some(id) = find_insert_conflict_row_id(
                cassie,
                Some(session),
                &intent.source.statement,
                payload.get(),
                &intent.source.schema,
                controls,
            )? {
                cassie.check_repeatable_conflict_row(
                    session,
                    &intent.source.statement.table,
                    &id,
                    controls,
                )?;
            }
        }
        Ok(())
    })();
    diagnosed.err().map_or(original, CassieError::from)
}
