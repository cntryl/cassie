//! #2068. Vary the target batch and the number of unrelated tables independently.
//! The timed window contains one autocommit statement. Preparing the next sample
//! and validating the resulting table happen outside that window.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};

#[derive(Clone, Copy)]
enum Write {
    Insert,
    InsertSelect,
    Delete,
    Update,
}

impl Write {
    fn name(self) -> &'static str {
        match self {
            Self::Insert => "mutation_catalog_insert",
            Self::InsertSelect => "mutation_catalog_insert_select",
            Self::Delete => "mutation_catalog_delete",
            Self::Update => "mutation_catalog_update",
        }
    }

    fn sql(self, rows: usize) -> String {
        match self {
            Self::Insert => {
                let mut sql = String::from("INSERT INTO target VALUES (1, 0)");
                for id in 2..=rows {
                    write!(sql, ", ({id}, 0)").expect("write VALUES");
                }
                sql
            }
            Self::InsertSelect => {
                format!("INSERT INTO target SELECT i, 0 FROM generate_series(1, {rows}) AS g(i)")
            }
            Self::Delete => format!("DELETE FROM target WHERE id <= {rows}"),
            Self::Update => "UPDATE target SET v = v + 1 WHERE id = 1".to_owned(),
        }
    }

    fn tag(self, rows: usize) -> String {
        match self {
            Self::Insert | Self::InsertSelect => format!("INSERT 0 {rows}"),
            Self::Delete => format!("DELETE {rows}"),
            Self::Update => "UPDATE 1".to_owned(),
        }
    }
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
}

impl Fixture {
    fn open(tables: usize) -> Self {
        let mut config = CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        config.storage_memory_budget_bytes = Some(2 * 1024 * 1024 * 1024);
        config.storage_memtable_size_bytes = Some(512 * 1024 * 1024);
        let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
        cassie.startup().expect("start fixture");
        let session = cassie.create_session("benchmark", None);
        let fixture = Self { cassie, session };
        fixture.execute("CREATE TABLE target (id INT NOT NULL, v INT NOT NULL)");
        // Keep the representative 100k source separate from the writable keys.
        for range in super::workloads::bench_document_write_batch_ranges(super::FIXTURE_ROWS) {
            let count = range.len();
            let documents = range
                .map(|ordinal| {
                    let id = ordinal + 1_001;
                    (
                        Some(format!("catalog-{id}")),
                        serde_json::json!({"id": id, "v": 0}),
                    )
                })
                .collect();
            let written = fixture
                .cassie
                .midge
                .put_fresh_documents("target", documents)
                .expect("seed the representative mutation fixture");
            assert_eq!(written.len(), count);
        }
        // The fresh loader cannot maintain secondary indexes, including a
        // primary key's backing index. Build it only after the full load.
        let metadata = fixture
            .cassie
            .midge
            .projection_metadata("target")
            .expect("read target projection metadata")
            .expect("published target row count");
        assert_eq!(
            metadata.hashes.rows.row_count,
            u64::try_from(super::FIXTURE_ROWS).expect("fixture row count")
        );
        fixture.execute("ALTER TABLE target ADD PRIMARY KEY (id)");
        for id in 1..tables {
            fixture.execute(&format!(
                "CREATE TABLE other_{id} (id INT PRIMARY KEY, v INT NOT NULL)"
            ));
        }
        fixture
    }

    fn execute(&self, sql: &str) -> cassie_runtime::QueryResult {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .expect("catalog write fixture")
    }

    fn reset(&self, operation: Write, rows: usize) {
        self.execute("DELETE FROM target WHERE id <= 1000");
        if matches!(operation, Write::Delete | Write::Update) {
            self.execute(&Write::InsertSelect.sql(rows));
        }
    }

