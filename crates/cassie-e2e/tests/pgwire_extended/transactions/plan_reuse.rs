//! Cached plans outlive writes, and follow the schema and table sizes.

use crate::support_wire_sessions::{
    with_wire_fixture, with_wire_fixture_result_cache, Rows, WireFixture, WireSession,
};
use cassie::config::ExecutionResultCacheEnabled;

async fn read(session: &mut WireSession, sql: &str, extended: bool) -> Rows {
    if extended {
        session.extended_rows(sql, &[]).await
    } else {
        session.rows(sql).await
    }
}

/// Plans compiled so far.
fn compiled(fixture: &WireFixture) -> u64 {
    fixture.cassie.metrics()["plan_cache"]["misses"]
        .as_u64()
        .expect("compiled plans")
}

fn single(count: i32) -> Rows {
    vec![vec![Some(count.to_string())]]
}

async fn read_with_plan_deltas(
    fixture: &WireFixture,
    session: &mut WireSession,
    sql: &str,
) -> (Rows, u64, u64) {
    let before = fixture.cassie.metrics();
    let rows = session.rows(sql).await;
    let after = fixture.cassie.metrics();
    let delta = |field: &str| {
        let count = |metrics: &serde_json::Value| {
            metrics["plan_cache"][field].as_u64().expect("plan counter")
        };
        count(&after) - count(&before)
    };
    (rows, delta("hits"), delta("misses"))
}

/// Refs #1871.
#[test]
fn should_reuse_a_read_plan_through_rollback() {
    // Arrange
    let query = "SELECT amount FROM rollback_plan_rows WHERE id = 1";
    let (cold, reads, disabled_reads) = with_wire_fixture_result_cache(
        ExecutionResultCacheEnabled::disabled(),
        |fixture| async move {
            let mut writer = fixture.connect().await;
            let mut reader = fixture.connect().await;
            writer
                .rows("CREATE TABLE rollback_plan_rows (id INTEGER PRIMARY KEY, amount INTEGER)")
                .await;
            writer
                .rows("INSERT INTO rollback_plan_rows VALUES (1, 10)")
                .await;
            let cold = read_with_plan_deltas(&fixture, &mut reader, query).await;
            let disabled_before = fixture.bypasses("disabled");
            let warm = read_with_plan_deltas(&fixture, &mut reader, query).await;
            let disabled_reads = fixture.bypasses("disabled") - disabled_before;

            // Act
            writer.rows("BEGIN ISOLATION LEVEL READ COMMITTED").await;
            writer
                .rows("UPDATE rollback_plan_rows SET amount = 11 WHERE id = 1")
                .await;
            let staged = read_with_plan_deltas(&fixture, &mut writer, query).await;
            let independent = read_with_plan_deltas(&fixture, &mut reader, query).await;
            writer.rows("ROLLBACK").await;
            let writer_after = read_with_plan_deltas(&fixture, &mut writer, query).await;
            let reader_after = read_with_plan_deltas(&fixture, &mut reader, query).await;
            let reads = [
                ("warm reader", warm, 10),
                ("writer with staged rows", staged, 11),
                ("independent reader during the write", independent, 10),
                ("writer after rollback", writer_after, 10),
                ("reader after rollback", reader_after, 10),
            ];
            (cold, reads, disabled_reads)
        },
    );

    // Assert
    let (cold_rows, _, cold_misses) = cold;
    assert_eq!(cold_rows, single(10));
    assert!(cold_misses > 0, "the first read must compile a plan");
    assert!(
        disabled_reads > 0,
        "execution-result caching must be disabled"
    );
    for (phase, (rows, hits, misses), expected) in reads {
        assert_eq!(rows, single(expected), "{phase}");
        assert!(hits > 0, "{phase} must hit the warmed plan");
        assert_eq!(misses, 0, "{phase} must not compile a plan");
    }
}

