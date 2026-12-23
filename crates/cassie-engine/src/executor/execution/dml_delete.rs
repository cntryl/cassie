use std::collections::BTreeSet;

use super::{
    build_dml_result, check_timeout, dml_referential_actions, inserted_row_to_batch_row,
    row_id_from_batch_row, BatchRow, Cassie, CassieSession, CollectionSchema, DmlResultContext,
    FunctionMeta, HashMap, QueryError, Value,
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
    if super::dml_joined_update::delete_is_joined(statement) {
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
    let returning_read_controls = if super::super::exists_projection::contains(&statement.returning)
    {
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
        ctes: super::CteContext::new(),
    };
    let matched_rows =
        if let Some(admitted) = admitted.filter(|rows| rows.expression_read.is_none()) {
            matched_target_only_rows(&subqueries, statement.filter.as_ref(), Some(&admitted.ids))?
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
                admitted.map(|rows| &rows.ids),
            )?
        };
    let (deleted_count, returning_rows) =
        apply_delete_rows(cassie, session, statement, &schema, &matched_rows, controls)?;
    build_dml_result(
        &DmlResultContext {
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
        },
        deleted_count,
        returning_rows,
    )
}

pub(super) fn matched_target_only_rows(
    subqueries: &super::dml_subqueries::RowSubqueries<'_>,
    filter: Option<&super::Expr>,
    ids: Option<&BTreeSet<String>>,
) -> Result<Vec<BatchRow>, QueryError> {
    let request = super::dml_keyed_rows::DmlRowRequest {
        cassie: subqueries.cassie,
        session: subqueries.session,
        table: subqueries.table,
        filter,
        params: subqueries.params,
    };
    let rows = super::dml_keyed_rows::target_only_rows(&request, ids, subqueries.controls)?;
    if let Some(filter) = filter {
        subqueries.filter(rows, filter)
    } else {
        Ok(rows)
    }
}

fn apply_delete_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::DeleteStatement,
    schema: &CollectionSchema,
    matched_rows: &[BatchRow],
    controls: &QueryExecutionControls,
) -> Result<(usize, Vec<BatchRow>), QueryError> {
    let mut deleted_count = 0usize;
    let mut returning_rows = Vec::new();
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
            if session.is_some_and(|session| {
                matches!(
                    session.document_change(&statement.table, &row_id),
                    Some(crate::app::TransactionRowChange::Delete)
                )
            }) {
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
        if !statement.returning.is_empty() {
            returning_rows.push(inserted_row_to_batch_row(&row_id, schema, &current.payload));
        }
        deleted_count += 1;
    }

    Ok((deleted_count, returning_rows))
}
