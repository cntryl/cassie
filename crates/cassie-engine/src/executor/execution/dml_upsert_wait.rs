//! Claims for `INSERT ... ON CONFLICT`: the selected arbiter before the first
//! read, an existing row before it is read for its update, and every unique
//! key of the written rows before they are published.
use super::dml::{ExecutionScope, RowClaim, RowMutation, RowWaitContext};
use super::{Cassie, CassieSession, FunctionMeta, HashMap, QueryError, Value};
use crate::app::{
    ArbiterKeys, FailureAuthorityIdentity, RowKeyClaim, UniqueKeyClaim, UniqueTransactionKey,
};
use crate::sql::ast::{InsertConflictAction, InsertStatement};
use crate::types::DataType;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;
use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(test)]
#[path = "dml_upsert_wait_tests.rs"]
mod tests;

pub(super) fn arbiter(cassie: &Cassie, statement: &InsertStatement) -> Option<Vec<String>> {
    let clause = statement.on_conflict.as_ref()?;
    if clause.constraint.is_some()
        || clause.target_predicate.is_some()
        || !clause.target_expressions.is_empty()
        || !clause.update_row_subqueries.is_empty()
    {
        return None;
    }
    let fields = match clause.target_fields.as_slice() {
        [] if matches!(&clause.action, InsertConflictAction::DoNothing) => {
            targetless_do_nothing_arbiter(cassie, &statement.table)?
        }
        [] => return None,
        fields => fields.to_vec(),
    };
    if let InsertConflictAction::DoUpdate { assignments, .. } = &clause.action {
        if assignments.iter().any(|(name, _)| fields.contains(name)) {
            return None;
        }
    }
    if let [field] = fields.as_slice() {
        let constraints = cassie.catalog.get_constraints(&statement.table);
        if !constraints.iter().any(|constraint| {
            constraint.field == *field
                && crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
        }) {
            return None;
        }
    } else {
        crate::app::composite_arbiter_index(&cassie.catalog, &statement.table, &fields)?;
    }
    let schema = cassie.catalog.get_schema(&statement.table)?;
    for field in &fields {
        let kind = &schema
            .fields
            .iter()
            .find(|column| column.name == *field)?
            .data_type;
        if !matches!(
            kind,
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Boolean
                | DataType::Text
                | DataType::Varchar { .. }
                | DataType::Uuid
                | DataType::Bytea
        ) {
            return None;
        }
    }
    if !cassie
        .catalog
        .list_vector_indexes(&statement.table)
        .is_empty()
    {
        return None;
    }
    Some(fields)
}

fn targetless_do_nothing_arbiter(cassie: &Cassie, table: &str) -> Option<Vec<String>> {
    targetless_do_nothing_primary_key(cassie, table)
        .map(|field| vec![field])
        .or_else(|| targetless_do_nothing_composite_key(cassie, table))
}

/// The sole unique index of a table without single-column unique constraints,
/// when it is a plain multi-column index.
fn targetless_do_nothing_composite_key(cassie: &Cassie, table: &str) -> Option<Vec<String>> {
    let constraints = cassie.catalog.get_constraints(table);
    if constraints.iter().any(|constraint| {
        crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
    }) {
        return None;
    }
    let unique_indexes = cassie
        .catalog
        .list_indexes(table)
        .into_iter()
        .filter(|index| index.unique && index.kind == crate::catalog::IndexKind::Scalar)
        .collect::<Vec<_>>();
    let [index] = unique_indexes.as_slice() else {
        return None;
    };
    let fields = index.normalized_fields();
    crate::app::composite_arbiter_index(&cassie.catalog, table, &fields)?;
    Some(fields)
}

