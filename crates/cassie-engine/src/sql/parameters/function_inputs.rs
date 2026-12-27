//! Input inference for the qualified Lower/COALESCE and primitive SQL-function slice.
//!
//! Catalog signatures are borrowed, never copied with their stored bodies. Unknown
//! finalization is local to an eligible COALESCE, not a statement-wide fallback.

use super::array_elements;
use super::compared_types::infer_compared_arguments;
use super::inference::{infer_parameter_type_from_expected_expr, infer_parameter_type_oids_expr};
use super::{
    ParameterAdmissionError, ParameterInference, ParameterSemanticDiagnostic,
    UNKNOWN_PARAMETER_TYPE_OID,
};
use crate::catalog::Catalog;
use crate::sql::ast::{CallProcedureStatement, Expr, FunctionCall, ARRAY_CONSTRUCTOR_FUNCTION};
use crate::sql::functions::{self, FunctionInputSignature, FunctionReturnType};
use crate::sql::{binder, FieldTypeMap};
use crate::types::DataType;
use cassie_runtime::CassieError;

/// Input positions whose types the built-in itself determines. Zero leaves
/// an overloaded or polymorphic position to its own input.
pub(super) fn parameter_signature(
    metadata: &functions::ScalarFunction,
    arity: usize,
) -> Option<FunctionInputSignature> {
    use functions::FunctionId;
    match metadata.id {
        FunctionId::Upper => Some(FunctionInputSignature::Text),
        FunctionId::Greatest | FunctionId::Least => Some(FunctionInputSignature::CommonArguments),
        FunctionId::CurrentSetting => Some(FunctionInputSignature::Positional(&[25, 16])),
        FunctionId::ParseIdent => Some(FunctionInputSignature::Positional(&[25, 16])),
        FunctionId::SetConfig => Some(FunctionInputSignature::Positional(&[25, 25, 16])),
        FunctionId::AdvisoryWait | FunctionId::AdvisoryRelease | FunctionId::AdvisoryAnswer => {
            Some(FunctionInputSignature::Positional(if arity == 1 {
                &[20]
            } else {
                &[23, 23]
            }))
        }
        FunctionId::Nextval => Some(FunctionInputSignature::Positional(&[2205])),
        FunctionId::HasTablePrivilege | FunctionId::HasAnyColumnPrivilege if arity == 3 => {
            Some(FunctionInputSignature::Positional(&[19, 25, 25]))
        }
        FunctionId::HasTablePrivilege
        | FunctionId::HasAnyColumnPrivilege
        | FunctionId::PgGetSerialSequence => Some(FunctionInputSignature::Positional(&[25, 25])),
        FunctionId::ConcatWs | FunctionId::QuoteIdent => {
            Some(FunctionInputSignature::Positional(&[25]))
        }
        FunctionId::ArrayToString => Some(FunctionInputSignature::Positional(&[0, 25, 25])),
        FunctionId::StringToArray => Some(FunctionInputSignature::Positional(&[25, 25, 25])),
        FunctionId::Temporal => Some(FunctionInputSignature::Positional(
            match (metadata.name, arity) {
                ("date_trunc", _) => &[25, 0, 25],
                ("date_part" | "extract", _) | ("timezone", 2) => &[25],
                ("to_char", _) => &[0, 25],
                ("to_date" | "to_number", _) | ("to_timestamp", 2) => &[25, 25],
                ("to_timestamp", 1) => &[701],
                ("make_date", _) => &[23, 23, 23],
                ("make_time", _) => &[23, 23, 701],
                ("make_timestamp", _) => &[23, 23, 23, 23, 23, 701],
                ("make_timestamptz", _) => &[23, 23, 23, 23, 23, 701, 25],
                ("make_interval", _) => &[23, 23, 23, 23, 23, 23, 701],
                ("justify_days" | "justify_hours" | "justify_interval" | "date_bin", _) => &[1186],
                ("date_add" | "date_subtract", _) => &[1184, 1186, 25],
                _ => return None,
            },
        )),
        FunctionId::Math(math) => {
            functions::math::input_oids(math, arity).map(FunctionInputSignature::Positional)
        }
        id => functions::input_signature(id),
    }
}

pub(super) fn hashing_inputs(name: &str) -> &'static [i32] {
    match name.strip_prefix("pg_catalog.").unwrap_or(name) {
        "md5" | "hashtext" => &[25],
        "hashtextextended" => &[25, 20],
        "crc32" | "crc32c" => &[17],
        "uuid_extract_version" | "uuid_extract_timestamp" => &[2950],
        "uuidv7" => &[1186],
        _ => &[],
    }
}

