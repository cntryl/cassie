//! Scalar expression result types and parameter carrier identities.
use super::{
    arithmetic_type, infer_function_return_type, numeric, power_type, schema_field_type, types,
    BinaryOp, DataType, Expr, HashMap, Schema,
};
use cassie_binder::conditional::common_case_type;

fn infer_case_result_type(
    branches: &[(Expr, Expr)],
    else_expr: Option<&Expr>,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    // The value of ELSE comes first, as in PostgreSQL.
    let mut result = DataType::Null;
    for value in else_expr
        .into_iter()
        .chain(branches.iter().map(|(_, value)| value))
    {
        result = common_case_type(
            result,
            infer_expr_type(value, source_schema, user_functions, parameter_types)?,
        )?;
    }
    Some(if result == DataType::Null {
        DataType::Text
    } else {
        result
    })
}

/// The value of `ROW(...)`.
fn anonymous_row_type(
    function: &crate::sql::ast::FunctionCall,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    let types = function
        .args
        .iter()
        .map(|argument| {
            if matches!(argument, Expr::Null) {
                Some(DataType::Text)
            } else {
                infer_expr_type(argument, source_schema, user_functions, parameter_types)
            }
        })
        .collect::<Option<Vec<_>>>()?;
    Some(DataType::Composite(
        crate::types::CompositeType::anonymous(types).into(),
    ))
}

/// The row of a relation, whose arguments are the name and value of each column.
fn named_row_type(
    function: &crate::sql::ast::FunctionCall,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    let columns = function.args.as_chunks::<2>().0.iter();
    let fields = columns
        .map(|[name, value]| {
            let Expr::StringLiteral(name) = name else {
                return None;
            };
            Some(crate::types::composite::CompositeField {
                name: name.clone(),
                data_type: infer_expr_type(value, source_schema, user_functions, parameter_types)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(DataType::Composite(
        crate::types::CompositeType::of_columns(fields).into(),
    ))
}

/// The rows that a field is read of. A function that gives rows in the select list
/// gives them one by one, but its type is an array.
pub(crate) fn row_of<'a>(operand: &Expr, operand_type: &'a DataType) -> &'a DataType {
    match operand_type {
        DataType::Array(row)
            if matches!(operand, Expr::Function(function)
                if crate::sql::table_sources::is_generated(&function.name)) =>
        {
            row
        }
        _ => operand_type,
    }
}

pub(crate) fn infer_expr_type(
    expr: &Expr,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    #[cfg(test)]
    tests::count_visit();
    match expr {
        Expr::Column(name) => schema_field_type(source_schema, name),
        Expr::Case {
            branches,
            else_expr,
            ..
        } => infer_case_result_type(
            branches,
            else_expr.as_deref(),
            source_schema,
            user_functions,
            parameter_types,
        ),
        // A cast to a domain yields its base type; only the cast enforces it.
        Expr::Cast { data_type, .. } => Some(data_type.flattened().clone()),
        Expr::Collate { expr, .. } => {
            infer_expr_type(expr, source_schema, user_functions, parameter_types)
        }
        Expr::ArraySubscript { array, subscripts } => Some(array_subscript_result_type(
            infer_expr_type(array, source_schema, user_functions, parameter_types)?,
            subscripts,
        )),
        Expr::Function(function)
            if function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION) =>
        {
            infer_array_constructor_type(function, source_schema, user_functions, parameter_types)
        }
        Expr::Function(function)
            if function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::ROW_CONSTRUCTOR_FUNCTION) =>
        {
            anonymous_row_type(function, source_schema, user_functions, parameter_types)
        }
        Expr::Function(function)
            if function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::NAMED_ROW_FUNCTION) =>
        {
            named_row_type(function, source_schema, user_functions, parameter_types)
        }
        Expr::Function(function)
            if function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::FIELD_ACCESS_FUNCTION) =>
        {
            let [operand, Expr::StringLiteral(field)] = function.args.as_slice() else {
                return None;
            };
            let operand_type =
                infer_expr_type(operand, source_schema, user_functions, parameter_types)?;
            super::composite_field_type(row_of(operand, &operand_type), field).ok()
        }
        Expr::Function(function) => {
            infer_function_return_type(function, source_schema, user_functions, parameter_types)
        }
        Expr::NumericLiteral(_) => Some(numeric::NUMERIC),
        Expr::StringLiteral(_) => Some(DataType::Text),
        Expr::NumberLiteral(_) => Some(DataType::Float),
        Expr::UnaryNumeric { expr, op } => super::super::unary_numeric::result_type(
            *op,
            expr,
            infer_expr_type(expr, source_schema, user_functions, parameter_types),
        ),
        Expr::IntegerNegate { width, .. } => Some(width.data_type()),
        Expr::IntegerLiteral(value) => Some(integer_literal_type(*value)),
        Expr::RowCompare(_)
        | Expr::BoolLiteral(_)
        | Expr::Exists(_)
        | Expr::IsNull { .. }
        | Expr::TruthTest { .. }
        | Expr::InList { .. }
        | Expr::Between { .. }
        | Expr::Like { .. }
        | Expr::Not { .. } => Some(DataType::Boolean),
        Expr::Null => Some(DataType::Null),
        Expr::Subquery(subquery) => subquery.result_type(),
        Expr::Param(index) => parameter_types
            .get(*index)
            .copied()
            .and_then(data_type_for_parameter_oid)
            .or(Some(DataType::Null)),
        Expr::Binary { left, op, right } => infer_binary_type(
            left,
            op,
            right,
            source_schema,
            user_functions,
            parameter_types,
        ),
    }
}