fn targetless_do_nothing_primary_key(cassie: &Cassie, table: &str) -> Option<String> {
    let constraints = cassie.catalog.get_constraints(table);
    let mut single_column_unique = constraints.iter().filter(|constraint| {
        crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
    });
    let primary_key = single_column_unique.next()?;
    if !primary_key.primary_key || single_column_unique.next().is_some() {
        return None;
    }

    let unique_indexes = cassie
        .catalog
        .list_indexes(table)
        .into_iter()
        .filter(|index| index.unique && index.kind == crate::catalog::IndexKind::Scalar)
        .collect::<Vec<_>>();
    let [index] = unique_indexes.as_slice() else {
        return None;
    };
    let fields = index.normalized_fields();
    if index.predicate.is_some()
        || !index.normalized_expressions().is_empty()
        || fields.len() != 1
        || !fields[0].eq_ignore_ascii_case(&primary_key.field)
    {
        return None;
    }
    Some(primary_key.field.clone())
}

/// Whether the statement can update a row that exists already.
pub(super) fn may_update(statement: &InsertStatement) -> bool {
    statement
        .on_conflict
        .as_ref()
        .is_some_and(|clause| matches!(clause.action, InsertConflictAction::DoUpdate { .. }))
}

#[derive(Clone, Copy)]
pub(super) struct UpsertRequest<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) statement: &'a InsertStatement,
    pub(super) params: &'a [Value],
    pub(super) functions: &'a HashMap<String, FunctionMeta>,
    pub(super) controls: &'a QueryExecutionControls,
    /// The columns of a unique key that can be claimed before the first read.
    pub(super) arbiter: Option<&'a [String]>,
}

/// What an upsert keeps between its attempts.
struct PendingUpsert<'a> {
    request: UpsertRequest<'a>,
    session: &'a CassieSession,
    identity: FailureAuthorityIdentity,
    owner: uuid::Uuid,
    prepared: Option<super::dml::WaitingInsert>,
    keys: Option<ArbiterKeys>,
}

/// Another transaction that has to end before the statement can go on.
struct Blocked {
    by: uuid::Uuid,
    wait_id: uuid::Uuid,
    on: Contended,
}

enum Contended {
    Key(UniqueTransactionKey),
    Row { collection: String, id: String },
}

enum Attempt {
    Published(QueryResult),
    Blocked(Blocked),
}

pub(super) fn execute(request: UpsertRequest<'_>) -> Result<QueryResult, QueryError> {
    let UpsertRequest {
        cassie, controls, ..
    } = request;
    let fallback = request
        .session
        .is_none()
        .then(|| cassie.create_session("root", None));
    let session = request
        .session
        .or(fallback.as_ref())
        .expect("upsert session");
    let table = &request.statement.table;
    let tables = || cassie.referential_write_collections(table);
    let identity = session.with_row_admission_owner(None, controls, Ok)?;
    let owner = session.transaction_unique_owner_id();
    let waits = &cassie.transaction_unique_waits;
    // A transaction keeps its claims until it ends.
    let _claims = identity
        .transaction
        .is_none()
        .then(|| RowClaim::new(Arc::clone(waits), owner));
    let mut pending = PendingUpsert {
        request,
        session,
        identity,
        owner,
        prepared: None,
        keys: None,
    };
    loop {
        let attempt = cassie.with_statement_write_gates(tables, controls, || pending.attempt())?;
        match attempt {
            Attempt::Published(result) => return Ok(result),
            Attempt::Blocked(blocked) => {
                let waited = pending.wait(&blocked);
                if waited.is_err() {
                    waits.abandon_row_wait(owner, blocked.by, blocked.wait_id);
                }
                waited?;
            }
        }
    }
}