pub(super) fn infer_function_parameter_type_oids(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) {
    if !inference.check() {
        return;
    }
    for argument in function.expressions() {
        infer_parameter_type_oids_expr(argument, field_types, catalog, inference);
    }
    if let Some(filter) = &function.filter {
        infer_parameter_type_from_expected_expr(filter, &DataType::Boolean, inference);
    }
    if function.args.is_empty() {
        return;
    }
    if !inference.check() {
        return;
    }
    if let Err(error) = infer_inputs(function, field_types, catalog, inference) {
        inference.failure = Some(error);
    }
}

pub(super) fn infer_procedure_parameter_type_oids(
    procedure: &CallProcedureStatement,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) {
    if !inference.check() {
        return;
    }
    let result =
        catalog.with_procedure_signature(&procedure.name, inference.controls, |arguments| {
            let Some(arguments) =
                arguments.filter(|arguments| arguments.len() == procedure.args.len())
            else {
                return;
            };
            for (argument, input) in procedure.args.iter().zip(arguments) {
                if let Some(data_type) = primitive_type(&input.data_type) {
                    infer_parameter_type_from_expected_expr(argument, &data_type, inference);
                }
            }
        });
    if let Err(error) = result {
        inference.failure = Some(admission_error(error));
        return;
    }
    // An operator or function types a parameter that no declaration did.
    let no_columns = FieldTypeMap::new();
    for argument in &procedure.args {
        if argument.any_descendant_or_self(&mut |child| matches!(child, Expr::Param(_))) {
            infer_parameter_type_oids_expr(argument, &no_columns, catalog, inference);
        }
    }
}

