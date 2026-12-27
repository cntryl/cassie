//! Supply engine-inferred expression types to binder-owned COALESCE policy.
use super::coalesce_results::ResultTypes;
use super::FunctionCall;
use cassie_runtime::CassieError;

/// Gives the constants of `function` their type.
///
/// # Errors
/// Returns the error of a constant that is no value of the type, also when the
/// call never reads it.
pub(super) fn coerce_function(
    function: &mut FunctionCall,
    scope: &ResultTypes,
) -> Result<(), CassieError> {
    super::temporal_arrays::function(function, scope);
    cassie_binder::conditional::coerce_coalesce(
        function,
        scope.resolved_coalesce_domains(),
        |argument| scope.expression_type(argument),
    );
    if !function.name.eq_ignore_ascii_case("coalesce") {
        return Ok(());
    }
    for argument in &function.args {
        super::typed_constants::require_input(argument, scope)?;
    }
    Ok(())
}
