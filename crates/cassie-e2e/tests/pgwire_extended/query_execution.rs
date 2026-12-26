//! Focused PostgreSQL 18 pgwire inventory gaps for #762, #796, #798, and #799.

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;

#[path = "subqueries/query/nulls.rs"]
mod query_nulls;

#[path = "subqueries/query/semantics.rs"]
mod query_semantics;

#[path = "types/arrays/query/metadata.rs"]
mod query_metadata;

#[path = "grammar/query/semantics.rs"]
mod grammar_query_semantics;

#[path = "patterns/query/parameters.rs"]
mod query_parameters;

#[path = "functions/math/query/metadata.rs"]
mod math_query_metadata;

#[path = "protocol/query/errors.rs"]
mod query_errors;

#[path = "grammar/query/metadata.rs"]
mod grammar_query_metadata;
