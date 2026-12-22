//! Cache keys and SQL result-cache state shared with the engine.

mod execution_result;
mod identity;

pub use execution_result::{
    CacheBypassReason, CacheSettings, CacheStoreOutcome, ExecutionResultCache,
};
pub use identity::{
    hash_params, parameter_shape, DmlPlanIdentity, ExecutionMode, ExecutionResultCacheKey,
    ParameterShape, PlanCacheKey, ResultVersion,
};
