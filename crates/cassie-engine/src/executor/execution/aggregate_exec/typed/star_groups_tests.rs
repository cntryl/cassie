//! A grouped star join folds typed batches into the aggregate phase's group
//! rows; every later phase must then answer exactly as over joined rows.
use super::star_tests::{answer, ledger};
use crate::types::Value;

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// Refs #1851. Embedded SQL before startup binds the catalog's bare names.
#[test]
fn should_fold_a_grouped_join_over_unscoped_catalog_names() {
    // Arrange
    let cassie = crate::app::Cassie::new_in_memory_with_config(
        crate::config::CassieRuntimeConfig::default(),
    )
    .expect("memory fixture");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE facts (k INT, amount INT)",
        "CREATE TABLE dimensions (k INT, label TEXT)",
        "INSERT INTO facts VALUES (1, 3), (1, 7), (2, 2)",
        "INSERT INTO dimensions VALUES (1, 'a')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    let sql = "SELECT d.label, SUM(f.amount) FROM facts f JOIN dimensions d ON d.k = f.k \
        GROUP BY d.label";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(rows, [vec![text("a"), Value::Int64(10)]]);
    assert_eq!(joins, 0);
}

/// Refs #1851.
#[test]
fn should_fold_conditional_sums_over_duplicate_matches_in_each_group() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT t.tag, SUM(CASE WHEN p.credit > 0 THEN -p.credit ELSE p.debit END) \
        FROM postings p JOIN tags t ON t.account_id = p.account_id \
        JOIN journals j ON j.id = p.journal_id \
        WHERE j.posted_on < DATE '2025-10-01' GROUP BY t.tag ORDER BY 1";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("x"), Value::Int64(-1400)],
            vec![text("y"), Value::Int64(-1400)],
            vec![text("z"), Value::Int64(200)],
        ]
    );
    assert_eq!(joins, 0);
}

/// Refs #1851.
#[test]
fn should_keep_null_groups_separate_from_the_windowed_rollup_total() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT j.activity, GROUPING(j.activity), COUNT(*), \
        LAG(COUNT(*)) OVER (ORDER BY GROUPING(j.activity), j.activity NULLS LAST) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        JOIN accounts a ON a.id = p.account_id \
        GROUP BY ROLLUP(j.activity) ORDER BY 2, 1 NULLS LAST";

    // Act
    let (rows, joins) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, pull_joins), work) =
        super::star::pull::observe(|| answer(&cassie, &session, sql));

    // Assert
    assert_eq!(pulled, rows);
    assert_eq!(pull_joins, 0);
    assert_eq!(work.joined_rows, 6);
    assert_eq!(work.groups, 3);
    assert_eq!(work.retained_joined_rows, 0);
    assert_eq!(
        rows,
        [
            vec![
                text("financing"),
                Value::Int64(0),
                Value::Int64(1),
                Value::Null
            ],
            vec![
                text("operating"),
                Value::Int64(0),
                Value::Int64(3),
                Value::Int64(1)
            ],
            vec![
                Value::Null,
                Value::Int64(0),
                Value::Int64(2),
                Value::Int64(3)
            ],
            vec![
                Value::Null,
                Value::Int64(1),
                Value::Int64(6),
                Value::Int64(2)
            ],
        ]
    );
    assert_eq!(joins, 0);
}

/// Refs #1851.
#[test]
fn should_deduplicate_unindexed_paths_without_losing_distinct_terminal_payloads() {
    // Arrange
    let (cassie, session) = ledger();
    let sql =
        "SELECT DISTINCT t.tag FROM postings p JOIN postings s ON s.journal_id = p.journal_id \
        JOIN tags t ON t.account_id = s.account_id ORDER BY 1";

    // Act
    let (rows, joins) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, pull_joins), work) =
        super::star::pull::observe(|| answer(&cassie, &session, sql));

    // Assert
    assert_eq!(rows, [vec![text("x")], vec![text("y")], vec![text("z")]]);
    assert_eq!(pulled, rows);
    assert_eq!((joins, pull_joins), (0, 0));
    assert_eq!(work.joined_rows, 3);
    assert_eq!(work.groups, 3);
    assert_eq!(work.retained_joined_rows, 0);
}

