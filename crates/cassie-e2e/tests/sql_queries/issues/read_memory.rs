//! Reads under a lowered query memory budget that only a read which keeps fewer
//! rows can meet.

use crate::support_pgwire as wire;
use crate::support_sql_fixture::{
    local_sql_fixture_with_config, sql_fixture_with_config, SqlFixture,
};
use crate::support_waiting_sessions::WaitingSession;
use cassie::config::{CassieRuntimeConfig, PgwireSortSpillLimits};
use cassie::types::Value;
use std::num::{NonZeroU64, NonZeroUsize};

fn config(query_memory_budget_bytes: usize) -> CassieRuntimeConfig {
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.query_memory_budget_bytes = query_memory_budget_bytes;
    config
}

/// 8,000 sales with a small calendar and region table. Grouped state for any
/// report over them is a few rows; the joined rows themselves are many MiB.
fn sales(label: &str) -> SqlFixture {
    let fixture = sql_fixture_with_config(
        label,
        &[
            "CREATE TABLE cal (day_id INTEGER PRIMARY KEY, holiday BOOLEAN)",
            "CREATE TABLE reg (id INTEGER PRIMARY KEY, name TEXT)",
            "CREATE TABLE sales (id INTEGER PRIMARY KEY, day_id INTEGER, region_id INTEGER, \
             net INTEGER, kind TEXT)",
            "INSERT INTO cal SELECT x, x % 2 = 0 FROM generate_series(1, 100) s(x)",
            "INSERT INTO reg VALUES (1, 'a'), (2, 'b'), (3, NULL), (4, 'd')",
        ],
        config(4 * 1024 * 1024),
    );
    for start in (0..8).map(|batch| batch * 1000) {
        fixture
            .execute(&format!(
                "INSERT INTO sales SELECT x, x % 100 + 1, x % 4 + 1, x % 7, \
                 CASE WHEN x % 3 = 0 THEN 'debit' ELSE 'credit' END \
                 FROM generate_series({}, {}) s(x)",
                start + 1,
                start + 1000
            ))
            .expect("sales batch");
    }
    fixture
}

