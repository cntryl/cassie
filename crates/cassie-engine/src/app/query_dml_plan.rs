//! Prepared-DML plan-cache identity and Describe-to-Bind authority checks.
//!
//! A prepared DML plan is shared only outside transaction catalog overlays and
//! repeatable-read catalog snapshots; those sessions always compile cold.

use super::Cassie;
use super::CassieSession;
use super::QueryStatement;
use crate::sql::ast::{IdentifierPath, ParsedStatement};
use cassie_runtime::cache::{ExecutionMode, PlanCacheKey};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

fn target_changed() -> CassieError {
    CassieError::Planner(
        "prepared DML target relation changed before authoritative Bind".to_owned(),
    )
}

fn same_prepared_dml_authority(describe: &PlanCacheKey, live: &PlanCacheKey) -> bool {
    describe.dml_target.as_deref() == live.dml_target.as_deref()
        && describe.dml_target_identity == live.dml_target_identity
        && describe.dml_target_revision == live.dml_target_revision
        && describe.database == live.database
        && describe.search_path == live.search_path
        && describe.dml_parameter_oids == live.dml_parameter_oids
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
        key.dml_target = Some(target);
        key.dml_target_identity = identity;
        key.dml_target_revision = revision;
        key.dml_catalog_epoch = catalog_epoch;
        key.dml_parameter_oids = parameter_type_oids.to_vec();
        Some(key)
    }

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
        if describe.dml_target.is_none() {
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

    pub(super) fn revalidate_prepared_dml_plan_authority(
        &self,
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
        let live = match self.live_prepared_dml_target(parsed, session) {
            Ok(Some(live)) => live,
            Ok(None) | Err(_) => {
                return Err(target_changed());
            }
        };
        let (target, identity, revision, catalog_epoch) = live;
        if key.dml_target.as_deref() != Some(target.as_str())
            || key.dml_target_identity != identity
            || key.dml_target_revision != revision
        {
            return Err(target_changed());
        }
        Ok(key.dml_catalog_epoch == catalog_epoch
            && key.database == session.database.clone()
            && key.search_path == session.search_path()
            && key.dml_parameter_oids == parameter_type_oids)
    }
}
