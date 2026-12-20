//! Join decisions over plain keys and bounds.
//!
//! Row payloads, expression trees and memory accounting stay with the engine;
//! these functions decide which key runs match and which run to advance next,
//! when an `EXISTS` target is irrelevant and how scalar subqueries are bounded.
pub mod merge_plan;
pub mod semi;
pub mod subquery_cardinality;