/// Refs #1871.
#[test]
fn should_reuse_a_join_plan_after_the_projector_pair_commits() {
    // Arrange
    let old = vec![vec![Some("pending".to_owned()), Some("10".to_owned())]];
    let new = vec![vec![Some("shipped".to_owned()), Some("11".to_owned())]];
    let (cold, warm, pinned_before, staged, before_commit, after_commit, pinned_after) =
        with_wire_fixture_result_cache(
            ExecutionResultCacheEnabled::disabled(),
            |fixture| async move {
                let mut writer = fixture.connect().await;
                let mut fresh = fixture.connect().await;
                let mut pinned = fixture.connect().await;
                for sql in [
                    "CREATE TABLE orders (id INT PRIMARY KEY, status TEXT NOT NULL)",
                    "CREATE TABLE checkpoint (order_id INT PRIMARY KEY, last_event INT NOT NULL)",
                    "INSERT INTO orders VALUES (1, 'pending')",
                    "INSERT INTO checkpoint VALUES (1, 10)",
                ] {
                    writer.rows(sql).await;
                }
                let query = "SELECT o.status, c.last_event FROM orders o JOIN checkpoint c \
                             ON c.order_id = o.id WHERE o.id = 1";
                let cold = read_with_plan_deltas(&fixture, &mut fresh, query).await;
                let warm = read_with_plan_deltas(&fixture, &mut fresh, query).await;
                pinned.rows("BEGIN ISOLATION LEVEL REPEATABLE READ").await;
                let pinned_before = pinned.rows(query).await;

                // Act
                writer.rows("BEGIN").await;
                writer
                    .rows("UPDATE orders SET status = 'shipped' WHERE id = 1")
                    .await;
                writer
                    .rows("UPDATE checkpoint SET last_event = 11 WHERE order_id = 1")
                    .await;
                let staged = writer.rows(query).await;
                let before_commit = read_with_plan_deltas(&fixture, &mut fresh, query).await;
                writer.rows("COMMIT").await;
                let after_commit = read_with_plan_deltas(&fixture, &mut fresh, query).await;
                let pinned_after = pinned.rows(query).await;
                pinned.rows("COMMIT").await;

                (
                    cold,
                    warm,
                    pinned_before,
                    staged,
                    before_commit,
                    after_commit,
                    pinned_after,
                )
            },
        );

    // Assert
    assert_eq!(cold.0, old);
    assert!(cold.2 > 0, "the first read must compile a plan");
    assert_eq!(pinned_before, old);
    assert_eq!(staged, new);
    assert_eq!(pinned_after, old);
    for (phase, (rows, hits, misses), expected) in [
        ("warm", warm, &old),
        ("before commit", before_commit, &old),
        ("after commit", after_commit, &new),
    ] {
        assert_eq!(&rows, expected, "{phase}");
        assert!(hits > 0, "{phase} must hit the warmed join plan");
        assert_eq!(misses, 0, "{phase} must not replan");
    }
}

#[test]
fn should_keep_plans_across_writes() {
    // Arrange
    let queries = [
        "SELECT name FROM users WHERE id = 1",
        "SELECT COUNT(*) FROM users u JOIN members m ON m.user_id = u.id",
    ];

    // Act
    let (replanned, counts) = with_wire_fixture(|fixture| async move {
        let mut writer = fixture.connect().await;
        let mut reader = fixture.connect().await;
        for statement in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)",
            "CREATE TABLE members (id INTEGER PRIMARY KEY, user_id INTEGER)",
            "CREATE TABLE events (id INTEGER PRIMARY KEY, state TEXT NOT NULL)",
            "INSERT INTO users VALUES (1, 'ann'), (2, 'bob')",
        ] {
            writer.rows(statement).await;
        }
        for extended in [false, true] {
            for query in queries {
                read(&mut reader, query, extended).await;
            }
        }
        let warm = compiled(&fixture);
        let mut replanned = 0;
        let mut counts = Vec::new();
        for id in 1..=20 {
            for statement in [
                format!("INSERT INTO events VALUES ({id}, 'active')"),
                format!("INSERT INTO members VALUES ({id}, {})", 1 + id % 2),
                "UPDATE users SET name = name || '.' WHERE id = 1".to_owned(),
            ] {
                let before = compiled(&fixture);
                writer.rows(&statement).await;
                replanned -= i64::try_from(compiled(&fixture) - before).expect("write plans");
            }
            for extended in [false, true] {
                read(&mut reader, queries[0], extended).await;
                counts.push(read(&mut reader, queries[1], extended).await);
            }
        }
        replanned += i64::try_from(compiled(&fixture) - warm).expect("all plans");
        (replanned, counts)
    });

    // Assert
    assert_eq!(replanned, 0);
    let expected = (1..=20)
        .flat_map(|id| [single(id), single(id)])
        .collect::<Vec<_>>();
    assert_eq!(counts, expected);
}

