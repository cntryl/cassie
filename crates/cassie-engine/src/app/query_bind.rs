//! Validate executable plans at Bind without reading rows or applying writes.
use cassie_runtime::cache::ExecutionMode;
use std::time::Instant;

use super::{Cassie, CassieSession};
use crate::sql::{ParsedStatement, QueryStatement};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

#[derive(Debug)]
pub(crate) struct BoundReadData {
    pub(super) needs_data: bool,
    pub(super) single_source: Option<String>,
}

impl From<bool> for BoundReadData {
    fn from(needs_data: bool) -> Self {
        Self {
            needs_data,
            single_source: None,
        }
    }
}

impl Cassie {
    /// # Errors
    /// Returns an error if the statement or parameters cannot be bound or admitted.
    pub fn validate_pgwire_bind(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        sql_fingerprint: u64,
        parameter_types: &[i32],
        parameters: &[crate::types::Value],
        authority: (&QueryCancellationHandle, &QueryExecutionControls),
    ) -> Result<Option<std::sync::Arc<super::BoundReadView>>, CassieError> {
        let (cancellation, retention) = authority;
        let started = Instant::now();
        let mut controls = self
            .runtime
            .query_controls_with_cancellation(started, cancellation.clone());
        session.apply_statement_timeout(&mut controls, started);
        let result = self
            .validate_pgwire_bind_with_controls(
                session,
                parsed,
                sql_fingerprint,
                parameter_types,
                parameters,
                &controls,
            )
            .and_then(|needs_data| {
                needs_data
                    .map(|needs_data| {
                        session.capture_bound_read_view(
                            &self.midge,
                            session.current_database().unwrap_or(&self.default_database),
                            needs_data,
                            &controls,
                            retention,
                        )
                    })
                    .transpose()
                    .map(Option::flatten)
            });
        self.runtime.record_query_memory(&controls);
        result
    }

    #[doc(hidden)]
    pub fn validate_pgwire_bind_with_prepared_key(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        sql_fingerprint: u64,
        parameter_types: &[i32],
        parameters: &[crate::types::Value],
        authority: (&QueryCancellationHandle, &QueryExecutionControls),
        describe_key: Option<&cassie_runtime::cache::PlanCacheKey>,
    ) -> Result<Option<std::sync::Arc<super::BoundReadView>>, CassieError> {
        let (cancellation, retention) = authority;
        let started = Instant::now();
        let mut controls = self
            .runtime
            .query_controls_with_cancellation(started, cancellation.clone());
        session.apply_statement_timeout(&mut controls, started);
        let result = self
            .validate_pgwire_bind_with_controls_and_describe_key(
                session,
                parsed,
                sql_fingerprint,
                parameter_types,
                parameters,
                &controls,
                describe_key,
            )
            .and_then(|needs_data| {
                needs_data
                    .map(|needs_data| {
                        session.capture_bound_read_view(
                            &self.midge,
                            session.current_database().unwrap_or(&self.default_database),
                            needs_data,
                            &controls,
                            retention,
                        )
                    })
                    .transpose()
                    .map(Option::flatten)
            });
        self.runtime.record_query_memory(&controls);
        result
    }

    fn validate_pgwire_bind_with_controls(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        sql_fingerprint: u64,
        parameter_types: &[i32],
        parameters: &[crate::types::Value],
        controls: &QueryExecutionControls,
    ) -> Result<Option<BoundReadData>, CassieError> {
        self.validate_pgwire_bind_with_controls_and_describe_key(
            session,
            parsed,
            sql_fingerprint,
            parameter_types,
            parameters,
            controls,
            None,
        )
    }

