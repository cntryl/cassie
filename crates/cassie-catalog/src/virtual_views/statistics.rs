//! The columns of the statistics views. Cassie does not count what they report, so
//! a table or database has its row there and every counter reads as NULL.
use cassie_core::types::{DataType, ExtendedType, ObjectIdKind};

use crate::virtual_views::row::{bool, int, oid, text};

const TABLE_COUNTERS: &[&str] = &[
    "seq_scan",
    "last_seq_scan",
    "seq_tup_read",
    "idx_scan",
    "last_idx_scan",
    "idx_tup_fetch",
    "n_tup_ins",
    "n_tup_upd",
    "n_tup_del",
    "n_tup_hot_upd",
    "n_tup_newpage_upd",
    "n_live_tup",
    "n_dead_tup",
    "n_mod_since_analyze",
    "n_ins_since_vacuum",
    "last_vacuum",
    "last_autovacuum",
    "last_analyze",
    "last_autoanalyze",
    "vacuum_count",
    "autovacuum_count",
    "analyze_count",
    "autoanalyze_count",
    "total_vacuum_time",
    "total_autovacuum_time",
    "total_analyze_time",
    "total_autoanalyze_time",
    "stats_reset",
];

const BLOCK_COUNTERS: &[&str] = &[
    "heap_blks_read",
    "heap_blks_hit",
    "idx_blks_read",
    "idx_blks_hit",
    "toast_blks_read",
    "toast_blks_hit",
    "tidx_blks_read",
    "tidx_blks_hit",
    "stats_reset",
];

const DATABASE_COUNTERS: &[&str] = &[
    "xact_commit",
    "xact_rollback",
    "blks_read",
    "blks_hit",
    "tup_returned",
    "tup_fetched",
    "tup_inserted",
    "tup_updated",
    "tup_deleted",
    "conflicts",
    "temp_files",
    "temp_bytes",
    "deadlocks",
    "checksum_failures",
    "checksum_last_failure",
    "blk_read_time",
    "blk_write_time",
    "session_time",
    "active_time",
    "idle_in_transaction_time",
    "sessions",
    "sessions_abandoned",
    "sessions_fatal",
    "sessions_killed",
    "parallel_workers_to_launch",
    "parallel_workers_launched",
    "stats_reset",
];

/// The tables that a view of PostgreSQL's table statistics lists.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tables {
    /// Those outside the system schemas. Cassie lists no table of its own, so the
    /// view of all tables has the same rows.
    User,
    /// Those of the system schemas, of which there is none.
    System,
}

/// Which tables the statistics view `name` lists; `None` for another relation.
#[must_use]
pub fn tables(name: &str) -> Option<Tables> {
    match name {
        "pg_catalog.pg_stat_all_tables"
        | "pg_catalog.pg_stat_user_tables"
        | "pg_catalog.pg_statio_all_tables"
        | "pg_catalog.pg_statio_user_tables" => Some(Tables::User),
        "pg_catalog.pg_stat_sys_tables" | "pg_catalog.pg_statio_sys_tables" => Some(Tables::System),
        _ => None,
    }
}

#[must_use]
pub fn schema(name: &str) -> Option<Vec<(String, DataType)>> {
    let columns = match name {
        "pg_catalog.pg_locks" => locks(),
        "pg_catalog.pg_stat_database" => {
            let mut columns = vec![oid("datid"), named("datname"), int("numbackends")];
            columns.extend(DATABASE_COUNTERS.iter().map(|name| counter(name)));
            columns
        }
        _ => {
            tables(name)?;
            let counters = if name.contains("statio") {
                BLOCK_COUNTERS
            } else {
                TABLE_COUNTERS
            };
            let mut columns = vec![oid("relid"), named("schemaname"), named("relname")];
            columns.extend(counters.iter().map(|name| counter(name)));
            columns
        }
    };
    Some(columns)
}

fn locks() -> Vec<(String, DataType)> {
    vec![
        text("locktype"),
        oid("database"),
        oid("relation"),
        int("page"),
        ("tuple".to_owned(), DataType::SmallInt),
        text("virtualxid"),
        text("transactionid"),
        oid("classid"),
        oid("objid"),
        ("objsubid".to_owned(), DataType::SmallInt),
        text("virtualtransaction"),
        int("pid"),
        text("mode"),
        bool("granted"),
        bool("fastpath"),
        ("waitstart".to_owned(), timestamp()),
    ]
}

fn named(name: &str) -> (String, DataType) {
    (name.to_owned(), DataType::Name)
}

fn timestamp() -> DataType {
    DataType::Extended(ExtendedType::TimestampTz { precision: None })
}

fn counter(name: &str) -> (String, DataType) {
    let data_type =
        if name.starts_with("last_") || matches!(name, "stats_reset" | "checksum_last_failure") {
            timestamp()
        } else if name.ends_with("_time") {
            DataType::Float
        } else {
            DataType::BigInt
        };
    (name.to_owned(), data_type)
}

/// The columns of `pg_rewrite`.
#[must_use]
pub fn rewrite_schema() -> Vec<(String, DataType)> {
    let code = DataType::Char { length: Some(1) };
    vec![
        oid("oid"),
        named("rulename"),
        ("ev_class".to_owned(), DataType::ObjectId(ObjectIdKind::Oid)),
        ("ev_type".to_owned(), code.clone()),
        ("ev_enabled".to_owned(), code),
        bool("is_instead"),
        text("ev_qual"),
        text("ev_action"),
    ]
}
