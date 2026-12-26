//! PostgreSQL 18 row-subquery and row-comparison pgwire semantics for #762/#800.

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;

#[path = "../ordering/row_subquery_wire_semantics/nulls.rs"]
mod row_subquery_wire_semantics_nulls;

#[path = "row_subquery_wire_semantics/nulls.rs"]
mod row_subquery_wire_semantics_nulls_cases;