fn answer(fixture: &SqlFixture, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    fixture
        .execute(sql)
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// Refs #1851.
#[test]
fn should_sum_conditions_over_dimension_joins_without_keeping_the_joined_rows() {
    // Arrange
    let fixture = sales("conditional-join-sums");

    // Act
    let rows = answer(
        &fixture,
        "SELECT r.name, \
         SUM(CASE WHEN s.kind = 'debit' THEN s.net ELSE 0 END), \
         SUM(CASE WHEN s.kind = 'credit' THEN -s.net ELSE 0 END) \
         FROM sales s JOIN cal d ON d.day_id = s.day_id JOIN reg r ON r.id = s.region_id \
         WHERE d.holiday AND r.name <> 'zz' GROUP BY r.name ORDER BY 1",
    );

    // Assert
    let row = |name, debit, credit| vec![text(name), Value::Int64(debit), Value::Int64(credit)];
    assert_eq!(rows, Ok(vec![row("b", 1997, -4005), row("d", 1999, -3999)]));
}

/// Refs #1851.
#[test]
fn should_return_distinct_dimension_values_without_keeping_the_joined_rows() {
    // Arrange
    let fixture = sales("distinct-join");

    // Act
    let rows = answer(
        &fixture,
        "SELECT DISTINCT r.name FROM sales s JOIN cal d ON d.day_id = s.day_id \
         JOIN reg r ON r.id = s.region_id ORDER BY 1",
    );

    // Assert
    assert_eq!(
        rows,
        Ok(vec![
            vec![text("a")],
            vec![text("b")],
            vec![text("d")],
            vec![Value::Null],
        ])
    );
}

/// Refs #1851. The chain has 640,000 paths that end in ten values.
#[test]
fn should_deduplicate_a_fanout_join_chain_without_expanding_equivalent_paths() {
    // Arrange
    let fixture = sql_fixture_with_config("fanout-chain", &[], config(4 * 1024 * 1024));
    for hop in ["hop1", "hop2", "hop3"] {
        for sql in [
            format!("CREATE TABLE {hop} (src INTEGER, dst INTEGER)"),
            format!(
                "INSERT INTO {hop} SELECT x % 10, (x / 10) % 10 FROM generate_series(1, 400) s(x)"
            ),
        ] {
            fixture.execute(&sql).expect("hop table");
        }
    }

    // Act
    let rows = answer(
        &fixture,
        "SELECT DISTINCT c.dst FROM hop1 a JOIN hop2 b ON b.src = a.dst \
         JOIN hop3 c ON c.src = b.dst ORDER BY 1",
    );

    // Assert
    assert_eq!(
        rows,
        Ok((0..10).map(|value| vec![Value::Int64(value)]).collect())
    );
}

/// Refs #1851. A ROLLUP with GROUPING and a window over a join already keeps only
/// its groups; a real NULL label stays apart from the total.
#[test]
fn should_roll_up_a_dimension_join_within_the_memory_of_its_groups() {
    // Arrange
    let fixture = sales("join-rollup");

    // Act
    let rows = answer(
        &fixture,
        "SELECT r.name, GROUPING(r.name), COUNT(*), \
         LAG(COUNT(*)) OVER (ORDER BY GROUPING(r.name), r.name NULLS LAST) \
         FROM sales s JOIN cal d ON d.day_id = s.day_id JOIN reg r ON r.id = s.region_id \
         GROUP BY ROLLUP(r.name) ORDER BY 2, 1 NULLS LAST",
    );

    // Assert
    let row =
        |name, total, count, before| vec![name, Value::Int64(total), Value::Int64(count), before];
    assert_eq!(
        rows,
        Ok(vec![
            row(text("a"), 0, 2000, Value::Null),
            row(text("b"), 0, 2000, Value::Int64(2000)),
            row(text("d"), 0, 2000, Value::Int64(2000)),
            row(Value::Null, 0, 2000, Value::Int64(2000)),
            row(Value::Null, 1, 8000, Value::Int64(2000)),
        ])
    );
}

/// Refs #2082. Each run of a nested `LATERAL` body holds its own copy of the
/// `WITH` rows, though no body names them. The same statement with a plain join
/// needs about 5 MiB; with the copies it needs about 9 MiB.
#[test]
fn should_not_copy_with_rows_for_lateral_bodies_that_do_not_read_them() {
    // Arrange
    let fixture = sql_fixture_with_config(
        "with-rows-shared",
        &[
            "CREATE TABLE big (id INTEGER PRIMARY KEY, pad TEXT)",
            "CREATE TABLE l (id INTEGER PRIMARY KEY)",
            "INSERT INTO l VALUES (1), (2), (3)",
            "CREATE TABLE t (k INTEGER PRIMARY KEY, v INTEGER)",
            "INSERT INTO t VALUES (1, 1), (2, 2), (3, 3)",
        ],
        config(7 * 1024 * 1024),
    );
    for start in (0..5).map(|batch| batch * 20) {
        fixture
            .execute(&format!(
                "INSERT INTO big SELECT x, repeat('x', 1000) FROM generate_series({}, {}) s(x)",
                start + 1,
                start + 20
            ))
            .expect("big batch");
    }
    let with =
        "WITH x AS MATERIALIZED (SELECT b.id, b.pad FROM big b, generate_series(1, 20) g(n)) ";
    let unread = " UNION ALL SELECT x.id, 0 FROM x WHERE x.id < 0";
    let joined = format!("{with}SELECT l.id, t.v FROM l JOIN t ON t.k = l.id{unread}");
    let lateral = format!(
        "{with}SELECT l.id, s.v FROM l JOIN LATERAL (\
           SELECT b.v FROM t JOIN LATERAL (\
             SELECT c.v FROM t c2 JOIN LATERAL (\
               SELECT c3.v FROM t c3 WHERE c3.k = c2.k) c ON true \
             WHERE c2.k = t.k) b ON true \
           WHERE t.k = l.id) s ON true{unread}"
    );

    // Act
    let results = [joined, lateral].map(|sql| {
        answer(&fixture, &sql).map(|mut rows| {
            rows.sort_by_key(|row| row[0].as_i64());
            rows
        })
    });

    // Assert
    let expected = Ok((1..=3)
        .map(|id| vec![Value::Int64(id), Value::Int64(id)])
        .collect::<Vec<_>>());
    assert_eq!(results, [expected.clone(), expected]);
}

/// Refs #1674. The unordered read of these rows fits in the budget; the ordered
/// one does not, over the simple and the extended protocol.
#[test]
fn should_sort_more_rows_than_fit_in_memory_by_using_local_disk() {
    // Arrange
    let mut config = config(1_572_864);
    config.limits.pgwire_sort_spill = Some(PgwireSortSpillLimits {
        memory_bytes: NonZeroUsize::new(64 * 1024).expect("spill memory"),
        disk_bytes: NonZeroU64::new(8 * 1024 * 1024).expect("spill disk"),
        max_owners: NonZeroUsize::MIN,
    });
    let fixture = local_sql_fixture_with_config(
        "sort-spill",
        &["CREATE TABLE s (id INTEGER PRIMARY KEY, payload TEXT)"],
        config,
    );
    for start in (0..20).map(|batch| batch * 50) {
        fixture
            .execute(&format!(
                "INSERT INTO s SELECT x, repeat(chr(97 + x % 26), 400) || x \
                 FROM generate_series({}, {}) g(x)",
                start + 1,
                start + 50
            ))
            .expect("sort rows");
    }
    fixture.cassie.startup().expect("server startup");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");
    let ordered = "SELECT id, payload FROM s ORDER BY payload, id";

    // Act
    let [unordered, simple, extended] = runtime.block_on(async {
        let server = wire::spawn_server(fixture.cassie.clone()).await;
        let mut session = WaitingSession::connect(server.addr).await;
        let unordered = session.run("SELECT id, payload FROM s").await;
        let simple = session.run(ordered).await;
        session
            .send(vec![
                wire::parse_frame("", ordered),
                wire::bind_frame("", "", &[]),
                wire::execute_frame(""),
                wire::sync_frame(),
            ])
            .await;
        let extended = session.answer().await;
        [unordered, simple, extended]
    });
    runtime.shutdown_background();

    // Assert
    assert_eq!(wire::data_rows(&unordered).len(), 1000, "control");
    let mut expected = (1..=1000_u32)
        .map(|id| {
            let letter = char::from(b'a' + u8::try_from(id % 26).expect("letter"));
            (format!("{}{id}", letter.to_string().repeat(400)), id)
        })
        .collect::<Vec<_>>();
    expected.sort();
    let expected = expected
        .into_iter()
        .map(|(payload, id)| vec![Some(id.to_string()), Some(payload)])
        .collect::<Vec<_>>();
    for (protocol, frames) in [("simple", simple), ("extended", extended)] {
        assert_eq!(wire::error_code(&frames), None, "{protocol}");
        assert!(
            wire::data_rows(&frames) == expected,
            "{protocol} rows differ"
        );
    }
}
