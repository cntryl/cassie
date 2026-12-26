//! Residual PostgreSQL 18 string edge cases tracked by #803.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

#[path = "nulls.rs"]
mod nulls_cases;

#[path = "semantics.rs"]
mod semantics_cases;
