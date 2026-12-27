//! `GENERATED ALWAYS AS (...) STORED` columns (#2576): every write computes them
//! from the other columns of the row, whatever value it was given.

use super::Cassie;
use crate::catalog::{Catalog, FieldConstraint};
use crate::executor::unknown_literal_value;
use crate::sql::ast::Expr;
use crate::types::Value;
use cassie_catalog::{CollectionSchema, FieldMeta};
use cassie_runtime::{CassieError, DiagnosticError};

/// The names of the generated columns of `table`.
#[must_use]
pub fn names(catalog: &Catalog, table: &str) -> Vec<String> {
    catalog
        .get_constraints(table)
        .into_iter()
        .filter(|constraint| constraint.generated.is_some())
        .map(|constraint| constraint.field)
        .collect()
}

/// Refuses a `COPY` that names the generated column `field`.
///
/// # Errors
///
/// Returns SQLSTATE 42P10 when `field` is one of `generated`.
pub fn refuse_copy(generated: &[String], field: &str) -> Result<(), CassieError> {
    if !generated.iter().any(|name| name == field) {
        return Ok(());
    }
    Err(
        DiagnosticError::new("42P10", format!("column \"{field}\" is a generated column"))
            .with_detail("Generated columns cannot be used in COPY.")
            .into(),
    )
}

/// Refuses a generated column that reads one of the generated columns `generated`.
pub(crate) fn refuse_generated_sources(
    generated: &[String],
    constraint: &FieldConstraint,
) -> Result<(), CassieError> {
    let Some(rule) = &constraint.generated else {
        return Ok(());
    };
    let Some(source) = generated.iter().find(|field| rule.expression_reads(field)) else {
        return Ok(());
    };
    Err(DiagnosticError::new(
        "42P17",
        format!("cannot use generated column \"{source}\" in column generation expression"),
    )
    .with_detail("A generated column cannot reference another generated column.")
    .into())
}

impl Cassie {
    /// Gives the generated columns of the row `payload` their values. The other
    /// columns are in the form in which they are stored.
    pub(super) fn fill_generated_columns(
        schema: &CollectionSchema,
        constraints: &[FieldConstraint],
        payload: &mut serde_json::Value,
    ) -> Result<(), CassieError> {
        let Some(object) = payload.as_object_mut() else {
            return Ok(());
        };
        for constraint in constraints {
            if constraint.generated.is_none() {
                continue;
            }
            match Self::generated_value(schema, constraint, object)? {
                Some(value) => object.insert(constraint.field.clone(), value),
                None => object.remove(&constraint.field),
            };
        }
        Ok(())
    }

    /// The stored value of the generated column of `constraint` for the row
    /// `object`, or `None` for SQL NULL.
    pub(crate) fn generated_value(
        schema: &CollectionSchema,
        constraint: &FieldConstraint,
        object: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Option<serde_json::Value>, CassieError> {
        let Some(rule) = &constraint.generated else {
            return Ok(None);
        };
        crate::sql::definition_guard::constraints(std::slice::from_ref(constraint))?;
        let field = schema
            .fields
            .iter()
            .find(|field| field.name == constraint.field)
            .ok_or_else(|| CassieError::UndefinedColumn(constraint.field.clone()))?;
        let mut value = Self::evaluate_rule(Some(schema), rule, |column| object.get(column))?;
        if matches!(value, Value::Null) {
            return Ok(None);
        }
        if matches!(
            rule.bound_expression.as_deref(),
            Some(Expr::StringLiteral(_))
        ) {
            value = unknown_literal_value(value, &field.data_type, None)?;
        }
        let value =
            crate::executor::value_to_json_for_field(&field.name, &value, &field.data_type, None)?;
        let field = FieldMeta::declared(field.name.clone(), field.data_type.clone(), false, None);
        Self::stored_field_value(&field, &value).map(Some)
    }
}
