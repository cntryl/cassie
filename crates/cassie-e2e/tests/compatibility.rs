// compatibility: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;

#[path = "support/desktop_trace.rs"]
mod support_desktop_trace;
#[path = "support/pg_client_tools.rs"]
mod support_pg_client_tools;
#[path = "support/scalar_index_rebuild.rs"]
mod support_scalar_index_rebuild;
#[path = "support/unique_conflict.rs"]
mod support_unique_conflict;

#[path = "compatibility/mod.rs"]
mod compatibility;
#[path = "compatibility/clients/diesel/semantics.rs"]
mod compatibility_diesel;
#[path = "compatibility/clients/tokio_postgres/matrix/mod.rs"]
mod compatibility_matrix;
#[path = "compatibility/clients/sqlx/semantics.rs"]
mod compatibility_sqlx;
#[path = "compatibility/clients/desktop_traces/desktop_client_trace_replay.rs"]
mod desktop_client_trace_replay;
#[path = "compatibility/workspace.rs"]
mod workspace;