#[test]
fn should_plan_again_once_a_table_outgrows_its_estimate() {
    // Arrange
    let query = "SELECT COUNT(*) FROM growing WHERE id > 0";

    // Act
    let (replanned, counts) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE growing (id INTEGER PRIMARY KEY)")
            .await;
        let mut replanned = Vec::new();
        let mut counts = Vec::new();
        for (first, last) in [(1, 10), (11, 61), (62, 62), (63, 63)] {
            session
                .rows(&format!(
                    "INSERT INTO growing SELECT n FROM generate_series({first}, {last}) AS g(n)"
                ))
                .await;
            let before = compiled(&fixture);
            counts.push(session.rows(query).await);
            replanned.push(compiled(&fixture) - before);
        }
        (replanned, counts)
    });

    // Assert
    assert_eq!(replanned, [1, 0, 1, 0]);
    assert_eq!(counts, [10, 61, 62, 63].map(single));
}

#[test]
fn should_read_a_refreshed_materialized_view_through_its_index() {
    // Arrange
    let query = "SELECT total FROM totals WHERE id = 1";

    // Act
    let reads = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for statement in [
            "CREATE TABLE amounts (id INTEGER, amount INTEGER)",
            "INSERT INTO amounts VALUES (1, 5), (2, 7)",
            "CREATE MATERIALIZED VIEW totals AS \
             SELECT id, SUM(amount) AS total FROM amounts GROUP BY id",
            "CREATE UNIQUE INDEX totals_id ON totals (id)",
        ] {
            session.rows(statement).await;
        }
        let mut reads = Vec::new();
        for refresh in [
            "REFRESH MATERIALIZED VIEW totals",
            "REFRESH MATERIALIZED VIEW CONCURRENTLY totals",
        ] {
            reads.push(session.rows(query).await);
            session.rows("INSERT INTO amounts VALUES (1, 1)").await;
            session.rows(refresh).await;
        }
        reads.push(session.rows(query).await);
        reads
    });

    // Assert
    assert_eq!(reads, [5, 6, 7].map(single));
}

/// A statement reads the schema as of its own start, as in `PostgreSQL`, so
/// one plan serves a repeatable-read transaction and its neighbors.
#[test]
fn should_plan_for_the_current_schema_in_an_older_transaction() {
    // Arrange
    let query = "SELECT * FROM reshaped ORDER BY id";
    let expected: Rows = vec![vec![Some("1".to_owned()), None]];

    // Act
    let reads = [(false, false), (false, true), (true, false), (true, true)].map(
        |(extended, current_first)| {
            with_wire_fixture(|fixture| async move {
                let mut old = fixture.connect().await;
                let mut live = fixture.connect().await;
                live.rows("CREATE TABLE reshaped (id INTEGER)").await;
                live.rows("INSERT INTO reshaped VALUES (1)").await;
                old.rows("BEGIN ISOLATION LEVEL REPEATABLE READ").await;
                old.rows("SELECT COUNT(*) FROM reshaped").await;
                live.rows("ALTER TABLE reshaped ADD COLUMN note TEXT").await;
                if current_first {
                    read(&mut live, query, extended).await;
                }
                let pinned = read(&mut old, query, extended).await;
                let current = read(&mut live, query, extended).await;
                (pinned, current)
            })
        },
    );

    // Assert
    for (pinned, current) in reads {
        assert_eq!((pinned, current), (expected.clone(), expected.clone()));
    }
}

/// Refs #1871.
#[test]
fn should_reuse_the_plan_only_within_its_resolved_search_path() {
    // Arrange
    let query = "SELECT amount FROM scoped_amount WHERE id = 1";
    let reads = with_wire_fixture_result_cache(
        ExecutionResultCacheEnabled::disabled(),
        |fixture| async move {
            let mut writer = fixture.connect().await;
            let mut reader = fixture.connect().await;
            for sql in [
                "CREATE SCHEMA other_scope",
                "CREATE TABLE public.scoped_amount (id INT PRIMARY KEY, amount INT)",
                "CREATE TABLE other_scope.scoped_amount (id INT PRIMARY KEY, amount INT)",
                "INSERT INTO public.scoped_amount VALUES (1, 10)",
                "INSERT INTO other_scope.scoped_amount VALUES (1, 20)",
            ] {
                writer.rows(sql).await;
            }
            let first = read_with_plan_deltas(&fixture, &mut reader, query).await;
            reader.rows("SET search_path TO other_scope, public").await;
            let other = read_with_plan_deltas(&fixture, &mut reader, query).await;
            writer
                .rows("UPDATE public.scoped_amount SET amount = 11 WHERE id = 1")
                .await;
            let unchanged = read_with_plan_deltas(&fixture, &mut reader, query).await;
            reader.rows("SET search_path TO public").await;
            let current = read_with_plan_deltas(&fixture, &mut reader, query).await;
            [first, other, unchanged, current]
        },
    );

    // Act
    let [first, other, unchanged, current] = reads;

    // Assert
    assert_eq!(first.0, single(10));
    assert_eq!(other.0, single(20));
    assert_eq!(unchanged.0, single(20));
    assert_eq!(current.0, single(11));
    assert!(first.2 > 0 && other.2 > 0);
    assert!(unchanged.1 > 0 && current.1 > 0);
    assert_eq!((unchanged.2, current.2), (0, 0));
}

