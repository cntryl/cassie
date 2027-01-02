//! Row ownership for `DELETE` and `MERGE`, and the owner wait that `UPDATE` shares.
//!
//! The row-update contract in `docs/pgwire-transaction-contract.md` applies to every
//! statement that rewrites existing rows: a statement of an explicit transaction claims the
//! rows it matched before taking collection gates and waits for any other transaction that
//! already owns one of them. Claims are held until the owning transaction resolves. An
//! autocommit statement waits for existing owners but retains nothing once it finishes.
//!
//! The isolation level decides what follows a wait. READ COMMITTED reads fresh committed
//! data, so a concurrent update is observed (not overwritten) and a concurrent delete is
//! honored. REPEATABLE READ keeps its retained view: it fails with `40001` when the owner
//! committed a change of the row, and goes on when the owner rolled back.

use crate::app::StatementReadControls;
use std::collections::BTreeSet;
use std::mem::size_of;
use std::sync::Arc;

use uuid::Uuid;

use super::dml_joined::{
    ExecutionScope, JoinedTarget, SourceRows, join_condition, matching_pairs, source_rows,
};
use super::dml_joined_update::{joined_schema_and_qualifier, joined_source_with_equalities};
use super::dml_target_rows::matching_target_rows;
use super::dml_update::matched_dml_rows;
use super::{
    BatchRow, Cassie, CassieSession, FunctionMeta, HashMap, QueryError, row_id_from_batch_row,
    row_id_ref_from_batch_row,
};
use crate::app::{FailureAuthorityIdentity, RowKeyClaim, TransactionUniqueWaits};
use crate::sql::ast::{DeleteStatement, Expr, MergeMatch, MergeStatement};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

#[path = "dml_row_claims/publication.rs"]
mod publication;
pub(in crate::executor::execution) use publication::{RowMutation, RowWaitContext};

#[path = "dml_row_claims/recheck.rs"]
mod recheck;
pub(in crate::executor::execution) use recheck::SelectedRows;

#[cfg(test)]
#[path = "dml_row_claim_memory_tests.rs"]
mod memory_tests;

/// Releases an autocommit statement's temporary claims when the statement finishes.
pub(in crate::executor::execution) struct RowClaim {
    waits: Arc<TransactionUniqueWaits>,
    owner: Uuid,
}

/// The admitted rows of a statement, which an autocommit statement claims for
/// as long as it runs.
pub(in crate::executor::execution) trait TemporaryOwner {
    /// Who holds those claims. Rows that the statement's referential actions
    /// change go to the same owner, so that a wait cycle through both is found.
    fn temporary_owner(&self) -> Option<Uuid>;
}

pub(in crate::executor::execution) struct AdmittedRows {
    pub(super) ids: BTreeSet<String>,
    pub(super) expression_read: Option<Arc<crate::app::StatementDataRead>>,
    pub(super) join: Option<AdmittedJoin>,
    /// The rows of a statement without a join, when `WHERE` is volatile.
    pub(super) selected: SelectedRows,
    claim: Option<RowClaim>,
    _target_memory: QueryMemoryReservation,
}

impl TemporaryOwner for AdmittedRows {
    fn temporary_owner(&self) -> Option<Uuid> {
        self.claim.as_ref().map(RowClaim::owner)
    }
}

/// Source rows and their statement-start target pairs. A target can occur in
/// multiple pairs, and a source row with no pair stays unmatched.
pub(super) struct AdmittedJoin {
    pub(super) source: SourceRows,
    pub(super) matches: Vec<Vec<usize>>,
    /// The condition used to recheck a changed target.
    pub(super) condition: Option<Expr>,
    /// The targets that `condition` matched, when it is volatile.
    pub(super) selected: SelectedRows,
    target_ids: Vec<String>,
    _memory: QueryMemoryReservation,
}

