//! Generated columns in `CREATE TABLE` and `ALTER TABLE ... ADD COLUMN`.

use super::bind_generated;
use crate::catalog::{Catalog, FieldConstraint};
use crate::sql::binder::BindingContext;
use crate::sql::ColumnIdentifierPath;
use cassie_catalog::CollectionSchema;
use cassie_runtime::{CassieError, DiagnosticError};

/// Binds the expression of each generated column in `constraints`. The table
/// has the columns of `schema`, of which `generated` are the generated ones.
pub(super) fn bind(
    constraints: &mut [FieldConstraint],
    generated: &[String],
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for constraint in constraints.iter_mut() {
        let Some(mut rule) = constraint.generated.take() else {
            continue;
        };
        let field = schema
            .fields
            .iter()
            .find(|field| ColumnIdentifierPath::same_stored_field(&field.name, &constraint.field))
            .ok_or_else(|| CassieError::UndefinedColumn(constraint.field.clone()))?;
        if let Some(expression) = &mut rule.bound_expression {
            **expression = bind_generated(expression, field, schema, catalog, context)?;
        }
        rule.field.clone_from(&field.name);
        constraint.generated = Some(rule);
        crate::app::generated_columns::refuse_generated_sources(generated, constraint)?;
    }
    refuse_key_actions(constraints, generated)
}

/// Refuses a foreign key whose action would write to a generated column.
fn refuse_key_actions(
    constraints: &[FieldConstraint],
    generated: &[String],
) -> Result<(), CassieError> {
    for key in constraints {
        if !generated.iter().any(|field| key.foreign_key_uses(field)) {
            continue;
        }
        let writes = |action: Option<&str>, actions: &[&str]| {
            action.is_some_and(|action| {
                actions
                    .iter()
                    .any(|writing| action.eq_ignore_ascii_case(writing))
            })
        };
        let clause = if writes(
            key.foreign_key_on_update.as_deref(),
            &["CASCADE", "SET NULL", "SET DEFAULT"],
        ) {
            "ON UPDATE"
        } else if writes(
            key.foreign_key_on_delete.as_deref(),
            &["SET NULL", "SET DEFAULT"],
        ) {
            "ON DELETE"
        } else {
            continue;
        };
        return Err(DiagnosticError::new(
            "42601",
            format!(
                "invalid {clause} action for foreign key constraint containing generated column"
            ),
        )
        .into());
    }
    Ok(())
}
