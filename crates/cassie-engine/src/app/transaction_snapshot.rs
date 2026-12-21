//! Acquire a retained view without extending idle or READ COMMITTED ownership.

use crate::app::StatementReadControls;
use cassie_storage::adapter::QueryStorageRequest;
use std::time::Duration;

use super::{Cassie, CassieSession, QueryStatement};
use crate::sql::ast::SessionObjectStatement;
use crate::sql::ParsedStatement;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

impl Cassie {
    pub(super) fn prepare_command_catalog_scope(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
        controls: &QueryExecutionControls,
    ) -> Result<(super::CommandCatalogScope, QueryExecutionControls), CassieError> {
        let bound = super::BoundReadScope::take(
            session,
            &self.midge,
            session.current_database().unwrap_or(&self.default_database),
        )?;
        let command_controls =
            controls.with_statement_read(bound.as_ref().and_then(|owner| owner.data().cloned()));
        self.prepare_transaction_read_view(session, parsed, controls)?;
        if matches!(
            parsed.statement,
            QueryStatement::Transaction(_)
                | QueryStatement::Set(_)
                | QueryStatement::Show(_)
                | QueryStatement::SessionObject(SessionObjectStatement::Fetch(_))
        ) {
            return Ok((
                super::CommandCatalogScope::enter(session, None),
                command_controls,
            ));
        }
        if session.has_transaction_catalog_snapshot()
            && Self::repeatable_catalog_surface_query(parsed)
        {
            return Ok((
                super::CommandCatalogScope::enter(session, None),
                command_controls,
            ));
        }
        self.ensure_session_database_access(session)?;
        self.ensure_statement_can_execute(session, parsed, controls)?;
        // Standalone setup takes the cancellable writer guard on the same
        // worker. An implicit owner cannot retain a repeatable command view.
        if bound.is_none()
            && session.is_implicit_transaction()
            && super::query_implicit_ddl::serialized_wire_ddl(&parsed.statement)
        {
            return Ok((
                super::CommandCatalogScope::enter(session, None),
                command_controls,
            ));
        }
        let _publication = self.catalog_publication.read();
        if parsed.statement.family() != crate::sql::ast::StatementFamily::Runtime {
            session.check_repeatable_catalog_write(
                &self.publication_catalog,
                session.current_database().unwrap_or(&self.default_database),
                controls,
            )?;
        }
        let owner = if let Some(bound) = bound {
            Some(bound.catalog())
        } else {
            session.command_catalog_snapshot(controls)?
        };
        Ok((
            super::CommandCatalogScope::enter(session, owner),
            command_controls,
        ))
    }

    #[doc(hidden)]
    pub fn prepare_transaction_read_view(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if matches!(
            parsed.statement,
            QueryStatement::Transaction(_)
                | QueryStatement::Set(_)
                | QueryStatement::Show(_)
                | QueryStatement::SessionObject(SessionObjectStatement::Fetch(_))
        ) {
            return Ok(());
        }
        if session.repeatable_read_capture_generation().is_some() {
            self.ensure_statement_can_execute(session, parsed, controls)?;
        }
        self.capture_transaction_read_view(session, parsed, controls)
    }

    #[doc(hidden)]
    pub fn prepare_transaction_analysis_view(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
        has_parameters: bool,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        self.check_storage_statement_admission(&parsed.statement)?;
        // PostgreSQL18.6 analyze_requires_snapshot and exec_bind_message:
        // utility wrappers acquire during analysis only in these cases; Bind
        // also needs a snapshot for parameter input functions.
        let requires_analysis = Self::analysis_requires_snapshot(parsed);
        if !requires_analysis && !has_parameters {
            return Ok(());
        }
        self.capture_transaction_read_view(session, parsed, controls)
    }

    pub(super) fn analysis_requires_snapshot(parsed: &ParsedStatement) -> bool {
        match &parsed.statement {
            QueryStatement::Select(_)
            | QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_)
            | QueryStatement::Explain(_)
            | QueryStatement::CallProcedure(_)
            | QueryStatement::SessionObject(SessionObjectStatement::DeclareCursor(_)) => true,
            QueryStatement::CreateTable(statement) => statement.as_query.is_some(),
            _ => false,
        }
    }

    pub(crate) fn check_repeatable_conflict_row(
        &self,
        session: &CassieSession,
        collection: &str,
        id: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        let Some(history) = session.repeatable_conflict_history(collection, id) else {
            return Ok(());
        };
        let relation = self
            .catalog
            .collection_storage_id(collection)
            .filter(|identity| *identity != 0)
            .ok_or_else(|| {
                CassieError::Unsupported(
                    "REPEATABLE READ conflict validation requires a persisted relation identity"
                        .to_owned(),
                )
            })?;
        let database = session.current_database().unwrap_or(&self.default_database);
        history
            .check_row(
                &self.midge,
                database,
                (collection, relation, id),
                &controls.storage_request(),
            )
            .map_err(CassieError::from)
    }

    fn capture_transaction_read_view(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if session.repeatable_read_capture_generation().is_none() {
            return Ok(());
        }
        self.ensure_session_database_access(session)?;
        Self::ensure_transaction_recovery(session, parsed)?;
        session.authorize_statement(&parsed.statement)?;
        self.authorize_role_object_access(session, &parsed.statement)?;
        // Existing executable statements hold the publication read guard. A
        // brief exclusive capture keeps data and SQL metadata at one boundary.
        // The publication lock lets readers pass a waiting writer, so the capture
        // announces its intent and new statements yield until it is done.
        let _intent = self.publication_intent.announce();
        let _publication = loop {
            controls.check_interruption()?;
            #[cfg(test)]
            tests::before_publication_lock();
            if let Some(guard) = self
                .catalog_publication
                .try_write_for(Duration::from_millis(2))
            {
                break guard;
            }
        };
        let Some(generation) = session.repeatable_read_capture_generation() else {
            return Ok(());
        };
        let database = session.current_database().unwrap_or(&self.default_database);
        let request = controls.storage_request();
        let (data, catalog, fence, history) = self.midge.with_database_publication(
            database,
            &request,
            || -> Result<_, CassieError> {
                let history = session
                    .is_repeatable_read_write()
                    .then(|| {
                        self.midge
                            .capture_repeatable_row_history(database, &request)
                            .map_err(CassieError::from)
                    })
                    .transpose()?;
                let fence = session
                    .is_repeatable_read_write()
                    .then(|| {
                        cassie_storage::adapter::RetainedRowFence::capture(
                            &self.midge,
                            database,
                            &request,
                        )
                        .map_err(CassieError::from)
                    })
                    .transpose()?;
                let data = session.capture_statement_read(&self.midge, database, controls)?;
                let catalog = self.publication_catalog.snapshot_with_controls(controls)?;
                controls.check_interruption()?;
                Ok((data, catalog, fence, history))
            },
        )?;
        session
            .install_repeatable_read_snapshot(generation, data, catalog, fence, history, controls)
    }
}

#[cfg(test)]
mod tests;