/// Refs #1851. Equal calendar keys do not imply equal region keys.
#[test]
fn should_deduplicate_only_the_terminal_probe_given_independent_fact_keys() {
    // Arrange
    let (cassie, session) = ledger();
    for statement in [
        "CREATE TABLE events (day_id INT, owner_id INT)",
        "CREATE TABLE days (id INT)",
        "CREATE TABLE owners (id INT, label TEXT)",
        "INSERT INTO events VALUES (1, 1), (1, 2), (1, 1), (NULL, 3), (2, 3), (1, NULL)",
        "INSERT INTO days VALUES (1), (1)",
        "INSERT INTO owners VALUES (1, 'one'), (1, 'other'), (2, NULL), (3, 'missing')",
    ] {
        cassie.execute_sql(&session, statement, vec![]).unwrap();
    }
    let sql = "SELECT DISTINCT o.label FROM events e JOIN days d ON d.id = e.day_id \
        JOIN owners o ON o.id = e.owner_id ORDER BY 1 NULLS LAST";

    // Act
    let (star, _) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, joins), work) = super::star::pull::observe(|| answer(&cassie, &session, sql));
    let (ordinary, _) = answer(&cassie, &session, &sql.replace("DISTINCT ", ""));

    // Assert
    assert_eq!(pulled, star);
    assert_eq!(
        pulled,
        [vec![text("one")], vec![text("other")], vec![Value::Null]]
    );
    assert_eq!(ordinary.len(), 10);
    assert_eq!(joins, 0);
    assert_eq!(work.joined_rows, 3);
    assert_eq!(work.groups, 3);
    assert_eq!(work.retained_joined_rows, 0);
}

const ROLLUP: &str = "SELECT a.kind, GROUPING(a.kind) AS is_total, SUM(p.debit), COUNT(*) \
    FROM postings p \
    JOIN accounts a ON a.id = p.account_id \
    JOIN journals j ON j.id = p.journal_id \
    WHERE j.posted_on < DATE '2025-10-01' \
    GROUP BY ROLLUP(a.kind) \
    ORDER BY 2, 1 NULLS LAST";

#[test]
fn should_emit_rollup_groups_before_their_grand_total_without_row_joins() {
    // Arrange
    let (cassie, session) = ledger();

    // Act
    let (rows, joins) = answer(&cassie, &session, ROLLUP);

    // Assert
    assert_eq!(
        rows,
        [
            vec![
                text("asset"),
                Value::Int64(0),
                Value::Int64(500),
                Value::Int64(2)
            ],
            vec![
                text("expense"),
                Value::Int64(0),
                Value::Int64(200),
                Value::Int64(1)
            ],
            vec![
                text("revenue"),
                Value::Int64(0),
                Value::Int64(0),
                Value::Int64(2)
            ],
            vec![
                Value::Null,
                Value::Int64(1),
                Value::Int64(700),
                Value::Int64(5)
            ],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_emit_only_the_grand_total_when_no_fact_row_joins() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = ROLLUP.replace("< DATE '2025-10-01'", ">= DATE '2030-01-01'");

    // Act
    let (rows, joins) = answer(&cassie, &session, &sql);

    // Assert
    assert_eq!(
        rows,
        [vec![
            Value::Null,
            Value::Int64(1),
            Value::Null,
            Value::Int64(0)
        ]]
    );
    assert_eq!(joins, 0);
}

/// Refs #1851.
#[test]
fn should_pull_hidden_having_sums_given_two_dimensions() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT a.kind FROM postings p JOIN accounts a ON a.id = p.account_id         JOIN journals j ON j.id = p.journal_id GROUP BY a.kind         HAVING SUM(p.credit) > SUM(p.debit) ORDER BY 1";

    // Act
    let (star, star_joins) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, pull_joins), work) =
        super::star::pull::observe(|| answer(&cassie, &session, sql));

    // Assert
    assert_eq!(star, [vec![text("revenue")]]);
    assert_eq!(pulled, star);
    assert_eq!((star_joins, pull_joins), (0, 0));
    assert_eq!(work.joined_rows, 6);
    assert_eq!(work.retained_joined_rows, 0);
}

#[test]
fn should_filter_order_limit_star_groups_through_the_general_phases() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT a.kind, SUM(p.credit) AS c \
        FROM postings p JOIN accounts a ON a.id = p.account_id \
        GROUP BY a.kind HAVING SUM(p.credit) > 0 ORDER BY c DESC LIMIT 1";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(rows, [vec![text("revenue"), Value::Int64(1400)]]);
    assert_eq!(joins, 0);
}

