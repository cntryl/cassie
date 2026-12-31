//! Statement shapes that each isolate one executor mechanism, over tables at
//! two scales.
//!
//! Every shape is a complete statement through `Cassie::execute_sql`, so it
//! measures the path the planner actually picks, but the data and SQL are
//! chosen so one mechanism does the row work:
//!
//! - `scan_filter_aggregate`: heap lane scan, integer filter, `SUM`/`COUNT`;
//! - `case_aggregate`: per-row `CASE` with text `IN`/`=` and integer arithmetic;
//! - `date_filter_aggregate`: DATE lanes compared with a DATE literal;
//! - `hash_join_group`: fact-to-dimension hash join and `GROUP BY`;
//! - `index_join_distinct`: an indexed join chain, then `DISTINCT` and `ORDER BY`;
//! - `json_extract_1_field`, `json_extract_10_fields`: text fields of a 4 KB JSONB
//!   document in each row;
//! - `index_rows`: an index range, then the row of every entry;
//! - `point_lookup`: one primary-key row, the fixed cost of a statement.
//!
//! Row shapes report rows of work per statement, so the 512-row and 2,048-row scales
//! give the cost per row (slope) and the fixed cost per statement
//! (intercept). Each answer is checked once against values computed here.

use cassie_core::types::extended::numeric::{self, Numeric};
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;
use cassie_engine::app::{Cassie, CassieSession};
use cassie_engine::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};

const INSERT_BATCH: usize = 500;
/// Keeps an insert of 4 KB documents below the limit on SQL text.
const DOCUMENT_BATCH: usize = 128;
/// The query budget of the PostgreSQL comparison's smallest profile.
const QUERY_BUDGET_BYTES: usize = 64 * 1024 * 1024;
const KINDS: [&str; 4] = ["a", "b", "c", "d"];
const DIMENSIONS: usize = 64;
const CATEGORIES: usize = 8;
const DOCUMENT_FIELDS: usize = 64;
/// Hops whose `link2` rows `index_rows` reads.
const INDEX_HOPS: usize = 8;
/// Days before 2025-07-01 in 2025.
const FIRST_HALF_DAYS: usize = 181;

/// One table scale.
#[derive(Clone, Copy)]
pub struct Scale {
    pub name: &'static str,
    pub rows: usize,
    /// Links from the chain's start, and onward links per hop.
    fan_out: (usize, usize),
}

pub const SCALES: [Scale; 2] = [
    Scale {
        name: "512",
        rows: 512,
        fan_out: (8, 8),
    },
    Scale {
        name: "2k",
        rows: 2_048,
        fan_out: (32, 16),
    },
];

/// The measured shapes, with whether each reports rows (else statements).
pub const SHAPES: [(&str, bool); 9] = [
    ("scan_filter_aggregate", true),
    ("case_aggregate", true),
    ("date_filter_aggregate", true),
    ("hash_join_group", true),
    ("index_join_distinct", true),
    ("json_extract_1_field", true),
    ("json_extract_10_fields", true),
    ("index_rows", true),
    ("point_lookup", false),
];

pub struct Fixture {
    pub cassie: Cassie,
    session: CassieSession,
    scale: Scale,
}

impl Fixture {
    pub fn seed(scale: Scale) -> Self {
        let mut config = CassieRuntimeConfig::default();
        // Never reuse rows: the result cache would skip the work under test.
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        config.limits.query_memory_budget_bytes = QUERY_BUDGET_BYTES;
        let cassie = Cassie::new_in_memory_with_config(config).expect("open memory database");
        cassie.startup().expect("start memory database");
        let session = cassie.create_session("root", None);
        let fixture = Self {
            cassie,
            session,
            scale,
        };
        fixture.load();
        fixture
    }

