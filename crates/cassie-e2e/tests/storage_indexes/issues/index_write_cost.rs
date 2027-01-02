//! What one write costs in a vector index.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;
use cassie_storage::adapter::StorageFamily;
use cntryl_midge::{TransactionMode, WriteOptions};

/// Written into a stored membership entry, whose value Cassie leaves empty.
const UNTOUCHED: &[u8] = b"untouched";

fn ivfflat_table() -> SqlFixture {
    sql_fixture(
        "ivfflat-write-cost",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, label TEXT, e VECTOR(2))",
            "INSERT INTO t VALUES (1, 'a', '[1,0]'), (2, 'b', '[0,1]'), (3, 'c', '[1,1]')",
            "CREATE INDEX t_e ON t USING ivfflat (e vector_l2_ops) WITH (lists = 1)",
        ],
    )
}

/// The first stored membership entry of the index, as key and value.
fn first_membership(fixture: &SqlFixture) -> (Vec<u8>, Vec<u8>) {
    let collection = crate::support_sql::canonical_test_collection(&fixture.cassie, "t");
    let prefix = fixture
        .cassie
        .midge
        .ivfflat_membership_prefix_for_diagnostics(&collection, "e")
        .expect("membership prefix");
    fixture
        .cassie
        .midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("membership scan")
        .into_iter()
        .next()
        .expect("stored membership")
}

/// Marks one entry, so that a later rewrite of it shows.
fn mark_membership(fixture: &SqlFixture) -> Vec<u8> {
    let (key, _) = first_membership(fixture);
    let mut transaction = fixture
        .cassie
        .midge
        .data_tx(TransactionMode::ReadWrite)
        .expect("storage transaction");
    transaction
        .put(key.clone(), UNTOUCHED.to_vec(), None)
        .expect("mark the entry");
    transaction
        .commit(WriteOptions::strict())
        .expect("commit the mark");
    key
}

/// Refs #2043.
#[test]
fn should_leave_an_ivfflat_index_alone_when_no_vector_changed() {
    // Arrange
    let fixture = ivfflat_table();
    let key = mark_membership(&fixture);

    // Act
    let _ = fixture.rows("UPDATE t SET label = 'z' WHERE id = 3");

    // Assert
    assert_eq!(first_membership(&fixture), (key, UNTOUCHED.to_vec()));
}

/// Refs #2043. The entries of the other rows are not written again.
#[test]
fn should_add_a_row_to_an_ivfflat_index_without_rewriting_the_others() {
    // Arrange
    let fixture = ivfflat_table();
    let key = mark_membership(&fixture);

    // Act
    let _ = fixture.rows("INSERT INTO t VALUES (4, 'd', '[2,2]')");

    // Assert
    assert_eq!(first_membership(&fixture), (key, UNTOUCHED.to_vec()));
}

/// Writes of every kind against an index with several lists, small enough to
/// pass some powers of two in rows.
const CHANGES: [&str; 7] = [
    "INSERT INTO t SELECT i, 'n', ('[' || i || ',' || (i * 7 % 11) || ']')::vector \
     FROM generate_series(4, 40) AS g(i)",
    "UPDATE t SET e = ('[' || id || '.7,-9]')::vector WHERE id IN (1, 7, 20)",
    "UPDATE t SET e = NULL WHERE id IN (2, 8)",
    "DELETE FROM t WHERE id IN (3, 9, 30)",
    "UPDATE t SET e = '[-4,2]' WHERE id = 8",
    "INSERT INTO t VALUES (3, 'again', '[0.5,0.25]')",
    "DELETE FROM t WHERE id > 25",
];

