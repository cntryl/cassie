//! `UPDATE ... FROM` and `DELETE ... USING`, plus the row update every joined
//! mutation (including `MERGE ... THEN UPDATE`) applies.

use super::dml_joined::{
    combined_row, current_target_rows, joined_returning_schema, match_rows, pair_matches,
    payload_row, row_image_entries, source_rows, ExecutionScope, JoinedTarget, PairCondition,
    SourceRows,
};
use super::dml_missing_row::{check_skipped_row, claim_row};
use super::dml_row_claims::{AdmittedJoin, AdmittedRows};
use super::dml_target_rows::matching_target_rows;
use super::dml_update::{
    stored_assignments, updated_payload_from_row, AdmittedUpdateRows, AssignmentTarget,
};
use super::{
    check_timeout, dml_referential_actions, row_id_from_batch_row, update_assignment_to_json,
    BatchRow, Cassie, CassieSession, CollectionSchema, DmlResultContext, Expr, FunctionMeta,
    HashMap, QueryError, ReturningRows, Value,
};
use crate::executor::execution::subquery_runs::Subqueries;
use crate::sql::ast::{
    BinaryOp, DeleteStatement, MutationSourceField, SelectItem, UpdateStatement,
};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

type PreparedJoinedAssignments = (
    Vec<(String, Expr)>,
    Vec<super::dml_row_subquery::PreparedRowSubquery>,
);
use std::collections::HashSet;

/// Whether a subquery of `RETURNING` could read the target by its alias. Only
/// the joined path keeps the alias; without it a relation of the target's name
/// in the subquery takes its references.
fn aliased_returning_sublink(alias: Option<&str>, returning: &[SelectItem]) -> bool {
    alias.is_some()
        && returning.iter().any(|item| match item {
            SelectItem::Expr { expr, .. } => expr.contains_subquery(),
            SelectItem::Function { function, .. } => {
                function.expressions().any(Expr::contains_subquery)
            }
            _ => false,
        })
}

/// Whether an `UPDATE` binds and executes through the joined path.
#[must_use]
pub(crate) fn update_is_joined(statement: &UpdateStatement) -> bool {
    statement.from.is_some()
        || !statement.row_subqueries.is_empty()
        || statement.returning_aliases.is_some()
        || aliased_returning_sublink(statement.alias.as_deref(), &statement.returning)
        || statement
            .assignments
            .iter()
            .any(|(_, expression)| expression.contains_subquery())
        || statement
            .filter
            .as_ref()
            .is_some_and(Expr::contains_subquery)
}

/// Whether a `DELETE` binds and executes through the joined path.
#[must_use]
pub(crate) fn delete_is_joined(statement: &DeleteStatement) -> bool {
    statement.using.is_some()
        || statement.returning_aliases.is_some()
        || aliased_returning_sublink(statement.alias.as_deref(), &statement.returning)
        || statement
            .filter
            .as_ref()
            .is_some_and(Expr::contains_subquery)
}

/// One target row's stored state before and after an update.
pub(super) struct UpdatedRow {
    pub(super) before: serde_json::Value,
    pub(super) after: serde_json::Value,
}

/// What an update stores in each target row.
pub(super) struct RowChange<'a> {
    /// The assignments with stored column names.
    pub(super) assignments: &'a [(String, Expr)],
    pub(super) array_targets: &'a [crate::sql::ast::UpdateTarget],
    pub(super) row_subqueries: &'a [super::dml_row_subquery::PreparedRowSubquery],
    /// The subqueries of both.
    pub(super) subqueries: &'a Subqueries<'a>,
}

