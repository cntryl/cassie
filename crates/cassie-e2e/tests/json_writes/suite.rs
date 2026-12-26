use crate::support_sql::{data_dir, new_in_memory_cassie, use_local_storage};
use cassie::app::{Cassie, CassieSession};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;

fn with_json_database(test: impl FnOnce(&Cassie, &CassieSession)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        test(&cassie, &session);
        drop(session);
        drop(cassie);
    });
}

fn seed_valid_json_row(cassie: &Cassie, session: &CassieSession, table: &str) {
    cassie
        .execute_sql(
            session,
            &format!("CREATE TABLE {table} (id TEXT, doc JSON)"),
            vec![],
        )
        .expect("create table");
    cassie
        .execute_sql(
            session,
            &format!("INSERT INTO {table} (id, doc) VALUES ('valid', '{{\"a\":1}}')"),
            vec![],
        )
        .expect("insert valid JSON");
}

#[path = "contracts/semantics.rs"]
mod contracts_semantics;

#[path = "contracts/errors.rs"]
mod contracts_errors;

#[path = "contracts/nulls_distinguish_json_document_null_from_sql_null.rs"]
mod nulls_distinguish_json_document_null_from_sql_null;

#[path = "contracts/restart.rs"]
mod contracts_restart;

#[path = "contracts/nulls_apply_check_constraints_to_json_null_values.rs"]
mod nulls_apply_check_constraints_to_json_null_values;
