//! Binds column `DEFAULT` clauses against the column's declared type.
//!
//! A literal default is coerced to the declared type (so `BOOLEAN DEFAULT
//! 'f'` stores `false`), and a volatile default such as `now()` must produce
//! a value the column can hold. A default the column could never accept is
//! rejected here, before any metadata is written.

use super::{AlterTableOperation, BindingContext, CollectionSchema};
use crate::catalog::FieldConstraint;
use crate::types::DataType;
use cassie_runtime::CassieError;

pub(super) fn bind_constraint_defaults(
    field: &str,
    data_type: &DataType,
    constraints: &mut [FieldConstraint],
    context: &BindingContext,
) -> Result<(), CassieError> {
    for constraint in constraints {
        bind_column_default(
            field,
            data_type,
            &mut constraint.default_value,
            &mut constraint.default_expression,
            constraint.default_sequence.as_deref(),
            context,
        )?;
    }
    Ok(())
}

pub(super) fn bind_column_default(
    field: &str,
    data_type: &DataType,
    default_value: &mut Option<serde_json::Value>,
    default_expression: &mut Option<String>,
    default_sequence: Option<&str>,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if default_sequence.is_some() {
        return Ok(());
    }
    if let Some(expression) = default_expression
        .as_deref()
        .filter(|expression| crate::sql::definition_guard::null_safe_default(expression))
    {
        *default_value = Some(fold_null_safe_default(expression)?);
    }
    if let Some(text) = typed_literal(default_expression.as_deref(), data_type)? {
        *default_value = Some(text.into());
        *default_expression = None;
    }
    if let Some(mut value) = default_value.take() {
        read_in_session(&mut value, data_type, context)?;
        let sql_null = value.is_null()
            && default_expression
                .as_deref()
                .and_then(cassie_sql::default_expression::json_null_default)
                != Some(cassie_sql::default_expression::JsonNullDefault::Document);
        let coerced =
            crate::catalog::coerce_default_literal(data_type, value).map_err(|message| {
                CassieError::Planner(format!("invalid DEFAULT for column '{field}': {message}"))
            })?;
        if coerced.is_null() {
            remember_json_null(data_type, default_expression, sql_null);
        }
        *default_value = Some(coerced);
        return Ok(());
    }
    if let Some(expression) = default_expression {
        if crate::sql::parser::parse_expression(expression)
            .is_ok_and(|expr| cassie_sql::default_expression::is_constant(&expr))
        {
            let (value, sql_null) = fold_constant_default(expression, data_type, context)?;
            if value.is_null() {
                remember_json_null(data_type, default_expression, sql_null);
            }
            *default_value = Some(value);
            return Ok(());
        }
        if !crate::catalog::volatile_default_accepts(expression, data_type.flattened()) {
            return Err(CassieError::Planner(format!(
                "DEFAULT {expression} cannot be used for column '{field}' of type {}",
                data_type.type_name()
            )));
        }
    }
    Ok(())
}

/// The text of a default like `DATE '2026-01-01'` for a column of the same type,
/// where it means what the text alone does.
///
/// # Errors
/// Returns `42804` when a value of its type cannot be assigned to the column.
fn typed_literal(
    expression: Option<&str>,
    data_type: &DataType,
) -> Result<Option<String>, CassieError> {
    use crate::sql::ast::Expr;
    use crate::sql::binder::assignment_casts::{assignable, has_modifier};
    use std::mem::discriminant;
    let parsed = expression.map(crate::sql::parser::parse_expression);
    let Some(Ok(Expr::Cast {
        expr,
        data_type: written,
        ..
    })) = parsed
    else {
        return Ok(None);
    };
    let Expr::StringLiteral(text) = *expr else {
        return Ok(None);
    };
    let column = data_type.flattened();
    // Every cast to an enum is explicit, also from another enum or a string.
    let other_enum = matches!(column, DataType::Enum(_)) && written != *column;
    if other_enum || !assignable(&written, column) {
        return Err(crate::sql::binder::unknown_coercion::assignment_type_error(
            column, &written,
        ));
    }
    let same_kind = match (&written, column) {
        (DataType::Extended(written), DataType::Extended(column)) => {
            discriminant(written) == discriminant(column)
        }
        (written, column) => discriminant(written) == discriminant(column),
    };
    // A cast to a length cuts the value, which the text alone would not do.
    let same = written == *column || (same_kind && !has_modifier(&written));
    let json_null = matches!(written, DataType::Json | DataType::Jsonb) && text.trim() == "null";
    Ok((same && !json_null).then_some(text))
}

/// Both defaults fold to a JSON null. Keep their SQL spelling so the
/// payload writer can distinguish a missing column from a JSON document.
fn remember_json_null(data_type: &DataType, expression: &mut Option<String>, sql_null: bool) {
    let kind = match data_type.flattened() {
        DataType::Json => "json",
        DataType::Jsonb => "jsonb",
        _ => return,
    };
    let literal = if sql_null { "NULL" } else { "'null'" };
    *expression = Some(format!("{literal}::{kind}"));
}