/// Refs #1871.
#[test]
fn should_replan_when_only_a_nested_source_outgrows_its_estimate() {
    // Arrange
    let queries = [
        "SELECT COUNT(*) FROM (SELECT id FROM nested_growth WHERE id > 0) AS source_rows",
        "WITH source_rows AS MATERIALIZED (SELECT id FROM nested_growth WHERE id > 0) SELECT COUNT(*) FROM source_rows",
    ];
    let measurements = with_wire_fixture_result_cache(
        ExecutionResultCacheEnabled::disabled(),
        |fixture| async move {
            let mut reader = fixture.connect().await;
            let mut writer = fixture.connect().await;
            writer
                .rows("CREATE TABLE nested_growth (id INT PRIMARY KEY)")
                .await;
            let mut measurements = Vec::new();

            // Act
            for (first, last) in [(1, 10), (11, 61), (62, 62), (63, 63)] {
                writer.rows(&format!(
                    "INSERT INTO nested_growth SELECT n FROM generate_series({first}, {last}) AS g(n)"
                )).await;
                for sql in queries {
                    let before = compiled(&fixture);
                    let answer = reader.rows(sql).await;
                    measurements.push((answer, compiled(&fixture) - before));
                }
            }
            measurements
        },
    );

    // Assert
    let expected = [(10, 1), (61, 0), (62, 1), (63, 0)]
        .into_iter()
        .flat_map(|(count, misses)| [(single(count), misses), (single(count), misses)])
        .collect::<Vec<_>>();
    assert_eq!(measurements, expected);
}

/// Refs #1871.
#[test]
fn should_ignore_growth_of_an_unused_cte_or_a_table_named_like_an_alias() {
    // Arrange
    let queries = [
        "WITH unused AS (SELECT id FROM unrelated) SELECT COUNT(*) FROM kept",
        "SELECT COUNT(*) FROM (SELECT id FROM kept) AS unrelated",
    ];
    let measurements = with_wire_fixture_result_cache(
        ExecutionResultCacheEnabled::disabled(),
        |fixture| async move {
            let mut reader = fixture.connect().await;
            let mut writer = fixture.connect().await;
            for sql in [
                "CREATE TABLE kept (id INT PRIMARY KEY)",
                "CREATE TABLE unrelated (id INT PRIMARY KEY)",
                "INSERT INTO kept VALUES (1)",
                "INSERT INTO unrelated VALUES (1)",
            ] {
                writer.rows(sql).await;
            }
            for sql in queries {
                reader.rows(sql).await;
            }

            // Act
            writer
                .rows("INSERT INTO unrelated SELECT n FROM generate_series(2, 60) AS g(n)")
                .await;
            let mut outcomes = Vec::new();
            for sql in queries {
                outcomes.push(read_with_plan_deltas(&fixture, &mut reader, sql).await);
            }
            outcomes
        },
    );

    // Assert
    for (rows, hits, misses) in measurements {
        assert_eq!(rows, single(1));
        assert!(hits > 0);
        assert_eq!(misses, 0);
    }
}

/// Refs #1871.
#[test]
fn should_keep_a_long_filter_over_a_derived_source_out_of_cte_depth_accounting() {
    // Arrange
    let predicate = vec!["id > 0"; 128].join(" AND ");
    let sql = format!("SELECT COUNT(*) FROM (SELECT id FROM kept) t WHERE {predicate}");

    // Act
    let result = with_wire_fixture(|fixture| async move {
        let mut reader = fixture.connect().await;
        reader.rows("CREATE TABLE kept (id INT PRIMARY KEY)").await;
        reader.rows("INSERT INTO kept VALUES (1)").await;
        reader.rows(&sql).await
    });

    // Assert
    assert_eq!(result, single(1));
}
