//! READ COMMITTED row ownership for `DELETE` and `MERGE`.
//!
//! The row-update contract in `docs/pgwire-transaction-contract.md` applies to every
//! statement that rewrites existing rows: an explicit READ COMMITTED statement claims the
//! rows it matched before taking collection gates and waits for any other transaction that
//! already owns one of them. After the wait the statement reads fresh committed data, so a
//! concurrent update is observed (not overwritten) and a concurrent delete is honored.
//! Claims are held until the owning transaction resolves. An autocommit statement waits for
//! existing owners but retains nothing once it finishes.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use uuid::Uuid;

use super::dml_joined::{match_rows, source_rows, target_rows, ExecutionScope, JoinedTarget};
use super::dml_joined_update::{joined_schema_and_qualifier, joined_source};
use super::dml_merge::prepare_merge_statement;
use super::dml_update::matched_dml_rows;
use super::{
    row_id_from_batch_row, Cassie, CassieSession, FunctionMeta, HashMap, QueryError,
    QueryExecutionControls,
};
use crate::app::{RowKeyClaim, TransactionUniqueWaits};
use crate::sql::ast::{DeleteStatement, MergeMatch, MergeStatement};

/// Releases an autocommit statement's temporary claims when the statement finishes.
pub(in crate::executor::execution) struct RowClaim {
    waits: Arc<TransactionUniqueWaits>,
    owner: Uuid,
}

impl Drop for RowClaim {
    fn drop(&mut self) {
        self.waits.release_owner(self.owner);
    }
}

/// How a statement participates in row ownership.
enum Participation {
    /// Explicit READ COMMITTED transaction: claims are retained until it resolves.
    Transaction(Arc<TransactionUniqueWaits>, Uuid),
    /// Autocommit statement: waits for owners and holds a temporary claim.
    Statement(Arc<TransactionUniqueWaits>),
}

fn participation(cassie: &Cassie, session: Option<&CassieSession>) -> Option<Participation> {
    let session = session?;
    if session.is_transaction_active() {
        if session.is_repeatable_read_write() {
            return None;
        }
        session.attach_transaction_unique_waits(Arc::clone(&cassie.transaction_unique_waits));
        let waits = session.transaction_unique_waits()?;
        return Some(Participation::Transaction(
            waits,
            session.transaction_unique_owner_id(),
        ));
    }
    let waits = Arc::clone(&cassie.transaction_unique_waits);
    waits
        .has_row_owners()
        .then_some(Participation::Statement(waits))
}

/// Claim the rows selected by `select`, waiting for other owners first.
fn admit(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    table: &str,
    controls: &QueryExecutionControls,
    select: impl FnOnce() -> Result<BTreeSet<String>, QueryError>,
) -> Result<Option<RowClaim>, QueryError> {
    let Some(participation) = participation(cassie, session) else {
        return Ok(None);
    };
    let ids = select()?;
    if ids.is_empty() {
        return Ok(None);
    }
    let (waits, owner, temporary) = match participation {
        Participation::Transaction(waits, owner) => (waits, owner, false),
        Participation::Statement(waits) => (waits, Uuid::new_v4(), true),
    };
    claim_with_wait(waits, owner, table, &ids, temporary, controls)
}

/// Claim `ids` for `owner`, waiting for other owners first. A temporary claim is
/// returned as a guard that releases it when dropped.
pub(super) fn claim_with_wait(
    waits: Arc<TransactionUniqueWaits>,
    owner: Uuid,
    table: &str,
    ids: &BTreeSet<String>,
    temporary: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<RowClaim>, QueryError> {
    loop {
        controls.check_interruption().map_err(QueryError::from)?;
        match waits
            .claim_row_keys(owner, table, ids)
            .map_err(QueryError::from)?
        {
            RowKeyClaim::Claimed => {
                return Ok(temporary.then(|| RowClaim { waits, owner }));
            }
            claim @ RowKeyClaim::Wait { .. } => {
                let (collection, id, blocker, wait_id) = claim.into_wait().expect("row wait claim");
                let waited = waits
                    .wait_for_row(owner, blocker, &collection, &id, wait_id, controls)
                    .map_err(QueryError::from);
                if let Err(error) = waited {
                    if temporary {
                        waits.release_owner(owner);
                    }
                    return Err(error);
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
) -> Result<Option<RowClaim>, QueryError> {
    admit(cassie, session, &statement.table, controls, || {
        if super::dml_joined_update::delete_is_joined(statement) {
            return joined_delete_ids(cassie, session, statement, params, user_functions, controls);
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
        matched_dml_rows(
            cassie,
            session,
            &statement.table,
            statement.filter.as_ref(),
            &subqueries,
            controls,
            None,
        )?
        .iter()
        .map(row_id_from_batch_row)
        .collect()
    })
}

fn joined_delete_ids(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DeleteStatement,
    params: &[crate::types::Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<BTreeSet<String>, QueryError> {
    let controls = crate::executor::execution::entrypoints::statement_read_controls(
        cassie, session, controls,
    )?;
    let scope = ExecutionScope {
        cassie,
        session,
        params,
        user_functions,
        controls: &controls,
    };
    let (schema, qualifier) =
        joined_schema_and_qualifier(cassie, &statement.table, statement.alias.as_deref())?;
    let target = JoinedTarget {
        table: &statement.table,
        qualifier: &qualifier,
        schema: &schema,
    };
    let targets = target_rows(&scope, &statement.table)?;
    let source = joined_source(&scope, statement.using.as_ref())?;
    let matches = match_rows(
        &scope,
        &target,
        &targets,
        &source,
        statement.filter.as_ref(),
    )?;
    matches
        .iter()
        .flatten()
        .map(|index| row_id_from_batch_row(&targets[*index]))
        .collect()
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
) -> Result<Option<RowClaim>, QueryError> {
    admit(cassie, session, &statement.table, controls, || {
        let controls = crate::executor::execution::entrypoints::statement_read_controls(
            cassie, session, controls,
        )?;
        let scope = ExecutionScope {
            cassie,
            session,
            params,
            user_functions,
            controls: &controls,
        };
        let (schema, qualifier) =
            joined_schema_and_qualifier(cassie, &statement.table, statement.alias.as_deref())?;
        let source = source_rows(&scope, &statement.source)?;
        let outer_qualifiers = source
            .fields
            .iter()
            .map(|field| field.qualifier.clone())
            .chain(std::iter::once(qualifier.clone()))
            .map(|qualifier| qualifier.to_ascii_lowercase())
            .chain(std::iter::once(String::new()))
            .collect::<HashSet<_>>();
        let folded = prepare_merge_statement(&scope, statement, &outer_qualifiers)?;
        let target = JoinedTarget {
            table: &statement.table,
            qualifier: &qualifier,
            schema: &schema,
        };
        let targets = target_rows(&scope, &statement.table)?;
        let reaches_unmatched = folded
            .clauses
            .iter()
            .any(|clause| clause.kind == MergeMatch::NotMatchedBySource);
        if reaches_unmatched {
            return targets.iter().map(row_id_from_batch_row).collect();
        }
        match_rows(&scope, &target, &targets, &source, Some(&folded.on))?
            .iter()
            .flatten()
            .map(|index| row_id_from_batch_row(&targets[*index]))
            .collect()
    })
}
