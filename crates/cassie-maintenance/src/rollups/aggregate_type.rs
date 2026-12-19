//! Result typing for aggregates stored in rollup outputs.

use cassie_core::types::DataType;

/// Chooses the stored column type for a rollup aggregate from its lowercase-insensitive
/// function name and the inferred type of its first argument.
#[must_use]
pub fn aggregate_result_type(function_name: &str, argument_type: Option<DataType>) -> DataType {
    match function_name.to_ascii_lowercase().as_str() {
        "count" => DataType::BigInt,
        // SUM widens every integer input to int8, exactly as the query path
        // types it (`FunctionReturnType::SumArgument`), so a bucket total
        // that exceeds the source column's range still fits.
        "sum" => match argument_type {
            Some(DataType::SmallInt | DataType::Int | DataType::BigInt) => DataType::BigInt,
            Some(_) | None => DataType::Float,
        },
        "avg" => DataType::Float,
        "min" | "max" => argument_type.unwrap_or(DataType::Text),
        _ => DataType::Text,
    }
}
