//! Shared transaction unique-key arbitration for atomic DML commands.

use super::super::dml::{RowClaim, RowMutation, RowWaitContext, TemporaryOwner};
use super::{check_timeout, Cassie, CassieSession, FunctionMeta, HashMap, QueryError};
use crate::sql::ast::InsertStatement;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::{CassieError, QueryResult};

#[path = "dml_unique_wait/cascade_claims.rs"]
mod cascade_claims;
use cascade_claims::{CascadeClaims, CascadedRow};

#[cfg(test)]
#[path = "dml_unique_wait_tests.rs"]
mod tests;

/// Runs an `INSERT` that updates no row. Without an `ON CONFLICT` clause it
/// waits for another transaction that holds a unique key of its rows.
pub(super) fn execute_atomic_insert(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &InsertStatement,
    functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    execute: impl FnMut(
        &Cassie,
        &CassieSession,
        &QueryExecutionControls,
    ) -> Result<QueryResult, QueryError>,
) -> Result<QueryResult, QueryError> {
    Ok(execute_atomic_dml_attempt(
        cassie,
        session,
        &statement.table,
        controls,
        AtomicDmlOptions {
            insert_wait: statement.on_conflict.is_none().then_some(InsertWait {
                statement,
                functions,
            }),
            include_preimages: false,
            recheck_row_owners: false,
            cascade: None,
        },
        execute,
    )?
    .expect("this DML does not retry row admission"))
}

pub(super) fn execute_atomic_row_dml<A: TemporaryOwner>(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    (mutation, functions): (RowMutation<'_>, &HashMap<String, FunctionMeta>),
    controls: &QueryExecutionControls,
    admit: impl Fn(&CassieSession) -> Result<Option<A>, QueryError>,
    mut execute: impl FnMut(
        &Cassie,
        &CassieSession,
        &QueryExecutionControls,
        Option<&A>,
    ) -> Result<QueryResult, QueryError>,
) -> Result<QueryResult, QueryError> {
    let fallback = session
        .is_none()
        .then(|| cassie.create_session("root", None));
    let session = session.or(fallback.as_ref()).expect("DML session");
    loop {
        check_timeout(controls)?;
        let admitted = admit(session)?;
        let result = execute_atomic_dml_attempt(
            cassie,
            Some(session),
            mutation.table(),
            controls,
            AtomicDmlOptions {
                insert_wait: None,
                include_preimages: true,
                recheck_row_owners: admitted.is_none() && !session.is_transaction_active(),
                cascade: Some(CascadeClaims::new(
                    mutation,
                    functions,
                    admitted.as_ref().and_then(A::temporary_owner),
                )),
            },
            |cassie, working, controls| execute(cassie, working, controls, admitted.as_ref()),
        )?;
        if let Some(result) = result {
            return Ok(result);
        }
        // A row owner registered after the fast-path check. The collection gates
        // have been released, so admission can wait while that owner commits.
    }
}

/// An `INSERT` that waits for the owner of a unique key.
#[derive(Clone, Copy)]
struct InsertWait<'a> {
    statement: &'a InsertStatement,
    functions: &'a HashMap<String, FunctionMeta>,
}

impl InsertWait<'_> {
    /// Runs `wait` without the query worker and the shared catalog guard, as a
    /// wait for a row does. The rows were checked against the catalog before,
    /// so the table must not have changed for them.
    fn wait(
        self,
        cassie: &Cassie,
        session: &CassieSession,
        controls: &QueryExecutionControls,
        wait: impl FnOnce(&QueryExecutionControls) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        RowWaitContext {
            cassie,
            session,
            mutation: RowMutation::Insert(self.statement),
            functions: self.functions,
            admission_owner: session.with_row_admission_owner(None, controls, Ok)?,
        }
        .wait(controls, wait)
    }
}

struct AtomicDmlOptions<'a> {
    insert_wait: Option<InsertWait<'a>>,
    include_preimages: bool,
    recheck_row_owners: bool,
    /// Present when the statement can run referential actions.
    cascade: Option<CascadeClaims<'a>>,
}

