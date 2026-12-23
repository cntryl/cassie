//! Ordinary SQL over small tables must fit a small query memory budget.
//!
//! Each case holds the budget at about 1 KiB for every stored row, so it fails when an
//! operator charges a query for much more than the rows it holds.

#[path = "support/sql.rs"]
mod support_sql;
#[path = "support/sql_fixture.rs"]
mod support_sql_fixture;

#[path = "support/temp_dirs.rs"]
mod support_temp_dirs;

#[path = "everyday_queries/fixture.rs"]
mod fixture;

#[path = "everyday_queries/default_limits.rs"]
mod default_limits;
#[path = "everyday_queries/documents.rs"]
mod documents;
#[path = "everyday_queries/full_memory.rs"]
mod full_memory;
#[path = "everyday_queries/reads.rs"]
mod reads;
#[path = "everyday_queries/stored_writes.rs"]
mod stored_writes;
#[path = "everyday_queries/unread_columns.rs"]
mod unread_columns;
#[path = "everyday_queries/writes.rs"]
mod writes;