/// Applies the values of `change`, evaluated against `row`, to the
/// stored target row `row_id`; `None` when the row is no longer visible.
/// The caller runs the referential actions of `keys` when it has written all rows.
pub(super) fn update_target_row(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    row_id: &str,
    row: &BatchRow,
    change: &RowChange<'_>,
    keys: &mut dml_referential_actions::KeyChanges,
) -> Result<Option<UpdatedRow>, QueryError> {
    check_timeout(scope.controls)?;
    let RowChange {
        assignments,
        array_targets,
        row_subqueries,
        subqueries,
    } = *change;
    let Some(current) = scope
        .cassie
        .get_document_for_session(scope.session, target.table, row_id)
        .map_err(QueryError::from)?
    else {
        check_skipped_row(scope.session, row_id, target.table)?;
        return Ok(None);
    };
    let mut payload = {
        // Assignment subqueries read the data as it was when the statement began.
        let (_read, _overlay) =
            crate::executor::execution::entrypoints::enter_statement_read(scope.controls);
        updated_payload_from_row(
            &AssignmentTarget {
                cassie: scope.cassie,
                table: target.table,
                schema: target.schema,
                joined: Some((scope, subqueries)),
                array_targets,
            },
            row,
            assignments,
            scope.params,
            scope.user_functions,
            scope.session,
            &current.payload,
        )?
    };
    for assignment in row_subqueries {
        let values = super::dml_row_subquery::evaluate_prepared_row_subquery(
            scope, subqueries, assignment, row,
        )?;
        let columns = match assignment {
            super::dml_row_subquery::PreparedRowSubquery::Correlated(assignment) => {
                assignment.columns.as_slice()
            }
            super::dml_row_subquery::PreparedRowSubquery::Uncorrelated { columns, .. } => {
                columns.as_slice()
            }
        };
        let object = payload
            .as_object_mut()
            .ok_or_else(|| QueryError::General("stored row payload must be object".to_string()))?;
        for (column, value) in columns.iter().zip(values) {
            object.insert(
                column.clone(),
                update_assignment_to_json(column, &value, target.schema, scope.session)?,
            );
        }
    }
    let assigned = assignments
        .iter()
        .map(|(column, _)| column.as_str())
        .chain(row_subqueries.iter().flat_map(|assignment| {
            match assignment {
                super::dml_row_subquery::PreparedRowSubquery::Correlated(assignment) => assignment
                    .columns
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                super::dml_row_subquery::PreparedRowSubquery::Uncorrelated { columns, .. } => {
                    columns.iter().map(String::as_str).collect::<Vec<_>>()
                }
            }
        }))
        .collect::<Vec<_>>();
    scope.cassie.discard_stale_vector_embeddings(
        scope.session,
        target.table,
        &mut payload,
        assigned,
    )?;
    let prepared = scope
        .cassie
        .prepare_document_write_for_session(
            scope.session,
            target.table,
            payload,
            false,
            Some(row_id),
        )
        .map_err(QueryError::from)?;
    let document = keys.update_row(
        &scope.referential(),
        target.table,
        row_id,
        &current.payload,
        prepared,
    )?;
    Ok(Some(UpdatedRow {
        before: current.payload,
        after: document.payload,
    }))
}

/// The first source row that matched each target row, in target order.
fn first_matches(matches: &[Vec<usize>], target_count: usize) -> Vec<Option<usize>> {
    let mut chosen = vec![None; target_count];
    for (source_index, targets) in matches.iter().enumerate() {
        for target_index in targets {
            chosen[*target_index].get_or_insert(source_index);
        }
    }
    chosen
}

/// Runs a mutation source after applying source-only equality conjuncts from
/// its WHERE clause, so comma-separated sources can connect before expansion.
pub(super) fn joined_source_with_equalities(
    scope: &ExecutionScope<'_>,
    source: Option<&crate::sql::ast::MutationSource>,
    condition: Option<&Expr>,
) -> Result<SourceRows, QueryError> {
    let Some(source) = source else {
        return Ok(SourceRows::single_empty_row());
    };
    let mut source = source.clone();
    let filter = source_join_equalities(condition, &source.fields);
    if let (Some(query), Some(filter)) = (source.query.as_deref_mut(), filter) {
        query.filter = Some(match query.filter.take() {
            Some(existing) => Expr::Binary {
                left: Box::new(existing),
                op: BinaryOp::And,
                right: Box::new(filter),
            },
            None => filter,
        });
    }
    source_rows(scope, &source)
}

/// Keeps only top-level equality conditions whose two columns belong to the
/// mutation source. The original mutation filter still checks every candidate.
fn source_join_equalities(
    condition: Option<&Expr>,
    fields: &[MutationSourceField],
) -> Option<Expr> {
    let condition = condition?;
    let mut terms = Vec::new();
    crate::planner::lateral_filter::conjuncts(condition, &mut terms);
    terms
        .into_iter()
        .filter_map(|term| {
            let Expr::Binary {
                left,
                op: BinaryOp::Eq,
                right,
            } = term
            else {
                return None;
            };
            let (Expr::Column(left), Expr::Column(right)) = (&**left, &**right) else {
                return None;
            };
            Some(Expr::Binary {
                left: Box::new(Expr::Column(source_column(left, fields)?)),
                op: BinaryOp::Eq,
                right: Box::new(Expr::Column(source_column(right, fields)?)),
            })
        })
        .reduce(|left, right| Expr::Binary {
            left: Box::new(left),
            op: BinaryOp::And,
            right: Box::new(right),
        })
}

