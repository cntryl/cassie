use super::command_output::empty as empty_result;
use cassie_maintenance::retention::window;
use ownership::{missing_policy, RetentionOwner};
use time::OffsetDateTime;

#[path = "retention/explicit_scan.rs"]
mod explicit_scan;
#[path = "retention/ownership.rs"]
mod ownership;
#[path = "retention/scheduled.rs"]
mod scheduled;

#[cfg(test)]
#[path = "retention/explicit_admission_tests.rs"]
mod explicit_admission_tests;

#[cfg(test)]
#[path = "retention/ownership_tests.rs"]
mod ownership_tests;

use super::{check_timeout, Cassie, CassieSession, FunctionMeta, HashMap, QueryError};
use crate::app::{RowIds, UnsessionedRowClaim};
use crate::catalog::RetentionPolicyMeta;
use crate::sql::ast::{
    AlterRetentionPolicyAction, CreateRetentionPolicyStatement, RetentionEnforcementMode,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

pub(super) fn create_retention_policy(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &CreateRetentionPolicyStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if statement.if_not_exists
        && (statement.collection.is_empty()
            || cassie
                .catalog
                .get_retention_policy(&statement.name)
                .is_some())
    {
        return empty_result("CREATE RETENTION POLICY", controls);
    }

    let name = cassie.midge.canonical_collection_name(&statement.name);
    let collection = create_target_collection(cassie, session, &statement.collection)?;
    let owner = RetentionOwner::for_collection(cassie, name.clone(), collection.clone(), controls)?;
    owner.with_gates(cassie, controls, || {
        if owner.read_policy(cassie, controls)?.is_some() {
            if statement.if_not_exists {
                return empty_result("CREATE RETENTION POLICY", controls);
            }
            return Err(
                CassieError::Planner(format!("retention policy '{name}' already exists")).into(),
            );
        }
        owner.verify_collection(cassie)?;
        let field = statement.timestamp_field.trim();
        crate::sql::binder::validate_retention_definition(
            &cassie.catalog,
            &collection,
            field,
            &statement.retention_duration,
        )?;
        let metadata = RetentionPolicyMeta::new(
            name,
            collection,
            field.to_owned(),
            statement.retention_duration.clone(),
        );
        let output = empty_result("CREATE RETENTION POLICY", controls)?;
        publish_policy(cassie, metadata)?;
        Ok(output)
    })
}

fn create_target_collection(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    collection: &str,
) -> Result<String, QueryError> {
    if let Some(database) = crate::catalog::relation_database_name(collection) {
        let current = session
            .and_then(CassieSession::current_database)
            .unwrap_or(&cassie.default_database);
        if database != current {
            return Err(CassieError::Unsupported(
                "cross-database relation references are not supported".to_string(),
            )
            .into());
        }
        return Ok(collection.to_owned());
    }
    let context = cassie.binding_context_for_session(session);
    Ok(crate::sql::binder::resolve_relation_name(
        collection,
        &cassie.catalog,
        &context,
    )?)
}

pub(super) fn alter_retention_policy(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::AlterRetentionPolicyStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if !matches!(
        &statement.action,
        AlterRetentionPolicyAction::SetDuration(_)
    ) {
        require_scheduled_policy_admin(session)?;
    }
    let owner = RetentionOwner::capture_required(cassie, &statement.name, controls)?;
    owner.with_policy(cassie, controls, |policy| {
        let mut policy = policy.ok_or_else(|| missing_policy(&statement.name))?;
        apply_policy_change(cassie, &mut policy, &statement.action)?;
        let output = empty_result("ALTER RETENTION POLICY", controls)?;
        publish_policy(cassie, policy)?;
        Ok(output)
    })
}

fn apply_policy_change(
    cassie: &Cassie,
    metadata: &mut RetentionPolicyMeta,
    action: &AlterRetentionPolicyAction,
) -> Result<(), QueryError> {
    match action {
        AlterRetentionPolicyAction::SetDuration(duration) => {
            scheduled::preserve_pending_duration_before_alter(metadata, duration);
            metadata.retention_duration.clone_from(duration);
            metadata.state = crate::catalog::RetentionPolicyState::Ready;
            metadata.last_error = None;
        }
        AlterRetentionPolicyAction::ScheduleDaily { start_at } => {
            if metadata.pending_cutoff_us.is_some() {
                return Err(QueryError::General(
                    "retention schedule cannot be changed while a cutoff is pending".to_owned(),
                ));
            }
            if cassie
                .midge
                .collection_uses_column_store(&metadata.collection)
                .map_err(QueryError::from)?
            {
                return Err(QueryError::General(
                    "scheduled retention requires row storage".to_owned(),
                ));
            }
            let start = parse_timestamp(start_at)?;
            metadata.schedule_state = crate::catalog::RetentionScheduleState::Active;
            metadata.next_due_at_us = Some(timestamp_micros(start)?);
            metadata.state = crate::catalog::RetentionPolicyState::Ready;
            metadata.last_error = None;
        }
        AlterRetentionPolicyAction::Suspend => {
            if metadata.schedule_state == crate::catalog::RetentionScheduleState::Unscheduled {
                return Err(QueryError::General(
                    "retention policy has no schedule to suspend".to_owned(),
                ));
            }
            metadata.schedule_state = crate::catalog::RetentionScheduleState::Suspended;
        }
        AlterRetentionPolicyAction::Resume => {
            if metadata.schedule_state == crate::catalog::RetentionScheduleState::Unscheduled {
                return Err(QueryError::General(
                    "retention policy has no schedule to resume".to_owned(),
                ));
            }
            metadata.schedule_state = crate::catalog::RetentionScheduleState::Active;
        }
    }
    Ok(())
}

pub(super) fn drop_retention_policy(
    cassie: &Cassie,
    name: &str,
    if_exists: bool,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let missing = || {
        if if_exists {
            empty_result("DROP RETENTION POLICY", controls)
        } else {
            Err(missing_policy(name))
        }
    };
    let Some(owner) = RetentionOwner::capture(cassie, name, controls)? else {
        return missing();
    };
    owner.with_policy(cassie, controls, |policy| {
        let Some(policy) = policy else {
            return missing();
        };
        let output = empty_result("DROP RETENTION POLICY", controls)?;
        cassie
            .midge
            .delete_retention_policy_for_collection(&policy.name, &policy.collection)
            .map_err(|error| QueryError::General(error.to_string()))?;
        cassie.catalog.unregister_retention_policy(&policy.name);
        Ok(output)
    })
}

/// What one attempt to enforce a policy came to.
enum Attempt<T> {
    Finished(T),
    /// Another transaction owns one of these rows, which the policy deletes.
    /// The attempt deleted and recorded nothing.
    Blocked(RowIds),
}

/// Deletes the expired rows. An open transaction that wrote one of them would
/// store it again with its COMMIT, so the enforcement first waits for it.
pub(super) fn enforce_retention_policy(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::EnforceRetentionPolicyStatement,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if statement.mode == RetentionEnforcementMode::DueAt {
        require_scheduled_policy_admin(session)?;
    }
    let owner = RetentionOwner::capture_required(cassie, &statement.name, controls)?;
    let claim = cassie.unsessioned_row_claim();
    let mut current_functions = None;
    loop {
        let functions = current_functions.as_ref().unwrap_or(user_functions);
        let attempt = owner.with_policy(cassie, controls, |policy| {
            let policy = policy.ok_or_else(|| missing_policy(&statement.name))?;
            let at = statement.at.as_str();
            if statement.mode == RetentionEnforcementMode::DueAt {
                return scheduled::enforce_due(cassie, &owner, policy, &claim, at, controls);
            }
            if policy.schedule_state != crate::catalog::RetentionScheduleState::Unscheduled
                && policy.pending_cutoff_us.is_some()
            {
                require_scheduled_policy_admin(session)?;
                return scheduled::replay_pending(cassie, &owner, policy, &claim, at, controls);
            }
            enforce_explicit(cassie, policy, &claim, at, functions, controls)
        })?;
        match attempt {
            Attempt::Finished(result) => return Ok(result),
            Attempt::Blocked(rows) => {
                // The owner of a row needs the write gates to commit, so the
                // wait comes after them. The next attempt reads the policy and
                // the rows again.
                cassie.claim_rows_after_owners(&claim, &owner.collection, &rows, controls)?;
                current_functions = Some(cassie.user_functions_for_session(session));
            }
        }
    }
}

fn enforce_explicit(
    cassie: &Cassie,
    mut metadata: RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    at: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Attempt<QueryResult>, QueryError> {
    let mut output = QueryResult::try_builder(controls)?;
    super::command_output::set_counted(&mut output, "ENFORCE RETENTION", u64::MAX)?;
    let result = enforce(cassie, &metadata, claim, at, user_functions, controls);
    match result {
        Ok(Attempt::Blocked(rows)) => Ok(Attempt::Blocked(rows)),
        Ok(Attempt::Finished((deleted, skipped, enforced_ms))) => {
            metadata.state = crate::catalog::RetentionPolicyState::Ready;
            metadata.last_enforced_ms = Some(enforced_ms);
            metadata.last_deleted_rows = deleted;
            metadata.last_skipped_rows = skipped;
            metadata.last_error = None;
            cassie
                .runtime
                .record_retention_enforcement(metadata.name.clone(), deleted, skipped);
            publish_policy(cassie, metadata)?;
            super::command_output::set_counted(&mut output, "ENFORCE RETENTION", deleted)?;
            Ok(Attempt::Finished(output.finish()?))
        }
        Err(error) => {
            let message = error.to_string();
            metadata.state = crate::catalog::RetentionPolicyState::Error;
            metadata.last_error = Some(message.clone());
            cassie
                .runtime
                .record_retention_error(metadata.name.clone(), message);
            let _ = publish_policy(cassie, metadata);
            Err(error)
        }
    }
}

fn publish_policy(cassie: &Cassie, policy: RetentionPolicyMeta) -> Result<(), QueryError> {
    cassie
        .midge
        .put_retention_policy(&policy)
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.register_retention_policy(policy);
    Ok(())
}

fn enforce(
    cassie: &Cassie,
    metadata: &crate::catalog::RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    at: &str,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Attempt<(u64, u64, u64)>, QueryError> {
    let enforce_at = parse_timestamp(at)?;
    let cutoff = retention_delete_before(enforce_at, &metadata.retention_duration)?;
    enforce_with_held_referential_gates(
        cassie,
        metadata,
        claim,
        (cutoff, enforce_at),
        user_functions,
        controls,
    )
}

fn enforce_with_held_referential_gates(
    cassie: &Cassie,
    metadata: &crate::catalog::RetentionPolicyMeta,
    claim: &UnsessionedRowClaim<'_>,
    (cutoff, enforce_at): (OffsetDateTime, OffsetDateTime),
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Attempt<(u64, u64, u64)>, QueryError> {
    let eligible = explicit_scan::collect_eligible_rows(cassie, metadata, cutoff, controls)?;
    let ids = eligible.ids.iter().map(String::as_str);
    if let Some(rows) = cassie.blocked_rows(claim, &metadata.collection, ids, controls)? {
        return Ok(Attempt::Blocked(rows));
    }
    let mut deleted = 0u64;
    let mut skipped = eligible.skipped;

    eligible.consume(|row_id| {
        check_timeout(controls)?;
        let Some(current) = cassie
            .get_document_for_session(None, &metadata.collection, row_id)
            .map_err(QueryError::from)?
        else {
            return Ok(());
        };
        match super::dml_referential_actions::delete_existing_row(
            &super::dml_referential_actions::ReferentialScope {
                cassie,
                session: None,
                controls,
                children: &super::dml_referential_actions::ChildRows::default(),
            },
            &metadata.collection,
            row_id,
            &current.payload,
        )? {
            super::dml_referential_actions::DeleteOutcome::Deleted(true) => deleted += 1,
            super::dml_referential_actions::DeleteOutcome::Restricted(_) => skipped += 1,
            super::dml_referential_actions::DeleteOutcome::Deleted(false) => {}
        }
        Ok(())
    })?;

    super::rollups::refresh_rollups_for_source(
        cassie,
        &metadata.collection,
        &cassie_storage::adapter::documents::RollupSourceChangeReport::default(),
        user_functions,
        controls,
        false,
    )?;
    let enforced_ms = timestamp_millis(enforce_at);
    Ok(Attempt::Finished((deleted, skipped, enforced_ms)))
}

fn retention_delete_before(
    enforce_at: OffsetDateTime,
    raw: &str,
) -> Result<OffsetDateTime, QueryError> {
    window::delete_before(enforce_at, raw).map_err(QueryError::General)
}

pub(super) fn parse_timestamp(raw: &str) -> Result<OffsetDateTime, QueryError> {
    window::parse_timestamp(raw).map_err(QueryError::General)
}

pub(super) fn timestamp_millis(timestamp: OffsetDateTime) -> u64 {
    window::millis(timestamp)
}

pub(super) fn timestamp_micros(timestamp: OffsetDateTime) -> Result<i64, QueryError> {
    window::micros(timestamp).map_err(QueryError::General)
}

pub(super) fn timestamp_from_micros(value: i64) -> Result<OffsetDateTime, QueryError> {
    window::from_micros(value).map_err(QueryError::General)
}

fn require_scheduled_policy_admin(session: Option<&CassieSession>) -> Result<(), QueryError> {
    if session.is_some_and(CassieSession::is_authenticated_read_only) {
        return Err(QueryError::from(
            cassie_runtime::CassieError::InsufficientPrivilege,
        ));
    }
    Ok(())
}