/// Refs #2043. With a probe of every list, the index finds each row.
#[test]
fn should_find_every_row_in_an_ivfflat_index_after_writes_of_each_kind() {
    for operator in ["<->", "<#>", "<=>"] {
        // Arrange
        let class = match operator {
            "<->" => "vector_l2_ops",
            "<#>" => "vector_ip_ops",
            _ => "vector_cosine_ops",
        };
        let index = format!("CREATE INDEX t_e ON t USING ivfflat (e {class}) WITH (lists = 4)");
        let fixture = sql_fixture(
            "ivfflat-changes",
            &[
                "CREATE TABLE t (id INT PRIMARY KEY, label TEXT, e VECTOR(2))",
                "INSERT INTO t VALUES (1, 'a', '[1,0]'), (2, 'b', '[0,1]'), (3, 'c', '[1,1]')",
                &index,
                "SET ivfflat.probes = 4",
            ],
        );
        let nearest = format!("SELECT id FROM t ORDER BY e {operator} '[3.17,-2.39]' LIMIT 6");
        let used = || {
            fixture.cassie.metrics()["vector"]["ivfflat_executions"]
                .as_u64()
                .expect("index searches")
        };

        for change in CHANGES {
            // Act
            let _ = fixture.rows(change);
            let before = used();
            let indexed = fixture.rows(&nearest);
            let searches = used() - before;
            let exact = fixture.rows(&format!(
                "SELECT id FROM (SELECT id, e {operator} '[3.17,-2.39]' AS d FROM t \
                 WHERE e IS NOT NULL OFFSET 0) s ORDER BY d LIMIT 6"
            ));

            // Assert
            assert_eq!((searches, &indexed), (1, &exact), "{operator}: {change}");
        }
    }
}

fn vectors(ids: std::ops::Range<u32>) -> String {
    let rows = ids
        .map(|id| format!("({id}, '[{id},{},1]')", id * 7 % 11))
        .collect::<Vec<_>>()
        .join(", ");
    format!("INSERT INTO t VALUES {rows}")
}

/// Index rebuilds that writes caused, after `added` rows join 1,000 rows.
fn rebuilds_for_a_batch(added: u32) -> u64 {
    let stored = vectors(0..1_000);
    let fixture = sql_fixture(
        "hnsw-batch-cost",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, e VECTOR(3))",
            &stored,
            "CREATE INDEX t_e ON t USING hnsw (e vector_l2_ops)",
        ],
    );
    let rebuilds = || {
        let vector = &fixture.cassie.metrics()["vector"];
        [
            "index_maintenance_full_rebuilds_total",
            "index_maintenance_deferred_rebuilds_total",
        ]
        .map(|name| vector[name].as_u64().expect("maintenance counter"))
        .iter()
        .sum::<u64>()
    };
    let before = rebuilds();
    let _ = fixture.rows(&vectors(1_000..1_000 + added));
    rebuilds() - before
}

/// Refs #2044.
#[test]
fn should_add_a_batch_above_128_rows_to_a_large_hnsw_index_without_a_rebuild() {
    // Arrange
    let batches = [128, 129];

    // Act
    let rebuilds = batches.map(rebuilds_for_a_batch);

    // Assert
    assert_eq!(rebuilds, [0, 0], "rebuilds for 128 and for 129 rows");
}

/// Refs #2044. A batch with new, changed and deleted rows is applied after its
/// commit. The graph then serves searches again.
#[test]
fn should_search_an_hnsw_graph_after_a_large_batch_of_changes() {
    // Arrange
    let stored = vectors(0..1_500);
    let fixture = sql_fixture(
        "hnsw-batch-search",
        &[
            "CREATE TABLE t (id INT PRIMARY KEY, e VECTOR(3))",
            &stored,
            "CREATE INDEX t_e ON t USING hnsw (e vector_l2_ops)",
        ],
    );
    let counter = |name: &str| {
        fixture.cassie.metrics()["vector"][name]
            .as_u64()
            .expect("vector counter")
    };
    let changes = [
        vectors(1_500..1_700),
        "UPDATE t SET e = '[5000,1,1]' WHERE id < 200".to_owned(),
        "DELETE FROM t WHERE id BETWEEN 300 AND 499".to_owned(),
    ];

    // Act
    let deferred = counter("index_maintenance_deferred_rebuilds_total");
    for change in &changes {
        let _ = fixture.rows(change);
    }
    let before = counter("hnsw_executions");
    let answers = [
        "SELECT id FROM t ORDER BY e <-> '[1650,0,1]' LIMIT 1",
        "SELECT id < 200 FROM t ORDER BY e <-> '[5001,1,1]' LIMIT 1",
        "SELECT id FROM t ORDER BY e <-> '[299,3,1]' LIMIT 1",
    ]
    .map(|sql| fixture.rows(sql));

    // Assert
    assert_eq!(
        counter("index_maintenance_deferred_rebuilds_total"),
        deferred
    );
    assert_eq!(counter("hnsw_executions") - before, 3);
    assert_eq!(answers[0], [[Value::Int64(1_650)]]);
    assert_eq!(answers[1], [[Value::Bool(true)]]);
    assert_eq!(answers[2], [[Value::Int64(299)]]);
}

