//! Supply engine-inferred expression types to binder-owned COALESCE policy.
use super::coalesce_results::ResultTypes;
use super::FunctionCall;

pub(super) fn coerce_function(function: &mut FunctionCall, scope: &ResultTypes) {
    super::temporal_arrays::function(function, scope);
    cassie_binder::conditional::coerce_coalesce(
        function,
        scope.resolved_coalesce_domains(),
        |argument| scope.expression_type(argument),
    );
}