fn execute_atomic_dml_attempt(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    controls: &QueryExecutionControls,
    options: AtomicDmlOptions<'_>,
    mut execute: impl FnMut(
        &Cassie,
        &CassieSession,
        &QueryExecutionControls,
    ) -> Result<QueryResult, QueryError>,
) -> Result<Option<QueryResult>, QueryError> {
    let AtomicDmlOptions {
        insert_wait,
        include_preimages,
        recheck_row_owners,
        mut cascade,
    } = options;
    let wait_for_unique_owner = insert_wait.is_some();
    let fallback = session
        .is_none()
        .then(|| cassie.create_session("root", None));
    let session = session.or(fallback.as_ref());
    let collections = cassie.referential_write_collections(table);
    let mut pending_attempt: Option<PendingUniqueDml> = None;
    loop {
        let attempt = cassie.midge.with_collection_write_gates(&collections, || {
            if recheck_row_owners && cassie.transaction_unique_waits.has_row_owners() {
                return Ok(AtomicDmlAttempt::NeedsRowAdmission);
            }
            if let Some(pending) = pending_attempt.take() {
                let Some(original) =
                    session.filter(|session| pending.batch.matches_current_owner(session))
                else {
                    return Err(QueryError::from(cassie_runtime::CassieError::Execution(
                        "transaction changed while DML waited for a unique key".to_owned(),
                    )));
                };
                pending.batch.session().forget_unique_rules();
                return attempt_unique_dml_publication(
                    cassie,
                    original,
                    controls,
                    pending,
                    wait_for_unique_owner,
                );
            }

            let batch = prepare_batch(
                cassie,
                session,
                controls,
                table,
                wait_for_unique_owner,
                include_preimages,
            )?;
            // Leave generic ON CONFLICT and Repeatable Read mutations on
            // their existing native commit paths.
            let arbitrate = wait_for_unique_owner
                || (include_preimages && !batch.session().is_repeatable_read_write());
            batch.session().set_defer_unique_wait_duplicate(arbitrate);
            attempt_new_unique_dml(
                NewUniqueDml {
                    cassie,
                    session,
                    controls,
                    wait_for_unique_owner,
                    include_preimages,
                    arbitrate,
                    batch,
                    cascade: cascade.as_mut(),
                },
                &mut execute,
            )
        })?;

        match attempt {
            AtomicDmlAttempt::Published(result) => return Ok(Some(result)),
            AtomicDmlAttempt::NeedsRowAdmission => return Ok(None),
            AtomicDmlAttempt::Cascaded(row) => {
                let (cascade, session) = cascade
                    .as_ref()
                    .zip(session)
                    .expect("only a row change of a session runs referential actions");
                cascade.wait(cassie, session, controls, &row)?;
            }
            AtomicDmlAttempt::Wait {
                pending,
                key,
                owner,
                wait_id,
            } => {
                let pending = *pending;
                let (insert, session) = insert_wait
                    .zip(session)
                    .expect("only an INSERT of a session waits for a unique key");
                let waits = &cassie.transaction_unique_waits;
                let waited = insert.wait(cassie, session, controls, |controls| {
                    waits.wait_for_key(pending.owner, owner, &key, wait_id, controls)
                });
                if waited.is_err() {
                    waits.abandon_row_wait(pending.owner, owner, wait_id);
                }
                waited?;
                pending_attempt = Some(pending);
            }
        }
    }
}

fn prepare_batch(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
    table: &str,
    ordinary_insert: bool,
    row_write: bool,
) -> Result<crate::app::StatementMutationBatch, QueryError> {
    let mut batch = cassie.new_statement_batch(session)?;
    batch.defer_foreign_keys();
    // An ordinary INSERT can use a prior upsert's RETURNING value.
    // An UPDATE or DELETE also depends on seeing the target's rows.
    // Repeated upserts have their own ordered replay path.
    if ordinary_insert || row_write {
        batch
            .session()
            .note_later_write(row_write.then_some(table), controls)?;
    }
    Ok(batch)
}

struct NewUniqueDml<'a, 'statement> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    controls: &'a QueryExecutionControls,
    wait_for_unique_owner: bool,
    include_preimages: bool,
    arbitrate: bool,
    batch: crate::app::StatementMutationBatch,
    cascade: Option<&'a mut CascadeClaims<'statement>>,
}

fn attempt_new_unique_dml(
    request: NewUniqueDml<'_, '_>,
    execute: &mut impl FnMut(
        &Cassie,
        &CassieSession,
        &QueryExecutionControls,
    ) -> Result<QueryResult, QueryError>,
) -> Result<AtomicDmlAttempt, QueryError> {
    let NewUniqueDml {
        cassie,
        session,
        controls,
        wait_for_unique_owner,
        include_preimages,
        arbitrate,
        batch,
        cascade,
    } = request;
    let statement_controls = super::super::entrypoints::working_statement_read_controls(
        cassie,
        session,
        batch.session(),
        controls,
    )?;
    let working_cassie = cassie.with_statement_metadata_writer(batch.session())?;
    let result = execute(&working_cassie, batch.session(), &statement_controls)?;
    check_timeout(controls)?;
    let Some(original) = session else {
        return Err(QueryError::from(cassie_runtime::CassieError::Execution(
            "DML unique-key ownership requires a session".to_owned(),
        )));
    };
    if !batch.matches_current_owner(original) {
        return Err(QueryError::from(cassie_runtime::CassieError::Execution(
            "session transaction changed while DML was executing".to_owned(),
        )));
    }
    if let Some(cascade) = cascade {
        if let Some(row) = cascade.claim(cassie, original, controls, &batch)? {
            return Ok(AtomicDmlAttempt::Cascaded(row));
        }
    }
    if !arbitrate {
        cassie.publish_statement_batch(Some(original), batch, controls)?;
        return Ok(AtomicDmlAttempt::Published(result));
    }
    let owner = if batch.has_enclosing_transaction() {
        batch.unique_owner_id()
    } else {
        uuid::Uuid::new_v4()
    };
    let keys = {
        let _read = crate::app::StatementReadScope::enter(None);
        let _overlay = crate::app::SessionReadScope::enter(None);
        cassie.statement_unique_keys(
            batch.session(),
            &batch.changed_row_ids()?,
            include_preimages,
        )?
    };
    attempt_unique_dml_publication(
        cassie,
        original,
        controls,
        PendingUniqueDml {
            owner,
            batch,
            result,
            keys,
            has_waited: false,
        },
        wait_for_unique_owner,
    )
}

