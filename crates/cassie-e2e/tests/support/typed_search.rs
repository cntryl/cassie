//! A table with columns that a stored row holds in another form than SQL, and
//! the rows that conditions on them keep (#2410). The rows are the ones that
//! PostgreSQL 18.6 returns.

use std::collections::{BTreeMap, BTreeSet};

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

use crate::support_read_equivalence::sql;

const COLUMNS: &str = "k INT, g INT, body TEXT, v VECTOR(3), n NUMERIC(8,2), r REAL, d DATE, \
     ts TIMESTAMP, tz TIMESTAMPTZ, span INTERVAL, j JSONB, m mood, a INT[], c CHAR(3)[], p pair, u UUID";

const FIRST: &str = "2.5, 2.5, '2026-01-02', '2026-01-02 03:04:05', '2026-01-02 03:04:05+00', \
     '90 minutes', '{\"a\": 1}', 'sad', '{1,2}', '{ab,c}', '(1,2.5)', \
     '00000000-0000-0000-0000-000000000001'";
const SECOND: &str = "10, 10, '2025-01-01', '2025-01-01', '2025-01-01 00:00:00+00', '1 day', \
     '\"x\"', 'happy', '{10}', '{b}', '(2,10)', \
     '00000000-0000-0000-0000-000000000002'";
const THIRD: &str = "0.5, 0.1, '10000-01-01', '10000-01-01', '10000-01-01 00:00:00+00', \
     '2 hours', '1.5', 'ok', '{3,NULL}', '{10}', '(3,)', \
     '00000000-0000-0000-0000-000000000003'";
const NULLS: &str = "NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL";

/// The row without the word `alpha`, and the row of another group.
pub const UNMATCHED: i64 = 5;
pub const OTHER_GROUP: i64 = 6;

/// Conditions and the rows, by `k`, for which they hold.
pub const CONDITIONS: [(&str, &[i64]); 37] = [
    ("n > 1", &[1, 2, 5, 6]),
    ("n = 10.00", &[2]),
    ("n * 2 > 5", &[2]),
    ("n IN (0.5, 10)", &[2, 3]),
    ("n BETWEEN 1 AND 3", &[1, 5, 6]),
    ("n IS DISTINCT FROM 10", &[1, 3, 4, 5, 6]),
    ("coalesce(n, 99) > 9", &[2, 4]),
    ("CASE WHEN n > 1 THEN true ELSE false END", &[1, 2, 5, 6]),
    ("r > 2", &[1, 2, 5, 6]),
    ("d > '2025-06-01'", &[1, 3, 5, 6]),
    ("d + 1 > '2025-06-01'", &[1, 3, 5, 6]),
    ("d < '9999-01-01'", &[1, 2, 5, 6]),
    ("ts > '2025-06-01'", &[1, 3, 5, 6]),
    ("ts + INTERVAL '1 day' > '2026-01-03'", &[1, 3, 5, 6]),
    ("ts::date = '2026-01-02'", &[1, 5, 6]),
    ("tz + INTERVAL '1 day' > '2026-01-03'", &[1, 3, 5, 6]),
    ("span = '24 hours'", &[2]),
    ("span * 2 = '3 hours'", &[1, 5, 6]),
    ("j = '\"x\"'", &[2]),
    ("j > '1'", &[1, 3, 5, 6]),
    ("j @> '{\"a\": 1}'", &[1, 5, 6]),
    ("j::text = '1.5'", &[3]),
    ("m = 'sad'", &[1, 5, 6]),
    ("m > 'sad'", &[2, 3]),
    ("m IN ('ok', 'happy')", &[2, 3]),
    ("a = '{1,2}'", &[1, 5, 6]),
    ("a[1] > 2", &[2, 3]),
    ("10 = ANY(a)", &[2]),
    ("c[1] = 'ab'", &[1, 5, 6]),
    ("c = '{ab,c}'", &[1, 5, 6]),
    ("(p).a = 1", &[1, 5, 6]),
    ("(p).b > 2", &[1, 2, 5, 6]),
    ("p = '(1,2.5)'::pair", &[1, 5, 6]),
    ("u > '00000000-0000-0000-0000-000000000001'", &[2, 3]),
    ("k > 1", &[2, 3, 4, 5, 6]),
    ("n > 1 AND d > '2025-06-01'", &[1, 5, 6]),
    ("n > 1 OR m = 'ok'", &[1, 2, 3, 5, 6]),
];

