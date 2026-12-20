//! Issue #1358: eligible queries over column tables read vector batches (no row
//! documents), equal the heap tables, and report why the rest read documents.

use super::pair::{with_pair, with_pair_config, Pair, COL, ROW};
use cassie::types::Value;
use cassie_storage::adapter::ColumnVectorReadSnapshot;

#[path = "vector_execution/uuid_between.rs"]
mod uuid_between;

const COLUMNS: &str = "g TEXT, k INT, v INT, f FLOAT, b BOOLEAN";
const ROWS: &str = "('a',1,10,1.5,true),('a',1,NULL,2.5,false),('b',2,30,NULL,true),\
    ('b',NULL,30,4.5,NULL),(NULL,2,50,5.5,false),('c',NULL,NULL,NULL,true),\
    (NULL,NULL,-7,0.25,NULL),('a',1,10,1.5,true)";
const SHAPES: [&str; 9] = [
    "SELECT COUNT(*), COUNT(v), SUM(v), MIN(v), MAX(v) FROM {t}",
    "SELECT COUNT(f), SUM(f), MIN(f), MAX(f) FROM {t}",
    "SELECT g, COUNT(*), SUM(v), MIN(v), MAX(v) FROM {t} GROUP BY g",
    "SELECT k, COUNT(v), SUM(f), MAX(f) FROM {t} GROUP BY k",
    "SELECT SUM(v) FROM {t} WHERE k = 1",
    "SELECT g, MAX(v) FROM {t} WHERE v > 5 AND k IS NOT NULL GROUP BY g",
    "SELECT v, f FROM {t} WHERE v >= 10",
    "SELECT g, b FROM {t} WHERE f IS NOT NULL",
    "SELECT COUNT(*) FROM {t} WHERE v > 1000",
];

fn table(template: &str, mode: &str) -> String {
    Pair::resolved(template, "t", mode)
}

fn vector(pair: &Pair) -> ColumnVectorReadSnapshot {
    pair.cassie.midge.column_vector_reads_for_diagnostics()
}

fn plan(pair: &Pair, sql: &str) -> String {
    match &pair.run(&format!("EXPLAIN {sql}"))[0][0] {
        Value::String(plan) => plan.clone(),
        other => panic!("EXPLAIN returned {other:?}"),
    }
}

fn token<'a>(plan: &'a str, name: &str) -> &'a str {
    plan.split_ascii_whitespace()
        .find_map(|part| part.strip_prefix(&format!("{name}=")))
        .unwrap_or_else(|| panic!("token {name} absent from {plan}"))
}

fn sorted(mut rows: Vec<Vec<Value>>) -> Vec<Vec<Value>> {
    rows.sort_by_key(|row| format!("{row:?}"));
    rows
}

#[test]
fn should_equal_the_heap_table_for_every_issue_shape() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        for shape in SHAPES {
            // Act
            let heap = sorted(pair.run(&table(shape, ROW)));
            let column = sorted(pair.run(&table(shape, COL)));

            // Assert
            assert_eq!(column, heap, "{shape}");
        }
    });
}

#[test]
fn should_read_every_issue_shape_through_vector_batches_without_row_documents() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        for shape in &SHAPES[..8] {
            let before = vector(pair);

            // Act
            pair.run(&table(shape, COL));
            let delta = vector(pair).since(before);

            // Assert
            assert!(delta.batches > 0, "{shape}: batches");
            assert_eq!(delta.row_documents_built, 0, "{shape}: row documents");
        }
    });
}

#[test]
fn should_read_row_documents_for_the_same_query_when_vector_batches_are_disabled() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        let sql = table(SHAPES[0], COL);
        let vector_rows = pair.run(&sql);
        pair.cassie
            .midge
            .set_column_vector_enabled_for_diagnostics(false);
        let before = vector(pair);

        // Act
        let document_rows = pair.run(&sql);
        let delta = vector(pair).since(before);
        pair.cassie
            .midge
            .set_column_vector_enabled_for_diagnostics(true);

        // Assert
        assert_eq!(document_rows, vector_rows);
        assert_eq!(delta.batches, 0);
        assert!(delta.row_documents_built > 0);
    });
}

