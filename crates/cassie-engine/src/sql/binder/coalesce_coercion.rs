//! Supply engine-inferred expression types to binder-owned COALESCE policy.
use super::coalesce_results::ResultTypes;
use super::FunctionCall;

pub(super) fn coerce_function(function: &mut FunctionCall, scope: &ResultTypes) {
    let argument_types = function
        .args
        .iter()
        .map(|argument| scope.expression_type(argument))
        .collect::<Vec<_>>();
    cassie_binder::conditional::coerce_coalesce(
        function,
        &argument_types,
        scope.resolved_coalesce_domains(),
    );
}