#[test]
fn should_group_a_null_dimension_key_as_one_group() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT j.activity, COUNT(*) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        GROUP BY j.activity ORDER BY 1 NULLS FIRST";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![Value::Null, Value::Int64(3)],
            vec![text("financing"), Value::Int64(1)],
            vec![text("operating"), Value::Int64(4)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_window_over_star_groups_read_through_a_common_table_expression() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "WITH monthly AS ( \
            SELECT j.activity AS act, SUM(p.debit) AS d \
            FROM postings p JOIN journals j ON j.id = p.journal_id \
            WHERE p.account_id IS NOT NULL GROUP BY j.activity) \
        SELECT act, d, LAG(d) OVER (ORDER BY act) FROM monthly ORDER BY act";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("financing"), Value::Int64(0), Value::Null],
            vec![text("operating"), Value::Int64(550), Value::Int64(0)],
            vec![Value::Null, Value::Int64(270), Value::Int64(550)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_group_the_rows_visible_to_the_session_transaction() {
    // Arrange
    let (cassie, session) = ledger();
    for sql in ["BEGIN", "INSERT INTO postings VALUES (11, 4, 2, 1000, 0)"] {
        cassie.execute_sql(&session, sql, vec![]).expect("staged");
    }
    let sql = "SELECT a.kind, SUM(p.debit) \
        FROM postings p JOIN accounts a ON a.id = p.account_id \
        GROUP BY a.kind ORDER BY a.kind";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("asset"), Value::Int64(500)],
            vec![text("expense"), Value::Int64(1250)],
            vec![text("revenue"), Value::Int64(0)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_count_nullable_inputs_after_filtering_on_an_unselected_field() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT j.activity, COUNT(*), COUNT(p.account_id) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        WHERE p.credit BETWEEN 0 AND 0 \
        GROUP BY j.activity HAVING COUNT(*) > 1 ORDER BY 1";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("operating"), Value::Int64(3), Value::Int64(2)],
            vec![Value::Null, Value::Int64(2), Value::Int64(2)],
        ]
    );
    assert_eq!(joins, 0);
}

