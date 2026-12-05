//! Preserve row admission while temporarily yielding catalog publication.

use crate::app::{Cassie, CassieError, CassieSession, TransactionErrorKind};
use crate::catalog::collections::CollectionStorageMode;
use crate::catalog::FunctionMeta;
use crate::midge::adapter::StatementReadScope;
use crate::runtime::QueryExecutionControls;
use crate::sql::ast::{
    ArraySubscript, DeleteStatement, Expr, FunctionCall, MergeAction, MergeStatement, SelectItem,
    UpdateStatement,
};
use crate::types::DataType;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(in crate::executor::execution) enum RowMutation<'a> {
    Update(&'a UpdateStatement),
    Delete(&'a DeleteStatement),
    Merge(&'a MergeStatement),
}

impl<'a> RowMutation<'a> {
    pub(super) fn table(self) -> &'a str {
        match self {
            Self::Update(statement) => &statement.table,
            Self::Delete(statement) => &statement.table,
            Self::Merge(statement) => &statement.table,
        }
    }

    /// After admission, joined inputs already own their rows and field types.
    /// These other expressions can still consult a live binding during use.
    fn has_deferred_bindings(self, functions: &HashMap<String, FunctionMeta>) -> bool {
        let deferred = |expression: &Expr| {
            super::super::exists_correlated::contains_exists_or_routine_subquery(
                expression, functions,
            ) || expression.any_descendant_or_self(&mut |part| match part {
                Expr::Cast { data_type, .. } => matches!(
                    data_type,
                    DataType::ObjectId(_)
                        | DataType::Domain(_)
                        | DataType::Enum(_)
                        | DataType::Composite(_)
                ),
                Expr::Function(function) => function_looks_up_catalog(function),
                _ => false,
            })
        };
        let returning = |projection: &[SelectItem]| {
            projection.iter().any(|item| match item {
                SelectItem::Expr { expr, .. } => deferred(expr),
                SelectItem::Function { function, .. } => {
                    function_looks_up_catalog(function)
                        || super::super::filter::function_contains_routine_subquery(
                            function, functions,
                        )
                        || function.expressions().any(deferred)
                }
                SelectItem::WindowFunction { .. } => true,
                SelectItem::Wildcard | SelectItem::Column { .. } => false,
            })
        };
        match self {
            Self::Update(statement) => {
                !statement.row_subqueries.is_empty()
                    || statement.filter.as_ref().is_some_and(deferred)
                    || statement
                        .assignments
                        .iter()
                        .any(|(_, value)| deferred(value))
                    || statement
                        .array_targets
                        .iter()
                        .flat_map(|target| &target.subscripts)
                        .any(|subscript| match subscript {
                            ArraySubscript::Index(value) => deferred(value),
                            ArraySubscript::Slice { lower, upper } => {
                                lower.iter().chain(upper).any(deferred)
                            }
                        })
                    || returning(&statement.returning)
            }
            Self::Delete(statement) => {
                statement.filter.as_ref().is_some_and(deferred) || returning(&statement.returning)
            }
            Self::Merge(statement) => {
                deferred(&statement.on)
                    || statement.clauses.iter().any(|clause| {
                        clause.condition.as_ref().is_some_and(deferred)
                            || match &clause.action {
                                MergeAction::Update {
                                    assignments,
                                    row_subqueries,
                                } => {
                                    !row_subqueries.is_empty()
                                        || assignments.iter().any(|(_, value)| deferred(value))
                                }
                                MergeAction::Insert { values, .. } => {
                                    values.iter().flatten().any(deferred)
                                }
                                MergeAction::Delete | MergeAction::DoNothing => false,
                            }
                    })
                    || returning(&statement.returning)
            }
        }
    }

    fn reauthorize(self, cassie: &Cassie, session: &CassieSession) -> Result<(), CassieError> {
        cassie.authorize_resumed_row_mutation(session, |current, binding| match self {
            Self::Update(statement) => current.authorize_update(session, binding, statement),
            Self::Delete(statement) => current.authorize_delete(session, binding, statement),
            Self::Merge(statement) => current.authorize_merge(session, binding, statement),
        })
    }
}

fn function_looks_up_catalog(function: &FunctionCall) -> bool {
    let name = function.name.rsplit('.').next().unwrap_or(&function.name);
    ["nextval", "currval", "lastval", "setval"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
        || name.starts_with("to_reg")
}

#[derive(PartialEq, Eq)]
struct PublishedTarget {
    family: u32,
    relation: Option<u64>,
    row_type_revision: Option<u64>,
    storage_mode: Option<CollectionStorageMode>,
}

pub(in crate::executor::execution) struct RowWaitContext<'a> {
    pub(in crate::executor::execution) cassie: &'a Cassie,
    pub(in crate::executor::execution) session: &'a CassieSession,
    pub(in crate::executor::execution) mutation: RowMutation<'a>,
    pub(in crate::executor::execution) functions: &'a HashMap<String, FunctionMeta>,
}

impl RowWaitContext<'_> {
    fn published_target(&self) -> Result<PublishedTarget, CassieError> {
        let table = self.mutation.table();
        let database = self
            .session
            .current_database()
            .unwrap_or(&self.cassie.default_database);
        let family = self.cassie.midge.database_family(database)?.id();
        let metadata = self.cassie.publication_catalog.get_collection(table);
        Ok(PublishedTarget {
            family,
            relation: self.cassie.midge.current_row_schema_identity(table)?,
            row_type_revision: metadata.as_ref().map(|meta| meta.row_type_revision),
            storage_mode: metadata.map(|meta| meta.storage_mode),
        })
    }

    fn target_encoding(&self) -> Result<(u64, u32), CassieError> {
        // Keep the waiter's transaction-local DDL, but never compare against
        // the old statement read view that owns its original expression rows.
        let _read = StatementReadScope::enter(None);
        let schema = self.cassie.midge.row_schema(self.mutation.table())?;
        Ok((schema.relation_id, schema.schema_version))
    }

    pub(super) fn wait(
        &self,
        controls: &QueryExecutionControls,
        wait: impl FnOnce() -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let catalog_version = self.cassie.publication_catalog.version();
        let expected_target = self.published_target()?;
        let expected_encoding = self.target_encoding()?;
        let enclosing_statement = self.cassie.wait_without_statement_catalog(controls, wait)?;

        if expected_target != self.published_target()?
            || expected_encoding != self.target_encoding()?
        {
            return Err(catalog_changed());
        }
        self.mutation.reauthorize(self.cassie, self.session)?;
        if catalog_version != self.cassie.publication_catalog.version()
            && (enclosing_statement || self.mutation.has_deferred_bindings(self.functions))
        {
            return Err(catalog_changed());
        }
        controls.check_interruption()
    }
}

fn catalog_changed() -> CassieError {
    CassieError::Transaction {
        kind: TransactionErrorKind::SerializationFailure,
        message: "catalog changed while DML waited for row ownership".to_owned(),
    }
}