fn infer_inputs(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<(), ParameterAdmissionError> {
    if function.name == ARRAY_CONSTRUCTOR_FUNCTION {
        array_elements::infer(function, field_types, catalog, inference);
        return Ok(());
    }
    let cast = functions::primitive_casts::candidate(function);
    if let Some(cast) = &cast {
        if matches!(cast.data_type, DataType::Text | DataType::Varchar { .. }) {
            inference.without_context_demands(|inference| {
                infer_parameter_type_from_expected_expr(
                    &function.args[0],
                    &cast.data_type,
                    inference,
                );
            });
            return Ok(());
        }
    }
    let declared = infer_declared_inputs(function, catalog, inference)?;
    if declared || !inference.check() {
        return Ok(());
    }
    if functions::hashing::is_hash_function(&function.name) {
        for (argument, &oid) in function.args.iter().zip(hashing_inputs(&function.name)) {
            if let Some(data_type) = binder::parameter_data_type_for_oid(oid) {
                infer_parameter_type_from_expected_expr(argument, &data_type, inference);
            }
        }
        return Ok(());
    }
    let Some(metadata) = functions::function(&function.name)
        .filter(|metadata| metadata.arity.matches(function.args.len()))
    else {
        return Ok(());
    };
    infer_compared_arguments(function, metadata.id, field_types, inference);
    // Both native pg_size_pretty overloads are candidates for an unknown
    // parameter. Only an explicit cast/declaration selects the bigint path.
    if matches!(
        metadata.id,
        functions::FunctionId::PgSizePretty | functions::FunctionId::PgCharToEncoding
    ) {
        return Ok(());
    }
    let data_type = infer_signature_inputs(function, metadata, field_types, catalog, inference)?;
    if let Some(data_type) = data_type {
        for argument in &function.args {
            infer_parameter_type_from_expected_expr(argument, &data_type, inference);
        }
    }
    Ok(())
}

fn infer_signature_inputs(
    function: &FunctionCall,
    metadata: &functions::ScalarFunction,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<Option<DataType>, ParameterAdmissionError> {
    let function_id = metadata.id;
    let data_type = match parameter_signature(metadata, function.args.len()) {
        Some(
            signature @ (FunctionInputSignature::Positional(_)
            | FunctionInputSignature::VariadicTail { .. }),
        ) => {
            infer_positional_inputs(
                function,
                function_id,
                signature,
                field_types,
                catalog,
                inference,
            )?;
            None
        }
        Some(FunctionInputSignature::RegexpReplace) => {
            infer_regexp_replace_inputs(function, field_types, catalog, inference)?;
            None
        }
        Some(FunctionInputSignature::Text) => Some(DataType::Text),
        Some(FunctionInputSignature::Digest) => {
            for argument in &function.args {
                infer_parameter_type_from_expected_expr(argument, &DataType::Text, inference);
            }
            None
        }
        Some(FunctionInputSignature::Boolean) => Some(DataType::Boolean),
        Some(FunctionInputSignature::AnyElement) => {
            validate_any_element_input(function, field_types, catalog, inference)?;
            None
        }
        Some(FunctionInputSignature::BitwiseInteger) => {
            let input_type = function
                .args
                .first()
                .map(|argument| argument_type(argument, field_types, catalog, inference));
            match input_type.transpose()? {
                Some(ArgumentType::Known(
                    data_type @ (DataType::SmallInt | DataType::Int | DataType::BigInt),
                )) => Some(data_type),
                _ => None,
            }
        }
        Some(FunctionInputSignature::PercentileFraction) => {
            let array_argument = function.args.first().is_some_and(|argument| {
                matches!(
                    argument,
                    Expr::Subquery(subquery)
                        if matches!(subquery.kind, crate::sql::ast::SubqueryKind::Array)
                ) || matches!(
                    argument,
                    Expr::Cast {
                        data_type: DataType::Array(_),
                        ..
                    } | Expr::Collate { .. }
                )
            });
            if !array_argument {
                if let Some(argument) = function.args.first() {
                    infer_parameter_type_from_expected_expr(argument, &DataType::Float, inference);
                }
            }
            None
        }
        Some(FunctionInputSignature::CommonArguments) => {
            common_argument_type(function, field_types, catalog, inference)?
        }
        None if function_id == functions::FunctionId::Abs => Some(DataType::Float),
        None if matches!(
            function_id,
            functions::FunctionId::Math(
                functions::math::MathFunction::Mod
                    | functions::math::MathFunction::Gcd
                    | functions::math::MathFunction::Lcm
            )
        ) =>
        {
            common_argument_type(function, field_types, catalog, inference)?
        }
        Some(FunctionInputSignature::HypotheticalSetArguments) => {
            infer_hypothetical_set_inputs(function, field_types, catalog, inference)?
        }
        None if function_id == functions::FunctionId::StringAgg => {
            // The value and the delimiter have one type: `bytea` when either
            // is known to be one, else `text`.
            let mut data_type = DataType::Text;
            for argument in &function.args {
                if matches!(
                    argument_type(argument, field_types, catalog, inference)?,
                    ArgumentType::Known(DataType::Bytea)
                ) {
                    data_type = DataType::Bytea;
                }
            }
            Some(data_type)
        }
        Some(FunctionInputSignature::OrderedSetOrderKey) | None => None,
    };
    Ok(data_type)
}

fn validate_any_element_input(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<(), ParameterAdmissionError> {
    let Some(argument) = function.args.first() else {
        return Ok(());
    };
    if functions::primitive_casts::unknown_literal(argument)
        || matches!(
            argument_type(argument, field_types, catalog, inference)?,
            ArgumentType::Unknown
        )
    {
        return Err(ParameterAdmissionError::Semantic(
            ParameterSemanticDiagnostic::PolymorphicUnknown,
        ));
    }
    Ok(())
}

fn infer_positional_inputs(
    function: &FunctionCall,
    function_id: functions::FunctionId,
    signature: FunctionInputSignature,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<(), ParameterAdmissionError> {
    let mut integer_substring = false;
    if function_id == functions::FunctionId::Substring {
        for argument in function.args.iter().skip(1) {
            integer_substring |= matches!(
                argument_type(argument, field_types, catalog, inference)?,
                ArgumentType::Known(DataType::SmallInt | DataType::Int)
            );
        }
    }
    let signature = if function
        .name
        .rsplit('.')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("substring"))
        && !integer_substring
    {
        FunctionInputSignature::Positional(&[25, 25, 25])
    } else {
        signature
    };
    let variadic_array = matches!(signature, FunctionInputSignature::VariadicTail { .. })
        && function
            .args
            .get(1)
            .is_some_and(functions::json::is_variadic_array_argument);
    for (index, argument) in function.args.iter().enumerate() {
        let oid = if variadic_array && index == 1 {
            Some(1009)
        } else {
            signature.argument_oid(index)
        };
        let Some(oid) = oid else {
            break;
        };
        let Some(data_type) = binder::parameter_data_type_for_oid(oid) else {
            continue;
        };
        infer_parameter_type_from_expected_expr(argument, &data_type, inference);
    }
    Ok(())
}

fn infer_regexp_replace_inputs(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<(), ParameterAdmissionError> {
    let oids = match function.args.len() {
        3 => &[25, 25, 25][..],
        4 => {
            let start_or_flags = argument_type(&function.args[3], field_types, catalog, inference)?;
            if matches!(
                start_or_flags,
                ArgumentType::Known(DataType::SmallInt | DataType::Int)
            ) {
                &[25, 25, 25, 23][..]
            } else {
                &[25, 25, 25, 25][..]
            }
        }
        5 => &[25, 25, 25, 23, 23][..],
        6 => &[25, 25, 25, 23, 23, 25][..],
        _ => &[],
    };
    for (argument, oid) in function.args.iter().zip(oids) {
        let data_type = if *oid == 23 {
            DataType::Int
        } else {
            DataType::Text
        };
        infer_parameter_type_from_expected_expr(argument, &data_type, inference);
    }
    Ok(())
}

fn infer_hypothetical_set_inputs(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<Option<DataType>, ParameterAdmissionError> {
    if function.args.len() == function.order_by.len() {
        for (argument, order) in function.args.iter().zip(&function.order_by) {
            let ArgumentType::Known(data_type) =
                argument_type(&order.expr, field_types, catalog, inference)?
            else {
                continue;
            };
            infer_parameter_type_from_expected_expr(argument, &data_type, inference);
        }
    }
    Ok(None)
}

enum ArgumentType {
    Known(DataType),
    Unknown,
    Unqualified,
}

fn infer_declared_inputs(
    function: &FunctionCall,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<bool, ParameterAdmissionError> {
    let cast = functions::primitive_casts::candidate(function);
    catalog
        .with_function_signature(
            &function.name,
            inference.scope,
            inference.controls,
            |signature| {
                let Some((arguments, _)) = signature else {
                    return false;
                };
                if cast.as_ref().is_some_and(|cast| cast.data_type != DataType::Uuid)
                    && arguments.len() == 1
                    && !matches!(arguments[0].data_type, DataType::Text | DataType::Varchar { .. } | DataType::Char { .. })
                    && matches!(function.args.as_slice(), [Expr::Param(index)] if matches!(inference.oids.get(*index).copied(), None | Some(0 | 705)))
                {
                    return false;
                }
                if arguments.len() == function.args.len() {
                    for (argument, input) in function.args.iter().zip(arguments) {
                        if let Some(data_type) = primitive_type(&input.data_type) {
                            // This visitor only sees Params/Casts; it cannot reenter
                            // the catalog while the signature read guard is held.
                            infer_parameter_type_from_expected_expr(
                                argument, &data_type, inference,
                            );
                        }
                    }
                }
                true
            },
        )
        .map_err(admission_error)
}

fn common_argument_type(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<Option<DataType>, ParameterAdmissionError> {
    let mut common = DataType::Null;
    for argument in &function.args {
        if !inference.check() {
            return Ok(None);
        }
        let data_type = match argument_type(argument, field_types, catalog, inference)? {
            ArgumentType::Known(data_type) => data_type,
            ArgumentType::Unknown => continue,
            ArgumentType::Unqualified => return Ok(None),
        };
        let Some(next) = cassie_binder::conditional::common_case_type(common, data_type) else {
            return Ok(None);
        };
        common = next;
    }
    Ok(Some(if common == DataType::Null {
        DataType::Text
    } else {
        common
    }))
}

fn argument_type(
    argument: &Expr,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<ArgumentType, ParameterAdmissionError> {
    if !inference.check() {
        return Ok(ArgumentType::Unqualified);
    }
    let known = match argument {
        Expr::Param(index) => {
            let oid = inference
                .oids
                .get(*index)
                .copied()
                .unwrap_or(UNKNOWN_PARAMETER_TYPE_OID);
            if matches!(oid, 0 | UNKNOWN_PARAMETER_TYPE_OID) {
                return Ok(ArgumentType::Unknown);
            }
            u32::try_from(oid)
                .ok()
                .and_then(crate::types::builtin::parameter_builtin_for_oid)
                .and_then(|metadata| primitive_type(&metadata.kind.data_type()))
        }
        Expr::Null => return Ok(ArgumentType::Unknown),
        Expr::Cast { data_type, .. } => primitive_type(data_type),
        Expr::Collate { expr, .. } => return argument_type(expr, field_types, catalog, inference),
        Expr::Column(name) => {
            crate::sql::field_type_for_column(field_types, name).and_then(primitive_type)
        }
        Expr::Function(function) => {
            return function_result_type(function, field_types, catalog, inference);
        }
        _ => binder::known_expr_type(argument, field_types)
            .and_then(|data_type| primitive_type(&data_type)),
    };
    Ok(known.map_or(ArgumentType::Unqualified, ArgumentType::Known))
}

fn function_result_type(
    function: &FunctionCall,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    inference: &mut ParameterInference,
) -> Result<ArgumentType, ParameterAdmissionError> {
    let declared = catalog
        .with_function_signature(
            &function.name,
            inference.scope,
            inference.controls,
            |signature| {
                signature
                    .filter(|(arguments, _)| {
                        !functions::has_distinct_builtin_arity(
                            &function.name,
                            function.args.len(),
                            arguments.len(),
                        )
                    })
                    .map(|(_, result)| primitive_type(result))
            },
        )
        .map_err(admission_error)?;
    if let Some(data_type) = declared {
        return Ok(data_type.map_or(ArgumentType::Unqualified, ArgumentType::Known));
    }
    let Some(metadata) = functions::function(&function.name)
        .filter(|metadata| metadata.arity.matches(function.args.len()))
    else {
        return Ok(ArgumentType::Unqualified);
    };
    match functions::input_signature(metadata.id) {
        Some(FunctionInputSignature::Boolean) => Ok(ArgumentType::Known(DataType::Boolean)),
        Some(FunctionInputSignature::AnyElement) => {
            let Some(argument) = function.args.first() else {
                return Ok(ArgumentType::Unqualified);
            };
            if functions::primitive_casts::unknown_literal(argument) {
                return Ok(ArgumentType::Unqualified);
            }
            Ok(
                match argument_type(argument, field_types, catalog, inference)? {
                    ArgumentType::Known(data_type) => ArgumentType::Known(data_type),
                    ArgumentType::Unknown | ArgumentType::Unqualified => ArgumentType::Unqualified,
                },
            )
        }
        Some(FunctionInputSignature::BitwiseInteger) => {
            let Some(argument) = function.args.first() else {
                return Ok(ArgumentType::Unqualified);
            };
            Ok(
                match argument_type(argument, field_types, catalog, inference)? {
                    ArgumentType::Known(
                        data_type @ (DataType::SmallInt | DataType::Int | DataType::BigInt),
                    ) => ArgumentType::Known(data_type),
                    ArgumentType::Unknown | ArgumentType::Known(_) | ArgumentType::Unqualified => {
                        ArgumentType::Unqualified
                    }
                },
            )
        }
        Some(FunctionInputSignature::CommonArguments) => {
            Ok(
                common_argument_type(function, field_types, catalog, inference)?
                    .map_or(ArgumentType::Unqualified, ArgumentType::Known),
            )
        }
        Some(FunctionInputSignature::Text | FunctionInputSignature::RegexpReplace)
            if metadata.return_type == FunctionReturnType::Text =>
        {
            Ok(ArgumentType::Known(DataType::Text))
        }
        Some(FunctionInputSignature::Positional(_)) => {
            Ok(ArgumentType::Known(match metadata.return_type {
                FunctionReturnType::Int => DataType::Int,
                FunctionReturnType::IntArray => DataType::Array(Box::new(DataType::Int)),
                FunctionReturnType::BigInt => DataType::BigInt,
                FunctionReturnType::Boolean => DataType::Boolean,
                FunctionReturnType::Bytea => DataType::Bytea,
                _ => DataType::Text,
            }))
        }
        Some(FunctionInputSignature::Digest) => Ok(ArgumentType::Known(DataType::Bytea)),
        _ => Ok(ArgumentType::Unqualified),
    }
}

fn primitive_type(data_type: &DataType) -> Option<DataType> {
    matches!(
        data_type,
        DataType::Null
            | DataType::Boolean
            | DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Text
            | DataType::Char { .. }
            | DataType::Varchar { .. }
    )
    .then(|| data_type.clone())
}

fn admission_error(error: CassieError) -> ParameterAdmissionError {
    match error {
        CassieError::QueryCanceled => ParameterAdmissionError::Canceled,
        CassieError::DeadlineExceeded | CassieError::RestDeadlineExceeded => {
            ParameterAdmissionError::Deadline
        }
        CassieError::ResourceLimit(message) => ParameterAdmissionError::Memory(message),
        other => ParameterAdmissionError::Memory(other.to_string()),
    }
}
