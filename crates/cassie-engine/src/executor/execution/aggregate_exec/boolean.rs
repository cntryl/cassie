//! Engine lookup of the boolean aggregate family; the fold lives in `cassie-executor`.

use crate::sql::functions::{self, FunctionId};
use cassie_executor::aggregate::boolean::BooleanState;

/// The boolean fold for the aggregate `name`, or `None` when it is not `bool_and`/`bool_or`.
pub(super) fn state_for(name: &str) -> Option<BooleanState> {
    let all = match functions::function(name)?.id {
        FunctionId::BoolAnd => true,
        FunctionId::BoolOr => false,
        _ => return None,
    };
    Some(BooleanState::new(all))
}
