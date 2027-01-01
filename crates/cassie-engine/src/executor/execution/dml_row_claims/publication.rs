//! Preserve row admission while temporarily yielding catalog publication.

use crate::app::StatementReadScope;
use crate::app::{Cassie, CassieSession, FailureAuthorityIdentity};
use crate::catalog::collections::CollectionStorageMode;
use crate::catalog::{Catalog, FieldConstraint, FunctionMeta, IndexMeta};
use crate::executor::execution::volatile_plan_inspection::{probe_mutation_source, PlanProbe};
use crate::executor::filter::catalog_dependencies::{
    call_uses_live_catalog, expression_uses_live_catalog,
};
use crate::sql::ast::{
    ArraySubscript, DeleteStatement, Expr, FunctionCall, InsertConflictAction, InsertStatement,
    MergeAction, MergeStatement, RowSubqueryAssignment, SelectItem, UpdateStatement,
};
use cassie_mutations::write::referential_row_wait::ReferenceProof;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::error::TransactionErrorKind;
use cassie_runtime::CassieError;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(in crate::executor::execution) enum RowMutation<'a> {
    Update(&'a UpdateStatement),
    Delete(&'a DeleteStatement),
    Merge(&'a MergeStatement),
    /// `INSERT`, whose new rows are evaluated before the first wait, with the
    /// update of its `ON CONFLICT` clause, if any.
    Insert(&'a InsertStatement),
}

/// The parts of the update that an upsert applies to an existing row.
fn conflict_update(
    statement: &InsertStatement,
) -> (&[(String, Expr)], Option<&Expr>, &[RowSubqueryAssignment]) {
    let Some(clause) = &statement.on_conflict else {
        return (&[], None, &[]);
    };
    let InsertConflictAction::DoUpdate {
        assignments,
        filter,
    } = &clause.action
    else {
        return (&[], None, &[]);
    };
    (assignments, filter.as_ref(), &clause.update_row_subqueries)
}

impl<'a> RowMutation<'a> {
    pub(in crate::executor::execution) fn table(self) -> &'a str {
        match self {
            Self::Update(statement) => &statement.table,
            Self::Delete(statement) => &statement.table,
            Self::Merge(statement) => &statement.table,
            Self::Insert(statement) => &statement.table,
        }
    }

    fn deletes_rows(self) -> bool {
        match self {
            Self::Delete(_) => true,
            Self::Update(_) | Self::Insert(_) => false,
            Self::Merge(statement) => statement
                .clauses
                .iter()
                .any(|clause| matches!(clause.action, MergeAction::Delete)),
        }
    }

    fn updated_fields(self) -> impl Iterator<Item = &'a str> {
        let (update, merge, upsert) = match self {
            Self::Update(statement) => (Some(statement), None, None),
            Self::Delete(_) => (None, None, None),
            Self::Merge(statement) => (None, Some(statement), None),
            Self::Insert(statement) => (None, None, Some(statement)),
        };
        let upsert_fields = upsert.into_iter().flat_map(|statement| {
            let (assignments, _, subqueries) = conflict_update(statement);
            assignments.iter().map(|(field, _)| field.as_str()).chain(
                subqueries
                    .iter()
                    .flat_map(|assignment| assignment.columns.iter().map(String::as_str)),
            )
        });
        let direct_fields = update.into_iter().flat_map(|statement| {
            statement
                .assignments
                .iter()
                .map(|(field, _)| field.as_str())
                .chain(
                    statement
                        .row_subqueries
                        .iter()
                        .flat_map(|assignment| assignment.columns.iter().map(String::as_str)),
                )
        });
        let merge_fields = merge
            .into_iter()
            .flat_map(|statement| &statement.clauses)
            .map(|clause| match &clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => (assignments.as_slice(), row_subqueries.as_slice()),
                _ => (&[][..], &[][..]),
            })
            .flat_map(|(assignments, subqueries)| {
                assignments.iter().map(|(field, _)| field.as_str()).chain(
                    subqueries
                        .iter()
                        .flat_map(|assignment| assignment.columns.iter().map(String::as_str)),
                )
            });
        direct_fields.chain(merge_fields).chain(upsert_fields)
    }

    /// Joined rows are already materialized, but the routine that read them
    /// can disappear during the wait. Reauthorization alone cannot inspect
    /// the old body after a DROP.
    fn source_uses_live_catalog(
        self,
        catalog: &Catalog,
        functions: &HashMap<String, FunctionMeta>,
    ) -> bool {
        let source = match self {
            Self::Update(statement) => statement.from.as_ref(),
            Self::Delete(statement) => statement.using.as_ref(),
            Self::Merge(statement) => Some(&statement.source),
            Self::Insert(_) => None,
        };
        source.is_some_and(|source| {
            probe_mutation_source(source, catalog, &mut BoundCalls(functions))
        })
    }

    /// Expressions that can still consult a live binding during use.
    pub(super) fn has_deferred_bindings(self, functions: &HashMap<String, FunctionMeta>) -> bool {
        let deferred = |expression: &Expr| expression_uses_live_catalog(expression, functions);
        let returning = |projection: &[SelectItem]| {
            projection.iter().any(|item| match item {
                SelectItem::Expr { expr, .. } => deferred(expr),
                SelectItem::Function { function, .. } => {
                    call_uses_live_catalog(function, functions)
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
            Self::Insert(statement) => {
                let (assignments, filter, subqueries) = conflict_update(statement);
                !subqueries.is_empty()
                    || filter.is_some_and(deferred)
                    || assignments.iter().any(|(_, value)| deferred(value))
                    || returning(&statement.returning)
            }
        }
    }

    /// An `INSERT` without an `ON CONFLICT` clause evaluates its rows, their
    /// checks and its `RETURNING` list before it waits, and never again.
    fn is_evaluated_before_waiting(self) -> bool {
        matches!(self, Self::Insert(statement) if statement.on_conflict.is_none())
    }

    fn may_evaluate_target_defaults(self) -> bool {
        let uses_default = |assignments: &[(String, Expr)]| {
            assignments
                .iter()
                .any(|(_, value)| value.is_default_assignment())
        };
        match self {
            Self::Update(statement) => uses_default(&statement.assignments),
            Self::Delete(_) => false,
            Self::Insert(statement) => uses_default(conflict_update(statement).0),
            Self::Merge(statement) => statement.clauses.iter().any(|clause| match &clause.action {
                MergeAction::Update { assignments, .. } => uses_default(assignments),
                // INSERT can use a column's default even without a DEFAULT expression.
                MergeAction::Insert { .. } => true,
                MergeAction::Delete | MergeAction::DoNothing => false,
            }),
        }
    }

    fn reauthorize(self, cassie: &Cassie, session: &CassieSession) -> Result<(), CassieError> {
        cassie.authorize_resumed_row_mutation(session, |current, binding| match self {
            Self::Update(statement) => current.authorize_update(session, binding, statement),
            Self::Delete(statement) => current.authorize_delete(session, binding, statement),
            Self::Merge(statement) => current.authorize_merge(session, binding, statement),
            Self::Insert(statement) => current.authorize_insert(session, binding, statement),
        })
    }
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
    pub(in crate::executor::execution) admission_owner: FailureAuthorityIdentity,
}

impl RowWaitContext<'_> {
    fn capture_reference_proof(
        &self,
        catalog: &Catalog,
        controls: &QueryExecutionControls,
    ) -> Result<ReferenceProof, CassieError> {
        // An update also changes what is computed from the assigned columns.
        let generated = crate::app::generated_columns::names(catalog, self.mutation.table());
        ReferenceProof::capture(
            catalog,
            self.mutation.table(),
            self.mutation.deletes_rows(),
            self.mutation
                .updated_fields()
                .chain(generated.iter().map(String::as_str)),
            |expression| expression_uses_live_catalog(expression, self.functions),
            controls,
        )
    }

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

    /// The published unique indexes of the target of an upsert. Its arbiter was
    /// chosen among them when the statement was bound.
    fn published_arbiters(&self) -> Vec<IndexMeta> {
        let RowMutation::Insert(InsertStatement {
            table,
            on_conflict: Some(_),
            ..
        }) = self.mutation
        else {
            return Vec::new();
        };
        let mut indexes = self.cassie.publication_catalog.list_indexes(table);
        indexes.retain(|index| index.unique);
        indexes
    }

    /// The published revision of each domain that a written column has. Every
    /// change of a domain raises its revision.
    fn published_domains(&self) -> Vec<Option<u64>> {
        if matches!(self.mutation, RowMutation::Delete(_)) {
            return Vec::new();
        }
        let published = &self.cassie.publication_catalog;
        self.cassie
            .catalog
            .get_schema(self.mutation.table())
            .into_iter()
            .flat_map(|schema| schema.fields)
            .filter_map(|field| field.domain)
            .map(|domain| Some(published.get_domain_type_by_oid(domain.oid)?.revision))
            .collect()
    }

    fn target_encoding(&self) -> Result<(u64, u32), CassieError> {
        // Keep the waiter's transaction-local DDL, but never compare against
        // the old statement read view that owns its original expression rows.
        let _read = StatementReadScope::enter(None);
        let schema = self.cassie.midge.row_schema(self.mutation.table())?;
        Ok((schema.relation_id, schema.schema_version))
    }

    pub(in crate::executor::execution) fn wait(
        &self,
        controls: &QueryExecutionControls,
        wait: impl FnOnce(&QueryExecutionControls) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let table = self.mutation.table();
        let published = &self.cassie.publication_catalog;
        let effective = &self.cassie.catalog;
        let catalog_version = published.version();
        let binding_revision = published.binding_revision();
        let expected_target = self.published_target()?;
        let expected_encoding = self.target_encoding()?;
        let (expected_constraints, _retained_memory) =
            published.retain_row_constraints(table, controls)?;
        let published_references = self.capture_reference_proof(published, controls)?;
        // Rows must satisfy the constraints of their domains, whether they were
        // evaluated before the wait or are evaluated after it.
        let expected_domains = self.published_domains();
        let expected_arbiters = self.published_arbiters();
        let scoped_constraints = (!effective.shares_row_constraint_store(published))
            .then(|| {
                let revisions = (effective.version(), effective.binding_revision());
                let (constraints, memory) = effective.retain_row_constraints(table, controls)?;
                let references = self.capture_reference_proof(effective, controls)?;
                Ok::<_, CassieError>((constraints, memory, references, revisions))
            })
            .transpose()?;
        let active_constraints = scoped_constraints
            .as_ref()
            .map_or(expected_constraints.as_slice(), |(scoped, ..)| {
                scoped.as_slice()
            });
        let deferred = !self.mutation.is_evaluated_before_waiting()
            && (self.mutation.has_deferred_bindings(self.functions)
                || self
                    .mutation
                    .source_uses_live_catalog(effective, self.functions)
                || self.constraints_use_live_catalog(active_constraints));
        let before_wait = deferred
            .then(|| published.snapshot_with_controls(controls))
            .transpose()?;
        let enclosing_statement = self.cassie.wait_without_statement_resources(controls, || {
            self.session.wait_for_lock(controls, wait)
        })?;

        if expected_target != self.published_target()?
            || expected_encoding != self.target_encoding()?
        {
            return Err(catalog_changed());
        }
        self.mutation.reauthorize(self.cassie, self.session)?;
        let scoped_matches = scoped_constraints.as_ref().map_or(
            Ok(true),
            |(scoped, _, references, (version, bindings))| {
                let binding_changed = *bindings != effective.binding_revision();
                Ok::<_, CassieError>(
                    effective.matches_row_constraints(table, scoped, controls)?
                        && ((!binding_changed && *version == effective.version())
                            || references.still_valid(
                                &self.capture_reference_proof(effective, controls)?,
                                binding_changed,
                            )),
                )
            },
        )?;
        if !scoped_matches {
            return Err(catalog_changed());
        }
        // Maintenance revises planner and status metadata during pure DML.
        // Keep the exact proofs, and only treat unverified bindings as stale
        // when a change could have affected them.
        let binding_changed = binding_revision != published.binding_revision();
        // The inner mutation cannot revalidate the bindings held by a CALL
        // or by the statement that owns a data-changing WITH query.
        if binding_changed && enclosing_statement && !self.mutation.is_evaluated_before_waiting() {
            return Err(catalog_changed());
        }
        if binding_changed || catalog_version != published.version() {
            let stale_bindings = binding_changed
                && before_wait.as_ref().map_or(Ok(false), |snapshot| {
                    self.bindings_changed(snapshot.catalog(), controls)
                })?;
            if stale_bindings
                || expected_domains != self.published_domains()
                || expected_arbiters != self.published_arbiters()
                || !published.matches_row_constraints(table, &expected_constraints, controls)?
                || !published_references.still_valid(
                    &self.capture_reference_proof(published, controls)?,
                    binding_changed,
                )
            {
                return Err(catalog_changed());
            }
        }
        controls.check_interruption()
    }

    /// A change in another database advances the global binding revision.
    /// Check the current database and shared dependencies under the restored
    /// publication guard before rejecting a deferred expression.
    fn bindings_changed(
        &self,
        before: &Catalog,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        let published = &self.cassie.publication_catalog;
        let database = self
            .session
            .current_database()
            .unwrap_or(&self.cassie.default_database);
        if published.matches_database_transaction_metadata(before, database, true, controls)? {
            return Ok(false);
        }
        let Some(owner) = before.get_database(database) else {
            return Ok(true);
        };
        Ok(!published.can_rebase_over_row_writes(before, before, &owner, true, controls)?)
    }

    fn constraints_use_live_catalog(&self, constraints: &[FieldConstraint]) -> bool {
        let uses_sequences = self.mutation.may_evaluate_target_defaults()
            && constraints
                .iter()
                .any(|item| item.default_sequence.is_some());
        let uses_live_check = constraints.iter().any(|item| {
            item.check
                .as_ref()
                .and_then(|check| check.bound_expression.as_deref())
                .is_some_and(|expression| expression_uses_live_catalog(expression, self.functions))
        });
        uses_sequences || uses_live_check
    }
}

struct BoundCalls<'a>(&'a HashMap<String, FunctionMeta>);

impl PlanProbe for BoundCalls<'_> {
    fn function(&mut self, function: &FunctionCall) -> bool {
        call_uses_live_catalog(function, self.0)
    }

    fn table_function(&mut self, function: &FunctionCall) -> bool {
        self.function(function)
    }
}

fn catalog_changed() -> CassieError {
    CassieError::Transaction {
        kind: TransactionErrorKind::SerializationFailure,
        message: "catalog changed while DML waited for row ownership".to_owned(),
    }
}