impl PendingUpsert<'_> {
    /// Waits outside the write gates, so that the owner can commit.
    fn wait(&self, blocked: &Blocked) -> Result<(), QueryError> {
        let UpsertRequest {
            cassie,
            statement,
            functions,
            controls,
            ..
        } = self.request;
        let waits = &cassie.transaction_unique_waits;
        let context = RowWaitContext {
            cassie,
            session: self.session,
            mutation: RowMutation::Insert(statement),
            functions,
            admission_owner: self.identity,
        };
        context.wait(controls, |controls| match &blocked.on {
            Contended::Key(key) => {
                waits.wait_for_key(self.owner, blocked.by, key, blocked.wait_id, controls)
            }
            Contended::Row { collection, id } => waits.wait_for_row(
                self.owner,
                blocked.by,
                collection,
                id,
                blocked.wait_id,
                controls,
            ),
        })?;
        Ok(())
    }

    fn attempt(&mut self) -> Result<Attempt, QueryError> {
        let UpsertRequest {
            cassie,
            statement,
            params,
            functions,
            controls,
            arbiter,
            ..
        } = self.request;
        controls.check_interruption()?;
        if self.session.transaction_unique_owner_id() != self.owner {
            return Err(cassie_runtime::CassieError::Execution(
                "transaction changed while upsert waited".into(),
            )
            .into());
        }
        // Default/identity expressions execute once before the working base is
        // captured. A wait reuses these candidates and never repeats inputs.
        if self.prepared.is_none() {
            let input_cassie = cassie.with_statement_metadata_writer(self.session)?;
            self.prepared = Some(super::dml::prepare_waiting_insert(
                &input_cassie,
                self.session,
                statement,
                params,
                functions,
                controls,
            )?);
        }
        let prepared = self.prepared.as_ref().expect("prepared candidates");
        let mut batch = cassie.new_statement_batch(Some(self.session))?;
        batch.defer_foreign_keys();
        // DO NOTHING may still write a child using a prior provisional result.
        if !may_update(statement) {
            batch.session().note_later_write(None, controls)?;
        }
        let statement_controls = super::entrypoints::working_statement_read_controls(
            cassie,
            Some(self.session),
            batch.session(),
            controls,
        )?;
        let working_cassie = cassie.with_statement_metadata_writer(batch.session())?;
        if self.keys.is_none() {
            self.keys = Some(match arbiter {
                Some(arbiter) => working_cassie.upsert_arbiter_keys(
                    Some(batch.session()),
                    &statement.table,
                    arbiter,
                    prepared.payloads(),
                )?,
                None => ArbiterKeys::default(),
            });
        }
        let keys = self.keys.as_ref().expect("arbiter keys");
        let waits = &cassie.transaction_unique_waits;
        let claimed = match waits.claim_keys(self.owner, keys.claims())? {
            UniqueKeyClaim::Claimed(claimed) => claimed,
            claim @ UniqueKeyClaim::Wait { .. } => {
                return Ok(Attempt::Blocked(blocked_on_key(claim)));
            }
        };
        // The subqueries keep the view of the statement, without the rows that
        // this attempt writes.
        let view = prepared
            .statement_view()
            .map(|view| {
                super::entrypoints::working_statement_read_controls(
                    cassie,
                    Some(self.session),
                    batch.session(),
                    view,
                )
            })
            .transpose()?;
        let publication = self.publish(
            (&statement_controls, view),
            &working_cassie,
            batch,
            prepared,
            keys,
        );
        // A waiting statement must not hold keys that the owner may need. An
        // open transaction keeps the keys of the rows it wrote.
        let released = match &publication {
            Ok(Publication::Done { unused, .. }) if self.identity.transaction.is_some() => {
                claimed.intersection(unused).cloned().collect()
            }
            _ => claimed,
        };
        waits.release_keys(self.owner, &released);
        Ok(match publication? {
            Publication::Done { result, .. } => Attempt::Published(result),
            Publication::Blocked(blocked) => Attempt::Blocked(blocked),
        })
    }

    fn publish(
        &self,
        (controls, view): (&QueryExecutionControls, Option<QueryExecutionControls>),
        working_cassie: &Cassie,
        batch: crate::app::StatementMutationBatch,
        prepared: &super::dml::WaitingInsert,
        keys: &ArbiterKeys,
    ) -> Result<Publication, QueryError> {
        let UpsertRequest {
            cassie,
            statement,
            params,
            functions,
            ..
        } = self.request;
        let blocked = std::cell::RefCell::new(None);
        let claim_row = |id: &str| {
            let claim = self.claim_row(id)?;
            let Some((collection, id, by, wait_id)) = claim.into_wait() else {
                return Ok(());
            };
            blocked.replace(Some(Blocked {
                by,
                wait_id,
                on: Contended::Row { collection, id },
            }));
            Err(QueryError::General(
                "another transaction owns the conflicting row".into(),
            ))
        };
        let children = super::dml_referential_actions::ChildRows::default();
        let scope = ExecutionScope {
            cassie: working_cassie,
            session: Some(batch.session()),
            params,
            user_functions: functions,
            controls,
            children: &children,
        };
        let result =
            super::dml::execute_prepared_insert(&scope, statement, (prepared, view), &claim_row);
        if let Some(blocked) = blocked.take() {
            return Ok(Publication::Blocked(blocked));
        }
        let result = result?;
        if let Some(blocked) = self.claim_cascaded_rows(&batch)? {
            return Ok(Publication::Blocked(blocked));
        }
        let unused = keys.unused_claims(batch.session(), &statement.table)?;
        let written = match self.claim_written_keys(&batch)? {
            UniqueKeyClaim::Claimed(written) => written,
            claim @ UniqueKeyClaim::Wait { .. } => {
                return Ok(Publication::Blocked(blocked_on_key(claim)));
            }
        };
        if let Err(error) =
            cassie.publish_row_mutation_statement_batch(Some(self.session), batch, controls)
        {
            cassie
                .transaction_unique_waits
                .release_keys(self.owner, &written);
            return Err(error.into());
        }
        Ok(Publication::Done { result, unused })
    }

    fn claim_row(&self, id: &str) -> Result<RowKeyClaim, cassie_runtime::CassieError> {
        let UpsertRequest {
            cassie,
            statement,
            controls,
            ..
        } = self.request;
        let ids = BTreeSet::from([id.to_owned()]);
        self.session
            .with_row_admission_owner(Some(self.identity), controls, |_| {
                cassie
                    .transaction_unique_waits
                    .claim_row_keys(self.owner, &statement.table, &ids)
            })
    }

    /// Claims the rows that the referential actions of the update changed
    /// (#2026), or returns the transaction that owns one of them.
    fn claim_cascaded_rows(
        &self,
        batch: &crate::app::StatementMutationBatch,
    ) -> Result<Option<Blocked>, QueryError> {
        let UpsertRequest {
            cassie, controls, ..
        } = self.request;
        let waits = &cassie.transaction_unique_waits;
        let rows = batch.session().take_cascaded_rows();
        let unowned = self.identity.transaction.is_none() && !waits.has_row_owners();
        if rows.is_empty() || unowned {
            return Ok(None);
        }
        let claim = self
            .session
            .with_row_admission_owner(Some(self.identity), controls, |_| {
                waits.claim_rows_of_tables(self.owner, &rows)
            })?;
        Ok(claim
            .into_wait()
            .map(|(collection, id, by, wait_id)| Blocked {
                by,
                wait_id,
                on: Contended::Row { collection, id },
            }))
    }

    /// Claims every unique key of the written rows, not only the arbiter's.
    /// Repeatable Read finds a key that is taken when it commits, as its `UPDATE` does.
    fn claim_written_keys(
        &self,
        batch: &crate::app::StatementMutationBatch,
    ) -> Result<UniqueKeyClaim, QueryError> {
        let cassie = self.request.cassie;
        if self.session.is_repeatable_read_write() {
            return Ok(UniqueKeyClaim::Claimed(BTreeSet::new()));
        }
        // Current data decides, whatever the statement itself may read.
        let _read = crate::app::StatementReadScope::enter(None);
        let _overlay = crate::app::SessionReadScope::enter(None);
        let keys =
            cassie.statement_unique_keys(batch.session(), &batch.changed_row_ids()?, true)?;
        Ok(cassie
            .transaction_unique_waits
            .claim_keys(self.owner, &keys.claims)?)
    }
}

enum Publication {
    Done {
        result: QueryResult,
        /// Arbiter claims that no written row needs.
        unused: BTreeSet<UniqueTransactionKey>,
    },
    Blocked(Blocked),
}

fn blocked_on_key(claim: UniqueKeyClaim) -> Blocked {
    let UniqueKeyClaim::Wait {
        key,
        owner,
        wait_id,
    } = claim
    else {
        unreachable!("only a wait blocks")
    };
    Blocked {
        by: owner,
        wait_id,
        on: Contended::Key(key),
    }
}
