//! Selected transaction state laws exercised through independent wire sessions.

use super::support_pgwire as wire;
use super::support_pgwire_transaction_boundary::{run_boundary, run_cycle, run_script, Prefix};

#[path = "../protocol/transaction_boundaries/semantics.rs"]
mod transaction_boundaries_semantics;

#[path = "../joins/transaction_boundaries/errors.rs"]
mod transaction_boundaries_errors;

#[path = "../joins/transaction_boundaries/semantics.rs"]
mod joins_transaction_boundaries_semantics;

#[path = "../protocol/transaction_boundaries/errors.rs"]
mod protocol_transaction_boundaries_errors;

#[path = "../ddl/transaction_boundaries/errors.rs"]
mod ddl_transaction_boundaries_errors;

#[path = "../protocol/transaction_boundaries/transactions.rs"]
mod transaction_boundaries_transactions;

#[path = "../portals/transaction_boundaries/semantics.rs"]
mod portals_transaction_boundaries_semantics;

#[path = "../protocol/transaction_boundaries/nulls.rs"]
mod transaction_boundaries_nulls;

fn copy_cycle() -> Vec<Vec<u8>> {
    vec![
        wire::simple_query_frame("COPY wire_tx (n) FROM STDIN WITH (FORMAT csv)"),
        wire::copy_data_frame(b"2\n"),
        wire::copy_done_frame(),
    ]
}

#[path = "../copy/transaction_boundaries/semantics.rs"]
mod copy_transaction_boundaries_semantics;

#[path = "../copy/transaction_boundaries/transactions.rs"]
mod copy_transaction_boundaries_transactions;

#[path = "../copy/transaction_boundaries/errors.rs"]
mod copy_transaction_boundaries_errors;

#[path = "transaction_boundaries/errors.rs"]
mod transaction_boundaries_errors_cases;

#[path = "transaction_boundaries/resources.rs"]
mod transaction_boundaries_resources;

#[path = "transaction_boundaries/semantics.rs"]
mod transaction_boundaries_semantics_cases;
