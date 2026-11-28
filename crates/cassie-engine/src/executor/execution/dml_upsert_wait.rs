//! Claim the selected arbiter before executing an upsert action or RETURNING.
use super::{
    Cassie, CassieSession, FunctionMeta, HashMap, QueryError, QueryExecutionControls, QueryResult,
    Value,
};
use crate::app::{UniqueKeyClaim, UniqueTransactionKey};
use crate::sql::ast::{InsertConflictAction, InsertStatement};
use crate::types::DataType;
use std::collections::BTreeSet;

#[cfg(test)]
#[path = "dml_upsert_wait_tests.rs"]
mod tests;

pub(super) fn arbiter(cassie: &Cassie, statement: &InsertStatement) -> Option<String> {
    let clause = statement.on_conflict.as_ref()?;
    if clause.constraint.is_some()
        || clause.target_predicate.is_some()
        || !clause.target_expressions.is_empty()
        || !clause.update_row_subqueries.is_empty()
    {
        return None;
    }
    let field = match clause.target_fields.as_slice() {
        [field] => field.clone(),
        [] if matches!(&clause.action, InsertConflictAction::DoNothing) => {
            targetless_do_nothing_primary_key(cassie, &statement.table)?
        }
        _ => return None,
    };
    if let InsertConflictAction::DoUpdate { assignments, .. } = &clause.action {
        if assignments.iter().any(|(name, _)| name == &field) {
            return None;
        }
    }
    let constraints = cassie.catalog.get_constraints(&statement.table);
    if !constraints.iter().any(|constraint| {
        constraint.field == field
            && crate::catalog::enforces_single_column_uniqueness(constraint, &constraints)
    }) {
        return None;
    }
    let schema = cassie.catalog.get_schema(&statement.table)?;
    let kind = &schema
        .fields
        .iter()
        .find(|column| column.name == field)?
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
    ) || !cassie
        .catalog
        .list_vector_indexes(&statement.table)
        .is_empty()
    {
        return None;
    }
    Some(field.clone())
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

#[derive(Clone, Copy)]
pub(super) struct UpsertRequest<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) statement: &'a InsertStatement,
    pub(super) params: &'a [Value],
    pub(super) functions: &'a HashMap<String, FunctionMeta>,
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) arbiter: &'a str,
}

#[derive(Default)]
struct PendingUpsert {
    prepared: Option<super::dml::WaitingInsert>,
    keys: Option<BTreeSet<UniqueTransactionKey>>,
    owner: Option<uuid::Uuid>,
    previous: Option<BTreeSet<UniqueTransactionKey>>,
    anonymous_session: Option<CassieSession>,
}

pub(super) fn execute(request: UpsertRequest<'_>) -> Result<QueryResult, QueryError> {
    let fallback = request
        .session
        .is_none()
        .then(|| request.cassie.create_session("root", None));
    let request = UpsertRequest {
        session: request.session.or(fallback.as_ref()),
        ..request
    };
    let collections = request
        .cassie
        .referential_write_collections(&request.statement.table);
    let mut pending = PendingUpsert::default();
    loop {
        let attempt = request
            .cassie
            .midge
            .with_collection_write_gates(&collections, || pending.attempt(request))?;
        match attempt {
            Attempt::Published(result) => return Ok(result),
            Attempt::Wait {
                key,
                blocker,
                owner,
                wait_id,
            } => request.cassie.transaction_unique_waits.wait_for_key(
                owner,
                blocker,
                &key,
                wait_id,
                request.controls,
            )?,
        }
    }
}

