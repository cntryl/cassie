//! `MERGE INTO target USING source ON condition WHEN ...`.
//!
//! The initial target snapshot and source determine the candidate pairs. Source rows are
//! processed in order: each matched pair takes the first `WHEN MATCHED` clause
//! whose condition holds, and an unmatched source row the first `WHEN NOT
//! MATCHED [BY TARGET]` clause. Target rows no source row matched then take
//! the first `WHEN NOT MATCHED BY SOURCE` clause. Where the statement also
//! inserts, the deletes among these run before the source rows, so that an
//! inserted row can take a key that a delete frees. A target row that a second
//! source row would update or delete again raises 21000. All actions run in the
//! statement's mutation batch, so any failure leaves no partial effect.

use std::collections::HashSet;

use super::dml_joined::{
    combined_row, current_target_rows, joined_returning_schema, match_rows, pair_matches,
    payload_row, row_image_entries, source_rows, target_rows, ExecutionScope, JoinedTarget,
    PairCondition, SourceRows,
};
use super::dml_joined_update::{delete_target_row, update_target_row, RowChange};
use super::dml_row_claims::{AdmittedJoin, AdmittedRows, SelectedRows};
use super::{
    check_timeout, row_id_from_batch_row, BatchRow, Cassie, CassieSession, CollectionSchema,
    DmlResultContext, Expr, FunctionMeta, HashMap, QueryError, ReturningRows, Value,
};
use crate::executor::execution::subquery_runs::Subqueries;
use crate::sql::ast::{
    InsertSource, InsertStatement, MergeAction, MergeClause, MergeMatch, MergeStatement,
    MERGE_ACTION_COLUMN,
};
use crate::types::DataType;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

struct MergeRun<'a> {
    scope: ExecutionScope<'a>,
    statement: &'a MergeStatement,
    target: JoinedTarget<'a>,
    source: &'a SourceRows,
    targets: Vec<BatchRow>,
    prepared_row_subqueries: &'a [Vec<super::dml_row_subquery::PreparedRowSubquery>],
    on: PairCondition<'a>,
    /// The subqueries of the clauses.
    subqueries: Subqueries<'a>,
    modified: HashSet<usize>,
    affected: usize,
    keys: super::dml_referential_actions::KeyChanges,
    rows_before: super::dml_rows_before::RowsBefore,
    returning: ReturningRows<'a>,
}

pub(in crate::executor::execution) fn execute_merge(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &MergeStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    admitted: Option<&AdmittedRows>,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    super::dml_table_routines::check_merge(&cassie.catalog, user_functions, statement)?;
    let schema = cassie.catalog.get_schema(&statement.table).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", statement.table))
    })?;
    let qualifier = statement
        .alias
        .clone()
        .unwrap_or_else(|| crate::catalog::local_name(&statement.table));
    // Source rows and expression subqueries retain the statement-start view.
    let statement_controls = super::dml_update::expression_read_controls(
        cassie,
        session,
        controls,
        admitted.and_then(|rows| rows.expression_read.as_deref()),
    )?;
    let children = super::dml_referential_actions::ChildRows::default();
    let scope = ExecutionScope {
        cassie,
        session,
        params,
        user_functions,
        controls: &statement_controls,
        children: &children,
    };
    let captured_source;
    let join = admitted.map(|rows| rows.join.as_ref().expect("MERGE admission"));
    let source = if let Some(join) = join {
        &join.source
    } else {
        captured_source = source_rows(&scope, &statement.source)?;
        &captured_source
    };
    let outer_qualifiers = source
        .fields
        .iter()
        .map(|field| field.qualifier.clone())
        .chain(std::iter::once(qualifier.clone()))
        .map(|qualifier| qualifier.to_ascii_lowercase())
        .chain(std::iter::once(String::new()))
        .collect::<HashSet<_>>();
    let folded_statement =
        prepare_merge_statement(&scope, statement, join, &schema, &outer_qualifiers)?;
    let statement = &folded_statement;
    let target = JoinedTarget::new(
        &statement.table,
        &qualifier,
        &schema,
        Some(&statement.source),
    );
    let targets = if let Some(admitted) = admitted {
        current_target_rows(
            &ExecutionScope { controls, ..scope },
            &statement.table,
            &admitted.ids,
        )?
    } else {
        unadmitted_target_rows(&scope, statement, &target, source)?
    };
    let prepared_row_subqueries = prepare_merge_row_subqueries(&scope, statement, &target, source)?;
    let returning_schema = joined_returning_schema(
        &schema,
        &qualifier,
        &source.fields,
        statement.returning_aliases.as_ref(),
        true,
    );
    let returning = ReturningRows::new(DmlResultContext {
        cassie,
        session,
        table: &statement.table,
        returning: &statement.returning,
        params,
        user_functions,
        command_prefix: "MERGE",
        controls,
        statement_read_controls: &statement_controls,
        returning_schema: Some(&returning_schema),
    })?;
    let on = PairCondition::of(&scope, Some(&statement.on));
    let rows_before = rows_before_merge(&scope, statement, &targets, returning.is_wanted())?;
    let run = MergeRun {
        target,
        scope,
        statement,
        source,
        targets,
        prepared_row_subqueries: &prepared_row_subqueries,
        on,
        subqueries: merge_subqueries(statement, &prepared_row_subqueries),
        modified: HashSet::new(),
        affected: 0,
        keys: super::dml_referential_actions::KeyChanges::default(),
        rows_before,
        returning,
    };
    run.apply(join)
}

