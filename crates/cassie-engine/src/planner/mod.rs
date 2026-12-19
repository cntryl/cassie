pub(crate) mod constant_sources;
pub(crate) mod cte_inlining;
pub(crate) mod lateral_filter;
pub mod logical;
pub mod optimizer;
pub mod physical;

pub use physical::{Operator, PhysicalPlan};
pub(crate) mod cte_reachability;