/// Conditions that run a subquery on the table of [`create_marks`].
pub const SUBQUERIES: [(&str, &[i64]); 4] = [
    ("n > (SELECT max(low) FROM marks)", &[1, 2, 5, 6]),
    ("k IN (SELECT mark FROM marks)", &[1, 3]),
    ("EXISTS (SELECT 1 FROM marks WHERE mark = k)", &[1, 3]),
    (
        "NOT EXISTS (SELECT 1 FROM marks WHERE low > n)",
        &[1, 2, 4, 5, 6],
    ),
];

pub fn create_marks(cassie: &Cassie, session: &CassieSession) {
    for statement in [
        "CREATE TABLE marks (mark INT, low NUMERIC(8,2))",
        "INSERT INTO marks VALUES (1, 1), (3, 0.2)",
    ] {
        sql(cassie, session, statement);
    }
}

pub fn create_types(cassie: &Cassie, session: &CassieSession) {
    sql(
        cassie,
        session,
        "CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy')",
    );
    sql(cassie, session, "CREATE TYPE pair AS (a INT, b NUMERIC)");
}

/// One table with the six rows, and which `k` belongs to which row identity.
pub struct TypedTable {
    keys: BTreeMap<String, i64>,
}

impl TypedTable {
    pub fn create(cassie: &Cassie, session: &CassieSession, name: &str) -> Self {
        sql(cassie, session, &format!("CREATE TABLE {name} ({COLUMNS})"));
        for row in [
            format!("(1, 7, 'alpha beta', '[1,0,0]', {FIRST})"),
            format!("(2, 7, 'alpha', '[2,0,0]', {SECOND})"),
            format!("(3, 7, 'alpha alpha', '[3,0,0]', {THIRD})"),
            format!("(4, 7, 'alpha', '[4,0,0]', {NULLS})"),
            format!("({UNMATCHED}, 7, 'gamma', '[5,0,0]', {FIRST})"),
            format!("({OTHER_GROUP}, 8, 'alpha beta', '[6,0,0]', {FIRST})"),
        ] {
            sql(cassie, session, &format!("INSERT INTO {name} VALUES {row}"));
        }
        let keys = sql(cassie, session, &format!("SELECT _id, k FROM {name}"))
            .rows()
            .iter()
            .map(|row| {
                let id = row[0].as_str().expect("row identity").to_owned();
                (id, integer(&row[1]))
            })
            .collect();
        Self { keys }
    }

    /// The rows that `query`, whose first column is `_id`, finds, or its error.
    pub fn found(
        &self,
        cassie: &Cassie,
        session: &CassieSession,
        query: &str,
    ) -> Result<BTreeSet<i64>, String> {
        let result = cassie
            .execute_sql(session, query, vec![])
            .map_err(|error| error.to_string())?;
        Ok(result
            .rows()
            .iter()
            .map(|row| self.keys[row[0].as_str().expect("row identity")])
            .collect())
    }
}

fn integer(value: &Value) -> i64 {
    match value {
        Value::Int64(value) => *value,
        other => panic!("expected an integer, got {other:?}"),
    }
}

/// Runs each of `conditions` on every plan and describes the answers that differ
/// from PostgreSQL's. `{condition}` in a plan stands for the condition.
pub fn wrong_answers(
    cassie: &Cassie,
    session: &CassieSession,
    conditions: &[(&str, &[i64])],
    plans: &[(&TypedTable, String)],
) -> Vec<String> {
    let mut wrong = Vec::new();
    for (condition, rows) in conditions {
        for (table, plan) in plans {
            let expected = rows
                .iter()
                .copied()
                .filter(|key| *key != UNMATCHED || !plan.contains("search("))
                .filter(|key| *key != OTHER_GROUP || !plan.contains("g = 7"))
                .collect::<BTreeSet<_>>();
            let query = plan.replace("{condition}", condition);
            let found = table.found(cassie, session, &query);
            if found.as_ref() != Ok(&expected) {
                wrong.push(format!("{query}: {found:?} instead of {expected:?}"));
            }
        }
    }
    wrong
}