/// Resolves a mutation filter column to one source field, when unambiguous.
fn source_column(name: &str, fields: &[MutationSourceField]) -> Option<String> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    let key = path.namespace_key();
    let field = path.field_lookup_key();
    let mut matches = fields.iter().filter(|candidate| {
        let candidate_name = candidate.qualified_name();
        ColumnIdentifierPath::parse(&candidate_name).is_ok_and(|candidate_path| {
            if path.is_qualified() {
                candidate_path.namespace_key() == key
            } else {
                candidate_path.field_lookup_key() == field
            }
        })
    });
    let candidate = matches.next()?;
    matches.next().is_none().then(|| candidate.qualified_name())
}

/// Find the originating source and target pairs for UPDATE.
pub(super) fn initial_update_join(
    cassie: &Cassie,
    session: &CassieSession,
    statement: &UpdateStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<AdmittedJoin, QueryError> {
    let controls = crate::executor::execution::entrypoints::statement_read_controls(
        cassie,
        Some(session),
        controls,
    )?;
    let children = super::dml_referential_actions::ChildRows::default();
    let scope = ExecutionScope {
        cassie,
        session: Some(session),
        params,
        user_functions,
        controls: &controls,
        children: &children,
    };
    let (schema, qualifier) =
        joined_schema_and_qualifier(cassie, &statement.table, statement.alias.as_deref())?;
    let target = JoinedTarget::new(
        &statement.table,
        &qualifier,
        &schema,
        statement.from.as_ref(),
    );
    let source =
        joined_source_with_equalities(&scope, statement.from.as_ref(), statement.filter.as_ref())?;
    let targets = matching_target_rows(&scope, &target, &source, statement.filter.as_ref())?;
    AdmittedJoin::select(&scope, &target, &targets, source, statement.filter.as_ref())
}

pub(super) fn execute_joined_update(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &UpdateStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    admitted: Option<&AdmittedUpdateRows>,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    let statement_controls = crate::executor::execution::entrypoints::statement_read_controls(
        cassie, session, controls,
    )?;
    let (schema, qualifier) =
        joined_schema_and_qualifier(cassie, &statement.table, statement.alias.as_deref())?;
    let target = JoinedTarget::new(
        &statement.table,
        &qualifier,
        &schema,
        statement.from.as_ref(),
    );
    let children = super::dml_referential_actions::ChildRows::default();
    let target_scope = ExecutionScope {
        cassie,
        session,
        params,
        user_functions,
        controls: &statement_controls,
        children: &children,
    };
    let admitted_targets = admitted
        .map(|admitted| current_target_rows(&target_scope, &statement.table, &admitted.ids))
        .transpose()?;
    let expression_controls = super::dml_update::expression_read_controls(
        cassie,
        session,
        &statement_controls,
        admitted.and_then(|rows| rows.expression_read.as_deref()),
    )?;
    let scope = ExecutionScope {
        controls: &expression_controls,
        ..target_scope
    };
    let fresh_source;
    let targets;
    let (source, matches) = if let Some(join) = admitted.and_then(|initial| initial.join.as_ref()) {
        if let Some(source) = &statement.from {
            join.source.use_derived_statistics(source, scope.controls)?;
        }
        targets = admitted_targets.expect("an admitted join has admitted rows");
        let matches = recheck_join_pairs(&scope, &target, &targets, join)?;
        (&join.source, matches)
    } else {
        fresh_source = joined_source_with_equalities(
            &scope,
            statement.from.as_ref(),
            statement.filter.as_ref(),
        )?;
        targets = if let Some(targets) = admitted_targets {
            targets
        } else {
            let filter = statement.filter.as_ref();
            matching_target_rows(&target_scope, &target, &fresh_source, filter)?
        };
        let matches = match_rows(
            &scope,
            &target,
            &targets,
            &fresh_source,
            statement.filter.as_ref(),
        )?;
        (&fresh_source, matches)
    };
    let returning_schema = joined_returning_schema(
        &schema,
        &qualifier,
        &source.fields,
        statement.returning_aliases.as_ref(),
        false,
    );
    let mut returning = ReturningRows::new(DmlResultContext {
        cassie,
        session,
        table: &statement.table,
        returning: &statement.returning,
        params,
        user_functions,
        command_prefix: "UPDATE",
        controls: &statement_controls,
        statement_read_controls: &expression_controls,
        returning_schema: Some(&returning_schema),
    })?;
    let pairs = MatchedRows {
        targets: &targets,
        source,
        matches: &matches,
    };
    let updated = apply_joined_update(&scope, &target, statement, &pairs, &mut returning)?;
    returning.finish(updated)
}

/// The target rows of a joined mutation and the source rows each one matched.
#[derive(Clone, Copy)]
struct MatchedRows<'a> {
    targets: &'a [BatchRow],
    source: &'a SourceRows,
    matches: &'a [Vec<usize>],
}

