use std::fmt::Write as _;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_core::request::RequestMemory;
use cassie_core::types::{
    extended::numeric::{self, Numeric},
    typed::TypedValue,
};
use cassie_runtime::controls::{QueryCancellationHandle, StatementWorkCounts};
use cassie_runtime::QueryResult;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::fixture_dir::FixtureDir;

const INSERT_BATCH: usize = 250;

pub(super) fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            write!(out, "{byte:02x}").expect("write to String");
            out
        })
}

pub(super) fn select(
    mut workloads: Vec<Workload>,
    filter: Option<&str>,
) -> Result<Vec<Workload>, &'static str> {
    if let Some(filter) = filter {
        if filter.trim().is_empty() {
            return Err("BENCH_APPLICATION_FILTER cannot be blank");
        }
        for workload in &mut workloads {
            workload
                .queries
                .retain(|query| format!("{}/{}", workload.name, query.name).contains(filter));
        }
    }
    workloads.retain(|workload| !workload.queries.is_empty());
    if workloads.is_empty() {
        return Err("no application queries match the filter");
    }
    Ok(workloads)
}

#[derive(Deserialize)]
pub(super) struct Workload {
    pub(super) name: String,
    tables: Vec<Table>,
    pub(super) queries: Vec<Query>,
}

#[derive(Deserialize)]
struct Table {
    name: String,
    columns: String,
    rows: Vec<Vec<Cell>>,
    indexes: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct Query {
    pub(super) name: String,
    pub(super) sql: String,
    expected: Vec<Vec<Cell>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Cell {
    Null,
    Integer(i64),
    Text(String),
}

impl Cell {
    fn literal(&self, sql: &mut String) {
        match self {
            Self::Null => sql.push_str("NULL"),
            Self::Integer(value) => write!(sql, "{value}").expect("write to String"),
            Self::Text(value) => {
                sql.push('\'');
                for ch in value.chars() {
                    sql.push(ch);
                    if ch == '\'' {
                        sql.push(ch);
                    }
                }
                sql.push('\'');
            }
        }
    }

    fn matches(&self, actual: &Value, type_oid: i64) -> bool {
        match (self, actual) {
            (Self::Null, Value::Null) => true,
            (Self::Integer(expected), Value::Int64(value)) => value == expected,
            (Self::Integer(expected), Value::Typed(TypedValue::Numeric(value))) => {
                *value == Numeric::from_i64(*expected)
            }
            // The public result builder renders NUMERIC columns as text.
            (Self::Integer(expected), Value::String(value)) if type_oid == 1700 => {
                numeric::parse_text(value)
                    .is_ok_and(|actual| actual == Numeric::from_i64(*expected))
            }
            (Self::Text(expected), Value::String(value)) => value == expected,
            _ => false,
        }
    }

    /// Whether a pgwire text cell holds this value. Integers compare as
    /// numbers, so `NUMERIC` text such as `12.00` matches `12`.
    fn matches_text(&self, actual: Option<&str>) -> bool {
        match (self, actual) {
            (Self::Null, None) => true,
            (Self::Integer(expected), Some(text)) => {
                // A zero fraction is the same integer: `12.00` is `12`.
                let whole = text
                    .split_once('.')
                    .filter(|(_, fraction)| fraction.bytes().all(|digit| digit == b'0'))
                    .map_or(text, |(whole, _)| whole);
                whole == expected.to_string()
            }
            (Self::Text(expected), Some(text)) => text == expected,
            _ => false,
        }
    }
}

impl Query {
    /// Checks the text rows a pgwire client received.
    pub(super) fn verify_text(&self, rows: &[Vec<Option<String>>]) -> Result<(), String> {
        if rows.len() != self.expected.len() {
            return Err(format!(
                "{} expected {} rows over pgwire, got {}",
                self.name,
                self.expected.len(),
                rows.len()
            ));
        }
        for (index, (actual, expected)) in rows.iter().zip(&self.expected).enumerate() {
            if actual.len() != expected.len()
                || expected
                    .iter()
                    .zip(actual)
                    .any(|(cell, value)| !cell.matches_text(value.as_deref()))
            {
                return Err(format!(
                    "{} pgwire row {} expected {expected:?}, got {actual:?}",
                    self.name,
                    index + 1
                ));
            }
        }
        Ok(())
    }

    pub(super) fn verify(&self, result: &QueryResult) -> Result<(), String> {
        let width = match self.expected.first() {
            Some(row) => row.len(),
            None => match self.name.as_str() {
                "permission_ungranted" | "user_without_membership" => 2,
                "unbalanced_journals" => 1,
                _ => return Err(format!("{} has no defined result shape", self.name)),
            },
        };
        if !result.returns_rows()
            || result.columns().len() != width
            || result.row_count() != self.expected.len()
        {
            return Err(format!(
                "{} expected {} rows of width {width}, got {} rows of width {} ({})",
                self.name,
                self.expected.len(),
                result.row_count(),
                result.columns().len(),
                result.command()
            ));
        }
        for (index, (actual, expected)) in result.rows().iter().zip(&self.expected).enumerate() {
            if actual.len() != width
                || expected.len() != width
                || expected
                    .iter()
                    .zip(actual)
                    .zip(result.columns())
                    .any(|((cell, value), column)| !cell.matches(value, column.type_oid))
            {
                return Err(format!(
                    "{} row {} expected {expected:?}, got {actual:?}",
                    self.name,
                    index + 1
                ));
            }
        }
        Ok(())
    }
}

pub struct Database {
    pub(super) cassie: Cassie,
    session: CassieSession,
    config: CassieRuntimeConfig,
    schema: String,
    _cleanup: Option<FixtureDir>,
}

impl Database {
    pub(super) fn seed(workload: &Workload, storage_mode: &str, budget_bytes: usize) -> Self {
        Self::seed_with_shared_budget(workload, storage_mode, budget_bytes, None)
    }

    pub(super) fn seed_with_shared_budget(
        workload: &Workload,
        storage_mode: &str,
        budget_bytes: usize,
        shared: Option<std::num::NonZeroUsize>,
    ) -> Self {
        let path = (storage_mode == "local").then(|| {
            std::env::temp_dir().join(format!("cassie-application-{}", uuid::Uuid::new_v4()))
        });
        let cleanup = path.as_ref().map(|path| FixtureDir::new(path.clone()));
        let mut config = CassieRuntimeConfig::default();
        config.limits.query_memory_budget_bytes = budget_bytes;
        config.limits.shared_query_memory_budget_bytes = shared;
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        // A fresh secret per run authenticates the optional pgwire client.
        config.password = uuid::Uuid::new_v4().simple().to_string();
        let cassie = match path {
            Some(path) => Cassie::new_local_with_data_dir_and_config(&path, config.clone()),
            None => Cassie::new_in_memory_with_config(config.clone()),
        }
        .expect("open application benchmark database");
        cassie
            .startup()
            .expect("start application benchmark database");
        let limits = cassie.runtime().limits();
        assert!(!limits.execution_result_cache_enabled.is_enabled());
        assert_eq!(limits.query_memory_budget_bytes, budget_bytes);
        let session = cassie.create_session("root", None);
        let db = Self {
            cassie,
            session,
            config,
            schema: identifier(&format!("{}_relational", workload.name)),
            _cleanup: cleanup,
        };
        db.execute(&format!("CREATE SCHEMA {}", db.schema));
        db.execute(&format!("SET search_path TO {}", db.schema));
        for table in &workload.tables {
            let name = identifier(&table.name);
            db.execute(&format!("CREATE TABLE {name} ({})", table.columns));
        }
        for table in &workload.tables {
            for index in &table.indexes {
                db.execute(index);
            }
        }
        for table in &workload.tables {
            db.insert(table);
        }
        for table in &workload.tables {
            let count = db.execute(&format!("SELECT COUNT(*) FROM {}", identifier(&table.name)));
            assert_eq!(
                count.rows(),
                &[vec![Value::Int64(
                    i64::try_from(table.rows.len()).expect("row count")
                )]],
                "{} row count",
                table.name
            );
        }
        db
    }

    fn insert(&self, table: &Table) {
        let prefix = format!("INSERT INTO {} VALUES ", identifier(&table.name));
        for batch in table.rows.chunks(INSERT_BATCH) {
            let mut sql = prefix.clone();
            for (position, row) in batch.iter().enumerate() {
                if position > 0 {
                    sql.push(',');
                }
                sql.push('(');
                for (column, cell) in row.iter().enumerate() {
                    if column > 0 {
                        sql.push(',');
                    }
                    cell.literal(&mut sql);
                }
                sql.push(')');
            }
            self.execute(&sql);
        }
    }

    pub(super) fn config(&self) -> &CassieRuntimeConfig {
        &self.config
    }

    /// The quoted schema every workload table lives in.
    pub(super) fn schema(&self) -> &str {
        &self.schema
    }

    pub(super) fn session(&self) -> &CassieSession {
        &self.session
    }

    pub(super) fn execute(&self, sql: &str) -> QueryResult {
        self.cassie
            .execute_sql(self.session(), sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    /// Returns the result and the memory owner for the application diagnostic.
    ///
    /// # Panics
    /// Panics if the fixture query fails.
    #[must_use]
    pub fn request(&self, sql: &str) -> (QueryResult, RequestMemory) {
        self.cassie
            .execute_sql_with_cancellation_converted(
                &self.session,
                sql,
                vec![],
                &QueryCancellationHandle::new(),
                |result, controls| Ok((result, controls.request_memory().clone())),
            )
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    /// Also returns the general statement work counters for an untimed request.
    ///
    /// # Panics
    /// Panics if the fixture query fails.
    #[must_use]
    pub fn observed_request(&self, sql: &str) -> (QueryResult, RequestMemory, StatementWorkCounts) {
        self.cassie
            .execute_sql_with_cancellation_converted(
                &self.session,
                sql,
                vec![],
                &QueryCancellationHandle::new(),
                |result, controls| {
                    Ok((
                        result,
                        controls.request_memory().clone(),
                        controls.statement_work().counts(),
                    ))
                },
            )
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    }

    pub(super) fn explain(&self, sql: &str) -> serde_json::Value {
        let explain = format!("EXPLAIN {sql}");
        self.cassie
            .explain_sql_with_cancellation_converted(
                &self.session,
                &explain,
                vec![],
                &QueryCancellationHandle::new(),
                |output, _| {
                    assert!(
                        output.plan().analyze().is_none(),
                        "expected a planned-only receipt"
                    );
                    Ok(serde_json::to_value(output.plan()).expect("serializable query plan"))
                },
            )
            .unwrap_or_else(|error| panic!("{explain}: {error}"))
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        self.cassie.shutdown();
    }
}

fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