pub(super) fn infer_array_constructor_type(
    function: &crate::sql::ast::FunctionCall,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    constructor_type(&function.args, |argument| {
        infer_expr_type(argument, source_schema, user_functions, parameter_types)
    })
}

fn constructor_type(
    elements: &[Expr],
    mut type_of: impl FnMut(&Expr) -> Option<DataType>,
) -> Option<DataType> {
    super::super::common_element::of(
        elements,
        super::super::common_element::Use::Elements,
        |element| type_of(element).ok_or(()),
    )
    .ok()?
    .map(super::super::common_element::array_of)
}

fn infer_binary_type(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    source_schema: &Schema,
    user_functions: &HashMap<String, crate::catalog::FunctionMeta>,
    parameter_types: &[i32],
) -> Option<DataType> {
    // Each operand is inferred at most once. A chain of operators would repeat
    // the work of its first operand at every level otherwise.
    let left_type = std::cell::LazyCell::new(|| {
        infer_expr_type(left, source_schema, user_functions, parameter_types)
    });
    let right_type = std::cell::LazyCell::new(|| {
        infer_expr_type(right, source_schema, user_functions, parameter_types)
    });
    super::super::extended_inference::binary_type(op, || left_type.as_ref(), || right_type.as_ref())
        .or_else(|| match op {
            BinaryOp::Typed { .. }
            | BinaryOp::Quantified { .. }
            | BinaryOp::JsonbCompare { .. }
            | BinaryOp::And
            | BinaryOp::Or
            | BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
            | BinaryOp::Like
            | BinaryOp::JsonPathExists
            | BinaryOp::JsonPathMatch
            | BinaryOp::JsonbKeyExists
            | BinaryOp::JsonbKeyExistsAny
            | BinaryOp::JsonbKeyExistsAll => Some(DataType::Boolean),
            BinaryOp::JsonbDeletePath => left_type
                .clone()
                .filter(DataType::is_json)
                .or(Some(DataType::Jsonb)),
            BinaryOp::JsonExtract { as_text, .. } => Some(if *as_text {
                DataType::Text
            } else {
                left_type
                    .clone()
                    .filter(DataType::is_json)
                    .unwrap_or(DataType::Jsonb)
            }),
            BinaryOp::Sub if left_type.as_ref().is_some_and(DataType::is_json) => left_type.clone(),
            BinaryOp::Power => Some(power_type(left_type.as_ref(), right_type.as_ref())),
            BinaryOp::Concat => types::infer_concatenation_type(
                left,
                right,
                &[left_type.clone(), right_type.clone()],
            ),
            BinaryOp::ByteaConcat => Some(DataType::Bytea),
            BinaryOp::Bitwise { operation } if operation.is_shift() => left_type.clone(),
            BinaryOp::Integer { width, .. } => Some(width.data_type()),
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Modulo
            | BinaryOp::Bitwise { .. } => crate::sql::functions::temporal_binary_type(
                op,
                left_type.as_ref(),
                right_type.as_ref(),
            )
            .or_else(|| {
                Some(arithmetic_type(
                    left_type.as_ref(),
                    right_type.as_ref(),
                    matches!(op, BinaryOp::Modulo),
                ))
            }),
            BinaryOp::PgvectorCosine | BinaryOp::PgvectorL2 | BinaryOp::PgvectorDot => {
                Some(DataType::Float)
            }
        })
}

/// PostgreSQL types an integer literal as `int4` when it fits and `int8`
/// otherwise.
pub(crate) fn integer_literal_type(value: i64) -> DataType {
    if i32::try_from(value).is_ok() {
        DataType::Int
    } else {
        DataType::BigInt
    }
}