/// 200 facts, 199 in region 1 and one in region 2, behind a region index.
fn regional_facts() -> (crate::app::Cassie, crate::app::CassieSession) {
    let (cassie, session) = ledger();
    let facts = (1..=200)
        .map(|id| format!("({id}, {}, {})", if id == 200 { 2 } else { 1 }, id % 3))
        .collect::<Vec<_>>()
        .join(", ");
    for sql in [
        "CREATE TABLE regional (id INTEGER PRIMARY KEY, region INTEGER NOT NULL, kind INTEGER NOT NULL)"
            .to_owned(),
        "CREATE TABLE kinds (id INTEGER PRIMARY KEY, label TEXT NOT NULL)".to_owned(),
        "INSERT INTO kinds VALUES (0, 'zero'), (1, 'one'), (2, 'two')".to_owned(),
        format!("INSERT INTO regional VALUES {facts}"),
        "CREATE INDEX regional_region ON regional (region)".to_owned(),
    ] {
        cassie.execute_sql(&session, &sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

const REGIONAL: &str = "SELECT k.label, COUNT(*) FROM regional r \
    JOIN kinds k ON k.id = r.kind WHERE r.region = $1 GROUP BY k.label ORDER BY k.label";

#[test]
fn should_scan_instead_of_seeking_an_index_anchor_that_selects_most_rows() {
    // Arrange
    let (cassie, session) = regional_facts();
    let sql = REGIONAL.replace("$1", "1");

    // Act
    let (rows, joins) = answer(&cassie, &session, &sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("one"), Value::Int64(67)],
            vec![text("two"), Value::Int64(66)],
            vec![text("zero"), Value::Int64(66)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_read_only_the_selected_fact_rows_by_key() {
    // Arrange
    let (cassie, session) = regional_facts();
    let sql = REGIONAL.replace("$1", "2");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let (rows, joins) = answer(&cassie, &session, &sql);
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(rows, [vec![text("two"), Value::Int64(1)]]);
    assert_eq!(joins, 0);
    assert_eq!(after.prefix_scans - before.prefix_scans, 1);
    // Only the three-row dimension is scanned; the fact relation is read by key.
    assert_eq!(after.collection_scan_rows - before.collection_scan_rows, 3);
}

#[test]
fn should_keep_a_selective_anchor_on_the_indexed_chain_when_a_dimension_is_large() {
    // Arrange
    let (cassie, session) = regional_facts();
    let labels = (3..=200)
        .map(|id| format!("({id}, 'extra-{id}')"))
        .collect::<Vec<_>>()
        .join(", ");
    cassie
        .execute_sql(
            &session,
            &format!("INSERT INTO kinds VALUES {labels}"),
            vec![],
        )
        .expect("large dimension");
    let sql = REGIONAL.replace("$1", "2");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let (rows, _) = answer(&cassie, &session, &sql);
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(rows, [vec![text("two"), Value::Int64(1)]]);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}

#[test]
fn should_fold_a_staged_fact_row_the_index_read_cannot_see() {
    // Arrange
    let (cassie, session) = regional_facts();
    cassie
        .execute_sql(&session, "BEGIN", vec![])
        .expect("begin");
    cassie
        .execute_sql(&session, "INSERT INTO regional VALUES (201, 2, 0)", vec![])
        .expect("staged fact");
    let sql = REGIONAL.replace("$1", "2");

    // Act
    let (rows, _) = answer(&cassie, &session, &sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("two"), Value::Int64(1)],
            vec![text("zero"), Value::Int64(1)]
        ]
    );
}

#[test]
fn should_answer_index_selected_fact_aggregates_as_a_scan_does() {
    // Arrange
    let (cassie, session) = super::star_tests::ledger();
    let facts = (1..=600)
        .map(|id| {
            let region = if id % 50 == 0 {
                2
            } else if id % 7 == 0 {
                3
            } else {
                1
            };
            let amount = [9_000_000_000_000_000_i64, 15, -9_000_000_000_000_000, 1][id % 4];
            format!("({id}, {region}, {}, {amount})", id % 5)
        })
        .collect::<Vec<_>>()
        .join(", ");
    for sql in [
        "CREATE TABLE probe_fact (id INTEGER PRIMARY KEY, region INTEGER NOT NULL, \
            kind INTEGER NOT NULL, amount BIGINT)"
            .to_owned(),
        "CREATE TABLE probe_kind (id INTEGER PRIMARY KEY, label TEXT NOT NULL)".to_owned(),
        "INSERT INTO probe_kind VALUES (0, 'a'), (1, 'b'), (2, 'c'), (3, 'd')".to_owned(),
        format!("INSERT INTO probe_fact VALUES {facts}"),
        "CREATE INDEX probe_fact_region ON probe_fact (region, kind)".to_owned(),
    ] {
        cassie.execute_sql(&session, &sql, vec![]).expect("fixture");
    }
    let shapes = [
        "SELECT k.label, SUM(f.amount), COUNT(*), MIN(f.amount), MAX(f.amount) \
            FROM probe_fact f JOIN probe_kind k ON k.id = f.kind WHERE REGION \
            GROUP BY k.label ORDER BY k.label",
        "SELECT SUM(f.amount), COUNT(f.kind) FROM probe_fact f \
            JOIN probe_kind k ON k.id = f.kind WHERE REGION",
        "SELECT k.label, SUM(f.amount) FROM probe_fact f JOIN probe_kind k ON k.id = f.kind \
            WHERE REGION AND f.amount <> 1 GROUP BY k.label ORDER BY 1",
    ];
    // The `+ 0` forms bind no index, so the fact relation is scanned whole.
    let predicates = [
        ("f.region = 2", "f.region + 0 = 2"),
        ("f.region = 3", "f.region + 0 = 3"),
        (
            "f.region = 2 AND f.kind = 0",
            "f.region + 0 = 2 AND f.kind + 0 = 0",
        ),
        (
            "f.region = 3 AND f.kind BETWEEN 1 AND 3",
            "f.region + 0 = 3 AND f.kind + 0 BETWEEN 1 AND 3",
        ),
        ("f.region = 9", "f.region + 0 = 9"),
    ];

    // Act
    let mut selected = 0;
    let mut mismatches = Vec::new();
    for shape in shapes {
        for (indexed, scanned) in predicates {
            let before = cassie.runtime.snapshot().read_paths;
            let (by_key, _) = answer(&cassie, &session, &shape.replace("REGION", indexed));
            let after = cassie.runtime.snapshot().read_paths;
            if after.collection_scan_rows - before.collection_scan_rows < 600 {
                selected += 1;
            }
            let (by_scan, _) = answer(&cassie, &session, &shape.replace("REGION", scanned));
            if by_key != by_scan {
                mismatches.push(format!("{shape} WHERE {indexed}"));
            }
        }
    }

    // Assert
    assert!(mismatches.is_empty(), "{mismatches:?}");
    assert_eq!(selected, 7, "index-selected answers");
}

#[test]
fn should_group_many_keys_across_batches_like_one_pass() {
    // Arrange
    let (cassie, session) = ledger();
    let dims = (0..1_300)
        .map(|id| format!("({id}, 'd{id}')"))
        .collect::<Vec<_>>()
        .join(", ");
    let facts = (1..=3_000)
        .map(|id| format!("({id}, {})", id % 1_300))
        .collect::<Vec<_>>()
        .join(", ");
    for sql in [
        "CREATE TABLE dims (id INTEGER PRIMARY KEY, label TEXT NOT NULL)".to_owned(),
        "CREATE TABLE facts (id INTEGER PRIMARY KEY, dim_id INTEGER NOT NULL)".to_owned(),
        format!("INSERT INTO dims VALUES {dims}"),
        format!("INSERT INTO facts VALUES {facts}"),
    ] {
        cassie.execute_sql(&session, &sql, vec![]).expect("fixture");
    }
    let sql = "SELECT d.label, COUNT(*) FROM facts f JOIN dims d ON d.id = f.dim_id \
        GROUP BY d.label ORDER BY d.label";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    let counts = rows
        .iter()
        .map(|row| match row[1] {
            Value::Int64(count) => count,
            _ => -1,
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1_300);
    assert_eq!(counts.iter().sum::<i64>(), 3_000);
    assert_eq!(counts.iter().filter(|count| **count == 3).count(), 400);
    assert_eq!(joins, 0);
}

#[test]
fn should_stop_remembering_groups_past_the_batch_limit() {
    // Arrange
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut memo = super::star_groups::Memo::new(&controls, 1).expect("memo");

    // Act
    let limit = super::star_groups::Memo::LIMIT;
    for key in 0..limit + 5 {
        memo.remember(&[u64::try_from(key).expect("key")], key)
            .expect("remember");
    }

    // Assert
    assert_eq!(memo.get(&[0]), Some(0));
    assert_eq!(
        memo.get(&[super::star_groups::Memo::LIMIT as u64 - 1]),
        Some(1_023)
    );
    assert_eq!(
        memo.get(&[super::star_groups::Memo::LIMIT as u64 + 4]),
        None
    );
}

#[test]
fn should_count_the_examined_fact_rows_when_packed_star_output_is_empty() {
    // Arrange
    let (cassie, session) = ledger();
    for sql in [
        "CREATE TABLE sparse_fact (id INTEGER PRIMARY KEY, bucket INTEGER NOT NULL, \
            dimension INTEGER NOT NULL, amount INTEGER NOT NULL)",
        "CREATE TABLE sparse_dimension (id INTEGER PRIMARY KEY)",
        "INSERT INTO sparse_dimension VALUES (1), (2)",
        "INSERT INTO sparse_fact VALUES (1,9,1,2), (2,9,2,10), (3,9,2,100)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    let sql = "SELECT d.id, SUM(f.amount) FROM sparse_fact AS f \
        JOIN sparse_dimension AS d ON d.id = f.dimension WHERE f.bucket = 3 \
        GROUP BY d.id ORDER BY d.id";
    let before = cassie.runtime.snapshot();
    let (cold, _) = answer(&cassie, &session, sql);
    answer(&cassie, &session, sql);
    let warm_before = cassie.runtime.snapshot();

    // Act
    let (warm, _) = answer(&cassie, &session, sql);
    let warm_after = cassie.runtime.snapshot();

    // Assert
    assert_eq!(cold, Vec::<Vec<Value>>::new());
    assert_eq!(warm, cold);
    assert_eq!(
        warm_after.read_paths.collection_scan_rows - warm_before.read_paths.collection_scan_rows,
        5
    );
    assert_eq!(
        warm_after.storage.data.reads - warm_before.storage.data.reads,
        1
    );
    assert!(warm_before.storage.data.reads > before.storage.data.reads);
}

#[test]
fn should_pack_a_warm_scalar_literal_between_before_transport() {
    // Arrange
    let (cassie, session) = ledger();
    for sql in [
        "CREATE TABLE sparse_aggregate (id INTEGER PRIMARY KEY, bucket INTEGER NOT NULL, amount INTEGER NOT NULL)",
        "INSERT INTO sparse_aggregate VALUES (1,9,2), (2,11,10), (3,12,100)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    let sql = "SELECT SUM(amount), COUNT(*) FROM sparse_aggregate WHERE bucket BETWEEN 2 AND 4";
    let (cold, _) = answer(&cassie, &session, sql);
    answer(&cassie, &session, sql);
    let before = cassie.runtime.snapshot();

    // Act
    let (warm, _) = answer(&cassie, &session, sql);
    let after = cassie.runtime.snapshot();

    // Assert
    assert_eq!(cold, [vec![Value::Null, Value::Int64(0)]]);
    assert_eq!(warm, cold);
    assert_eq!(after.storage.data.reads, before.storage.data.reads);
}

#[test]
fn should_admit_duplicate_star_matches_in_bounded_packed_probes() {
    // Arrange
    const MATCHES: i64 = 257;
    let (cassie, session) = ledger();
    let dimension_rows = (1..=MATCHES)
        .map(|id| format!("({id}, 1, 2)"))
        .collect::<Vec<_>>()
        .join(", ");
    for sql in [
        "CREATE TABLE packed_probe_fact (id INTEGER PRIMARY KEY, bucket INTEGER NOT NULL, \
            join_key INTEGER NOT NULL, amount INTEGER NOT NULL)"
            .to_owned(),
        "CREATE TABLE packed_probe_dim (id INTEGER PRIMARY KEY, join_key INTEGER NOT NULL, \
            target INTEGER NOT NULL)"
            .to_owned(),
        "CREATE TABLE packed_probe_target (id INTEGER PRIMARY KEY, target INTEGER NOT NULL)"
            .to_owned(),
        "INSERT INTO packed_probe_fact VALUES (1,1,1,3), (2,9,1,99), (3,9,1,99)".to_owned(),
        format!("INSERT INTO packed_probe_dim VALUES {dimension_rows}"),
        "INSERT INTO packed_probe_target VALUES (1,2), (2,2)".to_owned(),
    ] {
        cassie.execute_sql(&session, &sql, vec![]).expect("fixture");
    }
    let query = "SELECT t.target, COUNT(*), SUM(f.amount) FROM packed_probe_fact AS f \
        JOIN packed_probe_dim AS d ON d.join_key = f.join_key \
        JOIN packed_probe_target AS t ON t.target = d.target \
        WHERE BUCKET GROUP BY t.target ORDER BY t.target";
    let packed = query.replace("BUCKET", "f.bucket = 1");
    let unpacked = query.replace("BUCKET", "1 = f.bucket");
    for sql in [&packed, &unpacked] {
        answer(&cassie, &session, sql);
        answer(&cassie, &session, sql);
    }
    let measure = |sql| {
        let (result, memory) = cassie
            .execute_sql_with_cancellation_converted(
                &session,
                sql,
                vec![],
                &cassie_runtime::controls::QueryCancellationHandle::new(),
                |result, controls| Ok((result, controls.request_memory().clone())),
            )
            .expect("query");
        let rows = result.rows().to_vec();
        drop(result);
        (rows, memory.peak_bytes(), memory.current_bytes())
    };

    // Act
    let (packed_rows, packed_peak, packed_remaining) = measure(&packed);
    let (unpacked_rows, unpacked_peak, unpacked_remaining) = measure(&unpacked);

    // Assert
    assert_eq!(
        packed_rows,
        [vec![
            Value::Int64(2),
            Value::Int64(2 * MATCHES),
            Value::Int64(6 * MATCHES)
        ]]
    );
    assert_eq!(packed_rows, unpacked_rows);
    // Observe a conservative fraction of the probe reservation difference on
    // the same warm relation and for the same duplicate matches.
    let saved_bytes =
        (crate::executor::batch::DEFAULT_BATCH_SIZE - 256) * std::mem::size_of::<usize>();
    assert!(
        unpacked_peak.saturating_sub(packed_peak) >= saved_bytes,
        "{packed_peak} vs {unpacked_peak}"
    );
    assert_eq!((packed_remaining, unpacked_remaining), (0, 0));
}

/// Refs #1851. Match the SQL suite's original four-MiB sales report.
#[test]
fn should_pull_the_full_sales_report_given_the_original_memory_limit() {
    // Arrange
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 4 * 1024 * 1024;
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = crate::Cassie::new_in_memory_with_config(config).unwrap();
    cassie.startup().unwrap();
    let session = cassie.create_session("root", None);
    for statement in [
        "CREATE TABLE cal (day_id INTEGER PRIMARY KEY, holiday BOOLEAN)",
        "CREATE TABLE reg (id INTEGER PRIMARY KEY, name TEXT)",
        "CREATE TABLE sales (id INTEGER PRIMARY KEY, day_id INTEGER, region_id INTEGER,             net INTEGER, kind TEXT)",
        "INSERT INTO cal SELECT x, x % 2 = 0 FROM generate_series(1, 100) s(x)",
        "INSERT INTO reg VALUES (1, 'a'), (2, 'b'), (3, NULL), (4, 'd')",
    ] {
        cassie.execute_sql(&session, statement, vec![]).unwrap();
    }
    for start in (0..8).map(|batch| batch * 1000) {
        let statement = format!(
            "INSERT INTO sales SELECT x, x % 100 + 1, x % 4 + 1, x % 7,              CASE WHEN x % 3 = 0 THEN 'debit' ELSE 'credit' END              FROM generate_series({}, {}) s(x)",
            start + 1,
            start + 1000
        );
        cassie.execute_sql(&session, &statement, vec![]).unwrap();
    }
    let sql = "SELECT r.name,         SUM(CASE WHEN s.kind = 'debit' THEN s.net ELSE 0 END),         SUM(CASE WHEN s.kind = 'credit' THEN -s.net ELSE 0 END)         FROM sales s JOIN cal d ON d.day_id = s.day_id JOIN reg r ON r.id = s.region_id         WHERE d.holiday AND r.name <> 'zz' GROUP BY r.name ORDER BY 1";

    // Act
    let (star, star_joins) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, pull_joins), work) =
        super::star::pull::observe(|| answer(&cassie, &session, sql));

    // Assert
    assert_eq!(
        star,
        [
            vec![text("b"), Value::Int64(1997), Value::Int64(-4005)],
            vec![text("d"), Value::Int64(1999), Value::Int64(-3999)],
        ]
    );
    assert_eq!(pulled, star);
    assert_eq!((star_joins, pull_joins), (0, 0));
    assert_eq!(work.joined_rows, 4000);
    assert_eq!(work.groups, 2);
    assert_eq!(work.compiled, 2);
    assert_eq!(work.retained_joined_rows, 0);
}

/// Refs #1851
#[test]
fn should_pull_conditional_sums_given_duplicate_dimensions_dates_and_nulls() {
    // Arrange
    let (cassie, session) = ledger();
    for statement in [
        "CREATE TABLE cal (day_id INT, holiday BOOLEAN, day DATE)",
        "CREATE TABLE reg (id INT, name TEXT)",
        "CREATE TABLE sales (day_id INT, region_id INT, net INT, kind TEXT)",
        "INSERT INTO cal VALUES (1, true, DATE '2026-01-01'), (1, true, DATE '2026-01-02'),          (2, NULL, DATE '2026-01-01'), (3, true, DATE '2025-12-31'), (4, true, DATE '2026-02-01')",
        "INSERT INTO reg VALUES (1, 'b'), (1, 'b'), (2, 'd'), (3, NULL), (4, 'zz')",
        "INSERT INTO sales VALUES (1, 1, 5, 'debit'), (1, 1, 3, 'credit'), (1, 2, NULL, 'debit'),          (1, 2, 7, 'credit'), (1, 2, 42, NULL), (2, 2, 9, 'credit'), (3, 2, 9, 'credit'),          (4, 2, 9, 'credit'), (1, 3, 9, 'debit'), (1, 4, 9, 'debit'), (1, NULL, 1, 'debit'),          (1, 99, 1, 'debit'), (NULL, 1, 1, 'debit')",
    ] {
        cassie.execute_sql(&session, statement, vec![]).unwrap();
    }
    let sql = "SELECT r.name, SUM(CASE WHEN s.kind = 'debit' THEN s.net ELSE 0 END),         SUM(CASE WHEN s.kind = 'credit' THEN -s.net ELSE 0 END)         FROM sales s JOIN cal d ON d.day_id = s.day_id JOIN reg r ON r.id = s.region_id         WHERE d.holiday AND d.day >= DATE '2026-01-01' AND d.day < DATE '2026-02-01'         AND r.name <> 'zz' GROUP BY r.name ORDER BY 1";
    let fallback = sql.replace("d.day_id = s.day_id", "d.day_id + 0 = s.day_id");

    // Act
    let (star, star_joins) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, pull_joins), work) =
        super::star::pull::observe(|| answer(&cassie, &session, sql));
    let ((rows, row_joins), declined) =
        super::star::pull::observe(|| answer(&cassie, &session, &fallback));

    // Assert
    assert_eq!(
        star,
        [
            vec![text("b"), Value::Int64(20), Value::Int64(-12)],
            vec![text("d"), Value::Int64(0), Value::Int64(-14)],
        ]
    );
    assert_eq!(pulled, star);
    assert_eq!(rows, star);
    assert_eq!(star_joins, 0);
    assert_eq!(pull_joins, 0);
    assert!(row_joins > 0);
    assert_eq!(work.joined_rows, 14);
    assert_eq!(work.groups, 2);
    assert!(work.group_bytes > 0);
    assert_eq!(work.compiled, 2);
    assert_eq!(work.retained_joined_rows, 0);
    assert_eq!(declined.joined_rows, 0);
}

/// Refs #1851
#[test]
fn should_preserve_lazy_negation_given_unselected_minimum_and_staged_credit() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT a.kind, SUM(CASE WHEN p.credit > 0 THEN -p.debit ELSE 0 END),         SUM(CASE WHEN p.credit > 0 THEN p.credit ELSE 0 END)         FROM postings p JOIN accounts a ON a.id = p.account_id         JOIN journals j ON j.id = p.journal_id         WHERE a.kind = 'revenue' GROUP BY a.kind ORDER BY 1";
    for statement in [
        "BEGIN",
        "INSERT INTO postings VALUES (10, 5, 1, -2147483648, 0)",
    ] {
        cassie.execute_sql(&session, statement, vec![]).unwrap();
    }

    // Act
    let (star, _) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, joins), work) = super::star::pull::observe(|| answer(&cassie, &session, sql));
    cassie
        .execute_sql(
            &session,
            "UPDATE postings SET credit = 1 WHERE line_no = 5",
            vec![],
        )
        .unwrap();
    let (failure, _) = super::star::pull::observe(|| cassie.execute_sql(&session, sql, vec![]));
    cassie.execute_sql(&session, "ROLLBACK", vec![]).unwrap();

    // Assert
    assert_eq!(
        star,
        [vec![text("revenue"), Value::Int64(0), Value::Int64(1400)]]
    );
    assert_eq!(pulled, star);
    assert_eq!(joins, 0);
    assert_eq!(work.joined_rows, 3);
    assert!(failure.is_err());
}

