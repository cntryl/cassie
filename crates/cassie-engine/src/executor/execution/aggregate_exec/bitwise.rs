//! Engine lookup of the bitwise aggregate family; the fold lives in `cassie-executor`.

use crate::sql::ast::FunctionCall;
use crate::sql::functions::{self, FunctionId};
use cassie_executor::aggregate::bitwise::{BitwiseOperation, BitwiseState};

/// The bitwise fold for `function`, or `None` when it is not a bitwise aggregate.
pub(super) fn state_for(function: &FunctionCall) -> Option<BitwiseState> {
    let operation = match functions::function(&function.name)?.id {
        FunctionId::BitAnd => BitwiseOperation::And,
        FunctionId::BitOr => BitwiseOperation::Or,
        FunctionId::BitXor => BitwiseOperation::Xor,
        _ => return None,
    };
    Some(BitwiseState::new(operation))
}