#[test]
fn should_report_the_vector_path_in_the_plan_output() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        let sql = table("SELECT g, SUM(v) FROM {t} GROUP BY g", COL);

        // Act
        let explained = plan(pair, &sql);
        let analyzed = plan(pair, &format!("ANALYZE {sql}"));

        // Assert
        assert_eq!(token(&explained, "column_vector"), "eligible");
        assert_eq!(token(&explained, "column_vector_reason"), "none");
        assert!(
            token(&analyzed, "column_vector_batches_delta")
                .parse::<u64>()
                .expect("number")
                > 0
        );
        assert_eq!(token(&analyzed, "row_documents_delta"), "0");
    });
}

#[test]
fn should_read_common_type_filters_through_vector_batches() {
    // Arrange
    with_pair(|pair| {
        seed_common_types(pair);
        for query in [
            "SELECT p FROM {t} WHERE p = 'b'",
            "SELECT u FROM {t} WHERE u >= \
             '00000000-0000-0000-0000-000000000002'",
            "SELECT d FROM {t} WHERE d BETWEEN DATE '2026-01-01' AND DATE '2026-01-02'",
            "SELECT COUNT(*) FROM {t} WHERE p IS NOT NULL",
            "SELECT p FROM {t} WHERE p IS NOT DISTINCT FROM 'b'",
            "SELECT p FROM {t} WHERE NOT active",
        ] {
            let heap = sorted(pair.run(&Pair::resolved(query, "t", "common_row")));
            let sql = Pair::resolved(query, "t", "common_col");
            let explained = plan(pair, &sql);
            let before = vector(pair);

            // Act
            let column = sorted(pair.run(&sql));
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(column, heap, "{sql}");
            assert_eq!(
                token(&explained, "column_vector"),
                "eligible",
                "{explained}"
            );
            assert!(delta.batches > 0, "{sql}");
            assert_eq!(delta.row_documents_built, 0, "{sql}");
        }
    });
}

#[test]
fn should_rank_common_types_through_vector_batches() {
    // Arrange
    with_pair(|pair| {
        seed_common_types(pair);
        for query in [
            "SELECT p, d FROM {t} ORDER BY p DESC LIMIT 2",
            "SELECT u, d FROM {t} ORDER BY u ASC LIMIT 2",
            "SELECT p, d FROM {t} ORDER BY d DESC LIMIT 2",
            "SELECT p, amount FROM {t} ORDER BY amount ASC LIMIT 2",
            "SELECT p, ts FROM {t} ORDER BY ts DESC LIMIT 2",
        ] {
            let heap = pair.run(&Pair::resolved(query, "t", "common_row"));
            let sql = Pair::resolved(query, "t", "common_col");
            let explained = plan(pair, &sql);
            let before = vector(pair);

            // Act
            let column = pair.run(&sql);
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(column, heap, "{sql}");
            assert_eq!(
                token(&explained, "column_vector"),
                "eligible",
                "{explained}"
            );
            assert!(delta.batches > 0, "{sql}");
            assert_eq!(delta.row_documents_built, 0, "{sql}");
        }
    });
}

fn seed_common_types(pair: &Pair) {
    pair.run(
        "CREATE TABLE t_common_row \
         (p TEXT, u UUID, d DATE, amount NUMERIC(18,2), ts TIMESTAMP, active BOOLEAN)",
    );
    pair.run(
        "CREATE TABLE t_common_col \
         (p TEXT, u UUID, d DATE, amount NUMERIC(18,2), ts TIMESTAMP, active BOOLEAN) \
         WITH (storage = column_store)",
    );
    for mode in [ROW, COL] {
        pair.run(&format!(
            "INSERT INTO t_common_{mode} VALUES \
             ('a','00000000-0000-0000-0000-000000000001',DATE '2026-01-01',10.25, \
              TIMESTAMP '2026-01-01 12:00:00', true), \
             ('b','00000000-0000-0000-0000-000000000002',DATE '2026-01-02',20.50, \
              TIMESTAMP '2026-01-02 12:00:00', false), \
             ('c','00000000-0000-0000-0000-000000000003',DATE '2026-01-03',-3.75, \
              TIMESTAMP '2026-01-03 12:00:00', NULL)"
        ));
    }
}