/// A date or time default has the meaning its text has in the session that
/// declares it, not in the sessions that insert rows later.
fn read_in_session(
    value: &mut serde_json::Value,
    data_type: &DataType,
    context: &BindingContext,
) -> Result<(), CassieError> {
    if let (Some(text), Some(session)) = (value.as_str(), context.temporal.as_deref()) {
        use crate::types::session_text::text_in_session;
        if let Some(stored) = text_in_session(text, data_type, session)? {
            *value = stored.into();
        }
    }
    Ok(())
}

/// Binds the default carried by `ALTER TABLE ... ADD COLUMN` or
/// `ALTER COLUMN ... SET DEFAULT` against the column's declared type.
pub(super) fn bind_alter_defaults(
    operation: &mut AlterTableOperation,
    schema: &CollectionSchema,
    context: &BindingContext,
) -> Result<(), CassieError> {
    match operation {
        AlterTableOperation::AddColumn {
            field,
            data_type,
            constraints,
            ..
        } => bind_constraint_defaults(field, data_type, constraints, context),
        AlterTableOperation::AlterColumnSetDefault {
            field,
            default_value,
            default_expression,
            default_sequence,
        } => {
            let Some(declared) = schema.fields.iter().find(|entry| {
                crate::sql::ColumnIdentifierPath::reference_matches_stored(
                    field.trim(),
                    &entry.name,
                )
            }) else {
                return Ok(());
            };
            bind_column_default(
                field,
                &declared.data_type,
                default_value,
                default_expression,
                default_sequence.as_deref(),
                context,
            )
        }
        _ => Ok(()),
    }
}

/// A literal-only query has no catalog names or effects; reuse the complete
/// selected expression binder so unknown literals and mixed inputs follow SQL.
fn fold_null_safe_default(expression: &str) -> Result<serde_json::Value, CassieError> {
    use crate::sql::ast::{QueryStatement, SelectItem};
    let parsed =
        crate::sql::parser::parse_statement(&format!("SELECT {expression} AS default_value"))
            .map_err(|error| CassieError::InvalidQuery(error.to_string()))?;
    let bound = crate::sql::binder::bind(parsed, &crate::catalog::Catalog::default())?;
    let QueryStatement::Select(select) = bound.statement.statement else {
        return Err(CassieError::InvalidQuery(
            "DEFAULT must bind a scalar constant".into(),
        ));
    };
    let Some(SelectItem::Expr { expr, .. }) = select.projection.first() else {
        return Err(CassieError::InvalidQuery(
            "DEFAULT must bind a scalar constant".into(),
        ));
    };
    let value = crate::executor::filter::evaluate_expr_value(
        &crate::executor::batch::BatchRow::new(Vec::new()),
        expr,
        &[],
        None,
        &std::collections::HashMap::new(),
        None,
        None,
    )
    .map_err(CassieError::from)?;
    let crate::types::Value::Bool(value) = value else {
        return Err(CassieError::InvalidQuery(
            "null-safe DEFAULT must produce BOOLEAN".into(),
        ));
    };
    Ok(serde_json::Value::Bool(value))
}

fn fold_constant_default(
    expression: &str,
    data_type: &DataType,
    context: &BindingContext,
) -> Result<(serde_json::Value, bool), CassieError> {
    use crate::sql::ast::{QueryStatement, SelectItem};
    let parsed =
        crate::sql::parser::parse_statement(&format!("SELECT {expression} AS default_value"))
            .map_err(|error| CassieError::InvalidQuery(error.to_string()))?;
    let bound = crate::sql::binder::bind_with_context(
        parsed,
        &crate::catalog::Catalog::default(),
        context,
    )?;
    let QueryStatement::Select(select) = bound.statement.statement else {
        return Err(CassieError::InvalidQuery(
            "DEFAULT must bind a scalar constant".into(),
        ));
    };
    let expression = match select.projection.first() {
        Some(SelectItem::Expr { expr, .. }) => expr.clone(),
        Some(SelectItem::Function { function, .. }) => {
            crate::sql::ast::Expr::Function(Box::new(function.clone()))
        }
        _ => {
            return Err(CassieError::InvalidQuery(
                "DEFAULT must bind a scalar constant".into(),
            ))
        }
    };
    let value = crate::executor::filter::evaluate_expr_value(
        &crate::executor::batch::BatchRow::new(Vec::new()),
        &expression,
        &[],
        None,
        &std::collections::HashMap::new(),
        None,
        None,
    )
    .map_err(CassieError::from)?;
    let sql_null = matches!(value, crate::types::Value::Null);
    let stored = crate::executor::value_to_json_for_field("DEFAULT", &value, data_type, None)
        .map_err(CassieError::from)?;
    Ok((stored, sql_null))
}
