//! Canonical Boolean literals in the existing simple comparison CHECK shape.

use super::schema_indexes::{bind_check, bind_generated, retype_check};
use super::{AlterTableOperation, BindingContext, Catalog, CollectionSchema};
use crate::catalog::FieldConstraint;
use crate::sql::ast::FieldDefinition;
use crate::sql::binder::assignment_casts;
use crate::types::DataType;
use cassie_runtime::CassieError;
use std::collections::HashSet;

#[path = "schema_check_literals.rs"]
mod check_literals;
#[path = "schema_generated.rs"]
mod generated;

#[path = "schema_enum_checks.rs"]
mod enum_checks;

/// Types every bound to its column, prepares null-safe checks, then resolves
/// named enum literals to members.
fn prepare_checks(
    constraints: &mut [FieldConstraint],
    fields: &[crate::types::FieldSchema],
    context: &BindingContext,
) -> Result<(), CassieError> {
    check_literals::bind(constraints, fields, context)?;
    crate::sql::binder::bound_checks::prepare(constraints, fields)?;
    enum_checks::bind(constraints, fields)
}

/// Binds each rule that is more than one simple comparison to the columns of
/// `schema`.
fn bind_expressions(
    constraints: &mut [FieldConstraint],
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for constraint in constraints {
        let Some(check) = expression_check(constraint) else {
            continue;
        };
        if let Some(expression) = &mut check.bound_expression {
            **expression = bind_check(expression, schema, catalog, context)?;
        }
    }
    Ok(())
}

fn expression_check(
    constraint: &mut FieldConstraint,
) -> Option<&mut crate::catalog::ConstraintCheck> {
    constraint
        .check
        .as_mut()
        .filter(|check| check.operator == crate::catalog::ConstraintOperator::Expression)
}

/// Binds each expression rule in `constraints` that reads `field` again, whose
/// type changes from that in `schema` to that in `altered`.
pub(crate) fn retype_check_expressions(
    constraints: &mut [FieldConstraint],
    field: &str,
    (schema, altered): (&CollectionSchema, &CollectionSchema),
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for constraint in constraints {
        let Some(check) =
            expression_check(constraint).filter(|check| check.expression_reads(field))
        else {
            continue;
        };
        if let Some(expression) = &mut check.bound_expression {
            **expression = retype_check(expression, (schema, altered), catalog, context)?;
        }
    }
    Ok(())
}

/// Types the bound of each CHECK in `constraints` for a column that changes
/// from `previous` to the type of `column`, as when the constraint was created.
pub(crate) fn retype_check_bounds(
    constraints: &mut [FieldConstraint],
    previous: &DataType,
    column: &crate::types::FieldSchema,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let data_type = &column.data_type;
    if previous == data_type {
        return Ok(());
    }
    for constraint in constraints {
        let Some(check) = constraint.check.as_mut() else {
            continue;
        };
        // A null-safe predicate keeps the expression that was bound for it.
        if check.value.is_null()
            || matches!(
                check.operator,
                crate::catalog::ConstraintOperator::IsDistinctFrom
                    | crate::catalog::ConstraintOperator::IsNotDistinctFrom
            )
        {
            continue;
        }
        // PostgreSQL types the bound with the column, so no operator compares a
        // character column with a bound of another kind, or the other way.
        if assignment_casts::character_type(previous) != assignment_casts::character_type(data_type)
        {
            return Err(cassie_runtime::DiagnosticError::new(
                "42883",
                format!(
                    "operator does not exist: {} {} {}",
                    data_type.type_name(),
                    enum_checks::operator_symbol(&check.operator),
                    previous.type_name()
                ),
            )
            .into());
        }
        // A bound written as text compares as a number with an integer column.
        if matches!(
            assignment_casts::family(data_type.flattened()),
            Some(assignment_casts::Family::Integer)
        ) {
            let number = check
                .value
                .as_str()
                .and_then(|text| serde_json::from_str::<serde_json::Number>(text.trim()).ok());
            if let Some(number) = number {
                check.value = number.into();
            }
        }
        check_literals::bind(
            std::slice::from_mut(constraint),
            std::slice::from_ref(column),
            context,
        )?;
    }
    Ok(())
}