/// The target rows before the merge, if one of its clauses deletes rows.
fn rows_before_merge(
    scope: &ExecutionScope<'_>,
    statement: &MergeStatement,
    targets: &[BatchRow],
    returned: bool,
) -> Result<super::dml_rows_before::RowsBefore, QueryError> {
    let deletes = statement
        .clauses
        .iter()
        .any(|clause| matches!(clause.action, MergeAction::Delete));
    super::dml_rows_before::RowsBefore::read(
        &scope.referential(),
        &statement.table,
        if deletes { targets } else { &[] },
        returned,
    )
}

/// The target rows that a clause of `statement` can apply to.
pub(super) fn unadmitted_target_rows(
    scope: &ExecutionScope<'_>,
    statement: &MergeStatement,
    target: &JoinedTarget<'_>,
    source: &SourceRows,
) -> Result<Vec<BatchRow>, QueryError> {
    let reaches_unmatched = statement
        .clauses
        .iter()
        .any(|clause| clause.kind == MergeMatch::NotMatchedBySource);
    if reaches_unmatched {
        target_rows(scope, &statement.table)
    } else {
        super::dml_target_rows::matching_target_rows(scope, target, source, Some(&statement.on))
    }
}

fn prepare_merge_statement(
    scope: &ExecutionScope<'_>,
    statement: &MergeStatement,
    admitted: Option<&AdmittedJoin>,
    schema: &CollectionSchema,
    outer_qualifiers: &HashSet<String>,
) -> Result<MergeStatement, QueryError> {
    let mut folded = statement.clone();
    // Admission already ran the subqueries of its `ON`.
    folded.on = match admitted.and_then(|join| join.condition.as_ref()) {
        Some(on) => on.clone(),
        None => super::dml_subqueries::resolve_statement_subqueries_with_outer(
            scope,
            &statement.on,
            outer_qualifiers,
        )?,
    };
    for clause in &mut folded.clauses {
        if let Some(condition) = &clause.condition {
            clause.condition = Some(
                super::dml_subqueries::resolve_statement_subqueries_with_outer(
                    scope,
                    condition,
                    outer_qualifiers,
                )?,
            );
        }
        match &mut clause.action {
            MergeAction::Update { assignments, .. } => {
                for (_, expression) in assignments.iter_mut() {
                    *expression = super::dml_subqueries::resolve_statement_subqueries_with_outer(
                        scope,
                        expression,
                        outer_qualifiers,
                    )?;
                }
                *assignments = super::dml_update::stored_assignments(schema, assignments);
            }
            MergeAction::Insert {
                values: Some(values),
                ..
            } => {
                for value in values {
                    *value = super::dml_subqueries::resolve_statement_subqueries_with_outer(
                        scope,
                        value,
                        outer_qualifiers,
                    )?;
                }
            }
            MergeAction::Delete
            | MergeAction::DoNothing
            | MergeAction::Insert { values: None, .. } => {}
        }
    }
    Ok(folded)
}

