//! Full reads of a table on cloud storage, from files that are not cached.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cassie_storage::adapter::Midge;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;

const ROWS: usize = 10_000;
const TEXT_BYTES: usize = 500;

struct DataDirectory(PathBuf);

impl DataDirectory {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("cassie-cloud-scan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("data directory");
        Self(root)
    }
}

impl Drop for DataDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(cache: &Path) -> Cassie {
    let mut config = CassieRuntimeConfig::default();
    config.limits.row_cache_max_bytes = 0;
    let midge = Midge::new_cloud_simulated_for_test(cache, &config.database, false)
        .expect("simulated cloud storage");
    let cassie = Cassie::new_with_midge_and_config(Arc::new(midge), config).expect("open Cassie");
    cassie.startup().expect("start Cassie");
    cassie
}

/// A reopened database without local copies of the files of its table `t`.
fn reopened(root: &Path, setup: &[String]) -> Cassie {
    let cache = root.join("cache");
    let cassie = open(&cache);
    run(&cassie, setup);
    cassie
        .midge
        .flush_data_family_for_collection("t")
        .expect("flush the table");
    cassie.shutdown();
    drop(cassie);
    // The first start after a flush can still find the files in memory.
    let cassie = open(&cache);
    cassie.shutdown();
    drop(cassie);
    std::fs::remove_dir_all(cache.join("cache")).expect("remove the cached files");
    open(&cache)
}

fn run(cassie: &Cassie, statements: &[String]) {
    let session = cassie.create_session("tester", None);
    for sql in statements {
        cassie.execute_sql(&session, sql, vec![]).expect(sql);
    }
}

fn downloaded(cassie: &Cassie) -> u64 {
    cassie
        .midge
        .native_runtime_metrics_within(Duration::from_secs(5))
        .expect("storage metrics")
        .remote_range_bytes_total
}

/// `TEXT_BYTES` hexadecimal digits that differ for each row.
fn noise(row: usize) -> String {
    let mut state = row as u64 + 1;
    let mut text = String::new();
    while text.len() < TEXT_BYTES {
        state = state.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (state >> 29);
        write!(text, "{state:016x}").expect("write to a string");
    }
    text.truncate(TEXT_BYTES);
    text
}

/// Refs #2763
#[test]
fn should_download_a_scanned_table_about_once() {
    // Arrange
    let root = DataDirectory::new();
    // Text that does not compress.
    let setup = std::iter::once("CREATE TABLE t (id INTEGER, body TEXT)".to_owned())
        .chain((0..ROWS / 1000).map(|part| {
            let rows = (part * 1000..(part + 1) * 1000)
                .map(|row| format!("({row}, '{}')", noise(row)))
                .collect::<Vec<_>>();
            format!("INSERT INTO t VALUES {}", rows.join(", "))
        }))
        .collect::<Vec<_>>();
    let cassie = reopened(&root.0, &setup);
    let session = cassie.create_session("tester", None);
    let before = downloaded(&cassie);

    // Act
    let result = cassie
        .execute_sql(&session, "SELECT count(body) FROM t", vec![])
        .expect("scan the table");

    // Assert
    let bytes = downloaded(&cassie) - before;
    let stored = (ROWS * TEXT_BYTES) as u64;
    assert_eq!(result.rows(), [[Value::Int64(10_000)]]);
    assert!(
        (stored / 2..stored * 2).contains(&bytes),
        "read {bytes} bytes of a table of {stored}"
    );
    cassie.shutdown();
}

/// Refs #2763
#[test]
fn should_return_every_row_when_cloud_pages_mix_row_versions() {
    // Arrange
    let root = DataDirectory::new();
    let insert = |columns: &str, values: &str, first: usize, last: usize| {
        format!(
            "INSERT INTO t {columns} SELECT {values} FROM generate_series({first}, {last}) AS s(n)"
        )
    };
    let setup = [
        "CREATE TABLE t (id INTEGER, body TEXT)".to_owned(),
        insert("(id, body)", "n, 'a' || n", 1, 700),
        "ALTER TABLE t ADD COLUMN extra INTEGER".to_owned(),
        insert("(id, body, extra)", "n, 'b' || n, n", 701, 1500),
        insert("(id, body, extra)", "n, NULL, n", 1501, 1600),
        insert("(id, body, extra)", "n, repeat('w', 20000), n", 1601, 1900),
    ];
    let cassie = reopened(&root.0, &setup);
    let session = cassie.create_session("tester", None);

    // Act
    let answers = [
        "SELECT count(*), sum(id), count(body), sum(extra) FROM t",
        "SELECT count(*), sum(id), count(DISTINCT body), sum(length(body)) FROM t WHERE id > 0",
        "SELECT count(*), sum(id), 0, 0 FROM (SELECT id, body FROM t WHERE id % 2 = 0) q",
    ]
    .map(|sql| {
        let result = cassie.execute_sql(&session, sql, vec![]).expect(sql);
        format!("{:?}", result.rows())
    });

    // Assert
    assert_eq!(
        answers,
        [
            "[[Int64(1900), Int64(1805950), Int64(1800), Int64(1560600)]]",
            "[[Int64(1900), Int64(1805950), Int64(1501), Int64(6006393)]]",
            "[[Int64(950), Int64(903450), Int64(0), Int64(0)]]",
        ]
    );
    cassie.shutdown();
}
