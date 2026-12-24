//! Prepared-DML plan-cache identity and Describe-to-Bind reuse.
//!
//! A prepared DML plan is shared only outside transaction catalog overlays and
//! repeatable-read catalog snapshots; those sessions always compile cold. When
//! the target authority recorded at Describe no longer matches the live catalog
//! at Bind, Bind compiles against the live catalog, as PostgreSQL replans: a
//! still-valid statement succeeds and an invalid one reports its own error.

use super::Cassie;
use super::CassieSession;
use super::QueryStatement;
use crate::sql::ast::{Expr, IdentifierPath, ParsedStatement};
use crate::types::extended::ExtendedType;
use crate::types::stored_text::{is_value_in_some_session, stored_text_in_every_session};
use crate::types::DataType;
use cassie_runtime::cache::{DmlPlanIdentity, ExecutionMode, PlanCacheKey};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::sync::Arc;

use crate::planner::physical::PhysicalPlan;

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

/// Whether the index that `ON CONFLICT` infers can depend on the session. The
/// condition `at > '2024-01-01'` means another one in another time zone, so that
/// sessions cannot share the plan.
fn infers_index_by_session(statement: &QueryStatement) -> bool {
    let QueryStatement::Insert(insert) = statement else {
        return false;
    };
    let is_dependent = |text: &str| {
        [
            ExtendedType::TimestampTz { precision: None },
            ExtendedType::Interval { typmod: -1 },
        ]
        .into_iter()
        .map(DataType::Extended)
        .any(|data_type| {
            is_value_in_some_session(text, &data_type)
                && stored_text_in_every_session(text, &data_type).is_none()
        })
    };
    insert.on_conflict.as_ref().is_some_and(|conflict| {
        let mut target = conflict
            .target_expressions
            .iter()
            .chain(&conflict.target_predicate);
        target.any(|expression| {
            expression.any_descendant_or_self(
                &mut |part| matches!(part, Expr::StringLiteral(text) if is_dependent(text)),
            )
        })
    })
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
            || infers_index_by_session(&parsed.statement)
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
        key.dml = Some(DmlPlanIdentity {
            target,
            target_identity: identity,
            target_revision: revision,
            catalog_epoch,
            parameter_oids: parameter_type_oids.to_vec(),
        });
        Some(key)
    }

    /// Whether Bind may reuse the shared plan for `live_key`: only when Describe
    /// recorded the same target authority. Any difference compiles cold.
    fn describe_authority_holds(
        describe_key: Option<&PlanCacheKey>,
        live_key: &PlanCacheKey,
    ) -> bool {
        describe_key.is_none_or(|describe| same_prepared_dml_authority(describe, live_key))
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
        // A missing or changed target compiles against the live catalog, which
        // reports a genuine resolution error itself.
        let Ok(Some((target, identity, revision, catalog_epoch))) =
            self.live_prepared_dml_target(parsed, session)
        else {
            return Ok(false);
        };
        let Some(dml) = &key.dml else {
            return Ok(false);
        };
        Ok(dml.target == target
            && dml.target_identity == identity
            && dml.target_revision == revision
            && dml.catalog_epoch == catalog_epoch
            && key.database == session.database
            && key.search_path == session.search_path()
            && dml.parameter_oids == parameter_type_oids)
    }

    /// Resolve the Bind-time plan for prepared DML, reusing the shared plan
    /// only when the Describe-time target authority still holds and compiling
    /// against the live catalog otherwise.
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
        controls.check_interruption()?;
        match live_key {
            Some(key) if Self::describe_authority_holds(describe_key, &key) => Ok(self
                .resolve_physical_plan_with_parameter_oids(
                    parsed,
                    key,
                    Some(session),
                    Some(controls),
                    parameter_types,
                )?
                .0),
            _ => self.compile_physical_plan_with_parameter_oids(
                parsed,
                Some(session),
                Some(controls),
                parameter_types,
            ),
        }
    }
}
