//! NOTICEs for `CREATE ... IF NOT EXISTS` statements that skip an existing
//! object and for `DROP` or `ALTER ... IF EXISTS` statements that find none.

use super::{Cassie, CassieSession};
use crate::catalog::local_name;
use crate::catalog::Catalog;
use crate::sql::ast::{
    AlterTableOperation, DomainAction, IdentifierPath, ParsedStatement, QueryStatement, TypeAction,
};
use crate::sql::ColumnIdentifierPath;

/// A skipped statement's PostgreSQL SQLSTATE and NOTICE message.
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

    /// The NOTICE for the first of `names` that no object of the kind has.
    fn missing<'a>(
        kind: &str,
        names: impl IntoIterator<Item = &'a String>,
        exists: impl Fn(&str) -> bool,
    ) -> Option<Self> {
        let name = names.into_iter().find(|name| !exists(name))?;
        Some(Self::missing_name(kind, name))
    }

    fn missing_name(kind: &str, name: &str) -> Self {
        let written = IdentifierPath::parse(name).map_or_else(
            |_| name.to_owned(),
            |path| {
                let parts = path
                    .components()
                    .iter()
                    .map(cassie_sql::ast::IdentifierComponent::value);
                parts.collect::<Vec<_>>().join(".")
            },
        );
        Self {
            code: "00000",
            message: format!("{kind} \"{written}\" does not exist, skipping"),
        }
    }
}

/// The NOTICE for the first column or constraint of `table` that `operation`
/// drops with `IF EXISTS` and that the table does not have.
fn missing_member(
    catalog: &Catalog,
    table: &str,
    operation: &AlterTableOperation,
) -> Option<SkipNotice> {
    let (kind, name) = match operation {
        AlterTableOperation::Multiple { operations } => {
            return operations
                .iter()
                .find_map(|operation| missing_member(catalog, table, operation));
        }
        AlterTableOperation::DropColumn {
            field,
            if_exists: true,
            ..
        } => {
            let schema = catalog.get_schema(table)?;
            let exists = schema
                .fields
                .iter()
                .any(|held| ColumnIdentifierPath::reference_matches_stored(field, &held.name));
            ("column", (!exists).then_some(field)?)
        }
        AlterTableOperation::DropConstraint {
            name,
            if_exists: true,
        } => {
            catalog.get_schema(table)?;
            let planned = cassie_ddl::constraint_lifecycle::plan_constraint_drop(
                table,
                catalog.get_constraints(table),
                name,
                false,
            );
            ("constraint", planned.is_err().then_some(name)?)
        }
        _ => return None,
    };
    let written = ColumnIdentifierPath::parse(name)
        .map_or_else(|_| name.clone(), |path| path.declared_name());
    Some(SkipNotice {
        code: "00000",
        message: format!(
            "{kind} \"{written}\" of relation \"{}\" does not exist, skipping",
            local_name(table)
        ),
    })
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
                let name =
                    crate::sql::binder::new_table_name(statement, &self.catalog, &context).ok()?;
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
    /// `DROP ... IF EXISTS` with a name that no such object has. A list reports
    /// the first such name.
    #[must_use]
    pub fn drop_skip_notice(
        &self,
        session: &CassieSession,
        parsed: &ParsedStatement,
    ) -> Option<SkipNotice> {
        let context = self.binding_context_for_session(Some(session));
        let overlay = session.notice_catalog_overlay();
        let catalog = overlay.as_ref().unwrap_or(&self.catalog);
        let is_relation = |name: &str| {
            crate::sql::binder::normalize_relation_name(name, &context)
                .is_ok_and(|name| catalog.relation_exists(&name))
        };
        match &parsed.statement {
            QueryStatement::DropView(statement) if statement.if_exists => {
                let names = std::iter::once(&statement.name).chain(&statement.additional_names);
                SkipNotice::missing("view", names, is_relation)
            }
            QueryStatement::DropMaterializedView(statement) if statement.if_exists => {
                SkipNotice::missing("materialized view", [&statement.name], is_relation)
            }
            QueryStatement::DropSequence(statement) if statement.if_exists => {
                let names = std::iter::once(&statement.name).chain(&statement.additional_names);
                SkipNotice::missing("sequence", names, |name| {
                    crate::sql::binder::finds_sequence(name, catalog, &context)
                })
            }
            QueryStatement::DropSchema(statement) if statement.if_exists => {
                SkipNotice::missing("schema", [&statement.schema], |_| {
                    crate::sql::binder::finds_dropped_schema(statement, catalog, &context)
                })
            }
            QueryStatement::DropIndex(statement) if statement.if_exists => {
                SkipNotice::missing("index", [&statement.name], |_| {
                    crate::sql::binder::finds_dropped_index(statement, catalog, &context)
                })
            }
            QueryStatement::Type(statement) => {
                let (TypeAction::Drop {
                    names,
                    if_exists: true,
                    ..
                }
                | TypeAction::Domain(DomainAction::Drop {
                    names,
                    if_exists: true,
                    ..
                })) = &statement.action
                else {
                    return None;
                };
                let database = &context.database;
                let order = context.relation_search_order();
                SkipNotice::missing("type", names, |name| {
                    catalog.resolve_enum_type(database, &order, name).is_some()
                        || catalog
                            .resolve_domain_type(database, &order, name)
                            .is_some()
                        || catalog
                            .resolve_composite_type(database, &order, name)
                            .is_some()
                })
            }
            QueryStatement::AlterTable(statement)
                if matches!(
                    statement.operation,
                    AlterTableOperation::ConfirmOwner { .. }
                ) =>
            {
                if !statement.if_exists {
                    return None;
                }
                let context = self.binding_context_using_catalog(Some(session), catalog);
                crate::sql::binder::owner_confirmation::target_is_missing(
                    &statement.table,
                    catalog,
                    &context,
                )
                .then(|| SkipNotice::missing_name("relation", &statement.table))
            }
            QueryStatement::AlterTable(statement) => {
                let table = crate::sql::binder::normalize_relation_name(&statement.table, &context);
                missing_member(catalog, &table.ok()?, &statement.operation)
            }
            _ => self.drop_routine_skip_notice(session, parsed),
        }
    }

    /// [`Self::drop_skip_notice`] for `DROP FUNCTION` and `DROP PROCEDURE`.
    fn drop_routine_skip_notice(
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
        let overlay = session.notice_catalog_overlay();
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