#[test]
fn should_aggregate_common_types_through_vector_batches() {
    // Arrange
    with_pair(|pair| {
        let columns = "u UUID, amount NUMERIC(18,2), note TEXT, active BOOLEAN";
        pair.run(&format!("CREATE TABLE t_aggregate_row ({columns})"));
        pair.run(&format!(
            "CREATE TABLE t_aggregate_col ({columns}) WITH (storage = column_store)"
        ));
        let values = "('00000000-0000-0000-0000-000000000001', 10.25, 'a', false), \
                      ('00000000-0000-0000-0000-000000000001', 20.50, NULL, true), \
                      ('00000000-0000-0000-0000-000000000002', -3.75, 'b', false)";
        for table in ["t_aggregate_row", "t_aggregate_col"] {
            pair.run(&format!("INSERT INTO {table} VALUES {values}"));
        }
        for query in [
            "SELECT SUM(amount), AVG(amount), MIN(amount), MAX(amount) FROM {t}",
            "SELECT u, COUNT(note), SUM(amount) FROM {t} GROUP BY u",
            "SELECT COUNT(note), COUNT(DISTINCT note) FROM {t}",
            "SELECT COUNT(*) FILTER (WHERE amount > 10), \
             SUM(amount) FILTER (WHERE note IS NOT NULL) FROM {t}",
            "SELECT u, COUNT(*) FILTER (WHERE amount > 0), \
             SUM(amount) FILTER (WHERE note IS NOT NULL) FROM {t} GROUP BY u",
            "SELECT u FROM {t} GROUP BY u HAVING MAX(amount) > 0",
            "SELECT u FROM {t} GROUP BY u HAVING BOOL_OR(active)",
            "SELECT SUM(CASE WHEN note IS NOT NULL THEN amount ELSE 0 END) FROM {t}",
        ] {
            let heap = sorted(pair.run(&Pair::resolved(query, "t", "aggregate_row")));
            let sql = Pair::resolved(query, "t", "aggregate_col");
            let explained = plan(pair, &sql);
            let before = vector(pair);

            // Act
            let column = sorted(pair.run(&sql));
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(column, heap, "{sql}");
            assert_eq!(
                token(&explained, "column_vector"),
                "eligible",
                "{explained}"
            );
            assert!(delta.batches > 0, "{sql}");
            assert_eq!(delta.row_documents_built, 0, "{sql}");
        }
    });
}

