//! PostgreSQL 18 query contracts that were missing from the focused owner suites.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

#[path = "../types/arrays/values_aggregate/nulls.rs"]
mod values_aggregate_nulls;