/// Returns the known type of an expression without catalog access; expressions
/// needing a resolved source schema return `None`.
pub(crate) fn known_expr_type(
    expr: &Expr,
    field_types: &crate::sql::FieldTypeMap,
) -> Option<DataType> {
    match expr {
        Expr::Column(name) => crate::sql::field_type_for_column(field_types, name).cloned(),
        // A cast to a domain yields its base type; only the cast enforces it.
        Expr::Cast { data_type, .. } => Some(data_type.flattened().clone()),
        Expr::Collate { expr, .. } => known_expr_type(expr, field_types),
        Expr::ArraySubscript { array, subscripts } => Some(array_subscript_result_type(
            known_expr_type(array, field_types)?,
            subscripts,
        )),
        Expr::Function(function)
            if function
                .name
                .eq_ignore_ascii_case(crate::sql::ast::ARRAY_CONSTRUCTOR_FUNCTION) =>
        {
            constructor_type(&function.args, |argument| {
                known_expr_type(argument, field_types)
            })
        }
        Expr::Subquery(subquery) => subquery.result_type(),
        Expr::StringLiteral(_) => Some(DataType::Text),
        Expr::NumberLiteral(_) => Some(DataType::Float),
        Expr::UnaryNumeric { expr, op } => {
            super::super::unary_numeric::result_type(*op, expr, known_expr_type(expr, field_types))
        }
        Expr::IntegerNegate { width, .. } => Some(width.data_type()),
        Expr::IntegerLiteral(value) => Some(integer_literal_type(*value)),
        Expr::RowCompare(_) | Expr::BoolLiteral(_) => Some(DataType::Boolean),
        Expr::Null => Some(DataType::Null),
        _ => None,
    }
}

fn array_subscript_result_type(
    mut result: DataType,
    subscripts: &[crate::sql::ast::ArraySubscript],
) -> DataType {
    if result == DataType::Name {
        // Internal "char" bytes use a string carrier with a wire OID override.
        return DataType::Text;
    }
    let mut element_type = result.clone();
    while let DataType::Array(inner) = &element_type {
        element_type = (**inner).clone();
    }
    let mut contains_slice = false;
    for subscript in subscripts {
        match subscript {
            crate::sql::ast::ArraySubscript::Index(_) => {
                if let DataType::Array(inner) = &result {
                    result = (**inner).clone();
                }
            }
            crate::sql::ast::ArraySubscript::Slice { .. } => contains_slice = true,
        }
    }
    if contains_slice {
        DataType::Array(Box::new(element_type))
    } else {
        result
    }
}

pub(crate) fn data_type_for_parameter_oid(oid: i32) -> Option<DataType> {
    if oid == VECTOR_PARAMETER_TYPE_OID {
        return Some(DataType::Vector(None));
    }

    if let Some(element_oid) = u32::try_from(oid)
        .ok()
        .and_then(cassie_catalog::builtin_identity::builtin_array_element_oid)
    {
        let element_oid = i32::try_from(element_oid).ok()?;
        let element_type = scalar_data_type_for_parameter_oid(element_oid)?;
        return Some(DataType::Array(Box::new(element_type)));
    }

    scalar_data_type_for_parameter_oid(oid)
}

/// Internal inference marker for an installed, database-owned vector OID.
/// This value is never accepted from or emitted to the PostgreSQL wire.
pub const VECTOR_PARAMETER_TYPE_OID: i32 = i32::MIN;

fn scalar_data_type_for_parameter_oid(oid: i32) -> Option<DataType> {
    if let Some(metadata) = u32::try_from(oid)
        .ok()
        .and_then(crate::types::builtin::parameter_builtin_for_oid)
    {
        return Some(metadata.kind.data_type());
    }
    crate::types::schema::vector_dimensions_for_oid(i64::from(oid))
        .map(|dimensions| DataType::Vector(Some(dimensions)))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    thread_local! {
        static VISITS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn count_visit() {
        VISITS.with(|visits| visits.set(visits.get() + 1));
    }

    /// Refs #2443.
    #[test]
    fn should_type_the_operands_of_a_chain_a_bounded_number_of_times() {
        // Arrange
        let schema = crate::types::Schema {
            fields: vec![crate::types::FieldSchema {
                name: "f".to_owned(),
                data_type: crate::types::DataType::Float,
                nullable: true,
            }],
        };
        let functions = std::collections::HashMap::new();
        let mut visits = Vec::new();

        // Act
        for terms in [8, 16, 100] {
            let chain = crate::sql::parser::parse_expression(&vec!["f"; terms].join(" + "))
                .expect("parse the chain");
            VISITS.with(|visits| visits.set(0));
            let inferred = super::infer_expr_type(&chain, &schema, &functions, &[]);
            assert_eq!(inferred, Some(crate::types::DataType::Float));
            visits.push((terms, VISITS.with(Cell::get)));
        }

        // Assert
        for (terms, visited) in &visits {
            assert!(visited / terms <= 4, "visits by terms: {visits:?}");
        }
    }
}