impl AdmittedJoin {
    pub(super) fn new(
        source: SourceRows,
        targets: &[BatchRow],
        matches: Vec<Vec<usize>>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let bytes = source.retained_bytes(controls)?;
        let bytes = add(bytes, mul(matches.capacity(), size_of::<Vec<usize>>())?)?;
        let bytes = matches.iter().try_fold(bytes, |bytes, pairs| {
            add(bytes, mul(pairs.capacity(), size_of::<usize>())?)
        })?;
        let bytes = add(bytes, mul(targets.len(), size_of::<String>())?)?;
        let bytes = targets.iter().try_fold(bytes, |bytes, row| {
            super::check_timeout(controls)?;
            Ok::<_, QueryError>(add(bytes, row_id_ref_from_batch_row(row)?.len())?)
        })?;
        let memory = controls.reserve_query_memory(bytes)?;
        let target_ids = targets
            .iter()
            .map(row_id_from_batch_row)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            source,
            matches,
            condition: None,
            selected: SelectedRows::default(),
            target_ids,
            _memory: memory,
        })
    }

    /// Matches `source` with `targets` as the statement found them. The
    /// uncorrelated subqueries run here once. A data-changing WITH query
    /// rechecks a volatile condition against a changed target in its own scope.
    pub(super) fn select(
        scope: &ExecutionScope<'_>,
        target: &JoinedTarget<'_>,
        targets: &[BatchRow],
        source: SourceRows,
        condition: Option<&Expr>,
    ) -> Result<Self, QueryError> {
        let folded = join_condition(scope, target, &source, condition)?;
        let matches = matching_pairs(scope, target, targets, &source, folded.as_ref())?;
        let mut admitted = Self::new(source, targets, matches, scope.controls)?;
        let mut chosen = vec![false; targets.len()];
        for index in admitted.matches.iter().flatten() {
            chosen[*index] = true;
        }
        let rows = targets.iter().zip(chosen);
        admitted.selected = SelectedRows::of(
            condition,
            rows.filter_map(|(row, chosen)| chosen.then_some(row)),
            &scope.cassie.catalog,
            scope.controls,
        )?;
        admitted.condition = if !admitted.selected.is_empty()
            && condition.is_some_and(Expr::contains_subquery)
            && scope.cassie.has_enclosing_row_statement()
        {
            condition.cloned()
        } else {
            folded
        };
        Ok(admitted)
    }

    pub(super) fn admitted_ids(&self, include_unmatched: bool) -> BTreeSet<String> {
        if include_unmatched {
            self.target_ids.iter().cloned().collect()
        } else {
            self.matches
                .iter()
                .flatten()
                .map(|index| self.target_ids[*index].clone())
                .collect()
        }
    }

    /// Map statement-start target indexes to their current rows. Deleted or
    /// unadmitted targets have no current row in this map.
    pub(super) fn current_indexes(
        &self,
        targets: &[BatchRow],
        controls: &QueryExecutionControls,
    ) -> Result<Vec<Option<usize>>, QueryError> {
        let current = targets
            .iter()
            .enumerate()
            .map(|(index, row)| {
                super::check_timeout(controls)?;
                Ok((row_id_ref_from_batch_row(row)?, index))
            })
            .collect::<Result<HashMap<_, _>, QueryError>>()?;
        self.target_ids
            .iter()
            .map(|id| {
                super::check_timeout(controls)?;
                Ok(current.get(id.as_str()).copied())
            })
            .collect()
    }
}

pub(super) fn reserve_target_ids(
    ids: &BTreeSet<String>,
    controls: &QueryExecutionControls,
) -> Result<QueryMemoryReservation, QueryError> {
    let slots = mul(ids.len(), size_of::<String>() + 2 * size_of::<usize>())?;
    let bytes = ids.iter().try_fold(slots, |bytes, id| {
        super::check_timeout(controls)?;
        Ok::<_, QueryError>(add(bytes, id.capacity())?)
    })?;
    Ok(controls.reserve_query_memory(bytes)?)
}

impl RowClaim {
    /// Releases everything `owner` claims when dropped.
    pub(in crate::executor::execution) const fn new(
        waits: Arc<TransactionUniqueWaits>,
        owner: Uuid,
    ) -> Self {
        Self { waits, owner }
    }

    pub(in crate::executor::execution) const fn owner(&self) -> Uuid {
        self.owner
    }
}

impl Drop for RowClaim {
    fn drop(&mut self) {
        self.waits.release_owner(self.owner);
    }
}

/// How a statement participates in row ownership.
enum Participation {
    /// Explicit transaction: claims are retained until it resolves.
    Transaction(Arc<TransactionUniqueWaits>, Uuid),
    /// Autocommit statement: waits for owners and holds a temporary claim.
    Statement(Arc<TransactionUniqueWaits>),
}

