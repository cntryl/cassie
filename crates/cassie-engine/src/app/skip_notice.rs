//! NOTICEs for `CREATE ... IF NOT EXISTS` statements that skip an existing
//! object and for `DROP FUNCTION`/`PROCEDURE ... IF EXISTS` that find none.

use super::{Cassie, CassieSession};
use crate::catalog::local_name;
use crate::sql::ast::{ParsedStatement, QueryStatement};

/// A skipped-creation NOTICE: PostgreSQL's SQLSTATE and message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipNotice {
    pub code: &'static str,
    pub message: String,
}

impl SkipNotice {
    fn relation(name: &str) -> Self {
        Self {
            code: "42P07",
            message: format!("relation \"{}\" already exists, skipping", local_name(name)),
        }
    }
}

impl Cassie {
    /// PostgreSQL's `... already exists, skipping` NOTICE when `parsed` is a
    /// `CREATE TABLE`, `CREATE INDEX`, `CREATE SCHEMA` or `CREATE SEQUENCE`
    /// with `IF NOT EXISTS` naming an object the catalog `session` reads
    /// already holds.
    #[must_use]
    pub fn create_if_not_exists_skip_notice(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
    ) -> Option<SkipNotice> {
        let context = self.binding_context_for_session(Some(session));
        match &parsed.statement {
            QueryStatement::CreateTable(statement) if statement.if_not_exists => {
                let name = crate::sql::binder::normalize_new_relation_path(
                    &statement.table,
                    &context,
                    &self.catalog,
                )
                .ok()?;
                (session.transaction_relation_exists(&self.catalog, &name)
                    || self.catalog.composite_type_exists(&name))
                .then(|| SkipNotice::relation(&name))
            }
            QueryStatement::CreateIndex(statement) => {
                crate::sql::binder::existing_index_skip(statement, &self.catalog, &context)
                    .map(|name| SkipNotice::relation(&name))
            }
            QueryStatement::CreateSchema(statement)
                if statement.if_not_exists && self.catalog.namespace_exists(&statement.schema) =>
            {
                Some(SkipNotice {
                    code: "42P06",
                    message: format!("schema \"{}\" already exists, skipping", statement.schema),
                })
            }
            QueryStatement::CreateSequence(statement)
                if statement.if_not_exists && self.catalog.sequence_exists(&statement.name) =>
            {
                Some(SkipNotice::relation(&statement.name))
            }
            _ => None,
        }
    }

    /// PostgreSQL's `... does not exist, skipping` NOTICE when `parsed` is a
    /// `DROP FUNCTION IF EXISTS` or `DROP PROCEDURE IF EXISTS` with a name
    /// that no routine fits. A list reports the first such name.
    #[must_use]
    pub fn drop_routine_skip_notice(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
    ) -> Option<SkipNotice> {
        let (noun, routines) = match &parsed.statement {
            QueryStatement::DropFunction(statement) if statement.if_exists => {
                ("function", &statement.routines)
            }
            QueryStatement::DropProcedure(statement) if statement.if_exists => {
                ("procedure", &statement.routines)
            }
            _ => return None,
        };
        let context = self.binding_context_for_session(Some(session));
        let overlay = session.transaction_catalog_overlay();
        let catalog = overlay.as_ref().unwrap_or(&self.catalog);
        let missing = routines.iter().find(|routine| {
            let Ok(name) = crate::sql::binder::normalize_relation_name(&routine.name, &context)
            else {
                return false;
            };
            let fits = if noun == "function" {
                catalog
                    .get_function(&name)
                    .is_some_and(|function| routine.fits(&function.args))
            } else {
                catalog
                    .get_procedure(&name)
                    .is_some_and(|procedure| routine.fits(&procedure.args))
            };
            !fits
        })?;
        Some(SkipNotice {
            code: "00000",
            message: missing.skip_message(noun),
        })
    }
}
