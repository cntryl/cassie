//! Prepared-DML plan-cache identity and Describe-to-Bind authority checks.
//!
//! A prepared DML plan is shared only outside transaction catalog overlays and
//! repeatable-read catalog snapshots; those sessions always compile cold.

use super::Cassie;
use super::CassieSession;
use super::QueryStatement;
use crate::sql::ast::{IdentifierPath, ParsedStatement};
use cassie_runtime::cache::{DmlPlanIdentity, ExecutionMode, PlanCacheKey};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::sync::Arc;

use crate::planner::physical::PhysicalPlan;

fn target_changed() -> CassieError {
    CassieError::Planner(
        "prepared DML target relation changed before authoritative Bind".to_owned(),
    )
}

fn same_prepared_dml_authority(describe: &PlanCacheKey, live: &PlanCacheKey) -> bool {
    let same_target = match (&describe.dml, &live.dml) {
        (Some(describe), Some(live)) => {
            describe.target == live.target
                && describe.target_identity == live.target_identity
                && describe.target_revision == live.target_revision
                && describe.parameter_oids == live.parameter_oids
        }
        (None, None) => true,
        _ => false,
    };
    same_target && describe.database == live.database && describe.search_path == live.search_path
}

impl Cassie {
    pub(super) fn is_prepared_dml_statement(statement: &QueryStatement) -> bool {
        matches!(
            statement,
            QueryStatement::Insert(_)
                | QueryStatement::Update(_)
                | QueryStatement::Delete(_)
                | QueryStatement::Merge(_)
        )
    }

    fn prepared_dml_target_path(parsed: &ParsedStatement) -> Option<&IdentifierPath> {
        match &parsed.statement {
            QueryStatement::Insert(statement) => Some(&statement.table),
            QueryStatement::Update(statement) => Some(&statement.table),
            QueryStatement::Delete(statement) => Some(&statement.table),
            QueryStatement::Merge(statement) => Some(&statement.table),
            _ => None,
        }
    }

    fn live_prepared_dml_target(
        &self,
        parsed: &ParsedStatement,
        session: &CassieSession,
    ) -> Result<Option<(String, u64, u64, u64)>, CassieError> {
        let Some(path) = Self::prepared_dml_target_path(parsed) else {
            return Ok(None);
        };
        let context = self.binding_context_for_session(Some(session));
        let resolved =
            crate::sql::binder::resolve_relation_path(path, &self.publication_catalog, &context)?;
        let Some(meta) = self.publication_catalog.get_collection(&resolved) else {
            return Ok(None);
        };
        if meta.storage_id == 0 {
            return Ok(None);
        }
        // Row-only writes update data epochs and derived catalog bookkeeping,
        // but not the live SQL catalog epoch used for physical plan authority.
        // Schema/DDL publication advances runtime.schema_epoch instead.
        let catalog_epoch = self.runtime.schema_epoch();
        Ok(Some((
            resolved,
            meta.storage_id,
            meta.row_type_revision,
            catalog_epoch,
        )))
    }

