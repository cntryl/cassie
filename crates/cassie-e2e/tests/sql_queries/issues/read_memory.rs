//! Reads under a lowered query memory budget that only a read which keeps fewer
//! rows can meet.

use crate::support_pgwire as wire;
use crate::support_sql_fixture::{
    local_sql_fixture_with_config, sql_fixture_with_config, SqlFixture,
};
use crate::support_waiting_sessions::{reaches, WaitingSession};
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

fn sort_rows(label: &str, config: CassieRuntimeConfig) -> SqlFixture {
    let fixture = local_sql_fixture_with_config(
        label,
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
    fixture
}

const ORDERED: &str = "SELECT id, payload FROM s ORDER BY payload, id";

async fn ordered_responses(fixture: &SqlFixture) -> [Vec<(u8, Vec<u8>)>; 2] {
    let server = wire::spawn_server(fixture.cassie.clone()).await;
    let mut session = WaitingSession::connect(server.addr).await;
    let simple = session.run(ORDERED).await;
    session
        .send(vec![
            wire::parse_frame("", ORDERED),
            wire::bind_frame("", "", &[]),
            wire::describe_portal_frame(""),
            wire::execute_frame(""),
            wire::sync_frame(),
        ])
        .await;
    let extended = session.answer().await;
    drop(session);
    server.stop().await;
    [simple, extended]
}

fn describe(frames: &[(u8, Vec<u8>)]) -> Vec<wire::RowDescription> {
    let (_, payload) = frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("ordered row description");
    wire::parse_row_description(payload)
}

/// Refs #1674. Identical persisted input fits the conventional sort at a
/// larger budget. The small budget requires native scratch on either protocol.
#[test]
fn should_sort_more_rows_than_fit_in_memory_by_using_local_disk() {
    // Arrange
    let fitting = sort_rows("sort-fit", config(16 * 1024 * 1024));
    let no_spill = sort_rows("sort-refused", config(1_572_864));
    let mut spilling = config(1_572_864);
    spilling.limits.pgwire_sort_spill = Some(PgwireSortSpillLimits {
        memory_bytes: NonZeroUsize::new(64 * 1024).expect("spill memory"),
        disk_bytes: NonZeroU64::new(8 * 1024 * 1024).expect("spill disk"),
        max_owners: NonZeroUsize::MIN,
    });
    let spilling = sort_rows("sort-spill", spilling);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("wire runtime");

    // Act
    let ([fitted, refused, spilled], owner_retired) = runtime.block_on(async {
        let responses = [
            ordered_responses(&fitting).await,
            ordered_responses(&no_spill).await,
            ordered_responses(&spilling).await,
        ];
        let owner_retired = reaches(|| {
            spilling
                .cassie
                .runtime()
                .try_acquire_pgwire_sort_spill()
                .is_ok()
        })
        .await;
        (responses, owner_retired)
    });
    runtime.shutdown_background();

    // Assert
    assert!(
        owner_retired,
        "the next sort must be able to acquire the scratch slot"
    );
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
    for (((protocol, fitted), refused), spilled) in ["simple", "extended"]
        .into_iter()
        .zip(fitted)
        .zip(refused)
        .zip(spilled)
    {
        assert_eq!(wire::error_code(&fitted), None, "{protocol} fitting sort");
        assert_eq!(
            wire::error_code(&refused).as_deref(),
            Some("54000"),
            "{protocol} without scratch"
        );
        assert_eq!(
            wire::data_rows(&refused),
            Vec::<Vec<Option<String>>>::new(),
            "{protocol} emitted partial rows after refusal"
        );
        assert_eq!(wire::error_code(&spilled), None, "{protocol} spilled sort");
        let completions = spilled
            .iter()
            .filter(|(tag, _)| *tag == b'C')
            .map(|(_, body)| body.as_slice())
            .collect::<Vec<_>>();
        assert_eq!(completions, [b"SELECT 1000\0".as_slice()], "{protocol}");
        assert_eq!(
            spilled.last().map(|(tag, body)| (*tag, body.as_slice())),
            Some((b'Z', b"I".as_slice())),
            "{protocol} final transaction status",
        );
        let first_changed_frame = fitted
            .iter()
            .zip(&spilled)
            .position(|(fit, spill)| fit != spill);
        assert_eq!(fitted.len(), spilled.len(), "{protocol} frame count");
        assert_eq!(first_changed_frame, None, "{protocol} response stream");

        assert_eq!(
            describe(&spilled),
            describe(&fitted),
            "{protocol} description"
        );
        assert!(
            wire::data_rows(&fitted) == expected && wire::data_rows(&spilled) == expected,
            "{protocol} rows differ from the independent oracle"
        );
    }
}

/// Refs #1851.
#[test]
fn should_match_the_row_join_for_a_conditional_sum_with_duplicate_keys() {
    // Arrange
    let fixture = sql_fixture_with_config("conditional-sum-oracle", &[
        "CREATE TABLE facts (day_id INT, region_id INT, kind TEXT, net INT)",
        "CREATE TABLE days (id INT, holiday BOOLEAN, day DATE)",
        "CREATE TABLE regions (id INT, name TEXT)",
        "INSERT INTO facts VALUES (1, 1, 'debit', 5), (1, 1, 'credit', 3), (1, 1, 'debit', NULL), (2, 1, 'debit', 100), (1, 2, 'debit', 30), (1, NULL, 'credit', 10), (4, 1, 'credit', 20)",
        "INSERT INTO days VALUES (1, true, '2026-01-02'), (2, false, '2026-01-01')",
        "INSERT INTO regions VALUES (1, 'a'), (1, 'a'), (2, NULL)",
    ], config(4 * 1024 * 1024));
    let sql = "SELECT r.name, SUM(CASE WHEN f.kind = 'debit' THEN f.net ELSE 0 END), \
               SUM(CASE WHEN f.kind = 'credit' THEN -f.net ELSE 0 END) \
               FROM facts f JOIN days d ON d.id = f.day_id JOIN regions r ON r.id = f.region_id \
               WHERE d.holiday AND d.day >= DATE '2026-01-01' AND r.name <> 'zz' GROUP BY r.name";
    let fallback = sql.replace("d.id = f.day_id", "d.id + 0 = f.day_id");
    let before = fixture.cassie.runtime().snapshot().joins.executions;

    // Act
    let star = fixture.rows(sql);
    let after_star = fixture.cassie.runtime().snapshot().joins.executions;
    let rows = fixture.rows(&fallback);
    let after_fallback = fixture.cassie.runtime().snapshot().joins.executions;
    let analyze = |query: &str| {
        fixture
            .cassie
            .explain_sql_with_cancellation_converted(
                &fixture.session,
                &format!("EXPLAIN ANALYZE {query}"),
                Vec::new(),
                &cassie_runtime::controls::QueryCancellationHandle::new(),
                |output, _| Ok(serde_json::to_value(output.plan()).expect("analyze plan")),
            )
            .expect("analyze grouped join")
    };
    let plan = analyze(sql);
    let declined = analyze(&fallback);

    // Assert
    let observed = &plan["analyze"]["grouped_star"];
    assert_eq!(observed["completed"], 1, "{plan}");
    assert_eq!(observed["joined_rows"], 6, "{plan}");
    assert_eq!(observed["groups"], 1, "{plan}");
    let bytes = observed["group_payload_bytes"]
        .as_u64()
        .expect("group payload");
    assert!(bytes > 0);
    assert!(
        bytes
            <= plan["analyze"]["statement_peak_accounted_memory_bytes"]
                .as_u64()
                .unwrap()
    );
    assert!(declined["analyze"]["grouped_star"].is_null(), "{declined}");
    assert_eq!(star, [vec![text("a"), Value::Int64(10), Value::Int64(-6)]]);
    assert_eq!(rows, star);
    assert_eq!(after_star, before);
    assert!(after_fallback > after_star);
}
