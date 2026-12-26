//! Remaining PostgreSQL 18 `format()` syntax and error contracts for #803.

use super::{error_fields, run_script, wire, Step};

#[path = "string/format/semantics.rs"]
mod format_semantics;

#[path = "string/format/errors.rs"]
mod format_errors;