#[test]
fn should_aggregate_the_bound_uuid_date_range_through_vector_batches() {
    // Arrange
    with_pair(|pair| {
        let columns = "partition_key TEXT NOT NULL, owner_id UUID NOT NULL, \
                       record_id UUID NOT NULL, occurred_on DATE NOT NULL, \
                       amount NUMERIC(18,2) NOT NULL, \
                       PRIMARY KEY (partition_key, owner_id, record_id)";
        let uuid = |suffix| format!("00000000-0000-0000-0000-{suffix:012}");
        let values = [
            (1, 1, 101, "2026-01-01", "90071992547409.93"),
            (1, 1, 102, "2026-01-02", "0.01"),
            (1, 2, 103, "2026-02-02", "10.255"),
            (2, 2, 104, "2026-02-02", "-3.755"),
            (1, 1, 105, "2026-04-01", "12.00"),
            (3, 3, 106, "2026-02-02", "700.00"),
        ]
        .into_iter()
        .map(|(part, owner, record, date, amount)| {
            format!(
                "('p{part}','{}','{}',DATE '{date}',{amount})",
                uuid(owner),
                uuid(record)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
        pair.create("facts", columns, &values);
        let query = "SELECT COUNT(*),SUM(amount) FROM {facts} WHERE partition_key='p1' \
                     AND owner_id=$1 AND occurred_on BETWEEN DATE '2026-01-01' AND DATE '2026-03-31'";
        let bind = |sql: &str| {
            pair.cassie
                .execute_sql(&pair.session, sql, vec![Value::String(uuid(1))])
                .unwrap_or_else(|error| panic!("{sql}: {error}"))
                .rows()
                .to_vec()
        };
        let heap = bind(&Pair::resolved(query, "facts", ROW));
        let column_sql = Pair::resolved(query, "facts", COL);
        let explained = bind(&format!("EXPLAIN {column_sql}"));
        let before = vector(pair);

        // Act
        let column = bind(&column_sql);
        let delta = vector(pair).since(before);

        // Assert
        assert_eq!(column, heap);
        assert_eq!(
            column,
            vec![vec![Value::Int64(2), Value::from("90071992547409.94")]]
        );
        let explained = explained[0][0].as_str().expect("EXPLAIN text");
        assert_eq!(token(explained, "column_vector"), "eligible", "{explained}");
        assert!(delta.batches > 0);
        assert_eq!(delta.row_documents_built, 0);
    });
}

#[test]
fn should_preserve_between_truth_on_vector_batches() {
    // Arrange
    with_pair(|pair| {
        pair.create(
            "ranges",
            "d DATE, lo DATE, hi DATE",
            "('2026-01-01','2026-01-01','2026-03-31'), \
             ('2026-03-31','2026-03-31','2026-01-01'), \
             ('2026-04-01','2026-01-01','2026-03-31'), \
             (NULL,'2026-01-01','2026-03-31'), \
             ('2026-02-01',NULL,'2026-03-31'), \
             ('2026-04-01',NULL,'2026-03-31')",
        );
        for (predicate, expected) in [
            ("d BETWEEN lo AND hi", 1),
            ("d NOT BETWEEN lo AND hi", 3),
            ("d BETWEEN SYMMETRIC lo AND hi", 2),
            ("d NOT BETWEEN SYMMETRIC lo AND hi", 1),
            ("(d BETWEEN lo AND hi) IS UNKNOWN", 2),
            ("(d BETWEEN SYMMETRIC lo AND hi) IS UNKNOWN", 3),
        ] {
            let heap = pair.run(&format!(
                "SELECT COUNT(*) FROM ranges_row WHERE {predicate}"
            ));
            let before = vector(pair);

            // Act
            let column = pair.run(&format!(
                "SELECT COUNT(*) FROM ranges_col WHERE {predicate}"
            ));
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(column, heap, "{predicate}");
            assert_eq!(column, vec![vec![Value::Int64(expected)]], "{predicate}");
            assert!(delta.batches > 0, "{predicate}");
            assert_eq!(delta.row_documents_built, 0, "{predicate}");
        }
    });
}

#[test]
fn should_keep_a_between_predicate_with_a_user_function_on_the_row_path() {
    // Arrange
    with_pair(|pair| {
        pair.create(
            "ranges",
            "d DATE, include_row BOOLEAN",
            "('2026-01-01',false),('2026-02-01',true),('2026-04-01',true)",
        );
        pair.run(
            r#"CREATE FUNCTION include_fact(flag BOOLEAN) RETURNS BOOLEAN IMMUTABLE AS "flag""#,
        );
        let predicate =
            "include_fact(include_row) AND d BETWEEN DATE '2026-01-01' AND DATE '2026-03-31'";
        let heap = pair.run(&format!(
            "SELECT COUNT(*) FROM ranges_row WHERE {predicate}"
        ));
        let sql = format!("SELECT COUNT(*) FROM ranges_col WHERE {predicate}");
        let explained = plan(pair, &sql);
        let before = vector(pair);

        // Act
        let column = pair.run(&sql);
        let delta = vector(pair).since(before);

        // Assert
        assert_eq!(column, heap);
        assert_eq!(column, vec![vec![Value::Int64(1)]]);
        assert_eq!(
            token(&explained, "column_vector"),
            "fallback",
            "{explained}"
        );
        assert_eq!(
            token(&explained, "column_vector_reason"),
            "column-vector-unsupported-expression"
        );
        assert_eq!(delta.batches, 0);
        assert!(delta.row_documents_built > 0);
    });
}

#[test]
fn should_keep_session_time_zone_comparisons_on_the_row_path() {
    // Arrange
    with_pair(|pair| {
        pair.create(
            "ranges",
            "d DATE, ts TIMESTAMPTZ",
            "('2026-01-15',TIMESTAMPTZ '2026-01-01 05:00:00+00'), \
             ('2026-04-01',TIMESTAMPTZ '2026-01-01 05:00:00+00')",
        );
        let predicate = "ts = DATE '2026-01-01' \
                         AND d BETWEEN DATE '2026-01-01' AND DATE '2026-03-31'";
        let sql = format!("SELECT COUNT(*) FROM ranges_col WHERE {predicate}");
        for (time_zone, expected) in [("America/New_York", 1), ("UTC", 0)] {
            pair.run(&format!("SET TIME ZONE '{time_zone}'"));
            let heap = pair.run(&format!(
                "SELECT COUNT(*) FROM ranges_row WHERE {predicate}"
            ));
            let before = vector(pair);

            // Act
            let column = pair.run(&sql);
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(column, heap, "{time_zone}");
            assert_eq!(column, vec![vec![Value::Int64(expected)]], "{time_zone}");
            assert_eq!(delta.batches, 0, "{time_zone}");
            assert!(delta.row_documents_built > 0, "{time_zone}");
        }
    });
}

#[test]
fn should_report_not_applicable_for_a_heap_table() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);

        // Act
        let explained = plan(pair, &table(SHAPES[2], ROW));

        // Assert
        assert_eq!(token(&explained, "column_vector"), "not_applicable");
    });
}

