//! Engine lookup for variance and standard-deviation aggregates; the accumulator
//! lives in `cassie-executor`.

use crate::sql::ast::{Expr, FunctionCall};
use crate::sql::functions::{self, FunctionId};
use cassie_executor::aggregate::statistical::{FloatCast, Kind, StatisticalAccumulator};

/// The accumulator for a variance or standard-deviation aggregate call, or `None`
/// when the call is not one of them. An explicit FLOAT8 or REAL argument cast
/// selects the floating transition.
pub(super) fn accumulator_for(
    function: &FunctionCall,
    arguments: &[Expr],
) -> Option<StatisticalAccumulator> {
    let id = functions::function(&function.name)?.id;
    let kind = match id {
        FunctionId::VarPop => Kind {
            sample: false,
            standard_deviation: false,
        },
        FunctionId::VarSamp | FunctionId::Variance => Kind {
            sample: true,
            standard_deviation: false,
        },
        FunctionId::StddevPop => Kind {
            sample: false,
            standard_deviation: true,
        },
        FunctionId::StddevSamp | FunctionId::Stddev => Kind {
            sample: true,
            standard_deviation: true,
        },
        _ => return None,
    };
    Some(StatisticalAccumulator::new(
        kind,
        explicit_float_cast(arguments),
    ))
}

fn explicit_float_cast(arguments: &[Expr]) -> Option<FloatCast> {
    match arguments {
        [Expr::Cast {
            data_type: crate::types::DataType::Float,
            ..
        }] => Some(FloatCast::Float8),
        [Expr::Cast {
            data_type: crate::types::DataType::Extended(crate::types::extended::ExtendedType::Real),
            ..
        }] => Some(FloatCast::Real),
        _ => None,
    }
}

/// True when `function` is a statistical aggregate called with an explicit float cast.
pub(super) fn uses_explicit_float(function: &FunctionCall) -> bool {
    functions::function(&function.name).is_some_and(|metadata| {
        functions::statistical::is_statistical_function(metadata.id)
            && explicit_float_cast(&function.args).is_some()
    })
}