fn apply_joined_update(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    statement: &UpdateStatement,
    pairs: &MatchedRows<'_>,
    returning: &mut ReturningRows<'_>,
) -> Result<usize, QueryError> {
    let MatchedRows {
        targets,
        source,
        matches,
    } = *pairs;
    let (assignments, row_subqueries) =
        prepare_joined_assignments(scope, statement, source, target)?;
    let assignments = stored_assignments(target.schema, &assignments);
    let subqueries = Subqueries::of_write(assignments.iter().map(|(_, value)| value))
        .and_statements(super::dml_row_subquery::statements(&row_subqueries));
    let change = RowChange {
        assignments: &assignments,
        array_targets: &statement.array_targets,
        row_subqueries: &row_subqueries,
        subqueries: &subqueries,
    };
    let mut updated = 0usize;
    let mut keys = dml_referential_actions::KeyChanges::default();
    for (target_index, source_index) in first_matches(matches, targets.len())
        .into_iter()
        .enumerate()
    {
        let Some(source_index) = source_index else {
            continue;
        };
        let row_id = row_id_from_batch_row(&targets[target_index])?;
        if !claim_row(scope.session, &target.schema.collection, &row_id)? {
            continue;
        }
        let source_row = source.rows[source_index].as_slice();
        let row = combined_row(
            target,
            Some(&targets[target_index]),
            source,
            Some(source_row),
            Vec::new(),
        );
        let Some(updated_row) =
            update_target_row(scope, target, &row_id, &row, &change, &mut keys)?
        else {
            continue;
        };
        updated += 1;
        if returning.is_wanted() {
            let images = row_image_entries(
                target.schema,
                statement.returning_aliases.as_ref(),
                Some(&updated_row.before),
                Some(&updated_row.after),
            );
            returning.push(combined_row(
                target,
                Some(&payload_row(&row_id, target.schema, &updated_row.after)),
                source,
                Some(source_row),
                images,
            ))?;
        }
    }
    keys.run_actions(&scope.referential(), target.table)?;
    Ok(updated)
}

fn joined_schema(cassie: &Cassie, table: &str) -> Result<CollectionSchema, QueryError> {
    cassie
        .catalog
        .get_schema(table)
        .ok_or_else(|| QueryError::General(format!("collection '{table}' not found")))
}

pub(super) fn joined_schema_and_qualifier(
    cassie: &Cassie,
    table: &str,
    alias: Option<&str>,
) -> Result<(CollectionSchema, String), QueryError> {
    Ok((
        joined_schema(cassie, table)?,
        alias.map_or_else(|| crate::catalog::local_name(table), str::to_owned),
    ))
}

fn prepare_joined_assignments(
    scope: &ExecutionScope<'_>,
    statement: &UpdateStatement,
    source: &SourceRows,
    target: &JoinedTarget<'_>,
) -> Result<PreparedJoinedAssignments, QueryError> {
    let outer_qualifiers = source
        .fields
        .iter()
        .map(|field| field.qualifier.to_ascii_lowercase())
        .chain(std::iter::once(target.qualifier.to_ascii_lowercase()))
        .chain(std::iter::once(String::new()))
        .collect::<HashSet<_>>();
    let assignments = statement
        .assignments
        .iter()
        .map(|(column, expression)| {
            super::dml_subqueries::resolve_statement_subqueries_with_outer(
                scope,
                expression,
                &outer_qualifiers,
            )
            .map(|expression| (column.clone(), expression))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let row_subqueries = super::dml_row_subquery::prepare_row_subqueries(
        scope,
        &statement.row_subqueries,
        &super::dml_row_subquery::WrittenRow::new(target, source),
    )?;
    Ok((assignments, row_subqueries))
}

pub(super) fn execute_joined_delete(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &DeleteStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    admitted: Option<&AdmittedRows>,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    let statement_controls = super::dml_update::expression_read_controls(
        cassie,
        session,
        controls,
        admitted.and_then(|rows| rows.expression_read.as_deref()),
    )?;
    let schema = cassie.catalog.get_schema(&statement.table).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", statement.table))
    })?;
    let qualifier = statement
        .alias
        .clone()
        .unwrap_or_else(|| crate::catalog::local_name(&statement.table));
    let target = JoinedTarget::new(
        &statement.table,
        &qualifier,
        &schema,
        statement.using.as_ref(),
    );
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
    let (targets, source, matches) = if let Some(admitted) = admitted {
        let join = admitted.join.as_ref().expect("joined DELETE admission");
        if let Some(source) = &statement.using {
            join.source.use_derived_statistics(source, scope.controls)?;
        }
        let targets = current_target_rows(
            &ExecutionScope { controls, ..scope },
            &statement.table,
            &admitted.ids,
        )?;
        let matches = recheck_join_pairs(&scope, &target, &targets, join)?;
        (targets, &join.source, matches)
    } else {
        captured_source = joined_source_with_equalities(
            &scope,
            statement.using.as_ref(),
            statement.filter.as_ref(),
        )?;
        let filter = statement.filter.as_ref();
        let targets = matching_target_rows(&scope, &target, &captured_source, filter)?;
        let matches = match_rows(
            &scope,
            &target,
            &targets,
            &captured_source,
            statement.filter.as_ref(),
        )?;
        (targets, &captured_source, matches)
    };
    let returning_schema = joined_returning_schema(
        &schema,
        &qualifier,
        &source.fields,
        statement.returning_aliases.as_ref(),
        false,
    );
    let mut returning = ReturningRows::new(DmlResultContext {
        cassie,
        session,
        table: &statement.table,
        returning: &statement.returning,
        params,
        user_functions,
        command_prefix: "DELETE",
        controls: &statement_controls,
        statement_read_controls: &statement_controls,
        returning_schema: Some(&returning_schema),
    })?;
    let pairs = MatchedRows {
        targets: &targets,
        source,
        matches: &matches,
    };
    let deleted = apply_joined_delete(&scope, &target, statement, &pairs, &mut returning)?;
    returning.finish(deleted)
}