struct PendingUniqueDml {
    owner: uuid::Uuid,
    batch: crate::app::StatementMutationBatch,
    result: QueryResult,
    keys: crate::app::StatementUniqueKeys,
    /// Whether another transaction may have committed since the rows were checked.
    has_waited: bool,
}

enum AtomicDmlAttempt {
    NeedsRowAdmission,
    /// A referential action reached a row that another transaction owns.
    Cascaded(CascadedRow),
    Published(QueryResult),
    Wait {
        pending: Box<PendingUniqueDml>,
        key: crate::app::UniqueTransactionKey,
        owner: uuid::Uuid,
        wait_id: uuid::Uuid,
    },
}

fn attempt_unique_dml_publication(
    cassie: &Cassie,
    original: &CassieSession,
    controls: &QueryExecutionControls,
    mut pending: PendingUniqueDml,
    wait_for_unique_owner: bool,
) -> Result<AtomicDmlAttempt, QueryError> {
    // An enclosing transaction publishes through the unique-key claim below
    // instead of the ordinary statement publication path.
    if pending.batch.has_enclosing_transaction() && !original.defer_foreign_keys {
        cassie.validate_statement_foreign_keys(pending.batch.session(), Some(&pending.batch))?;
    }
    #[cfg(test)]
    tests::before_unique_publication();
    let waits = &cassie.transaction_unique_waits;
    let claim =
        original.with_unique_statement_publication(&pending.batch, controls, |publish| {
            claim_unique_dml(cassie, &pending, wait_for_unique_owner, publish)
        })?;
    if let crate::app::UniqueKeyClaim::Wait {
        key,
        owner,
        wait_id,
    } = claim
    {
        pending.has_waited = true;
        return Ok(AtomicDmlAttempt::Wait {
            pending: Box::new(pending),
            key,
            owner,
            wait_id,
        });
    }
    if !pending.batch.has_enclosing_transaction() {
        let publication = cassie.publish_statement_batch(Some(original), pending.batch, controls);
        waits.release_owner(pending.owner);
        publication?;
    }
    Ok(AtomicDmlAttempt::Published(pending.result))
}

fn claim_unique_dml(
    cassie: &Cassie,
    pending: &PendingUniqueDml,
    wait_for_unique_owner: bool,
    publish: &mut dyn FnMut() -> Result<(), cassie_runtime::CassieError>,
) -> Result<crate::app::UniqueKeyClaim, cassie_runtime::CassieError> {
    use crate::app::UniqueKeyClaim;

    // A modifying WITH statement may still own a source snapshot. Its row
    // expressions retain that snapshot, while arbitration checks current data.
    let _read = crate::app::StatementReadScope::enter(None);
    let _overlay = crate::app::SessionReadScope::enter(None);
    let waits = &cassie.transaction_unique_waits;
    let session = pending.batch.session();
    if pending.has_waited {
        cassie.recheck_unique_constraints(session, &pending.keys.rows)?;
    }

    let claim = if wait_for_unique_owner {
        waits.claim_keys(pending.owner, &pending.keys.claims)
    } else {
        waits.claim_keys_without_wait(pending.owner, &pending.keys.claims)
    }?;
    let UniqueKeyClaim::Claimed(claimed) = &claim else {
        return Ok(claim);
    };

    // Validation may have deferred a committed duplicate to a registered
    // transaction owner. Recheck every staged candidate after claiming, even
    // when that owner resolved before claim_keys found a blocker.
    session.set_defer_unique_wait_duplicate(false);
    if let Err(error) = cassie
        .recheck_unique_constraints(session, &pending.keys.rows)
        .and_then(|()| publish())
    {
        waits.release_keys(pending.owner, claimed);
        return Err(error);
    }
    Ok(claim)
}
