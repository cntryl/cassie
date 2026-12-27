//! Bind scalar-array and JSONB subscript expressions.

use super::coalesce_results::ResultTypes;
use super::{BindingContext, Catalog, DataType, Expr};
use crate::sql::ast::{ArraySubscript, CastIdentity};
use cassie_runtime::CassieError;

pub(super) fn validate(
    array: &mut Expr,
    subscripts: &mut [ArraySubscript],
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    super::boolean_contexts::validate_expression_for_subscript(array, types, catalog, context)?;
    let array_type = types.expression_type(array);
    if array_type == Some(DataType::Jsonb) {
        return validate_jsonb(subscripts, types, catalog, context);
    }
    if array_type == Some(DataType::Name) {
        for subscript in subscripts {
            let ArraySubscript::Index(index) = subscript else {
                return Err(cassie_runtime::DiagnosticError::new(
                    "0A000",
                    "slices of fixed-length arrays not implemented",
                )
                .into());
            };
            super::boolean_contexts::validate_value(
                index,
                types,
                Some(&DataType::Int),
                catalog,
                context,
            )?;
        }
        if !matches!(
            array,
            Expr::Cast {
                data_type: DataType::Name,
                ..
            }
        ) {
            *array = Expr::Cast {
                expr: Box::new(std::mem::replace(array, Expr::Null)),
                data_type: DataType::Name,
                source_type: Some(DataType::Name),
                identity: CastIdentity::Scalar,
            };
        }
        return Ok(());
    }
    if let Some(data_type) = array_type
        .as_ref()
        .filter(|data_type| !matches!(data_type.flattened(), DataType::Array(_)))
    {
        return Err(cassie_runtime::DiagnosticError::new(
            "42804",
            format!(
                "cannot subscript type {} because it does not support subscripting",
                super::values::pg_name(data_type)
            ),
        )
        .into());
    }
    for subscript in subscripts {
        match subscript {
            ArraySubscript::Index(index) => {
                super::boolean_contexts::validate_value(
                    index,
                    types,
                    Some(&DataType::Int),
                    catalog,
                    context,
                )?;
            }
            ArraySubscript::Slice { lower, upper } => {
                for bound in lower.iter_mut().chain(upper) {
                    super::boolean_contexts::validate_value(
                        bound,
                        types,
                        Some(&DataType::Int),
                        catalog,
                        context,
                    )?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate_jsonb(
    subscripts: &mut [ArraySubscript],
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for subscript in subscripts {
        let ArraySubscript::Index(index) = subscript else {
            return Err(cassie_runtime::DiagnosticError::new(
                "42804",
                "JSONB subscripting does not support slices",
            )
            .into());
        };
        super::boolean_contexts::validate_expression_for_subscript(index, types, catalog, context)?;
    }
    Ok(())
}