fn apply_joined_delete(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    statement: &DeleteStatement,
    pairs: &MatchedRows<'_>,
    returning: &mut ReturningRows<'_>,
) -> Result<usize, QueryError> {
    let MatchedRows {
        targets,
        source,
        matches,
    } = *pairs;
    let mut deleted = 0usize;
    for (target_index, source_index) in first_matches(matches, targets.len())
        .into_iter()
        .enumerate()
    {
        let Some(source_index) = source_index else {
            continue;
        };
        let row_id = row_id_from_batch_row(&targets[target_index])?;
        if !claim_row(scope.session, &target.schema.collection, &row_id)? {
            continue;
        }
        let Some(before) = delete_target_row(scope, target, &row_id)? else {
            continue;
        };
        deleted += 1;
        if returning.is_wanted() {
            let images = row_image_entries(
                target.schema,
                statement.returning_aliases.as_ref(),
                Some(&before),
                None,
            );
            returning.push(combined_row(
                target,
                Some(&payload_row(&row_id, target.schema, &before)),
                source,
                Some(source.rows[source_index].as_slice()),
                images,
            ))?;
        }
    }
    Ok(deleted)
}

fn recheck_join_pairs(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    targets: &[BatchRow],
    join: &AdmittedJoin,
) -> Result<Vec<Vec<usize>>, QueryError> {
    let indexes = join.current_indexes(targets, scope.controls)?;
    let shared = PairCondition::of(scope, join.condition.as_ref());
    join.matches
        .iter()
        .zip(&join.source.rows)
        .map(|(matches, source_row)| {
            let mut retained = Vec::new();
            for &initial in matches {
                check_timeout(scope.controls)?;
                let Some(current) = indexes[initial] else {
                    continue;
                };
                if join.selected.still_holds(&targets[current])
                    || pair_matches(
                        scope,
                        target,
                        &join.source,
                        (&targets[current], source_row),
                        &shared,
                    )?
                {
                    retained.push(current);
                }
            }
            Ok(retained)
        })
        .collect()
}

/// Deletes the stored target row `row_id` with its referential actions and
/// returns its prior payload; `None` when the row is no longer visible.
pub(super) fn delete_target_row(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    row_id: &str,
) -> Result<Option<serde_json::Value>, QueryError> {
    check_timeout(scope.controls)?;
    let Some(current) = scope
        .cassie
        .get_document_for_session(scope.session, target.table, row_id)
        .map_err(QueryError::from)?
    else {
        check_skipped_row(scope.session, row_id, target.table)?;
        return Ok(None);
    };
    match dml_referential_actions::delete_existing_row(
        &scope.referential(),
        target.table,
        row_id,
        &current.payload,
    )? {
        dml_referential_actions::DeleteOutcome::Deleted(true) => Ok(Some(current.payload)),
        dml_referential_actions::DeleteOutcome::Deleted(false) => Ok(None),
        dml_referential_actions::DeleteOutcome::Restricted(error) => Err(error),
    }
}
