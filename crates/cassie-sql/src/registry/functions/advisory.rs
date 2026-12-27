//! Advisory lock functions. They change the locks of the session: never folded or cached.
use super::{FunctionArity, FunctionId, FunctionReturnType, ScalarFunction};

const KEYS: FunctionArity = FunctionArity::Range { min: 1, max: 2 };

const fn waits(name: &'static str) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::AdvisoryWait,
        name,
        arity: KEYS,
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

const fn answers(name: &'static str) -> ScalarFunction {
    ScalarFunction {
        id: FunctionId::AdvisoryAnswer,
        name,
        arity: KEYS,
        return_type: FunctionReturnType::Boolean,
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

/// The functions with [`FunctionId::AdvisoryWait`] and
/// [`FunctionId::AdvisoryRelease`] return `void`.
pub(super) const FUNCTIONS: &[ScalarFunction] = &[
    waits("pg_advisory_lock"),
    waits("pg_advisory_lock_shared"),
    waits("pg_advisory_xact_lock"),
    waits("pg_advisory_xact_lock_shared"),
    ScalarFunction {
        id: FunctionId::AdvisoryRelease,
        name: "pg_advisory_unlock_all",
        arity: FunctionArity::Exact(0),
        return_type: FunctionReturnType::Text,
        is_aggregate: false,
        bypass_arity_validation: false,
    },
    answers("pg_try_advisory_lock"),
    answers("pg_try_advisory_lock_shared"),
    answers("pg_try_advisory_xact_lock"),
    answers("pg_try_advisory_xact_lock_shared"),
    answers("pg_advisory_unlock"),
    answers("pg_advisory_unlock_shared"),
];

/// Every spelling that the result cache must not share.
pub fn advisory_function_names() -> impl Iterator<Item = &'static str> {
    FUNCTIONS.iter().map(|function| function.name)
}