    fn check(&self, operation: Write, rows: usize) {
        let result = self.execute("SELECT id, v FROM target WHERE id <= 1000 ORDER BY id");
        if matches!(operation, Write::Delete) {
            assert_eq!(result.rows(), &[] as &[Vec<Value>]);
            return;
        }
        let value = i64::from(matches!(operation, Write::Update));
        assert_eq!(result.rows().len(), rows);
        for (index, row) in result.rows().iter().enumerate() {
            let id = i64::try_from(index + 1).expect("fixture ID");
            assert_eq!(row, &[Value::Int64(id), Value::Int64(value)]);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cassie.shutdown();
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for tables in [1, 200, 900] {
        let mut fixture = None;
        for rows in [1, 100, 1_000] {
            for operation in [
                Write::Insert,
                Write::InsertSelect,
                Write::Delete,
                Write::Update,
            ] {
                if matches!(operation, Write::Update) && (rows != 1 || tables == 200)
                    || tables == 900 && (rows != 1 || matches!(operation, Write::InsertSelect))
                {
                    continue;
                }
                let scale = format!("{tables}-tables-{rows}-rows");
                let case = StressCase::new(operation.name(), &scale).runtime_contract(
                    FixtureDeclaration::new(
                        FixtureClass::Representative,
                        super::FIXTURE_ROWS,
                        format!("tier3_system_query/mutation_catalog/{scale}"),
                    ),
                    OperationUnit::Row,
                );
                if !runner.is_enabled(&case) {
                    continue;
                }
                let started = Instant::now();
                let db = fixture.get_or_insert_with(|| Fixture::open(tables));
                let sql = operation.sql(rows);
                let tag = operation.tag(rows);
                db.reset(operation, rows);
                assert_eq!(db.execute(&sql).command(), tag);
                db.check(operation, rows);
                let cassie = db.cassie.clone();
                let case = case
                    .metadata("setup_time_ns", started.elapsed().as_nanos().to_string())
                    .metadata("result_cardinality", rows.to_string())
                    .parameter("fixture_storage_mode", "memory")
                    .parameter("tables", tables.to_string())
                    .parameter("rows_per_statement", rows.to_string())
                    .preflight_evidence("mutation", "none")
                    .runtime_evidence(move || cassie.metrics());
                runner.measure_batch_with_setup(
                    case,
                    u64::try_from(rows).expect("fixture cardinality"),
                    || db.reset(operation, rows),
                    |()| {
                        assert_eq!(db.execute(&sql).command(), tag);
                        rows
                    },
                );
                db.check(operation, rows);
            }
        }
    }
}

/// A fixed request window for an external instruction counter. With
/// `BENCH_MUTATION_CATALOG_HANDSHAKE=1` the controller sends one byte after
/// each marker, so it can sample the process before the query and before exit.
pub(super) fn profile() -> bool {
    let Ok(selector) = std::env::var("BENCH_MUTATION_CATALOG_PROFILE") else {
        return false;
    };
    let (operation, tables) = selector.split_once('/').expect("operation/tables");
    let operation = match operation {
        "insert" => Write::Insert,
        "update" => Write::Update,
        "delete" => Write::Delete,
        _ => panic!("expected insert, update or delete"),
    };
    let tables = match tables {
        "1" => 1,
        "900" => 900,
        _ => panic!("expected 1 or 900 tables"),
    };
    let db = Fixture::open(tables);
    let sql = operation.sql(1);
    let tag = operation.tag(1);
    db.reset(operation, 1);
    assert_eq!(db.execute(&sql).command(), tag);
    db.check(operation, 1);
    db.reset(operation, 1);
    println!(
        "mutation_catalog_ready={selector} pid={}",
        std::process::id()
    );
    let handshake = std::env::var("BENCH_MUTATION_CATALOG_HANDSHAKE").as_deref() == Ok("1");
    acknowledge_marker(handshake);
    let result = db.execute(&sql);
    println!("mutation_catalog_complete={selector} requests=1");
    acknowledge_marker(handshake);
    assert_eq!(result.command(), tag);
    db.check(operation, 1);
    true
}

fn acknowledge_marker(handshake: bool) {
    std::io::stdout().flush().expect("profile marker");
    if handshake {
        std::io::stdin()
            .read_exact(&mut [0])
            .expect("profile controller acknowledgment");
    }
}
