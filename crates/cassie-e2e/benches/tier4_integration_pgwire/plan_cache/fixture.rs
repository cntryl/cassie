//! Locally seeded subset of the committed seed-42 application fixture.

use std::fmt::Write as _;

use cassie::Cassie;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio_postgres::SimpleQueryMessage;

const DATA: &[u8] = include_bytes!("../../tier3_application_queries/fixtures.json");
const INSERT_BATCH: usize = 250;
pub(super) const SEARCH_PATH: &str = "SET search_path TO rbac";

#[derive(Deserialize)]
struct Workload {
    name: String,
    tables: Vec<Table>,
    queries: Vec<Case>,
}

#[derive(Deserialize)]
struct Table {
    name: String,
    columns: String,
    rows: Vec<Vec<Cell>>,
    indexes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Cell {
    Integer(i64),
    Text(String),
    Null,
}

impl Cell {
    fn literal(&self) -> String {
        match self {
            Self::Integer(value) => value.to_string(),
            Self::Text(value) => format!("'{}'", value.replace('\'', "''")),
            Self::Null => "NULL".to_owned(),
        }
    }

    fn text(&self) -> Option<String> {
        match self {
            Self::Integer(value) => Some(value.to_string()),
            Self::Text(value) => Some(value.clone()),
            Self::Null => None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Case {
    pub(super) name: String,
    pub(super) sql: String,
    expected: Vec<Vec<Cell>>,
}

impl Case {
    pub(super) fn expected_rows(&self) -> usize {
        self.expected.len()
    }

    pub(super) fn verify(&self, messages: &[SimpleQueryMessage]) {
        let expected: Vec<Vec<_>> = self
            .expected
            .iter()
            .map(|row| row.iter().map(Cell::text).collect())
            .collect();
        assert_eq!(wire_rows(messages), expected, "{}", self.name);
    }
}

pub(super) fn wire_rows(messages: &[SimpleQueryMessage]) -> Vec<Vec<Option<String>>> {
    messages
        .iter()
        .filter_map(|message| match message {
            SimpleQueryMessage::Row(row) => Some(
                (0..row.len())
                    .map(|column| row.get(column).map(str::to_owned))
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

pub(super) fn sha256() -> String {
    Sha256::digest(DATA)
        .iter()
        .fold(String::with_capacity(64), |mut hash, byte| {
            write!(hash, "{byte:02x}").expect("append fixture hash byte");
            hash
        })
}

pub(super) fn seed(cassie: &Cassie) -> [Case; 2] {
    let workload = serde_json::from_slice::<Vec<Workload>>(DATA)
        .expect("decode committed application fixtures")
        .into_iter()
        .find(|workload| workload.name == "rbac")
        .expect("seed-42 RBAC fixture");
    let session = cassie.create_session("root", None);
    let execute = |sql: &str| {
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("load plan-cache benchmark fixture")
    };
    execute("CREATE SCHEMA rbac");
    execute(SEARCH_PATH);
    for table in &workload.tables {
        execute(&format!("CREATE TABLE {} ({})", table.name, table.columns));
    }
    for table in &workload.tables {
        for index in &table.indexes {
            execute(index);
        }
        for batch in table.rows.chunks(INSERT_BATCH) {
            let mut sql = format!("INSERT INTO {} VALUES ", table.name);
            for (position, row) in batch.iter().enumerate() {
                if position > 0 {
                    sql.push(',');
                }
                let values = row.iter().map(Cell::literal).collect::<Vec<_>>().join(", ");
                write!(sql, "({values})").expect("append fixture row");
            }
            let expected = u64::try_from(batch.len()).expect("fixture batch size fits u64");
            assert_eq!(execute(&sql).affected_rows(), expected);
        }
    }
    execute("CREATE TABLE projection_events (id INTEGER PRIMARY KEY, state TEXT NOT NULL)");

    let lookup = Case {
        name: "user_lookup".to_owned(),
        sql: "SELECT id, name FROM rbac_users WHERE id = 1 ORDER BY id, name".to_owned(),
        expected: vec![vec![Cell::Integer(1), Cell::Text("user-000001".to_owned())]],
    };
    let missing = workload
        .queries
        .into_iter()
        .find(|query| query.name == "user_without_membership")
        .expect("committed missing-membership oracle");
    [lookup, missing]
}