    fn execute(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, Vec::new())
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }

    fn load(&self) {
        for ddl in [
            "CREATE TABLE fact (id BIGINT PRIMARY KEY, k BIGINT, kind TEXT, amount BIGINT, \
             cost BIGINT, day DATE, dim_id BIGINT)",
            "CREATE TABLE dim (id BIGINT PRIMARY KEY, category TEXT)",
            "CREATE TABLE link1 (id BIGINT PRIMARY KEY, src BIGINT, dst BIGINT)",
            "CREATE TABLE link2 (id BIGINT PRIMARY KEY, src BIGINT, dst BIGINT)",
            "CREATE TABLE node (id BIGINT PRIMARY KEY, name TEXT)",
            "CREATE TABLE document (id BIGINT PRIMARY KEY, doc JSONB NOT NULL)",
            "CREATE INDEX link1_src_idx ON link1 (src)",
            "CREATE INDEX link2_src_idx ON link2 (src)",
        ] {
            self.execute(ddl);
        }
        let rows = self.scale.rows;
        self.insert("fact", (0..rows).map(fact_row));
        self.insert(
            "dim",
            (0..DIMENSIONS).map(|id| format!("({id}, 'cat{}')", id % CATEGORIES)),
        );
        self.insert(
            "node",
            (0..rows).map(|id| format!("({id}, 'node-{id:06}')")),
        );
        for first in (0..rows).step_by(DOCUMENT_BATCH) {
            let batch = first..rows.min(first + DOCUMENT_BATCH);
            self.insert("document", batch.map(document_row));
        }
        self.insert("link1", self.link1_rows().into_iter());
        self.insert("link2", self.link2_rows().into_iter());
    }

    fn insert(&self, table: &str, rows: impl Iterator<Item = String>) {
        let rows = rows.collect::<Vec<_>>();
        for batch in rows.chunks(INSERT_BATCH) {
            self.execute(&format!("INSERT INTO {table} VALUES {}", batch.join(",")));
        }
    }

    /// `src = 1` links to the first `start` hops; other sources fill the table.
    fn link1_rows(&self) -> Vec<String> {
        let (start, _) = self.scale.fan_out;
        let hops = self.hops();
        (0..self.scale.rows)
            .map(|id| {
                let (src, dst) = if id < start {
                    (1, id)
                } else {
                    (id / start + 1, (id * 7) % hops)
                };
                format!("({id}, {src}, {dst})")
            })
            .collect()
    }

    /// Hop `h` links to nodes `h * onward .. (h + 1) * onward`.
    fn link2_rows(&self) -> Vec<String> {
        let (_, onward) = self.scale.fan_out;
        (0..self.hops() * onward)
            .map(|id| format!("({id}, {}, {})", id / onward, id % self.scale.rows))
            .collect()
    }

    fn hops(&self) -> usize {
        self.scale.rows / self.scale.fan_out.1
    }

    /// The statement for a shape.
    pub fn sql(shape: &str) -> &'static str {
        match shape {
            "scan_filter_aggregate" => "SELECT SUM(amount), COUNT(*) FROM fact WHERE k >= 256",
            "case_aggregate" => {
                "SELECT SUM(CASE WHEN kind IN ('a', 'b') THEN amount - cost ELSE 0 END), \
                 SUM(CASE WHEN kind = 'c' THEN cost - amount ELSE 0 END), \
                 SUM(amount - cost) FROM fact"
            }
            "date_filter_aggregate" => {
                "SELECT SUM(amount), COUNT(*) FROM fact WHERE day < DATE '2025-07-01'"
            }
            "hash_join_group" => {
                "SELECT d.category, SUM(f.amount) FROM fact AS f \
                 JOIN dim AS d ON d.id = f.dim_id GROUP BY d.category ORDER BY d.category"
            }
            "index_join_distinct" => {
                "SELECT DISTINCT n.id, n.name FROM link1 AS l1 \
                 JOIN link2 AS l2 ON l2.src = l1.dst \
                 JOIN node AS n ON n.id = l2.dst \
                 WHERE l1.src = 1 ORDER BY n.id, n.name"
            }
            "json_extract_1_field" => "SELECT doc ->> 'f0' FROM document",
            "json_extract_10_fields" => {
                "SELECT doc ->> 'f0', doc ->> 'f1', doc ->> 'f2', doc ->> 'f3', \
                 doc ->> 'f4', doc ->> 'f5', doc ->> 'f6', doc ->> 'f7', \
                 doc ->> 'f8', doc ->> 'f9' FROM document"
            }
            "index_rows" => "SELECT id, src, dst FROM link2 WHERE src < 8",
            "point_lookup" => "SELECT amount, kind FROM fact WHERE id = 42",
            other => panic!("unknown operator shape {other}"),
        }
    }

    /// Rows of work one statement of the shape does at this scale.
    pub fn work(&self, shape: &str) -> u64 {
        let (start, onward) = self.scale.fan_out;
        let rows = match shape {
            "index_join_distinct" => start * onward,
            "index_rows" => INDEX_HOPS * onward,
            "point_lookup" => 1,
            _ => self.scale.rows,
        };
        u64::try_from(rows).expect("work fits u64")
    }

    /// Runs the shape once, checks its answer and the access path it took,
    /// and returns that path's counters for the case record.
    ///
    /// # Panics
    /// Panics when the result differs from the generated data's answer, or
    /// when the statement did not use the mechanism the shape measures.
    pub fn check(&self, shape: &str) -> String {
        let before = self.cassie.runtime().snapshot();
        let rows = self.execute(Self::sql(shape));
        let after = self.cassie.runtime().snapshot();
        let expected = self.expected(shape);
        assert_eq!(rows.len(), expected.len(), "{shape} row count");
        for (row, expected) in rows.iter().zip(&expected) {
            assert_eq!(row.len(), expected.len(), "{shape} width");
            for (value, expected) in row.iter().zip(expected) {
                assert!(expected.matches(value), "{shape}: {expected:?} differs");
            }
        }
        let joins = after.joins.executions - before.joins.executions;
        let strategy = if joins > 0 {
            after.joins.last_strategy.as_str()
        } else {
            "none"
        };
        let seeks = after.read_paths.index_seek_scans - before.read_paths.index_seek_scans;
        let points = after.read_paths.point_lookup_scans - before.read_paths.point_lookup_scans;
        let ranges = after.read_paths.range_scans - before.read_paths.range_scans;
        let scanned =
            after.read_paths.collection_scan_rows - before.read_paths.collection_scan_rows;
        match shape {
            "index_join_distinct" => assert_eq!(strategy, "indexed_join_chain", "{shape} path"),
            "index_rows" => assert_eq!(ranges, 1, "{shape} reads an index range"),
            "point_lookup" => assert!(seeks + points > 0, "{shape} reads through the key"),
            "hash_join_group" => assert_ne!(strategy, "indexed_join_chain", "{shape} path"),
            // No index covers the scan shapes' filters or groups.
            _ => assert_eq!(seeks + points, 0, "{shape} scans the table"),
        }
        format!("join={strategy} index_seeks={seeks} range_scans={ranges} point_lookups={points} scanned_rows={scanned}")
    }

    fn expected(&self, shape: &str) -> Vec<Vec<Expected>> {
        let rows = 0..self.scale.rows;
        let sum = |filter: &dyn Fn(usize) -> bool, value: &dyn Fn(usize) -> i64| {
            rows.clone()
                .filter(|row| filter(*row))
                .map(value)
                .sum::<i64>()
        };
        let count = |filter: &dyn Fn(usize) -> bool| {
            i64::try_from(rows.clone().filter(|row| filter(*row)).count()).expect("count")
        };
        match shape {
            "scan_filter_aggregate" => vec![vec![
                Expected::Integer(sum(&|row| row >= 256, &amount)),
                Expected::Integer(count(&|row| row >= 256)),
            ]],
            "case_aggregate" => vec![vec![
                Expected::Integer(sum(&|row| row % 4 < 2, &|row| amount(row) - cost(row))),
                Expected::Integer(sum(&|row| row % 4 == 2, &|row| cost(row) - amount(row))),
                Expected::Integer(sum(&|_| true, &|row| amount(row) - cost(row))),
            ]],
            "date_filter_aggregate" => {
                let first_half = |row: usize| row % 365 < FIRST_HALF_DAYS;
                vec![vec![
                    Expected::Integer(sum(&first_half, &amount)),
                    Expected::Integer(count(&first_half)),
                ]]
            }
            "hash_join_group" => (0..CATEGORIES)
                .map(|category| {
                    let in_category = |row: usize| (row % DIMENSIONS) % CATEGORIES == category;
                    vec![
                        Expected::Text(format!("cat{category}")),
                        Expected::Integer(sum(&in_category, &amount)),
                    ]
                })
                .collect(),
            "index_join_distinct" => {
                let (start, onward) = self.scale.fan_out;
                (0..start * onward)
                    .map(|id| {
                        vec![
                            Expected::Integer(i64::try_from(id).expect("id")),
                            Expected::Text(format!("node-{id:06}")),
                        ]
                    })
                    .collect()
            }
            "index_rows" => {
                let (_, onward) = self.scale.fan_out;
                let integer = |n: usize| Expected::Integer(i64::try_from(n).expect("integer"));
                (0..INDEX_HOPS * onward)
                    .map(|id| {
                        vec![
                            integer(id),
                            integer(id / onward),
                            integer(id % self.scale.rows),
                        ]
                    })
                    .collect()
            }
            "json_extract_1_field" => self.document_fields(1),
            "json_extract_10_fields" => self.document_fields(10),
            "point_lookup" => vec![vec![
                Expected::Integer(amount(42)),
                Expected::Text(KINDS[42 % KINDS.len()].to_owned()),
            ]],
            other => panic!("unknown operator shape {other}"),
        }
    }

    fn document_fields(&self, fields: usize) -> Vec<Vec<Expected>> {
        (0..self.scale.rows)
            .map(|row| {
                (0..fields)
                    .map(|field| Expected::Text(document_field(row, field)))
                    .collect()
            })
            .collect()
    }

    pub fn run(&self, shape: &str) {
        std::hint::black_box(
            self.cassie
                .execute_sql(&self.session, Self::sql(shape), Vec::new())
                .unwrap_or_else(|error| panic!("{shape}: {error}")),
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cassie.shutdown();
    }
}