const NEAREST: &str = "SELECT id FROM t ORDER BY e <-> '[1602.2,3.1,1]' LIMIT 3";

/// Writes in explicit transactions, with a row that changes twice and a part
/// that is taken back.
fn write_in_transactions(cassie: &Cassie, session: &CassieSession, index: &str) {
    let (stored, added) = (vectors(0..1_500), vectors(1_500..1_800));
    for sql in [
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE TABLE t (id INT PRIMARY KEY, e VECTOR(3))",
        &stored,
        index,
        "BEGIN",
        &added,
        "UPDATE t SET e = '[7000,1,1]' WHERE id = 1602",
        "UPDATE t SET e = '[1602,3,1]' WHERE id = 1602",
        "SAVEPOINT s",
        "DELETE FROM t WHERE id > 1400",
        "ROLLBACK TO SAVEPOINT s",
        "DELETE FROM t WHERE id = 1601",
        "COMMIT",
        "BEGIN",
        "DELETE FROM t",
        "ROLLBACK",
    ] {
        cassie
            .execute_sql(session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

/// Refs #2043 and #2044. The startup check accepts what the writes left.
#[test]
fn should_keep_a_vector_index_over_a_restart_after_writes_in_transactions() {
    for index in [
        "CREATE INDEX t_e ON t USING ivfflat (e vector_l2_ops) WITH (lists = 4)",
        "CREATE INDEX t_e ON t USING hnsw (e vector_l2_ops)",
    ] {
        // Arrange
        let path = crate::support_sql::data_dir("vector-restart-after-writes");
        let open = || {
            let cassie = crate::support_sql::new_local_cassie(&path).expect("cassie");
            cassie.startup().expect("startup");
            let session = cassie.create_session("root", None);
            (cassie, session)
        };
        let nearest = |cassie: &Cassie, session: &CassieSession| {
            cassie
                .execute_sql(session, "SET ivfflat.probes = 4", vec![])
                .expect("probes");
            let rows = cassie
                .execute_sql(session, NEAREST, vec![])
                .expect("search")
                .rows()
                .to_vec();
            let vector = &cassie.metrics()["vector"];
            let searches = ["ivfflat_executions", "hnsw_executions"]
                .map(|name| vector[name].as_u64().expect("searches"))
                .iter()
                .sum::<u64>();
            (rows, searches)
        };
        let (cassie, session) = open();
        write_in_transactions(&cassie, &session, index);

        // Act
        let before = nearest(&cassie, &session);
        drop((session, cassie));
        let (cassie, session) = open();
        let rebuilds = cassie.metrics()["vector"]["index_rebuilds_total"].as_u64();
        let after = nearest(&cassie, &session);

        // Assert
        let exact = cassie
            .execute_sql(
                &session,
                "SELECT id FROM (SELECT id, e <-> '[1602.2,3.1,1]' AS d FROM t OFFSET 0) s \
                 ORDER BY d LIMIT 3",
                vec![],
            )
            .expect("exact search");
        assert_eq!(before, (exact.rows().to_vec(), 1), "{index}");
        assert_eq!(after, before, "{index}");
        assert_eq!(rebuilds, Some(0), "{index}");
        drop((session, cassie));
        let _ = std::fs::remove_dir_all(path);
    }
}