    pub(super) fn validate_pgwire_bind_with_controls_and_describe_key(
        &self,
        session: &CassieSession,
        parsed: ParsedStatement,
        sql_fingerprint: u64,
        parameter_types: &[i32],
        parameters: &[crate::types::Value],
        controls: &QueryExecutionControls,
        describe_key: Option<&cassie_runtime::cache::PlanCacheKey>,
    ) -> Result<Option<BoundReadData>, CassieError> {
        self.check_storage_statement_admission(&parsed.statement)?;
        if self.check_storage_recovery_required().is_err() {
            return Ok(None);
        }
        self.prepare_transaction_analysis_view(session, &parsed, !parameters.is_empty(), controls)?;
        self.ensure_session_database_access(session)?;
        self.ensure_statement_can_execute(session, &parsed, controls)?;
        // Utility statements, notably EXPLAIN, plan their contained query when
        // executed. Bind must neither perform that work nor execute commands.
        if !matches!(
            parsed.statement,
            QueryStatement::Select(_)
                | QueryStatement::Insert(_)
                | QueryStatement::Update(_)
                | QueryStatement::Delete(_)
                | QueryStatement::Merge(_)
        ) {
            return Ok(
                (Self::analysis_requires_snapshot(&parsed) || !parameters.is_empty())
                    .then(|| true.into()),
            );
        }
        let _publication = self.catalog_publication.read();
        let descriptor_owner =
            session.command_descriptor_snapshot(&self.publication_catalog, controls)?;
        let catalog_overlay = session.transaction_catalog_overlay();
        let mut scoped_cassie = self.clone();
        scoped_cassie.catalog_owner.clone_from(&descriptor_owner);
        scoped_cassie.metadata_write_catalog = session
            .transaction_catalog_overlay()
            .unwrap_or_else(|| self.publication_catalog.clone());
        scoped_cassie.catalog = self.publication_catalog.clone();
        if let Some(owner) = &descriptor_owner {
            scoped_cassie.catalog = owner.catalog().clone();
        } else if let Some(catalog) = catalog_overlay.as_ref() {
            scoped_cassie.catalog = catalog.clone();
        } else if let Some(snapshot) = session.transaction_catalog_snapshot() {
            scoped_cassie.catalog = self
                .repeatable_catalog_for_statement(session)
                .unwrap_or_else(|| snapshot.catalog().detached_transaction_snapshot());
        }
        let physical =
            if matches!(parsed.statement, QueryStatement::Select(_)) && catalog_overlay.is_none() {
                let key = self.plan_cache_key_from_fingerprint(
                    sql_fingerprint,
                    parameter_types,
                    ExecutionMode::ExtendedQuery,
                    session.database.clone(),
                    &session.search_path(),
                );
                scoped_cassie
                    .resolve_physical_plan_with_parameter_oids(
                        parsed,
                        key,
                        Some(session),
                        Some(controls),
                        parameter_types,
                    )?
                    .0
            } else if Cassie::is_prepared_dml_statement(&parsed.statement)
                && catalog_overlay.is_none()
                && descriptor_owner.is_none()
            {
                let live_key = scoped_cassie.dml_plan_cache_key_from_fingerprint(
                    &parsed,
                    sql_fingerprint,
                    parameter_types,
                    session.database.clone(),
                    &session.search_path(),
                    session,
                );
                scoped_cassie.revalidate_prepared_dml_plan_authority(
                    describe_key,
                    live_key.as_ref(),
                    session,
                    controls,
                )?;
                if let Some(key) = live_key {
                    scoped_cassie
                        .resolve_physical_plan_with_parameter_oids(
                            parsed,
                            key,
                            Some(session),
                            Some(controls),
                            parameter_types,
                        )?
                        .0
                } else {
                    scoped_cassie.compile_physical_plan_with_parameter_oids(
                        parsed,
                        Some(session),
                        Some(controls),
                        parameter_types,
                    )?
                }
            } else {
                scoped_cassie.compile_physical_plan_with_parameter_oids(
                    parsed,
                    Some(session),
                    Some(controls),
                    parameter_types,
                )?
            };
        if session.has_transaction_catalog_snapshot() {
            scoped_cassie.validate_repeatable_snapshot_collection_identity(
                session,
                &physical.logical.collection,
            )?;
        }
        crate::executor::check_bound_plan_constants(&physical.logical, controls, parameters)?;
        controls.check_interruption()?;
        Ok(Some(BoundReadData {
            needs_data: physical.logical.command.is_some()
                || crate::executor::plan_needs_statement_data(&physical.logical),
            single_source: scoped_cassie.direct_materialized_read_source(&physical.logical),
        }))
    }
}

#[cfg(test)]
#[path = "query_bind_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "query_bind/read_view_tests.rs"]
mod read_view_tests;
