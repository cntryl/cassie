use std::mem::{size_of, size_of_val};

use super::{ConflictSource, Functions, OwnedConflictIntent, SharedConflictSource};
use crate::catalog::FunctionMeta;
use crate::sql::ast::{
    Expr, IdentifierComponent, InsertConflictAction, InsertConflictClause, InsertStatement,
    ParsedStatement, QueryStatement, RowSubqueryAssignment,
};
use crate::sql::parse_analysis::{expression_clone_bytes, select_clone_bytes};
use crate::types::Value;
use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{
    add, data_type_clone_bytes, hash_table_bytes, mul, serialized_json_bytes, value_clone_bytes,
};
use cassie_runtime::CassieError;

/// Bytes that one row's intent holds beside its shared source.
pub(super) fn intent_bytes(
    provisional_id: &str,
    payload: &serde_json::Value,
) -> Result<usize, CassieError> {
    // The text grows by doubling while it is written.
    let payload = mul(serialized_json_bytes(payload)?, 2)?;
    add(
        size_of::<OwnedConflictIntent>() + 2 * size_of::<usize>(),
        add(provisional_id.len(), payload)?,
    )
}

pub(super) fn source_bytes(
    statement: &InsertStatement,
    params: &[Value],
    user_functions: &Functions,
    schema: &CollectionSchema,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    let table = &statement.table;
    let components = table.components();
    let name_bytes = components.iter().try_fold(
        add(
            table.len(),
            mul(components.len(), size_of::<IdentifierComponent>())?,
        )?,
        |bytes, name| add(bytes, name.value().len()),
    )?;
    let clause_bytes = statement
        .on_conflict
        .as_ref()
        .map_or(Ok(0), |clause| conflict_bytes(clause, controls))?;
    let param_bytes =
        params
            .iter()
            .try_fold(mul(params.len(), size_of::<Value>())?, |bytes, param| {
                controls.check_interruption()?;
                add(bytes, value_clone_bytes(param)?)
            })?;
    let schema_bytes = schema.fields.iter().try_fold(
        add(
            schema.collection.len(),
            mul(schema.fields.len(), size_of::<FieldMeta>())?,
        )?,
        |bytes, field| {
            controls.check_interruption()?;
            add(
                add(bytes, field.name.len())?,
                data_type_clone_bytes(&field.data_type)?,
            )
        },
    )?;
    [
        name_bytes,
        clause_bytes,
        statement.alias.as_ref().map_or(0, String::len),
        param_bytes,
        functions_bytes(user_functions, controls)?,
        schema_bytes,
    ]
    .into_iter()
    .try_fold(
        size_of::<SharedConflictSource>() + 2 * size_of::<usize>(),
        add,
    )
}

fn strings_bytes(strings: &[String]) -> Result<usize, CassieError> {
    strings
        .iter()
        .try_fold(mul(strings.len(), size_of::<String>())?, |bytes, string| {
            add(bytes, string.len())
        })
}

fn functions_bytes(
    functions: &Functions,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    functions.iter().try_fold(
        hash_table_bytes::<(String, FunctionMeta)>(functions.capacity())?,
        |bytes, (key, function)| {
            controls.check_interruption()?;
            let bytes = add(add(bytes, key.len())?, function.name.len())?;
            let bytes = add(
                add(bytes, function.body.len())?,
                data_type_clone_bytes(&function.return_type)?,
            )?;
            function.args.iter().try_fold(bytes, |bytes, arg| {
                add(
                    add(add(bytes, size_of_val(arg))?, arg.name.len())?,
                    data_type_clone_bytes(&arg.data_type)?,
                )
            })
        },
    )
}

