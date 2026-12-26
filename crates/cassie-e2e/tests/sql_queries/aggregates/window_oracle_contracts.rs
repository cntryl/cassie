//! PostgreSQL 18.6 residual aggregate and window interactions for #804 and #806.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

#[path = "../joins/aggregate_window_oracle/semantics.rs"]
mod aggregate_window_oracle_semantics;

#[path = "windows/aggregate_window_oracle/semantics.rs"]
mod windows_aggregate_window_oracle_semantics;

#[path = "windows/aggregate_window_oracle/nulls.rs"]
mod aggregate_window_oracle_nulls;