    pub(super) fn dml_plan_cache_key_from_fingerprint(
        &self,
        parsed: &ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
        database: Option<String>,
        search_path: &[String],
        session: &CassieSession,
    ) -> Option<PlanCacheKey> {
        if !Self::is_prepared_dml_statement(&parsed.statement)
            || self.catalog_owner.is_some()
            || session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return None;
        }
        let (target, identity, revision, catalog_epoch) = self
            .live_prepared_dml_target(parsed, session)
            .ok()
            .flatten()?;
        let mut key = self.plan_cache_key_from_fingerprint(
            sql_fingerprint,
            parameter_type_oids,
            ExecutionMode::ExtendedQuery,
            database,
            search_path,
        );
        // A physical DML plan is independent of row data epochs.
        key.data_epoch = 0;
        key.dml = Some(DmlPlanIdentity {
            target,
            target_identity: identity,
            target_revision: revision,
            catalog_epoch,
            parameter_oids: parameter_type_oids.to_vec(),
        });
        Some(key)
    }

    /// Confirm that a prepared DML statement's Describe-time target still
    /// matches the live catalog before Bind refreshes its result descriptor.
    ///
    /// # Errors
    /// Returns a planner error when the target relation, its identity or
    /// revision, the database, search path, or parameter types changed.
    pub fn validate_prepared_dml_describe_authority(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
        sql_fingerprint: u64,
        parameter_type_oids: &[i32],
        describe_key: Option<&PlanCacheKey>,
    ) -> Result<(), CassieError> {
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return Ok(());
        }
        let Some(describe) = describe_key else {
            return Ok(());
        };
        if describe.dml.is_none() {
            return Ok(());
        }
        let live = self.dml_plan_cache_key_from_fingerprint(
            parsed,
            sql_fingerprint,
            parameter_type_oids,
            session.database.clone(),
            &session.search_path(),
            session,
        );
        if live.is_some_and(|live| same_prepared_dml_authority(describe, &live)) {
            Ok(())
        } else {
            Err(target_changed())
        }
    }

    fn revalidate_prepared_dml_plan_authority(
        describe_key: Option<&PlanCacheKey>,
        live_key: Option<&PlanCacheKey>,
        session: &CassieSession,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        controls.check_interruption()?;
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return Ok(());
        }
        let (Some(describe), Some(live)) = (describe_key, live_key) else {
            if describe_key.is_some() && live_key.is_none() {
                return Err(target_changed());
            }
            return Ok(());
        };
        if same_prepared_dml_authority(describe, live) {
            Ok(())
        } else {
            Err(target_changed())
        }
    }

    pub(super) fn revalidate_live_dml_plan_key(
        &self,
        parsed: &ParsedStatement,
        key: &PlanCacheKey,
        session: &CassieSession,
        controls: &QueryExecutionControls,
        parameter_type_oids: &[i32],
    ) -> Result<bool, CassieError> {
        controls.check_interruption()?;
        if session.transaction_catalog_overlay().is_some()
            || session.transaction_catalog_snapshot().is_some()
        {
            return Ok(false);
        }
        let Ok(Some(live)) = self.live_prepared_dml_target(parsed, session) else {
            return Err(target_changed());
        };
        let (target, identity, revision, catalog_epoch) = live;
        let Some(dml) = &key.dml else {
            return Err(target_changed());
        };
        if dml.target != target
            || dml.target_identity != identity
            || dml.target_revision != revision
        {
            return Err(target_changed());
        }
        Ok(dml.catalog_epoch == catalog_epoch
            && key.database == session.database
            && key.search_path == session.search_path()
            && dml.parameter_oids == parameter_type_oids)
    }

    /// Resolve the Bind-time plan for prepared DML, reusing the shared plan
    /// only when the Describe-time target authority still holds.
    pub(super) fn prepared_dml_bind_plan(
        &self,
        parsed: ParsedStatement,
        session: &CassieSession,
        parameter_types: &[i32],
        planning: (u64, &QueryExecutionControls),
        describe_key: Option<&PlanCacheKey>,
    ) -> Result<Arc<PhysicalPlan>, CassieError> {
        let (sql_fingerprint, controls) = planning;
        let live_key = self.dml_plan_cache_key_from_fingerprint(
            &parsed,
            sql_fingerprint,
            parameter_types,
            session.database.clone(),
            &session.search_path(),
            session,
        );
        Self::revalidate_prepared_dml_plan_authority(
            describe_key,
            live_key.as_ref(),
            session,
            controls,
        )?;
        match live_key {
            Some(key) => Ok(self
                .resolve_physical_plan_with_parameter_oids(
                    parsed,
                    key,
                    Some(session),
                    Some(controls),
                    parameter_types,
                )?
                .0),
            None => self.compile_physical_plan_with_parameter_oids(
                parsed,
                Some(session),
                Some(controls),
                parameter_types,
            ),
        }
    }
}