/// Refs #1851
#[test]
fn should_keep_pinned_facts_given_a_commit_between_build_and_probe() {
    use std::sync::Arc;

    // Arrange
    let (cassie, session) = ledger();
    let cassie = Arc::new(cassie);
    let writer = cassie.create_session("tester", None);
    let commit = Arc::clone(&cassie);
    let hook = crate::executor::JoinReadProbe::install(move || {
        commit
            .execute_sql(
                &writer,
                "INSERT INTO postings VALUES (10, 7, 1, 0, 30)",
                vec![],
            )
            .unwrap();
    });
    let sql = "SELECT a.kind, SUM(CASE WHEN p.credit > 0 THEN p.credit ELSE 0 END),         SUM(CASE WHEN p.debit > 0 THEN -p.debit ELSE 0 END)         FROM postings p JOIN accounts a ON a.id = p.account_id         JOIN journals j ON j.id = p.journal_id WHERE a.kind = 'revenue' GROUP BY a.kind";

    // Act
    let ((pinned, _), before) = super::star::pull::observe(|| answer(&cassie, &session, sql));
    drop(hook);
    let ((fresh, _), after) = super::star::pull::observe(|| answer(&cassie, &session, sql));

    // Assert
    assert_eq!(
        pinned,
        [vec![text("revenue"), Value::Int64(1400), Value::Int64(0)]]
    );
    assert_eq!(
        fresh,
        [vec![text("revenue"), Value::Int64(1430), Value::Int64(0)]]
    );
    assert_eq!(before.joined_rows, 2);
    assert_eq!(after.joined_rows, 3);
}