struct Fallback {
    sql: String,
    token: String,
    reason: String,
    batches: u64,
}

fn observe_fallback(pair: &Pair, sql: &str) -> Fallback {
    let explained = plan(pair, sql);
    let before = vector(pair);
    pair.run(sql);
    Fallback {
        sql: sql.to_owned(),
        token: token(&explained, "column_vector").to_owned(),
        reason: token(&explained, "column_vector_reason").to_owned(),
        batches: vector(pair).since(before).batches,
    }
}

fn assert_fallback(observed: &Fallback, reason: &str) {
    assert_eq!(observed.token, "fallback", "{}", observed.sql);
    assert_eq!(observed.reason, reason, "{}", observed.sql);
    assert_eq!(
        observed.batches, 0,
        "{}: a fallback reads no vector batch",
        observed.sql
    );
}

#[test]
fn should_fall_back_with_the_unsupported_type_label() {
    // Arrange
    with_pair(|pair| {
        pair.run("CREATE TABLE j_col (id INT, doc JSONB) WITH (storage = column_store)");
        pair.run("INSERT INTO j_col VALUES (1, '{\"a\":1}')");

        // Act
        let observed = observe_fallback(pair, "SELECT doc FROM j_col");

        // Assert
        assert_fallback(&observed, "column-vector-unsupported-type:jsonb");
    });
}

#[test]
fn should_fall_back_with_the_unsupported_expression_label() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);

        // Act
        let observed =
            observe_fallback(pair, &table("SELECT v FROM {t} WHERE lower(g) = 'a'", COL));

        // Assert
        assert_fallback(&observed, "column-vector-unsupported-expression");
    });
}

#[test]
fn should_fall_back_with_the_unsupported_aggregate_shape_label() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);

        // Act
        let observed = observe_fallback(pair, &table("SELECT SUM(DISTINCT v) FROM {t}", COL));

        // Assert
        assert_fallback(&observed, "column-vector-unsupported-aggregate-shape");
    });
}

#[test]
fn should_fall_back_with_the_unsupported_join_label() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);

        // Act
        let observed = observe_fallback(pair, "SELECT a.v FROM t_col a JOIN t_col b ON a.k = b.k");

        // Assert
        assert_fallback(&observed, "column-vector-unsupported-join");
    });
}

