//! #1872. Reuse the first 250 sorted memberships of the committed RBAC
//! fixture. Profile mode isolates the smaller issue workloads and measures
//! statement and commit separately. The registered cases use 100k users.

use std::fmt::Write as _;
use std::time::Instant;

use cassie::app::{Cassie, CassieSession};
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::sql::ast::{CopyFormat, CopyStatement};
use cassie::types::Value;
use cassie_bench_support::performance_benchmarks::FixtureClass;
use cassie_bench_support::stress::{
    CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase,
};
use serde_json::json;

#[cfg(feature = "replay-benchmark-observation")]
#[path = "foreign_keys/wire.rs"]
mod wire;

const MEMBERSHIPS: usize = 250;
const GROUPS: usize = 96;
const FIXTURE: &str = include_str!("../tier3_application_queries/fixtures.json");

#[derive(Clone, Copy)]
enum Write {
    Insert,
    Copy,
    Jsonb,
}

impl Write {
    fn case(self) -> StressCase {
        let (name, scale) = match self {
            Self::Insert => ("mutation_fk_insert", "100k-rbac"),
            Self::Copy => ("mutation_fk_copy", "100k-rbac"),
            Self::Jsonb => ("mutation_fk_jsonb", "100k-jsonb"),
        };
        StressCase::new(name, scale).runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Representative,
                super::FIXTURE_ROWS,
                format!("tier3_system_query/{scale}"),
            ),
            OperationUnit::Row,
        )
    }
}

struct Fixture {
    cassie: Cassie,
    session: CassieSession,
    insert: String,
    csv: String,
    copy: CopyStatement,
    expected: Vec<Vec<Value>>,
    jsonb: bool,
}

impl Fixture {
    fn open(users: usize, jsonb: bool) -> Self {
        let config = CassieRuntimeConfig {
            storage_memory_budget_bytes: Some(2 * 1024 * 1024 * 1024),
            storage_memtable_size_bytes: Some(512 * 1024 * 1024),
            ..CassieRuntimeConfig::default()
        };
        Self::with_config(users, jsonb, config)
    }

    fn with_config(users: usize, jsonb: bool, mut config: CassieRuntimeConfig) -> Self {
        config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
        let cassie = Cassie::new_in_memory_with_config(config).expect("membership fixture");
        cassie.startup().expect("start membership fixture");
        let session = cassie.create_session("root", None);
        let source: serde_json::Value = serde_json::from_str(FIXTURE).expect("committed workload");
        let rbac = source
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "rbac")
            .unwrap();
        let table = rbac["tables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "rbac_memberships")
            .unwrap();
        let pairs = &table["rows"].as_array().unwrap()[..MEMBERSHIPS];
        let mut values = Vec::with_capacity(MEMBERSHIPS);
        let mut csv = String::new();
        let mut expected = Vec::with_capacity(MEMBERSHIPS);
        for row in pairs {
            let user = row[0].as_i64().expect("user ID");
            let group = row[1].as_i64().expect("group ID");
            let literal = if jsonb {
                format!("'{user}'")
            } else {
                user.to_string()
            };
            values.push(format!("({literal}, {group})"));
            writeln!(csv, "{user},{group}").expect("membership CSV");
            expected.push(vec![Value::Int64(user), Value::Int64(group)]);
        }
        let fixture = Self {
            cassie,
            session,
            insert: format!("INSERT INTO rbac_memberships VALUES {}", values.join(", ")),
            csv,
            copy: CopyStatement {
                table: "rbac_memberships".to_owned(),
                columns: Vec::new(),
                format: CopyFormat::Csv,
                header: false,
            },
            expected,
            jsonb,
        };
        let user_type = if jsonb { "JSONB" } else { "INTEGER" };
        fixture.sql(&format!(
            "CREATE TABLE rbac_users (id {user_type} NOT NULL, name TEXT NOT NULL)"
        ));
        for range in super::workloads::bench_document_write_batch_ranges(users) {
            let count = range.len();
            let docs = range
                .map(|ordinal| {
                    let id = ordinal + 1;
                    (
                        Some(format!("user-{id:06}")),
                        json!({"id": id, "name": format!("user-{id:06}")}),
                    )
                })
                .collect();
            let stored = fixture
                .cassie
                .midge
                .put_fresh_documents("rbac_users", docs)
                .expect("seed users before building the primary key");
            assert_eq!(stored.len(), count);
        }
        fixture.sql("ALTER TABLE rbac_users ADD PRIMARY KEY (id)");
        fixture.sql("CREATE TABLE rbac_groups (id INTEGER PRIMARY KEY, name TEXT NOT NULL)");
        let groups = (1..=GROUPS)
            .map(|id| format!("({id}, 'team-{id:03}')"))
            .collect::<Vec<_>>()
            .join(", ");
        fixture.sql(&format!("INSERT INTO rbac_groups VALUES {groups}"));
        fixture.sql(&format!(
            "CREATE TABLE rbac_memberships (user_id {user_type} NOT NULL REFERENCES rbac_users(id),              group_id INTEGER NOT NULL REFERENCES rbac_groups(id), PRIMARY KEY (user_id, group_id))"
        ));
        fixture.sql("CREATE INDEX rbac_memberships_group_idx ON rbac_memberships (group_id)");
        fixture
    }