fn participation(
    cassie: &Cassie,
    session: &CassieSession,
    identity: FailureAuthorityIdentity,
) -> Option<Participation> {
    if let Some(owner) = identity.transaction {
        session.attach_transaction_unique_waits(Arc::clone(&cassie.transaction_unique_waits));
        let waits = session.transaction_unique_waits()?;
        return Some(Participation::Transaction(waits, owner));
    }
    let waits = Arc::clone(&cassie.transaction_unique_waits);
    waits
        .has_row_owners()
        .then_some(Participation::Statement(waits))
}

/// What a statement found to claim.
struct Selection {
    ids: BTreeSet<String>,
    selected: SelectedRows,
    join: Option<AdmittedJoin>,
}

impl Selection {
    fn joined(join: AdmittedJoin, include_unmatched: bool) -> Self {
        Self {
            ids: join.admitted_ids(include_unmatched),
            selected: SelectedRows::default(),
            join: Some(join),
        }
    }
}

/// Claim the rows selected by `select`, waiting for other owners first.
fn admit(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    mutation: RowMutation<'_>,
    functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    select: impl FnOnce(&QueryExecutionControls, bool) -> Result<Selection, QueryError>,
) -> Result<Option<AdmittedRows>, QueryError> {
    let Some(session) = session else {
        return Ok(None);
    };
    let admission_owner = session.with_row_admission_owner(None, controls, Ok)?;
    let Some(participation) = participation(cassie, session, admission_owner) else {
        return Ok(None);
    };
    // A target-only read is a fresh one, which REPEATABLE READ must not use.
    let target_only = matches!(mutation, RowMutation::Delete(statement)
        if controls.statement_read().is_none()
            && !session.is_repeatable_read_write()
            && statement.ctes.is_empty()
            && !super::dml_table_routines::delete_needs_join(statement, functions)
            && !mutation.has_deferred_bindings(functions));
    let expression_controls = (!target_only)
        .then(|| {
            super::super::entrypoints::statement_read_controls(cassie, Some(session), controls)
        })
        .transpose()?;
    let controls = expression_controls.as_ref().unwrap_or(controls);
    let Selection {
        ids,
        selected,
        join,
    } = select(controls, target_only)?;
    let target_memory = reserve_target_ids(&ids, controls)?;
    let (waits, owner, temporary) = match participation {
        Participation::Transaction(waits, owner) => (waits, owner, false),
        Participation::Statement(waits) => (waits, Uuid::new_v4(), true),
    };
    let claim = if ids.is_empty() {
        None
    } else {
        claim_with_wait(
            waits,
            owner,
            &ids,
            temporary,
            controls,
            &RowWaitContext {
                cassie,
                session,
                mutation,
                functions,
                admission_owner,
            },
        )?
    };
    let expression_read = expression_controls
        .as_ref()
        .and_then(QueryExecutionControls::statement_read)
        .cloned();
    Ok(Some(AdmittedRows {
        ids,
        expression_read,
        join,
        selected,
        claim,
        _target_memory: target_memory,
    }))
}

/// Claim `ids` for `owner`, waiting for other owners first. A temporary claim is
/// returned as a guard that releases it when dropped. A REPEATABLE READ statement
/// fails when the owner that it waited for committed a change of the row.
pub(super) fn claim_with_wait(
    waits: Arc<TransactionUniqueWaits>,
    owner: Uuid,
    ids: &BTreeSet<String>,
    temporary: bool,
    controls: &QueryExecutionControls,
    context: &RowWaitContext<'_>,
) -> Result<Option<RowClaim>, QueryError> {
    loop {
        controls.check_interruption().map_err(QueryError::from)?;
        let claim = context.session.with_row_admission_owner(
            Some(context.admission_owner),
            controls,
            |_| waits.claim_row_keys(owner, context.mutation.table(), ids),
        )?;
        match claim {
            RowKeyClaim::Claimed => {
                return Ok(temporary.then(|| RowClaim { waits, owner }));
            }
            claim @ RowKeyClaim::Wait { .. } => {
                let (collection, id, blocker, wait_id) = claim.into_wait().expect("row wait claim");
                let waited = context.wait(controls, |controls| {
                    waits.wait_for_row(owner, blocker, &collection, &id, wait_id, controls)
                });
                if let Err(error) = waited {
                    waits.abandon_row_wait(owner, blocker, wait_id);
                    if temporary {
                        waits.release_owner(owner);
                    }
                    return Err(error.into());
                }
                if context.session.is_repeatable_read_write() {
                    context.cassie.check_repeatable_conflict_row(
                        context.session,
                        context.mutation.table(),
                        &id,
                        controls,
                    )?;
                }
            }
        }
    }
}