#[test]
fn should_report_typed_authoritative_fact_join_as_vector_eligible() {
    // Arrange
    with_pair_config(
        |config| config.limits.vectorized_joins_enabled = true,
        |pair| {
            pair.run(
                "CREATE TABLE fact_col (id BIGINT, join_key BIGINT) \
                 WITH (storage = column_store)",
            );
            pair.run("CREATE TABLE dimension (join_key BIGINT, active BOOLEAN, label TEXT)");
            let values = (0..=cassie_storage::adapter::COLUMN_VECTOR_BATCH_ROWS)
                .map(|id| {
                    let join_key = if id == cassie_storage::adapter::COLUMN_VECTOR_BATCH_ROWS {
                        10
                    } else {
                        99
                    };
                    format!("({id}, {join_key})")
                })
                .collect::<Vec<_>>()
                .join(", ");
            pair.run(&format!("INSERT INTO fact_col VALUES {values}"));
            pair.run(
                "INSERT INTO dimension VALUES \
                 (10, TRUE, 'first'), (10, TRUE, 'second'), \
                 (10, FALSE, 'filtered'), (20, TRUE, 'third')",
            );
            let sql = "SELECT f.id, d.label FROM fact_col AS f INNER JOIN \
                       (SELECT join_key, label FROM dimension WHERE active = TRUE) AS d \
                       ON f.join_key = d.join_key ORDER BY f.id, d.label";
            let explained = plan(pair, sql);
            let before = vector(pair);

            // Act
            let rows = sorted(pair.run(sql));
            let delta = vector(pair).since(before);
            let joins = pair.cassie.runtime().snapshot().joins;

            // Assert
            let expected = vec![
                vec![Value::Int64(1024), Value::String("first".to_owned())],
                vec![Value::Int64(1024), Value::String("second".to_owned())],
            ];
            assert_eq!(rows, expected, "{rows:?}");
            assert_eq!(
                token(&explained, "column_vector"),
                "eligible",
                "{explained}"
            );
            assert_eq!(
                token(&explained, "column_vector_reason"),
                "none",
                "{explained}"
            );
            assert!(delta.batches > 0, "{explained}\n{joins:?}");
            assert_eq!(delta.row_documents_built, 0, "{explained}\n{joins:?}");
            assert_eq!(joins.last_strategy, "typed_hash", "{explained}");

            let unordered_sql = "SELECT f.id, d.label FROM fact_col AS f INNER JOIN \
                 (SELECT join_key, label FROM dimension WHERE active = TRUE) AS d \
                 ON f.join_key = d.join_key";
            let unordered = plan(pair, unordered_sql);
            assert_eq!(
                token(&unordered, "column_vector"),
                "fallback",
                "{unordered}"
            );
            assert_eq!(sorted(pair.run(unordered_sql)), expected);
            let fallback_joins = pair.cassie.runtime().snapshot().joins;
            assert_eq!(fallback_joins.last_strategy, "vectorized");
            assert!(fallback_joins.vectorized_joins > joins.vectorized_joins);

            pair.run("BEGIN");
            pair.run("INSERT INTO fact_col VALUES (1025, 20)");
            let overlay = plan(pair, sql);
            assert_eq!(token(&overlay, "column_vector"), "fallback", "{overlay}");
            let mut overlay_expected = expected;
            overlay_expected.push(vec![Value::Int64(1025), Value::String("third".to_owned())]);
            overlay_expected.sort_by_key(|row| format!("{row:?}"));
            assert_eq!(pair.run(sql), overlay_expected);
            let overlay_joins = pair.cassie.runtime().snapshot().joins;
            assert_ne!(overlay_joins.last_strategy, "typed_hash");
            pair.run("ROLLBACK");
        },
    );
}

#[test]
fn should_plan_typed_join_without_exceeding_the_query_budget() {
    // Arrange
    with_pair_config(
        |config| {
            config.limits.query_memory_budget_bytes = 12 * 1_024;
            config.limits.vectorized_joins_enabled = true;
        },
        |pair| {
            pair.run(
                "CREATE TABLE fact_budget (id BIGINT, join_key BIGINT) \
                 WITH (storage = column_store)",
            );
            pair.run("CREATE TABLE dimension_budget (join_key BIGINT, active BOOLEAN)");
            pair.run("INSERT INTO fact_budget VALUES (1, 10)");
            pair.run("INSERT INTO dimension_budget VALUES (10, TRUE)");
            let sql = "SELECT f.id FROM fact_budget AS f INNER JOIN \
                       (SELECT join_key FROM dimension_budget WHERE active = TRUE) AS d \
                       ON f.join_key = d.join_key ORDER BY f.id";

            // Act
            let explained = plan(pair, sql);

            // Assert
            assert_eq!(
                token(&explained, "column_vector"),
                "eligible",
                "{explained}"
            );
            assert_eq!(
                token(&explained, "column_vector_reason"),
                "none",
                "{explained}"
            );
        },
    );
}

