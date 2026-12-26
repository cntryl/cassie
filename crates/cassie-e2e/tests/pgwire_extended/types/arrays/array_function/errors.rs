//! Residual PostgreSQL array search function behavior for #807.

use super::super::support_pgwire as wire;
use super::super::support_type_metadata_contract as fixture;

#[path = "null_search.rs"]
mod null_search;

#[path = "search_positions.rs"]
mod search_positions;