#[derive(Debug)]
enum Expected {
    Integer(i64),
    Text(String),
}

impl Expected {
    fn matches(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Integer(expected), Value::Int64(actual)) => actual == expected,
            (Self::Integer(expected), Value::Typed(TypedValue::Numeric(actual))) => {
                *actual == Numeric::from_i64(*expected)
            }
            (Self::Integer(expected), Value::String(text)) => {
                numeric::parse_text(text).is_ok_and(|actual| actual == Numeric::from_i64(*expected))
            }
            (Self::Text(expected), Value::String(actual)) => actual == expected,
            _ => false,
        }
    }
}

fn amount(row: usize) -> i64 {
    i64::try_from(row % 1_000).expect("amount")
}

fn cost(row: usize) -> i64 {
    i64::try_from(row % 37).expect("cost")
}

fn fact_row(row: usize) -> String {
    let day = chrono_day(row % 365);
    format!(
        "({row}, {row}, '{}', {}, {}, DATE '{day}', {})",
        KINDS[row % KINDS.len()],
        amount(row),
        cost(row),
        row % DIMENSIONS
    )
}

fn document_field(row: usize, field: usize) -> String {
    format!("{row:04}-{field:02}-").repeat(6)
}

fn document_row(row: usize) -> String {
    let fields = (0..DOCUMENT_FIELDS)
        .map(|field| format!("\"f{field}\": \"{}\"", document_field(row, field)))
        .collect::<Vec<_>>();
    format!("({row}, '{{{}}}')", fields.join(", "))
}

/// The calendar date `offset` days after 2025-01-01, as `YYYY-MM-DD`.
fn chrono_day(offset: usize) -> String {
    const MONTH_DAYS: [usize; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut day = offset;
    for (month, days) in MONTH_DAYS.iter().enumerate() {
        if day < *days {
            return format!("2025-{:02}-{:02}", month + 1, day + 1);
        }
        day -= days;
    }
    unreachable!("offset {offset} is within 2025")
}
