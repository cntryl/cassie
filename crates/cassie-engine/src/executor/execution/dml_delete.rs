use std::collections::BTreeSet;

use super::dml_row_claims::SelectedRows;
use super::{
    check_timeout, dml_referential_actions, inserted_row_to_batch_row, row_id_from_batch_row,
    BatchRow, Cassie, CassieSession, CollectionSchema, DmlResultContext, FunctionMeta, HashMap,
    QueryError, ReturningRows, Value,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;

pub(in crate::executor::execution) fn execute_delete(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::DeleteStatement,
    params: &[Value],
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
    admitted: Option<&super::dml_row_claims::AdmittedRows>,
) -> Result<QueryResult, QueryError> {
    check_timeout(controls)?;
    super::dml_table_routines::check_delete(&cassie.catalog, user_functions, statement)?;
    if super::dml_table_routines::delete_needs_join(statement, user_functions) {
        return super::dml_joined_update::execute_joined_delete(
            cassie,
            session,
            statement,
            params,
            user_functions,
            controls,
            admitted,
        );
    }
    let returning_read_controls = if super::super::exists_projection::contains_routine_subquery(
        &statement.returning,
        user_functions,
    ) {
        Some(super::dml_update::expression_read_controls(
            cassie,
            session,
            controls,
            admitted.and_then(|rows| rows.expression_read.as_deref()),
        )?)
    } else {
        None
    };
    let statement_read_controls = returning_read_controls.as_ref().unwrap_or(controls);
    let schema = cassie.catalog.get_schema(&statement.table).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", statement.table))
    })?;

    let subqueries = super::dml_subqueries::RowSubqueries {
        cassie,
        session,
        params,
        user_functions,
        controls: statement_read_controls,
        table: &statement.table,
        alias: statement.alias.as_deref(),
    };
    let locked = admitted.map(|rows| (&rows.ids, &rows.selected));
    let matched_rows = if admitted.is_some_and(|rows| rows.expression_read.is_none()) {
        matched_target_only_rows(&subqueries, statement.filter.as_ref(), locked)?
    } else {
        super::dml_update::matched_dml_rows(
            cassie,
            session,
            &statement.table,
            statement.filter.as_ref(),
            &subqueries,
            if admitted.is_some() {
                controls
            } else {
                statement_read_controls
            },
            locked,
        )?
    };
    let matched_rows =
        super::dml_missing_row::claim_rows(session, &schema.collection, matched_rows)?;
    let mut returning = ReturningRows::new(DmlResultContext {
        cassie,
        session,
        table: &statement.table,
        returning: &statement.returning,
        params,
        user_functions,
        command_prefix: "DELETE",
        controls,
        statement_read_controls,
        returning_schema: None,
    })?;
    let deleted_count = apply_delete_rows(statement, &schema, &matched_rows, &mut returning)?;
    returning.finish(deleted_count)
}

pub(super) fn matched_target_only_rows(
    subqueries: &super::dml_subqueries::RowSubqueries<'_>,
    filter: Option<&super::Expr>,
    admitted: Option<(&BTreeSet<String>, &SelectedRows)>,
) -> Result<Vec<BatchRow>, QueryError> {
    let (ids, selected) = admitted.unzip();
    let request = super::dml_keyed_rows::DmlRowRequest {
        cassie: subqueries.cassie,
        session: subqueries.session,
        table: subqueries.table,
        filter,
        params: subqueries.params,
    };
    let rows = super::dml_keyed_rows::target_only_rows(&request, ids, subqueries.controls)?;
    match (filter, selected) {
        (Some(filter), Some(selected)) => subqueries.recheck(rows, filter, selected),
        (Some(filter), None) => subqueries.filter(rows, filter),
        (None, _) => Ok(rows),
    }
}

fn apply_delete_rows(
    statement: &crate::sql::ast::DeleteStatement,
    schema: &CollectionSchema,
    matched_rows: &[BatchRow],
    returning: &mut ReturningRows<'_>,
) -> Result<usize, QueryError> {
    let DmlResultContext {
        cassie,
        session,
        controls,
        ..
    } = *returning.context();
    let mut deleted_count = 0usize;
    let children = dml_referential_actions::ChildRows::default();
    let scope = dml_referential_actions::ReferentialScope {
        cassie,
        session,
        controls,
        children: &children,
    };
    for row in matched_rows {
        check_timeout(controls)?;
        let row_id = row_id_from_batch_row(row)?;
        let current = cassie
            .get_document_for_session(session, &statement.table, &row_id)
            .map_err(QueryError::from)?;
        let Some(current) = current else {
            if super::dml_missing_row::is_own_delete(session, &row_id, &statement.table) {
                continue;
            }
            return Err(super::dml_missing_row::missing_row_error(
                session,
                &row_id,
                &statement.table,
            ));
        };
        let deleted = match dml_referential_actions::delete_existing_row(
            &scope,
            &statement.table,
            &row_id,
            &current.payload,
        )? {
            dml_referential_actions::DeleteOutcome::Deleted(deleted) => deleted,
            dml_referential_actions::DeleteOutcome::Restricted(error) => return Err(error),
        };
        if !deleted {
            continue;
        }
        if returning.is_wanted() {
            let row = inserted_row_to_batch_row(&row_id, schema, &current.payload);
            returning.push(row)?;
        }
        deleted_count += 1;
    }

    Ok(deleted_count)
}