#[test]
fn should_fall_back_with_the_unsupported_transport_budget_label() {
    // Arrange
    with_pair_config(
        |config| config.limits.query_memory_budget_bytes = 12 * 1_024,
        |pair| {
            pair.create("t", COLUMNS, "");
            for mode in [ROW, COL] {
                let setup = cassie_runtime::controls::QueryExecutionControls::from_limits(
                    &cassie::config::CassieRuntimeLimits::default(),
                    std::time::Instant::now(),
                );
                pair.cassie
                    .execute_sql_with_controls(
                        &pair.session,
                        &format!("INSERT INTO t_{mode} VALUES {ROWS}"),
                        vec![],
                        cassie_runtime::cache::ExecutionMode::SimpleQuery,
                        &setup,
                    )
                    .expect("seed the table under independent setup controls");
            }

            // Act
            let explained = plan(pair, &table("SELECT v, f FROM {t} WHERE v > 1", COL));

            // Assert
            assert_eq!(token(&explained, "column_vector"), "fallback");
            assert_eq!(
                token(&explained, "column_vector_reason"),
                "column-vector-unsupported-transport-budget"
            );
        },
    );
}

fn transaction_script(mode: &str) -> Vec<String> {
    [
        "INSERT INTO {t} VALUES ('d',4,40,4.0,true),('a',1,5,0.5,false)",
        "UPDATE {t} SET v = 99 WHERE g = 'b' AND k = 2",
        "DELETE FROM {t} WHERE g = 'c'",
    ]
    .iter()
    .map(|sql| table(sql, mode))
    .collect()
}

#[test]
fn should_equal_the_heap_table_with_a_transactions_staged_rows_merged() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        pair.run("BEGIN");
        for mode in [ROW, COL] {
            for sql in transaction_script(mode) {
                pair.run(&sql);
            }
        }
        let before = vector(pair);

        // Act
        let results = SHAPES
            .iter()
            .map(|shape| {
                (
                    *shape,
                    sorted(pair.run(&table(shape, ROW))),
                    sorted(pair.run(&table(shape, COL))),
                )
            })
            .collect::<Vec<_>>();
        let delta = vector(pair).since(before);

        // Assert
        for (shape, heap, column) in results {
            assert_eq!(column, heap, "{shape}");
        }
        assert!(delta.staged_rows_merged > 0, "staged rows merged");
        assert!(delta.batches > 0);
        assert_eq!(delta.row_documents_built, 0);
        pair.run("ROLLBACK");
    });
}

#[test]
fn should_see_no_staged_rows_after_the_transaction_rolls_back() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        let sql = table(SHAPES[0], COL);
        let baseline = pair.run(&sql);
        pair.run("BEGIN");
        for statement in transaction_script(COL) {
            pair.run(&statement);
        }
        pair.run("ROLLBACK");

        // Act
        let after = pair.run(&sql);

        // Assert
        assert_eq!(after, baseline);
    });
}