fn conflict_bytes(
    conflict: &InsertConflictClause,
    controls: &QueryExecutionControls,
) -> Result<usize, CassieError> {
    let bytes = add(
        strings_bytes(&conflict.target_fields)?,
        conflict.constraint.as_ref().map_or(0, String::len),
    )?;
    let bytes = conflict
        .target_expressions
        .iter()
        .chain(conflict.target_predicate.iter())
        .try_fold(bytes, |bytes, expr| {
            add(bytes, expression_clone_bytes(expr, 0, controls)?)
        })?;
    let bytes = if let InsertConflictAction::DoUpdate {
        assignments,
        filter,
    } = &conflict.action
    {
        let bytes = assignments
            .iter()
            .try_fold(bytes, |bytes, (column, expr)| {
                add(
                    add(add(bytes, size_of::<String>())?, column.len())?,
                    expression_clone_bytes(expr, 0, controls)?,
                )
            })?;
        filter.as_ref().map_or(Ok(bytes), |expr| {
            add(bytes, expression_clone_bytes(expr, 0, controls)?)
        })?
    } else {
        bytes
    };
    conflict
        .update_row_subqueries
        .iter()
        .try_fold(bytes, |bytes, subquery| {
            let query = subquery.query.as_ref();
            let QueryStatement::Select(select) = &query.statement else {
                return Err(CassieError::Execution(
                    "multiple-column assignment requires a SELECT".to_owned(),
                ));
            };
            [
                size_of::<RowSubqueryAssignment>(),
                strings_bytes(&subquery.columns)?,
                size_of::<ParsedStatement>(),
                query.raw_sql.len(),
                select_clone_bytes(select, controls)?,
            ]
            .into_iter()
            .try_fold(bytes, add)
        })
}

/// Bytes for reading `payload` back, and for changing one of its names.
pub(super) fn payload_decode_bytes(payload: &str) -> Result<usize, CassieError> {
    add(
        cassie_runtime::accounted::json::decoded_text_bytes(payload.as_bytes())?,
        mul(payload.len(), 2)?,
    )
}

pub(super) fn column_rename_bytes(
    source: &ConflictSource,
    current: &str,
    next: &str,
) -> Result<usize, CassieError> {
    use crate::sql::ColumnIdentifierPath;
    let mut bytes = 0;
    for field in &source.schema.fields {
        if ColumnIdentifierPath::stored_field_key(&field.name) == current {
            bytes = add(bytes, next.len())?;
        }
    }
    if let Some(clause) = &source.statement.on_conflict {
        let key_len = ColumnIdentifierPath::stored_field_key(next).len();
        let mut count = 0;
        let mut references = 0;
        for field in &clause.target_fields {
            count = add(
                count,
                usize::from(ColumnIdentifierPath::stored_field_key(field) == current),
            )?;
        }
        for column in clause
            .update_row_subqueries
            .iter()
            .flat_map(|assignment| &assignment.columns)
        {
            count = add(
                count,
                usize::from(ColumnIdentifierPath::stored_field_key(column) == current),
            )?;
        }
        for expr in clause
            .target_expressions
            .iter()
            .chain(clause.target_predicate.iter())
        {
            references = add(references, renamed_reference_bytes(expr, current, key_len)?)?;
        }
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &clause.action
        {
            for (field, expr) in assignments {
                count = add(
                    count,
                    usize::from(ColumnIdentifierPath::stored_field_key(field) == current),
                )?;
                references = add(references, renamed_reference_bytes(expr, current, key_len)?)?;
            }
            if let Some(filter) = filter {
                references = add(
                    references,
                    renamed_reference_bytes(filter, current, key_len)?,
                )?;
            }
        }
        bytes = add(bytes, add(mul(count, next.len())?, references)?)?;
    }
    Ok(bytes)
}

/// The bytes of every reference in `expr` that the rename rewrites: its kept
/// qualifier and the new name's key.
fn renamed_reference_bytes(
    expr: &Expr,
    current: &str,
    key_len: usize,
) -> Result<usize, CassieError> {
    if let Expr::Column(column) = expr {
        let key = crate::sql::ColumnIdentifierPath::reference_field_key(column);
        if key != current {
            return Ok(0);
        }
        return add(column.len().saturating_sub(key.len()), key_len);
    }
    let mut bytes = 0;
    expr.try_visit_children(|child| {
        bytes = add(bytes, renamed_reference_bytes(child, current, key_len)?)?;
        Ok::<_, CassieError>(())
    })?;
    Ok(bytes)
}
