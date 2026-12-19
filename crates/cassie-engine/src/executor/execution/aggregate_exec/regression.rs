//! Engine lookup for PostgreSQL regression aggregates; the accumulator lives in `cassie-executor`.

use crate::sql::ast::FunctionCall;
use crate::sql::functions::{self, FunctionId};
use cassie_executor::aggregate::regression::{RegressionAccumulator, RegressionKind};

/// The accumulator for a regression aggregate call, or `None` when it is not one.
pub(super) fn accumulator_for(function: &FunctionCall) -> Option<RegressionAccumulator> {
    let id = functions::function(&function.name)?.id;
    let kind = match id {
        FunctionId::Corr => RegressionKind::Corr,
        FunctionId::CovarPop => RegressionKind::CovarPop,
        FunctionId::CovarSamp => RegressionKind::CovarSamp,
        FunctionId::RegrCount => RegressionKind::Count,
        FunctionId::RegrSlope => RegressionKind::Slope,
        FunctionId::RegrIntercept => RegressionKind::Intercept,
        FunctionId::RegrR2 => RegressionKind::R2,
        FunctionId::RegrSxx => RegressionKind::Sxx,
        FunctionId::RegrSxy => RegressionKind::Sxy,
        FunctionId::RegrSyy => RegressionKind::Syy,
        FunctionId::RegrAvgx => RegressionKind::AvgX,
        FunctionId::RegrAvgy => RegressionKind::AvgY,
        _ => return None,
    };
    Some(RegressionAccumulator::new(kind))
}