    fn sql(&self, sql: &str) -> cassie_runtime::QueryResult {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("membership statement failed: {error}"))
    }

    fn write(&self, operation: Write) -> usize {
        match operation {
            Write::Insert | Write::Jsonb => {
                assert_eq!(self.sql(&self.insert).command(), "INSERT 0 250");
                MEMBERSHIPS
            }
            Write::Copy => self
                .cassie
                .copy_from_csv_stdin(&self.session, &self.copy, self.csv.as_bytes())
                .expect("copy memberships"),
        }
    }

    fn check(&self) {
        let sql = if self.jsonb {
            "SELECT user_id::text::int, group_id FROM rbac_memberships ORDER BY 1, 2"
        } else {
            "SELECT user_id, group_id FROM rbac_memberships ORDER BY 1, 2"
        };
        assert_eq!(self.sql(sql).rows(), self.expected);
        let runtime = self.cassie.runtime().snapshot();
        assert_eq!(runtime.query.current_accounted_memory_bytes, 0);
        assert_eq!(runtime.runtime.running_queries, 0);
    }

    fn reset(&self) {
        self.sql("DELETE FROM rbac_memberships");
    }

    fn preflight(&self, operation: Write) -> [usize; 4] {
        self.reset();
        let (count, work) = Cassie::observe_foreign_key_work(|| self.write(operation));
        assert_eq!(count, MEMBERSHIPS);
        self.check();
        assert_eq!(work[1], 0, "reserved keys must not scan a parent");
        assert_eq!(work[2], 0, "reserved keys must not decode parent rows");
        assert!(
            work[0] > 0 && work[0] <= 2 * (73 + 89),
            "distinct probes: {work:?}"
        );
        work
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cassie.shutdown();
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    let mut rbac = None;
    for operation in [Write::Insert, Write::Copy, Write::Jsonb] {
        let case = operation.case();
        if !runner.is_enabled(&case) {
            continue;
        }
        let setup = Instant::now();
        let jsonb = matches!(operation, Write::Jsonb);
        if jsonb {
            drop(rbac.take());
        }
        let db = rbac.get_or_insert_with(|| Fixture::open(super::FIXTURE_ROWS, jsonb));
        let [probes, scans, decoded, retained] = db.preflight(operation);
        let cassie = db.cassie.clone();
        let case = case
            .metadata("setup_time_ns", setup.elapsed().as_nanos().to_string())
            .metadata("result_cardinality", MEMBERSHIPS.to_string())
            .metadata("preflight_parent_probes", probes.to_string())
            .metadata("preflight_parent_scans", scans.to_string())
            .metadata("preflight_parent_rows_decoded", decoded.to_string())
            .metadata("preflight_retained_reference_bytes", retained.to_string())
            .parameter("fixture_storage_mode", "memory")
            .parameter("users", super::FIXTURE_ROWS.to_string())
            .parameter("memberships", MEMBERSHIPS.to_string())
            .preflight_evidence("unique_key_reservation", "none")
            .runtime_evidence(move || cassie.metrics());
        runner.measure_batch_with_setup(
            case,
            u64::try_from(MEMBERSHIPS).expect("statement size"),
            || db.reset(),
            |()| db.write(operation),
        );
        db.check();
    }
}

/// Smaller issue fixtures for a separate diagnostic. Gate acquisition is
/// included in each statement, and no worker queue is used in-process.
pub(super) fn profile() -> bool {
    let Ok(value) = std::env::var("BENCH_FK_RBAC_USERS") else {
        return false;
    };
    let users = value.parse::<usize>().expect("user count");
    assert!(matches!(users, 73 | 500 | 1500));
    if std::env::var("BENCH_FK_RBAC_PGWIRE").as_deref() == Ok("1") {
        #[cfg(feature = "replay-benchmark-observation")]
        super::workloads::runtime().block_on(wire::profile(users));
        #[cfg(not(feature = "replay-benchmark-observation"))]
        panic!("wire attribution requires --features replay-benchmark-observation");
        #[cfg(feature = "replay-benchmark-observation")]
        return true;
    }
    let db = Fixture::open(users, false);
    for (name, operation) in [("insert", Write::Insert), ("copy", Write::Copy)] {
        let work = db.preflight(operation);
        db.reset();
        db.sql("BEGIN");
        let start = Instant::now();
        assert_eq!(db.write(operation), MEMBERSHIPS);
        let staged = start.elapsed();
        let start = Instant::now();
        db.sql("COMMIT");
        let committed = start.elapsed();
        db.check();
        println!(
            "foreign_key_profile={}",
            json!({
                "users": users, "operation": name, "embedded": true,
                "probes": work[0], "parent_scans": work[1], "decoded_parent_rows": work[2],
                "retained_reference_bytes": work[3],
                "statement_ns": staged.as_nanos().to_string(), "commit_ns": committed.as_nanos().to_string(),
            })
        );
    }
    true
}