/// Refs #1851. The full `read_memory` fixture exercises the same report at scale.
#[test]
fn should_match_the_sales_report_totals_given_preaggregated_fixture_inputs() {
    // Arrange
    let (cassie, session) = ledger();
    for statement in [
        "CREATE TABLE cal (day_id INT, holiday BOOLEAN)",
        "CREATE TABLE reg (id INT, name TEXT)",
        "CREATE TABLE sales (day_id INT, region_id INT, net INT, kind TEXT)",
        "INSERT INTO cal VALUES (1, false), (2, true)",
        "INSERT INTO reg VALUES (1, 'a'), (2, 'b'), (3, NULL), (4, 'd')",
        "INSERT INTO sales VALUES (2, 2, 1997, 'debit'), (2, 2, 4005, 'credit'),          (2, 4, 1999, 'debit'), (2, 4, 3999, 'credit'), (1, 1, 10, 'credit'), (1, 3, 7, 'debit')",
    ] {
        cassie.execute_sql(&session, statement, vec![]).unwrap();
    }
    let sql = "SELECT r.name,          SUM(CASE WHEN s.kind = 'debit' THEN s.net ELSE 0 END),          SUM(CASE WHEN s.kind = 'credit' THEN -s.net ELSE 0 END)          FROM sales s JOIN cal d ON d.day_id = s.day_id JOIN reg r ON r.id = s.region_id          WHERE d.holiday AND r.name <> 'zz' GROUP BY r.name ORDER BY 1";

    // Act
    let (star, _) = super::star::pull::callback(|| answer(&cassie, &session, sql));
    let ((pulled, _), work) = super::star::pull::observe(|| answer(&cassie, &session, sql));

    // Assert
    assert_eq!(pulled, star);
    assert_eq!(
        pulled,
        [
            vec![text("b"), Value::Int64(1997), Value::Int64(-4005)],
            vec![text("d"), Value::Int64(1999), Value::Int64(-3999)],
        ]
    );
    assert_eq!(work.joined_rows, 4);
    assert_eq!(work.compiled, 2);
}