/// Binds simple CHECK literals before returning the existing own-constraint
/// snapshot used to resolve CREATE TABLE's uniqueness and foreign keys.
pub(super) fn bind_create_checks(
    fields: &mut [FieldDefinition],
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Vec<FieldConstraint>, CassieError> {
    for field in fields.iter() {
        if field.constraints.iter().any(|constraint| {
            constraint.check.as_ref().is_some_and(|check| {
                !crate::sql::ColumnIdentifierPath::matches_stored_field(&check.field, &field.name)
            })
        }) {
            return Err(CassieError::Unsupported(
                "the CHECK of a column must read that column: write it as a CHECK of the table"
                    .into(),
            ));
        }
    }

    let booleans = boolean_fields(
        fields
            .iter()
            .map(|field| (field.name.as_str(), &field.data_type)),
    );
    let typed_fields = fields
        .iter()
        .map(|field| crate::types::FieldSchema {
            name: field.name.clone(),
            data_type: field.data_type.clone(),
            nullable: true,
        })
        .collect::<Vec<_>>();
    let mut schema = CollectionSchema::new(String::new());
    schema.fields = typed_fields
        .iter()
        .map(|field| {
            cassie_catalog::FieldMeta::declared(
                field.name.clone(),
                field.data_type.clone(),
                false,
                None,
            )
        })
        .collect();
    let generated = fields
        .iter()
        .filter(|field| {
            field
                .constraints
                .iter()
                .any(|constraint| constraint.generated.is_some())
        })
        .map(|field| field.name.clone())
        .collect::<Vec<_>>();
    for field in fields.iter_mut() {
        bind_checks(&mut field.constraints, &booleans)?;
        prepare_checks(&mut field.constraints, &typed_fields, context)?;
        bind_expressions(&mut field.constraints, &schema, catalog, context)?;
        generated::bind(
            &mut field.constraints,
            &generated,
            &schema,
            catalog,
            context,
        )?;
    }
    Ok(fields
        .iter()
        .flat_map(|field| field.constraints.iter().cloned())
        .collect())
}

/// Runs after ALTER has resolved declared column spelling and validated its
/// targets, before the executor validates stored rows or publishes metadata.
pub(super) fn bind_alter_checks(
    operation: &mut AlterTableOperation,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    let mut booleans = boolean_fields(
        schema
            .fields
            .iter()
            .map(|field| (field.name.as_str(), &field.data_type)),
    );
    let constraints = match operation {
        AlterTableOperation::AddConstraint { constraints } => constraints,
        AlterTableOperation::AddColumn {
            field,
            data_type,
            constraints,
            ..
        } => {
            if matches!(data_type, DataType::Boolean) {
                booleans.insert(crate::sql::ColumnIdentifierPath::stored_field_key(field));
            }
            constraints
        }
        _ => return Ok(()),
    };
    bind_checks(constraints, &booleans)?;
    let mut fields = schema
        .fields
        .iter()
        .map(|field| crate::types::FieldSchema {
            name: field.name.clone(),
            data_type: field.data_type.clone(),
            nullable: true,
        })
        .collect::<Vec<_>>();
    let mut generated = crate::app::generated_columns::names(catalog, &schema.collection);
    // ADD COLUMN's new field is not present in the existing schema yet.
    if let AlterTableOperation::AddColumn {
        field,
        data_type,
        constraints,
        ..
    } = operation
    {
        fields.push(crate::types::FieldSchema {
            name: field.clone(),
            data_type: data_type.clone(),
            nullable: true,
        });
        prepare_checks(constraints, &fields, context)?;
        let mut schema = schema.clone();
        schema.fields.push(cassie_catalog::FieldMeta::declared(
            field.clone(),
            data_type.clone(),
            false,
            None,
        ));
        bind_expressions(constraints, &schema, catalog, context)?;
        if constraints
            .iter()
            .any(|constraint| constraint.generated.is_some())
        {
            generated.push(field.clone());
        }
        generated::bind(constraints, &generated, &schema, catalog, context)
    } else if let AlterTableOperation::AddConstraint { constraints } = operation {
        prepare_checks(constraints, &fields, context)?;
        bind_expressions(constraints, schema, catalog, context)?;
        generated::bind(constraints, &generated, schema, catalog, context)
    } else {
        Ok(())
    }
}

fn boolean_fields<'a>(fields: impl Iterator<Item = (&'a str, &'a DataType)>) -> HashSet<String> {
    fields
        .filter(|(_, data_type)| matches!(data_type, DataType::Boolean))
        .map(|(name, _)| crate::sql::ColumnIdentifierPath::stored_field_key(name))
        .collect()
}

fn bind_checks(
    constraints: &mut [FieldConstraint],
    booleans: &HashSet<String>,
) -> Result<(), CassieError> {
    for check in constraints
        .iter_mut()
        .filter_map(|constraint| constraint.check.as_mut())
    {
        if matches!(
            check.operator,
            crate::catalog::ConstraintOperator::IsDistinctFrom
                | crate::catalog::ConstraintOperator::IsNotDistinctFrom
        ) {
            continue;
        }
        if check.field_cast.is_some() {
            continue;
        }
        if !booleans.contains(&crate::sql::ColumnIdentifierPath::stored_field_key(
            &check.field,
        )) && !booleans.contains(&crate::sql::ColumnIdentifierPath::reference_field_key(
            check.field.trim(),
        )) {
            continue;
        }
        let value = match &check.value {
            serde_json::Value::Bool(_) | serde_json::Value::Null => continue,
            serde_json::Value::String(text) => crate::types::boolean::parse_text(text)
                .map(serde_json::Value::Bool)
                .ok_or_else(|| {
                    cassie_runtime::DiagnosticError::new(
                        "22P02",
                        format!("invalid input syntax for type boolean: \"{text}\""),
                    )
                })?,
            other => {
                let right = if other.is_number() {
                    "integer"
                } else {
                    "unknown"
                };
                return Err(cassie_runtime::DiagnosticError::new(
                    "42883",
                    format!(
                        "operator does not exist: boolean {} {right}",
                        enum_checks::operator_symbol(&check.operator)
                    ),
                )
                .into());
            }
        };
        check.value = value;
    }
    Ok(())
}
