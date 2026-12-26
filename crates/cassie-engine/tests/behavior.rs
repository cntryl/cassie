//! Behavior of this crate through its public API.

#[path = "behavior/adaptive_promotion_evidence.rs"]
mod adaptive_promotion_evidence;
#[path = "behavior/aliases.rs"]
mod aliases;
#[path = "behavior/create_table_like.rs"]
mod create_table_like;
#[path = "behavior/database_scope.rs"]
mod database_scope;
#[path = "behavior/embedding_provider_controls.rs"]
mod embedding_provider_controls;
#[path = "behavior/planner_aggregates_sets.rs"]
mod planner_aggregates_sets;
#[path = "behavior/planner_commands.rs"]
mod planner_commands;
#[path = "behavior/planner_estimates.rs"]
mod planner_estimates;
#[path = "behavior/planner_indexes.rs"]
mod planner_indexes;
#[path = "behavior/planner_logical.rs"]
mod planner_logical;
#[path = "behavior/planner_physical.rs"]
mod planner_physical;
#[path = "behavior/planner_read_path_depth.rs"]
mod planner_read_path_depth;
#[path = "behavior/vector.rs"]
mod vector;
