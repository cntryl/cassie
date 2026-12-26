//! PostgreSQL 18 mathematical operator grammar tracked by #813.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

#[path = "functions/math/math_operators.rs"]
mod math_operators;

#[path = "functions/math/cube_root.rs"]
mod cube_root;