impl PendingUpsert {
    fn attempt(&mut self, request: UpsertRequest<'_>) -> Result<Attempt, QueryError> {
        let UpsertRequest {
            cassie,
            session,
            statement,
            params,
            functions,
            controls,
            arbiter,
        } = request;
        let Self {
            prepared,
            keys,
            owner,
            previous,
            anonymous_session,
        } = self;
        controls.check_interruption()?;
        let input_session = session.unwrap_or_else(|| {
            anonymous_session.get_or_insert_with(|| cassie.create_session("root", None))
        });
        let current_owner = retain_waiting_owner(owner, input_session)?;
        // Default/identity expressions execute once before the working base is
        // captured. A wait reuses these candidates and never repeats inputs.
        if prepared.is_none() {
            let input_cassie = cassie.with_statement_metadata_writer(input_session)?;
            *prepared = Some(super::dml::prepare_waiting_insert(
                &input_cassie,
                input_session,
                statement,
                params,
                functions,
                controls,
            )?);
        }
        let batch = cassie.new_statement_batch(Some(input_session))?;
        let statement_controls = super::entrypoints::working_statement_read_controls(
            cassie,
            Some(input_session),
            batch.session(),
            controls,
        )?;
        let controls = &statement_controls;
        let working_cassie = cassie.with_statement_metadata_writer(batch.session())?;
        let keys = keys.get_or_insert_with(|| {
            crate::app::collect_upsert_unique_keys(
                &cassie.catalog,
                &cassie.midge,
                &statement.table,
                arbiter,
                prepared.as_ref().expect("prepared candidates").payloads(),
            )
        });
        let previous = previous.get_or_insert_with(|| {
            cassie
                .transaction_unique_waits
                .snapshot_owner_keys(current_owner)
        });
        match cassie
            .transaction_unique_waits
            .claim_keys(current_owner, keys)?
        {
            UniqueKeyClaim::Wait {
                key,
                owner,
                wait_id,
            } => {
                return Ok(Attempt::Wait {
                    key,
                    blocker: owner,
                    owner: current_owner,
                    wait_id,
                })
            }
            UniqueKeyClaim::Claimed => {}
        }
        let result = publish_prepared_upsert(PreparedUpsertPublication {
            request,
            controls,
            working_cassie: &working_cassie,
            batch,
            prepared,
            current_owner,
            previous,
            keys,
        });
        if result.is_err() || !session.is_some_and(CassieSession::is_transaction_active) {
            cassie
                .transaction_unique_waits
                .restore_owner_keys(current_owner, previous)?;
        }
        result.map(Attempt::Published)
    }
}

struct PreparedUpsertPublication<'a> {
    request: UpsertRequest<'a>,
    controls: &'a QueryExecutionControls,
    working_cassie: &'a Cassie,
    batch: crate::app::StatementMutationBatch,
    prepared: &'a mut Option<super::dml::WaitingInsert>,
    current_owner: uuid::Uuid,
    previous: &'a BTreeSet<UniqueTransactionKey>,
    keys: &'a BTreeSet<UniqueTransactionKey>,
}

fn publish_prepared_upsert(
    publication: PreparedUpsertPublication<'_>,
) -> Result<QueryResult, QueryError> {
    let PreparedUpsertPublication {
        request,
        controls,
        working_cassie,
        batch,
        prepared,
        current_owner,
        previous,
        keys,
    } = publication;
    let UpsertRequest {
        cassie,
        session,
        statement,
        params,
        functions,
        controls: _,
        arbiter: _,
    } = request;
    let result = super::dml::execute_prepared_insert(
        working_cassie,
        batch.session(),
        statement,
        params,
        functions,
        controls,
        prepared.take().expect("prepared candidates"),
    )?;
    let actual = crate::app::collect_unique_keys(&cassie.catalog, &cassie.midge, batch.session());
    let mut retained = previous.clone();
    retained.extend(keys.intersection(&actual).cloned());
    cassie.publish_statement_batch(session, batch, controls)?;
    if session.is_some_and(CassieSession::is_transaction_active) {
        cassie
            .transaction_unique_waits
            .restore_owner_keys(current_owner, &retained)?;
    }
    Ok(result)
}

enum Attempt {
    Published(QueryResult),
    Wait {
        key: UniqueTransactionKey,
        blocker: uuid::Uuid,
        owner: uuid::Uuid,
        wait_id: uuid::Uuid,
    },
}

fn retain_waiting_owner(
    owner: &mut Option<uuid::Uuid>,
    session: &CassieSession,
) -> Result<uuid::Uuid, QueryError> {
    let current = session.transaction_unique_owner_id();
    if owner.is_some_and(|owner| owner != current) {
        return Err(crate::app::CassieError::Execution(
            "transaction changed while upsert waited".into(),
        )
        .into());
    }
    *owner = Some(current);
    Ok(current)
}
