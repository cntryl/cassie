//! Rows against a `CHECK` whose rule is an expression over several columns.

use std::collections::HashMap;

use super::Cassie;
use crate::catalog::{ConstraintCheck, ConstraintOperator};
use crate::executor::batch::BatchRow;
use crate::executor::filter::{evaluate_expr_value, evaluate_source_argument, EvaluationMemory};
use crate::types::{ColumnName, Value};
use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_runtime::CassieError;

impl Cassie {
    /// Whether the row whose stored values `value_of` gives satisfies `check`,
    /// a rule of the column `field`.
    pub(super) fn row_satisfies_check<'a>(
        schema: Option<&CollectionSchema>,
        field: &str,
        check: &ConstraintCheck,
        value_of: impl Fn(&str) -> Option<&'a serde_json::Value>,
    ) -> Result<bool, CassieError> {
        if check.operator != ConstraintOperator::Expression {
            return Self::satisfies_column_check(schema, value_of(field), check);
        }
        match Self::evaluate_rule(schema, check, value_of)? {
            Value::Bool(satisfied) => Ok(satisfied),
            // An unknown result does not break the rule.
            Value::Null => Ok(true),
            _ => Err(CassieError::InvalidQuery(
                "CHECK must produce BOOLEAN".into(),
            )),
        }
    }

    /// The value of the expression of `check` for the row whose stored values
    /// `value_of` gives.
    pub(super) fn evaluate_rule<'a>(
        schema: Option<&CollectionSchema>,
        check: &ConstraintCheck,
        value_of: impl Fn(&str) -> Option<&'a serde_json::Value>,
    ) -> Result<Value, CassieError> {
        let expression = check.bound_expression.as_deref().ok_or_else(|| {
            CassieError::Unsupported("a stored rule must keep its expression".into())
        })?;
        let controls = crate::midge::adapter::PublicationControlScope::current_query_controls();
        let memory = controls.as_ref().map(EvaluationMemory::new).transpose()?;
        let mut values = Vec::new();
        for column in check.columns() {
            let declared = schema
                .and_then(|schema| schema.fields.iter().find(|field| field.name == column))
                .ok_or_else(|| CassieError::UndefinedColumn(column.to_owned()))?;
            let stored = value_of(column);
            if let (Some(memory), Some(stored)) = (&memory, stored) {
                let bytes = cassie_runtime::accounted::json::retained_bytes(stored)?;
                memory.grow(cassie_runtime::memory::retained::mul(bytes, 4)?)?;
            }
            let value = match stored {
                Some(stored) if !super::field_value_is_sql_null(Some(stored), schema, column) => {
                    let declared_type = declared.data_type.clone();
                    let data_type =
                        FieldMeta::declared(String::new(), declared_type, false, None).data_type;
                    crate::midge::scalar_expression::stored_value(column, stored, &data_type)?
                }
                _ => Value::Null,
            };
            values.push((ColumnName::from(column), value));
        }
        let row = BatchRow::from_projected_values(values);
        let functions = HashMap::new();
        let result = if let (Some(controls), Some(memory)) = (&controls, &memory) {
            evaluate_source_argument(&row, expression, &[], &functions, None, controls, memory)
        } else {
            evaluate_expr_value(&row, expression, &[], None, &functions, None, None)
        }?;
        Ok(result)
    }
}