#[test]
fn should_keep_a_repeatable_read_snapshot_stable_across_a_concurrent_commit() {
    // Arrange
    with_pair(|pair| {
        pair.create("t", COLUMNS, ROWS);
        let other = pair.cassie.create_session("other", None);
        let sql = table("SELECT COUNT(*), SUM(v) FROM {t}", COL);
        let heap_sql = table("SELECT COUNT(*), SUM(v) FROM {t}", ROW);
        pair.run("BEGIN ISOLATION LEVEL REPEATABLE READ");
        let first = pair.run(&sql);
        let heap_first = pair.run(&heap_sql);

        // Act
        for mode in [ROW, COL] {
            pair.cassie
                .execute_sql(
                    &other,
                    &table("INSERT INTO {t} VALUES ('z',9,1000,1.0,true)", mode),
                    vec![],
                )
                .expect("concurrent insert");
        }
        let second = pair.run(&sql);
        let heap_second = pair.run(&heap_sql);
        pair.run("COMMIT");
        let committed = pair.run(&sql);

        // Assert
        assert_eq!(first, heap_first);
        assert_eq!(second, first, "the snapshot ignores the later commit");
        assert_eq!(heap_second, heap_first);
        assert_ne!(committed, first, "a new statement sees the commit");
    });
}

const BOUNDARY_ROWS: usize = 1_025;

fn boundary_row(index: usize) -> String {
    let v = match index {
        1_024 => "9000".to_owned(),
        i if i % 7 == 3 => "NULL".to_owned(),
        i => (i % 100).to_string(),
    };
    let g = if index < 1_024 { "early" } else { "late" };
    format!("('{g}', {}, {v}, NULL, NULL)", index % 3)
}

#[test]
fn should_fold_a_group_across_a_batch_boundary_with_the_only_extremum_in_the_second_batch() {
    // Arrange
    with_pair(|pair| {
        let values = (0..BOUNDARY_ROWS)
            .map(boundary_row)
            .collect::<Vec<_>>()
            .join(",");
        pair.create("t", COLUMNS, &values);
        let sql = table(
            "SELECT k, COUNT(*), COUNT(v), SUM(v), MIN(v), MAX(v) FROM {t} GROUP BY k",
            COL,
        );
        let heap = sorted(pair.run(&table(
            "SELECT k, COUNT(*), COUNT(v), SUM(v), MIN(v), MAX(v) FROM {t} GROUP BY k",
            ROW,
        )));
        let before = vector(pair);

        // Act
        let column = sorted(pair.run(&sql));
        let delta = vector(pair).since(before);

        // Assert
        assert_eq!(column, heap);
        assert!(column.iter().any(|row| row[5] == Value::Int64(9000)));
        assert_eq!(
            delta.batches, 2,
            "1025 rows are two batches of at most 1024"
        );
        assert_eq!(delta.row_documents_built, 0);
    });
}

#[test]
fn should_return_the_ungrouped_extremum_that_only_the_second_batch_holds() {
    // Arrange
    with_pair(|pair| {
        let values = (0..BOUNDARY_ROWS)
            .map(boundary_row)
            .collect::<Vec<_>>()
            .join(",");
        pair.create("t", COLUMNS, &values);

        // Act
        let column = pair.run(&table("SELECT MAX(v), COUNT(v) FROM {t}", COL));
        let heap = pair.run(&table("SELECT MAX(v), COUNT(v) FROM {t}", ROW));

        // Assert
        assert_eq!(column, heap);
        assert_eq!(column[0][0], Value::Int64(9000));
    });
}

#[test]
fn should_sum_beyond_the_bigint_range_exactly_like_the_heap_table() {
    // Arrange
    with_pair(|pair| {
        pair.create(
            "o",
            "v BIGINT",
            "(9223372036854775807),(9223372036854775807),(NULL)",
        );

        // Act
        let heap = pair.run("SELECT SUM(v), COUNT(v) FROM o_row");
        let column = pair.run("SELECT SUM(v), COUNT(v) FROM o_col");

        // Assert
        assert_eq!(column, heap);
    });
}

#[test]
fn should_return_the_empty_input_results_of_the_heap_table() {
    // Arrange
    with_pair(|pair| {
        pair.create("e", "v INT, g TEXT", "");

        // Act
        let queries = [
            "SELECT COUNT(*), SUM(v), MIN(v), MAX(v) FROM {e}",
            "SELECT g, COUNT(*) FROM {e} GROUP BY g",
        ];

        // Assert
        for query in queries {
            let sql = |mode| Pair::resolved(query, "e", mode);
            assert_eq!(pair.run(&sql(COL)), pair.run(&sql(ROW)), "{query}");
        }
    });
}