/// Claim the rows an explicit or autocommit `DELETE` matched.
pub(in crate::executor::execution) fn admit_delete_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DeleteStatement,
    params: &[crate::types::Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<AdmittedRows>, QueryError> {
    admit(
        cassie,
        session,
        RowMutation::Delete(statement),
        user_functions,
        controls,
        |controls, target_only| {
            if super::dml_table_routines::delete_needs_join(statement, user_functions) {
                let join = initial_delete_join(
                    cassie,
                    session,
                    statement,
                    params,
                    user_functions,
                    controls,
                )?;
                return Ok(Selection::joined(join, false));
            }
            let subqueries = super::dml_subqueries::RowSubqueries {
                cassie,
                session,
                user_functions,
                params,
                controls,
                table: &statement.table,
                alias: statement.alias.as_deref(),
            };
            let rows = if target_only {
                super::dml_delete::matched_target_only_rows(
                    &subqueries,
                    statement.filter.as_ref(),
                    None,
                )?
            } else {
                matched_dml_rows(
                    cassie,
                    session,
                    &statement.table,
                    statement.filter.as_ref(),
                    &subqueries,
                    controls,
                    None,
                )?
            };
            let ids = rows
                .iter()
                .map(row_id_from_batch_row)
                .collect::<Result<_, _>>()?;
            let filter = statement.filter.as_ref();
            Ok(Selection {
                ids,
                selected: SelectedRows::of(filter, &rows, &cassie.catalog, controls)?,
                join: None,
            })
        },
    )
}

fn initial_delete_join(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DeleteStatement,
    params: &[crate::types::Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<AdmittedJoin, QueryError> {
    let children = super::dml_referential_actions::ChildRows::default();
    let scope = ExecutionScope {
        cassie,
        session,
        params,
        user_functions,
        controls,
        children: &children,
    };
    let (schema, qualifier) =
        joined_schema_and_qualifier(cassie, &statement.table, statement.alias.as_deref())?;
    let target = JoinedTarget::new(
        &statement.table,
        &qualifier,
        &schema,
        statement.using.as_ref(),
    );
    let source =
        joined_source_with_equalities(&scope, statement.using.as_ref(), statement.filter.as_ref())?;
    let targets = matching_target_rows(&scope, &target, &source, statement.filter.as_ref())?;
    AdmittedJoin::select(&scope, &target, &targets, source, statement.filter.as_ref())
}

/// Claim the target rows a `MERGE` can update or delete. `WHEN NOT MATCHED BY SOURCE`
/// clauses can reach any target row, so they claim all of them.
pub(in crate::executor::execution) fn admit_merge_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &MergeStatement,
    params: &[crate::types::Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<AdmittedRows>, QueryError> {
    admit(
        cassie,
        session,
        RowMutation::Merge(statement),
        user_functions,
        controls,
        |controls, _| {
            let children = super::dml_referential_actions::ChildRows::default();
            let scope = ExecutionScope {
                cassie,
                session,
                params,
                user_functions,
                controls,
                children: &children,
            };
            let (schema, qualifier) =
                joined_schema_and_qualifier(cassie, &statement.table, statement.alias.as_deref())?;
            let source = source_rows(&scope, &statement.source)?;
            let target = JoinedTarget::new(
                &statement.table,
                &qualifier,
                &schema,
                Some(&statement.source),
            );
            let reaches_unmatched = statement
                .clauses
                .iter()
                .any(|clause| clause.kind == MergeMatch::NotMatchedBySource);
            let targets =
                super::dml_merge::unadmitted_target_rows(&scope, statement, &target, &source)?;
            let join =
                AdmittedJoin::select(&scope, &target, &targets, source, Some(&statement.on))?;
            Ok(Selection::joined(join, reaches_unmatched))
        },
    )
}
