//! Window aggregates share grouped argument and FILTER validation.
use super::coalesce_results::ResultTypes;
use crate::sql::ast::{CastIdentity, Expr, FunctionCall, WindowFunctionCall};
use crate::types::{extended::ExtendedType, DataType};
use cassie_runtime::CassieError;

pub(super) fn validate(
    function: &mut WindowFunctionCall,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let Some(metadata) = crate::sql::functions::aggregate_window_function(&function.name) else {
        return Ok(());
    };
    let mut aggregate = FunctionCall {
        name: function.name.clone(),
        args: function.args.clone(),
        filter: function.filter.clone(),
        ..FunctionCall::default()
    };
    super::boolean_contexts::validate_boolean_aggregate(&mut aggregate, types)?;
    // Grouped window inputs are later rewritten as columns of the aggregate
    // row. Preserve the numeric domain of SUM(bigint) before that rewrite.
    if metadata.id == crate::sql::functions::FunctionId::Sum {
        if let [arg @ Expr::Function(_)] = aggregate.args.as_mut_slice() {
            if crate::sql::functions::contains_aggregate(arg)
                && types.expression_type(arg) == Some(DataType::BigInt)
            {
                *arg = Expr::Cast {
                    expr: Box::new(std::mem::replace(arg, Expr::Null)),
                    data_type: DataType::Extended(ExtendedType::Numeric(None)),
                    source_type: Some(DataType::BigInt),
                    identity: CastIdentity::Numeric,
                };
            }
        }
    }
    function.args = aggregate.args;
    function.filter = aggregate.filter;
    Ok(())
}
