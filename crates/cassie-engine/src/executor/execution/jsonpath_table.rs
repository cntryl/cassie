//! Bounded JSONB rows for the selected `jsonb_path_query` table function.
use super::{BatchRow, Expr, QueryError, SourceExecutionEnv, Value};
use crate::sql::ast::FunctionCall;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryMemoryReservation;

pub(super) fn execute(
    env: &SourceExecutionEnv<'_>,
    function: &FunctionCall,
    outer_row: Option<&BatchRow>,
    with_ordinality: bool,
) -> Result<(Vec<BatchRow>, QueryMemoryReservation), QueryError> {
    env.controls.check_interruption()?;
    let query_name = if function
        .name
        .rsplit('.')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("jsonb_path_query_tz"))
    {
        "jsonb_path_query_array_tz"
    } else {
        "jsonb_path_query_array"
    };
    let call = FunctionCall {
        name: query_name.into(),
        args: function.args.clone(),
        ..FunctionCall::default()
    };
    let empty = BatchRow::new(Vec::new());
    let row = outer_row.unwrap_or(&empty);
    let value = crate::executor::filter::evaluate_expr_value(
        row,
        &Expr::Function(Box::new(call)),
        env.params,
        None,
        env.user_functions,
        env.session,
        None,
    )?;
    let mut rows = AccountedVec::try_new(env.controls)?;
    if value.is_null() {
        return Ok(rows.into_parts());
    }
    let Value::Json(serde_json::Value::Array(values)) = value else {
        return Err(QueryError::General(
            "jsonb_path_query must produce a JSONB array".into(),
        ));
    };
    for (index, value) in values.into_iter().enumerate() {
        env.controls.check_interruption()?;
        let mut bytes = cassie_runtime::memory::retained::serialized_json_bytes(&value)?
            .saturating_add("value".len())
            .saturating_add(std::mem::size_of::<BatchRow>());
        if with_ordinality {
            bytes = bytes
                .saturating_add("ordinality".len())
                .saturating_add(std::mem::size_of::<Value>());
        }
        rows.try_push_with(bytes, || {
            let mut columns = vec![("value".into(), Value::Json(value))];
            if with_ordinality {
                columns.push((
                    "ordinality".into(),
                    Value::Int64(i64::try_from(index + 1).unwrap_or(i64::MAX)),
                ));
            }
            BatchRow::new(columns)
        })?;
    }
    env.controls.check_interruption()?;
    Ok(rows.into_parts())
}