/// The subqueries that the clauses of a prepared `MERGE` run for its rows.
fn merge_subqueries<'a>(
    statement: &'a MergeStatement,
    row_subqueries: &'a [Vec<super::dml_row_subquery::PreparedRowSubquery>],
) -> Subqueries<'a> {
    let mut expressions = Vec::new();
    for clause in &statement.clauses {
        expressions.extend(&clause.condition);
        match &clause.action {
            MergeAction::Update { assignments, .. } => {
                expressions.extend(assignments.iter().map(|(_, value)| value));
            }
            MergeAction::Insert { values, .. } => expressions.extend(values.iter().flatten()),
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    let statements = row_subqueries
        .iter()
        .flat_map(|prepared| super::dml_row_subquery::statements(prepared));
    Subqueries::of_write(expressions).and_statements(statements)
}

fn prepare_merge_row_subqueries(
    scope: &ExecutionScope<'_>,
    statement: &MergeStatement,
    target: &JoinedTarget<'_>,
    source: &SourceRows,
) -> Result<Vec<Vec<super::dml_row_subquery::PreparedRowSubquery>>, QueryError> {
    let written = super::dml_row_subquery::WrittenRow::new(target, source);
    statement
        .clauses
        .iter()
        .map(|clause| match &clause.action {
            MergeAction::Update { row_subqueries, .. } => {
                super::dml_row_subquery::prepare_row_subqueries(scope, row_subqueries, &written)
            }
            _ => Ok(Vec::new()),
        })
        .collect()
}

impl<'a> MergeRun<'a> {
    fn apply(mut self, join: Option<&AdmittedJoin>) -> Result<QueryResult, QueryError> {
        match join {
            Some(join) => self.apply_admitted_pairs(join)?,
            None => self.apply_initial_pairs()?,
        }
        self.finish()
    }

    /// Runs the actions of the keys that the written rows changed.
    fn finish(self) -> Result<QueryResult, QueryError> {
        self.keys
            .run_actions(&self.scope.referential(), self.target.table)?;
        self.returning.finish(self.affected)
    }

    fn apply_initial_pairs(&mut self) -> Result<(), QueryError> {
        let matches = match_rows(
            &self.scope,
            &self.target,
            &self.targets,
            self.source,
            Some(&self.statement.on),
        )?;
        let mut matched_targets = vec![false; self.targets.len()];
        for &target_index in matches.iter().flatten() {
            matched_targets[target_index] = true;
        }
        let unmatched = if self.has_by_source_clause() {
            matched_targets
                .into_iter()
                .enumerate()
                .filter_map(|(index, matched)| (!matched).then_some(index))
                .collect()
        } else {
            Vec::new()
        };
        let by_source = self.delete_by_source_first(unmatched)?;
        for (source_index, target_indexes) in matches.iter().enumerate() {
            if target_indexes.is_empty() {
                self.not_matched_by_target(source_index)?;
            }
            for &target_index in target_indexes {
                self.matched(target_index, Some(source_index), MergeMatch::Matched)?;
            }
        }
        self.apply_by_source(by_source)
    }

    fn apply_admitted_pairs(&mut self, join: &AdmittedJoin) -> Result<(), QueryError> {
        let current = join.current_indexes(&self.targets, self.scope.controls)?;
        let mut initially_matched = vec![false; current.len()];
        for &initial_index in join.matches.iter().flatten() {
            initially_matched[initial_index] = true;
        }
        let by_source = self.has_by_source_clause();
        let unmatched = if by_source {
            current
                .iter()
                .zip(initially_matched)
                .filter_map(|(current_index, matched)| current_index.filter(|_| !matched))
                .collect()
        } else {
            Vec::new()
        };
        let remaining = self.delete_by_source_first(unmatched)?;
        for (source_index, target_indexes) in join.matches.iter().enumerate() {
            if target_indexes.is_empty() {
                self.not_matched_by_target(source_index)?;
            }
            for &initial_index in target_indexes {
                let current = current[initial_index];
                self.recheck_pair(current, source_index, &join.selected, by_source)?;
            }
        }
        self.apply_by_source(remaining)
    }

    /// Where a delete can free a key for an insert, runs the `BY SOURCE`
    /// deletes of the `unmatched` targets now. Returns the targets still to
    /// act on, with the clause already chosen for them, so that no condition
    /// is evaluated twice.
    fn delete_by_source_first(
        &mut self,
        unmatched: Vec<usize>,
    ) -> Result<Vec<(usize, Option<usize>)>, QueryError> {
        if unmatched.is_empty() || !self.deletes_free_keys() {
            return Ok(unmatched.into_iter().map(|index| (index, None)).collect());
        }
        let mut remaining = Vec::new();
        for target_index in unmatched {
            check_timeout(self.scope.controls)?;
            let row = self.pair_row(target_index, None);
            let Some((clause_index, clause)) =
                self.select_clause(MergeMatch::NotMatchedBySource, &row)?
            else {
                continue;
            };
            if matches!(clause.action, MergeAction::Delete) {
                self.apply_clause(target_index, None, clause_index, &row)?;
            } else {
                remaining.push((target_index, Some(clause_index)));
            }
        }
        Ok(remaining)
    }

    fn apply_by_source(&mut self, targets: Vec<(usize, Option<usize>)>) -> Result<(), QueryError> {
        for (target_index, chosen) in targets {
            match chosen {
                Some(clause_index) => {
                    let row = self.pair_row(target_index, None);
                    self.apply_clause(target_index, None, clause_index, &row)?;
                }
                None => self.matched(target_index, None, MergeMatch::NotMatchedBySource)?,
            }
        }
        Ok(())
    }

    /// Whether a row that is deleted `BY SOURCE` can free a key for a row the
    /// statement inserts. Not where the foreign keys of the table lead back to
    /// it: the delete could then reach a row that an inserted one references,
    /// and the statement keeps its order.
    fn deletes_free_keys(&self) -> bool {
        let clauses = &self.statement.clauses;
        clauses
            .iter()
            .any(|clause| matches!(clause.action, MergeAction::Insert { .. }))
            && clauses.iter().any(|clause| {
                clause.kind == MergeMatch::NotMatchedBySource
                    && matches!(clause.action, MergeAction::Delete)
            })
            && !super::dml_rows_before::references_itself(
                &self.scope.cassie.catalog,
                &self.statement.table,
            )
    }

    fn recheck_pair(
        &mut self,
        current: Option<usize>,
        source_index: usize,
        selected: &SelectedRows,
        by_source: bool,
    ) -> Result<(), QueryError> {
        check_timeout(self.scope.controls)?;
        if let Some(index) = current {
            if selected.still_holds(&self.targets[index])
                || pair_matches(
                    &self.scope,
                    &self.target,
                    self.source,
                    (&self.targets[index], &self.source.rows[source_index]),
                    &self.on,
                )?
            {
                return self.matched(index, Some(source_index), MergeMatch::Matched);
            }
            // A surviving target whose original ON pair no longer holds can
            // take BY SOURCE before the original source takes BY TARGET.
            if by_source {
                self.matched(index, None, MergeMatch::NotMatchedBySource)?;
            }
        }
        self.not_matched_by_target(source_index)
    }

    fn has_by_source_clause(&self) -> bool {
        self.statement
            .clauses
            .iter()
            .any(|clause| clause.kind == MergeMatch::NotMatchedBySource)
    }

    fn source_row(&self, index: Option<usize>) -> Option<&[Value]> {
        index.map(|index| self.source.rows[index].as_slice())
    }

    /// The first clause of `kind` whose condition holds for `row`.
    fn select_clause(
        &self,
        kind: MergeMatch,
        row: &BatchRow,
    ) -> Result<Option<(usize, &'a MergeClause)>, QueryError> {
        let statement: &'a MergeStatement = self.statement;
        for (index, clause) in statement
            .clauses
            .iter()
            .enumerate()
            .filter(|(_, clause)| clause.kind == kind)
        {
            let Some(condition) = clause.condition.as_ref() else {
                return Ok(Some((index, clause)));
            };
            match super::dml_subqueries::evaluate_joined(
                &self.scope,
                &self.subqueries,
                row,
                condition,
            )? {
                Value::Bool(true) => return Ok(Some((index, clause))),
                Value::Bool(false) | Value::Null => {}
                _ => {
                    return Err(QueryError::General(
                        "argument of MERGE WHEN must be type boolean".into(),
                    ));
                }
            }
        }
        Ok(None)
    }

    /// The target row beside the source row it matched, if any.
    fn pair_row(&self, target_index: usize, source_index: Option<usize>) -> BatchRow {
        combined_row(
            &self.target,
            Some(&self.targets[target_index]),
            self.source,
            self.source_row(source_index),
            Vec::new(),
        )
    }

    fn matched(
        &mut self,
        target_index: usize,
        source_index: Option<usize>,
        kind: MergeMatch,
    ) -> Result<(), QueryError> {
        check_timeout(self.scope.controls)?;
        let row = self.pair_row(target_index, source_index);
        let Some((clause_index, _)) = self.select_clause(kind, &row)? else {
            return Ok(());
        };
        self.apply_clause(target_index, source_index, clause_index, &row)
    }

    /// Runs the action of the chosen clause on a target row.
    fn apply_clause(
        &mut self,
        target_index: usize,
        source_index: Option<usize>,
        clause_index: usize,
        row: &BatchRow,
    ) -> Result<(), QueryError> {
        let statement: &'a MergeStatement = self.statement;
        let clause = &statement.clauses[clause_index];
        if matches!(clause.action, MergeAction::DoNothing) {
            return Ok(());
        }
        let row_id = row_id_from_batch_row(&self.targets[target_index])?;
        let table = &self.target.schema.collection;
        if !self.modified.insert(target_index)
            || !super::dml_missing_row::claim_row(self.scope.session, table, &row_id)?
        {
            return Err(QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "21000",
                    "MERGE command cannot affect row a second time",
                )
                .with_hint("Ensure that not more than one source row matches any one target row.")
                .into(),
            ));
        }
        match &clause.action {
            MergeAction::Update { assignments, .. } => {
                let Some(change) = update_target_row(
                    &self.scope,
                    &self.target,
                    &row_id,
                    row,
                    &RowChange {
                        assignments,
                        array_targets: &[],
                        row_subqueries: &self.prepared_row_subqueries[clause_index],
                        subqueries: &self.subqueries,
                    },
                    &mut self.keys,
                )?
                else {
                    return Ok(());
                };
                self.affected += 1;
                self.push_returning(
                    "UPDATE",
                    &row_id,
                    source_index,
                    Some(&change.before),
                    Some(&change.after),
                )?;
            }
            MergeAction::Delete => {
                let Some(before) = delete_target_row(
                    &self.scope,
                    &self.target,
                    &mut self.rows_before,
                    (target_index, &row_id),
                )?
                else {
                    return Ok(());
                };
                self.affected += 1;
                self.push_returning("DELETE", &row_id, source_index, Some(&before), None)?;
            }
            MergeAction::DoNothing | MergeAction::Insert { .. } => {}
        }
        Ok(())
    }

    fn not_matched_by_target(&mut self, source_index: usize) -> Result<(), QueryError> {
        check_timeout(self.scope.controls)?;
        let row = combined_row(
            &self.target,
            None,
            self.source,
            self.source_row(Some(source_index)),
            Vec::new(),
        );
        let Some((_, clause)) = self.select_clause(MergeMatch::NotMatchedByTarget, &row)? else {
            return Ok(());
        };
        let MergeAction::Insert {
            columns,
            values,
            overriding,
        } = &clause.action
        else {
            return Ok(());
        };
        let (columns, values) = self.insert_values(columns.as_slice(), values.as_deref(), &row)?;
        let insert = InsertStatement {
            table: self.statement.table.clone(),
            columns,
            array_targets: Vec::new(),
            source: InsertSource::Values(Vec::new()),
            on_conflict: None,
            returning: Vec::new(),
            overriding: *overriding,
            alias: None,
            returning_aliases: None,
            ctes: Vec::new(),
            casts: Vec::new(),
        };
        let row_id = super::dml_insert::insert_evaluated_row(
            self.scope.cassie,
            self.scope.session,
            &insert,
            values,
            self.scope.params,
            self.scope.user_functions,
            self.scope.controls,
        )?;
        // The new row can reference a target that a later source row deletes.
        self.scope.children.forget();
        self.affected += 1;
        if !self.statement.returning.is_empty() {
            let stored = self
                .scope
                .cassie
                .get_document_for_session(self.scope.session, self.target.table, &row_id)
                .map_err(QueryError::from)?
                .ok_or_else(|| {
                    QueryError::General(format!(
                        "inserted row '{row_id}' was not found in '{}'",
                        self.target.table
                    ))
                })?;
            self.push_returning(
                "INSERT",
                &row_id,
                Some(source_index),
                None,
                Some(&stored.payload),
            )?;
        }
        Ok(())
    }

    fn column_type(&self, column: &str) -> Option<&DataType> {
        self.target
            .schema
            .fields
            .iter()
            .find(|field| field.name == column)
            .map(|field| &field.data_type)
    }

    /// Evaluates `INSERT` values; a `DEFAULT` value leaves its column to the
    /// column default.
    fn insert_values(
        &self,
        columns: &[String],
        values: Option<&[Expr]>,
        row: &BatchRow,
    ) -> Result<(Vec<String>, Vec<Value>), QueryError> {
        let Some(values) = values else {
            return Ok((Vec::new(), Vec::new()));
        };
        let columns = if columns.is_empty() {
            self.target
                .schema
                .fields
                .iter()
                .take(values.len())
                .map(|field| field.name.clone())
                .collect()
        } else {
            columns.to_vec()
        };
        let (_read, _overlay) =
            crate::executor::execution::entrypoints::enter_statement_read(self.scope.controls);
        let mut kept_columns = Vec::with_capacity(columns.len());
        let mut kept_values = Vec::with_capacity(values.len());
        for (column, value) in columns.into_iter().zip(values) {
            if value.is_default_assignment() {
                continue;
            }
            let evaluated =
                super::dml_subqueries::evaluate_joined(&self.scope, &self.subqueries, row, value)?;
            // A quoted constant takes the type of its column, as in `INSERT`.
            let evaluated = match self.column_type(&column) {
                Some(data_type) if matches!(value, Expr::StringLiteral(_)) => {
                    super::unknown_literal_value(evaluated, data_type, self.scope.session)?
                }
                _ => evaluated,
            };
            kept_values.push(evaluated);
            kept_columns.push(column);
        }
        Ok((kept_columns, kept_values))
    }

    fn push_returning(
        &mut self,
        action: &str,
        row_id: &str,
        source_index: Option<usize>,
        before: Option<&serde_json::Value>,
        after: Option<&serde_json::Value>,
    ) -> Result<(), QueryError> {
        if !self.returning.is_wanted() {
            return Ok(());
        }
        let schema: &CollectionSchema = self.target.schema;
        let mut extras = vec![(
            MERGE_ACTION_COLUMN.into(),
            Value::String(action.to_string()),
        )];
        extras.extend(row_image_entries(
            schema,
            self.statement.returning_aliases.as_ref(),
            before,
            after,
        ));
        let image = after
            .or(before)
            .map(|payload| payload_row(row_id, schema, payload));
        let row = combined_row(
            &self.target,
            image.as_ref(),
            self.source,
            self.source_row(source_index),
            extras,
        );
        self.returning.push(row)
    }
}
