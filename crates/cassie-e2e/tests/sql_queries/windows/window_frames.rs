use cassie::sql::ast::{
    QueryStatement, SelectItem, WindowFrameBound, WindowFrameExclusion, WindowFrameUnit,
};
use cassie::sql::parse_statement;
use cassie::types::Value;
use cassie_runtime::CassieError;
use tokio_postgres::{Config, NoTls};

use super::support_sql as support;
use super::support_sql_fixture::sql_fixture;
use support::data_dir;

use super::support_pgwire as wire;

fn execute_window_query(
    label: &str,
    query: &str,
) -> Result<cassie_runtime::QueryResult, CassieError> {
    let path = data_dir(label);
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE window_frame_values (category TEXT, ordinal INT, value INT)",
            vec![],
        )
        .expect("create window fixture");
    for (category, ordinal, value) in [
        ("a", 1, 10),
        ("a", 2, 20),
        ("a", 3, 20),
        ("a", 4, 30),
        ("b", 1, 99),
    ] {
        cassie
            .execute_sql(
                &session,
                &format!(
                    "INSERT INTO window_frame_values (category, ordinal, value) VALUES ('{category}', {ordinal}, {value})"
                ),
                vec![],
            )
            .expect("insert window fixture row");
    }
    let result = cassie.execute_sql(&session, query, vec![]);
    let _ = std::fs::remove_dir_all(path);
    result
}

fn values_for_column(result: &cassie_runtime::QueryResult, index: usize) -> Vec<Value> {
    result.rows().iter().map(|row| row[index].clone()).collect()
}

#[test]
fn should_admit_framed_value_windows_without_retaining_unselected_payloads() {
    // Arrange
    let mut config =
        support::with_test_root_password(cassie::config::CassieRuntimeConfig::default());
    config.limits.query_memory_budget_bytes = 64 * 1024;
    let fixture = super::support_sql_fixture::sql_fixture_with_config(
        "framed_value_window_compact_source",
        &["CREATE TABLE frame_reads (id TEXT, category TEXT, score INT, payload TEXT)"],
        config,
    );
    let collection = support::canonical_test_collection(&fixture.cassie, "frame_reads");
    let rows_per_category = 20;
    let payload = "x".repeat(2048);
    fixture
        .cassie
        .midge
        .put_documents(
            &collection,
            (0_i64..2 * rows_per_category)
                .map(|index| {
                    (
                        Some(format!("row-{index:02}")),
                        serde_json::json!({
                            "id": format!("result-{:02}", 2 * rows_per_category - 1 - index),
                            "category": if index < rows_per_category { "a" } else { "b" },
                            "score": (index % rows_per_category) / 2,
                            "payload": &payload,
                        }),
                    )
                })
                .collect(),
        )
        .expect("seed window fixture");

    // Act
    let result = fixture
        .execute(
            "SELECT category, score,
            first_value(score) OVER (
                PARTITION BY category ORDER BY score ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING
            ) AS first_score,
            last_value(score) OVER (
                PARTITION BY category ORDER BY score ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING
            ) AS last_score
         FROM frame_reads ORDER BY category, score, id",
        )
        .expect("execute framed query within its memory allowance");

    // Assert
    assert_eq!(
        result
            .columns()
            .iter()
            .map(|column| (column.name.as_str(), column.type_oid))
            .collect::<Vec<_>>(),
        [
            ("category", 25),
            ("score", 23),
            ("first_score", 23),
            ("last_score", 23),
        ]
    );
    let score_count = rows_per_category / 2;
    let expected = ["a", "b"]
        .into_iter()
        .flat_map(|category| {
            (0..score_count).flat_map(move |score| {
                [
                    vec![
                        Value::String(category.to_owned()),
                        Value::Int64(score),
                        Value::Int64(score),
                        Value::Int64((score + 1).min(score_count - 1)),
                    ],
                    vec![
                        Value::String(category.to_owned()),
                        Value::Int64(score),
                        Value::Int64((score - 1).max(0)),
                        Value::Int64(score),
                    ],
                ]
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(result.rows(), expected);
}

#[test]
fn should_preserve_ordinary_frame_order_for_storage_identity_ties() {
    // Arrange
    let config = cassie::config::CassieRuntimeConfig::default();
    let fixture = super::support_sql_fixture::sql_fixture_with_config(
        "framed_value_window_identity_order",
        &["CREATE TABLE frame_ties (id TEXT, category TEXT, score INT, payload TEXT)"],
        support::with_test_root_password(config),
    );
    let collection = support::canonical_test_collection(&fixture.cassie, "frame_ties");
    let put = |identity: &str, score: Option<i32>| {
        fixture
            .cassie
            .midge
            .put_document(
                &collection,
                Some(identity.to_owned()),
                serde_json::json!({
                    "id": "same",
                    "category": "g",
                    "score": score,
                    "payload": identity,
                }),
            )
            .expect("seed identity");
    };
    put("before", Some(0));
    put("key", Some(1));
    put("key!", Some(1));
    put("after", Some(2));
    put("unknown", None);
    let query = "SELECT category, score,
        last_value(score) OVER (
            PARTITION BY category ORDER BY score ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING
        ) AS last_score,
        first_value(score) OVER (
            PARTITION BY category ORDER BY score ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING
        ) AS first_score
        FROM frame_ties ORDER BY category, score, id";
    let ordinary = format!("{query} LIMIT 10");

    // Act
    let prefix_rows = fixture.rows(query);
    let ordinary_prefix_rows = fixture.rows(&ordinary);
    put("key|remainder", Some(1));
    let delimiter_rows = fixture.rows(query);
    let ordinary_delimiter_rows = fixture.rows(&ordinary);

    // Assert
    assert_eq!(prefix_rows, ordinary_prefix_rows);
    assert_eq!(delimiter_rows, ordinary_delimiter_rows);
    assert_eq!(prefix_rows[1][2..], [Value::Int64(1), Value::Int64(0)]);
    assert_eq!(prefix_rows[2][2..], [Value::Int64(2), Value::Int64(1)]);
    assert_eq!(prefix_rows[4][1], Value::Null);
}

#[test]
fn should_parse_explicit_rows_frame_bounds() {
    // Arrange
    let sql = "SELECT first_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM window_frame_values";

    // Act
    let parsed = parse_statement(sql).expect("parse explicit ROWS frame");

    // Assert
    let QueryStatement::Select(select) = parsed.statement else {
        panic!("expected SELECT");
    };
    let SelectItem::WindowFunction { function, .. } = &select.projection[0] else {
        panic!("expected window function");
    };
    assert_eq!(
        function.frame,
        Some(cassie::sql::ast::WindowFrame {
            unit: WindowFrameUnit::Rows,
            start: WindowFrameBound::Preceding(1),
            end: WindowFrameBound::CurrentRow,
            exclusion: WindowFrameExclusion::NoOthers,
            offsets: None,
        })
    );
}

#[test]
fn should_share_default_frame_end_across_order_by_peers() {
    // Arrange
    let query = "SELECT ordinal, last_value(ordinal) OVER (ORDER BY value) AS last_peer FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result =
        execute_window_query("window_default_range_peers", query).expect("execute default frame");

    // Assert
    let last_peer = values_for_column(&result, 1);
    assert_eq!(last_peer[0], Value::Int64(1));
    assert_eq!(last_peer[1], last_peer[2], "peers share one frame end");
    assert!(matches!(last_peer[1], Value::Int64(2 | 3)));
    assert_eq!(last_peer[3], Value::Int64(4));
}

#[test]
fn should_apply_ordered_default_frame_with_unique_keys() {
    // Arrange
    let query = "SELECT ordinal, first_value(value) OVER (PARTITION BY category ORDER BY ordinal) AS first_value, last_value(value) OVER (PARTITION BY category ORDER BY ordinal) AS last_value FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_default_rows", query).expect("execute default frame");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![Value::Int64(1), Value::Int64(10), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(10), Value::Int64(20)],
            vec![Value::Int64(3), Value::Int64(10), Value::Int64(20)],
            vec![Value::Int64(4), Value::Int64(10), Value::Int64(30)],
        ]
    );
}

#[test]
fn should_apply_whole_partition_rows_frame() {
    // Arrange
    let query = "SELECT ordinal, first_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING), last_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result =
        execute_window_query("window_whole_partition", query).expect("execute whole frame");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![Value::Int64(1), Value::Int64(10), Value::Int64(30)],
            vec![Value::Int64(2), Value::Int64(10), Value::Int64(30)],
            vec![Value::Int64(3), Value::Int64(10), Value::Int64(30)],
            vec![Value::Int64(4), Value::Int64(10), Value::Int64(30)],
        ]
    );
}

#[test]
fn should_apply_bounded_preceding_following_rows_frame() {
    // Arrange
    let query = "SELECT ordinal, first_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), last_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_bounded_rows", query).expect("execute bounded frame");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![Value::Int64(1), Value::Int64(10), Value::Int64(20)],
            vec![Value::Int64(2), Value::Int64(10), Value::Int64(20)],
            vec![Value::Int64(3), Value::Int64(20), Value::Int64(30)],
            vec![Value::Int64(4), Value::Int64(20), Value::Int64(30)],
        ]
    );
}

#[test]
fn should_keep_frame_independent_functions() {
    // Arrange
    let query = "SELECT ordinal, rank() OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN CURRENT ROW AND CURRENT ROW), lag(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN CURRENT ROW AND CURRENT ROW), lead(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN CURRENT ROW AND CURRENT ROW) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_frame_independent", query)
        .expect("execute frame-independent functions");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![
                Value::Int64(1),
                Value::Int64(1),
                Value::Null,
                Value::Int64(20)
            ],
            vec![
                Value::Int64(2),
                Value::Int64(2),
                Value::Int64(10),
                Value::Int64(20)
            ],
            vec![
                Value::Int64(3),
                Value::Int64(3),
                Value::Int64(20),
                Value::Int64(30)
            ],
            vec![
                Value::Int64(4),
                Value::Int64(4),
                Value::Int64(20),
                Value::Null
            ],
        ]
    );
}

#[test]
fn should_apply_rows_frame_without_collapsing_peers() {
    // Arrange
    let query = "SELECT ordinal, last_value(value) OVER (PARTITION BY category ORDER BY value ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_rows_peers", query).expect("execute peer frame");

    // Assert
    assert_eq!(
        values_for_column(&result, 1),
        vec![
            Value::Int64(10),
            Value::Int64(20),
            Value::Int64(20),
            Value::Int64(30),
        ]
    );
}

#[test]
fn should_handle_empty_window_partition() {
    // Arrange
    let empty_query = "SELECT first_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) FROM window_frame_values WHERE category = 'missing'";
    let single_query = "SELECT first_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), last_value(value) OVER (PARTITION BY category ORDER BY ordinal ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM window_frame_values WHERE category = 'b'";

    // Act
    let empty =
        execute_window_query("window_empty_partition", empty_query).expect("empty partition");
    let single =
        execute_window_query("window_single_partition", single_query).expect("single partition");

    // Assert
    assert_eq!(empty.rows(), [] as [std::vec::Vec<cassie::types::Value>; 0]);
    assert_eq!(
        single.rows(),
        vec![vec![Value::Int64(99), Value::Int64(99)]]
    );
}

#[test]
fn should_apply_range_window_frame_to_peers() {
    // Arrange
    let query = "SELECT ordinal, first_value(value) OVER (ORDER BY value RANGE BETWEEN CURRENT ROW AND CURRENT ROW), last_value(value) OVER (ORDER BY value RANGE BETWEEN CURRENT ROW AND CURRENT ROW) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_range_peers", query).expect("execute RANGE frame");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![Value::Int64(1), Value::Int64(10), Value::Int64(10)],
            vec![Value::Int64(2), Value::Int64(20), Value::Int64(20)],
            vec![Value::Int64(3), Value::Int64(20), Value::Int64(20)],
            vec![Value::Int64(4), Value::Int64(30), Value::Int64(30)],
        ]
    );
}

#[test]
fn should_keep_large_integer_range_offsets_exact() {
    // Arrange
    let path = data_dir("window_range_exact_integer");
    let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE exact_range_values (ordinal BIGINT)",
            vec![],
        )
        .expect("create table");
    for value in [9_007_199_254_740_992_i64, 9_007_199_254_740_993_i64] {
        cassie
            .execute_sql(
                &session,
                "INSERT INTO exact_range_values (ordinal) VALUES ($1)",
                vec![Value::Int64(value)],
            )
            .expect("insert exact integer");
    }

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT ordinal, last_value(ordinal) OVER (ORDER BY ordinal RANGE BETWEEN 0 PRECEDING AND 0 FOLLOWING) FROM exact_range_values ORDER BY ordinal",
            vec![],
        )
        .expect("execute exact RANGE frame");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![
                Value::Int64(9_007_199_254_740_992),
                Value::Int64(9_007_199_254_740_992),
            ],
            vec![
                Value::Int64(9_007_199_254_740_993),
                Value::Int64(9_007_199_254_740_993),
            ],
        ]
    );

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn should_apply_integer_range_offsets_to_supported_numeric_order_keys() {
    // Arrange
    let fixture = sql_fixture(
        "issue-1709-window-order-types",
        &[
            "CREATE TABLE range_keys (k INT PRIMARY KEY, n NUMERIC, r REAL, b BIGINT, d FLOAT8)",
            "INSERT INTO range_keys VALUES \
             (10,9007199254740992.1,16777216,9007199254740992,1), \
             (5,9007199254740993.2,16777218,9007199254740993,2), \
             (6,9007199254740994.1,16777220,9007199254740995,4), \
             (20,NULL,NULL,NULL,NULL), (30,NULL,NULL,NULL,NULL)",
        ],
    );
    let cases = [
        (
            "n",
            [[5, 1, 2], [6, 2, 1], [10, 1, 1], [20, 2, 2], [30, 2, 2]],
        ),
        (
            "r",
            [[5, 1, 1], [6, 1, 1], [10, 1, 1], [20, 2, 2], [30, 2, 2]],
        ),
        (
            "b",
            [[5, 2, 1], [6, 1, 1], [10, 1, 2], [20, 2, 2], [30, 2, 2]],
        ),
        (
            "d",
            [[5, 2, 1], [6, 1, 1], [10, 1, 2], [20, 2, 2], [30, 2, 2]],
        ),
    ];

    // Act
    let results = cases.map(|(column, _)| {
        fixture.execute(&format!(
            "SELECT k, \
             count(*) OVER (ORDER BY {column} ASC RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) AS a, \
             count(*) OVER (ORDER BY {column} DESC RANGE BETWEEN 1 PRECEDING AND CURRENT ROW) AS z \
             FROM range_keys ORDER BY k"
        ))
    });

    // Assert
    for (result, (column, expected)) in results.into_iter().zip(cases) {
        let expected = expected.map(|row| row.map(Value::Int64).to_vec());
        let result = result.unwrap_or_else(|error| panic!("RANGE for {column}: {error}"));
        assert_eq!(result.rows(), &expected, "RANGE for {column}");
    }
}

#[test]
fn should_include_float8_nan_peers_in_either_range_sort_direction() {
    // Arrange
    let fixture = sql_fixture(
        "issue-1718-window-float8-peers",
        &[
            "CREATE TABLE range_peers (k INT PRIMARY KEY, x REAL)",
            "INSERT INTO range_peers VALUES \
             (1,1),(2,2),(3,'Infinity'),(4,'NaN'),(5,'NaN'),(6,NULL),(7,NULL),(8,'-Infinity')",
        ],
    );
    let query = "SELECT k, \
                 count(*) OVER (ORDER BY y ASC RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS a, \
                 count(*) OVER (ORDER BY y DESC RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING) AS z \
                 FROM (SELECT k, regr_avgx(x,x) AS y FROM range_peers GROUP BY k) t ORDER BY k";

    // Act
    let result = fixture.execute(query);

    // Assert
    let expected = [
        [1, 2, 2],
        [2, 2, 2],
        [3, 1, 1],
        [4, 2, 2],
        [5, 2, 2],
        [6, 2, 2],
        [7, 2, 2],
        [8, 1, 1],
    ]
    .map(|row| row.map(Value::Int64).to_vec());
    assert_eq!(
        result.expect("FLOAT8 offset RANGE frames").rows(),
        &expected
    );
}

#[test]
fn should_apply_groups_window_frame_offsets() {
    // Arrange
    let query = "SELECT ordinal, first_value(value) OVER (ORDER BY value GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW), last_value(value) OVER (ORDER BY value GROUPS BETWEEN CURRENT ROW AND 1 FOLLOWING) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result =
        execute_window_query("window_groups_offsets", query).expect("execute GROUPS frame");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![Value::Int64(1), Value::Int64(10), Value::Int64(20)],
            vec![Value::Int64(2), Value::Int64(10), Value::Int64(30)],
            vec![Value::Int64(3), Value::Int64(10), Value::Int64(30)],
            vec![Value::Int64(4), Value::Int64(20), Value::Int64(30)],
        ]
    );
}

#[test]
fn should_apply_window_frame_exclusions() {
    // Arrange
    let query = "SELECT ordinal, last_value(value) OVER (ORDER BY value ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE CURRENT ROW) AS without_current, first_value(value) OVER (ORDER BY value ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE GROUP) AS without_group, first_value(value) OVER (ORDER BY value ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE TIES) AS without_ties FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_exclusions", query).expect("execute exclusions");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![
                Value::Int64(1),
                Value::Int64(30),
                Value::Int64(20),
                Value::Int64(10)
            ],
            vec![
                Value::Int64(2),
                Value::Int64(30),
                Value::Int64(10),
                Value::Int64(10)
            ],
            vec![
                Value::Int64(3),
                Value::Int64(30),
                Value::Int64(10),
                Value::Int64(10)
            ],
            vec![
                Value::Int64(4),
                Value::Int64(20),
                Value::Int64(10),
                Value::Int64(10)
            ],
        ]
    );
}

#[test]
fn should_exclude_peer_rows_from_windowed_sum_with_exclude_ties() {
    // Arrange
    let query = "SELECT ordinal, SUM(value) OVER (ORDER BY value ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE TIES) FROM window_frame_values WHERE category = 'a' ORDER BY ordinal";

    // Act
    let result = execute_window_query("window_sum_exclude_ties", query)
        .expect("execute windowed SUM with peer exclusion");

    // Assert
    assert_eq!(
        result.rows(),
        vec![
            vec![Value::Int64(1), Value::Int64(80)],
            vec![Value::Int64(2), Value::Int64(60)],
            vec![Value::Int64(3), Value::Int64(60)],
            vec![Value::Int64(4), Value::Int64(80)],
        ]
    );
}

#[test]
fn should_reject_invalid_window_frame_order() {
    // Arrange
    let query = "SELECT first_value(value) OVER (ORDER BY ordinal ROWS BETWEEN CURRENT ROW AND 1 PRECEDING) FROM window_frame_values";

    // Act
    let error = execute_window_query("window_invalid_order", query)
        .expect_err("invalid frame order should be rejected");

    // Assert
    assert_eq!(error.sql_state(), "42P20");
    assert!(error.to_string().contains("cannot have preceding rows"));
}

#[test]
fn should_reject_negative_window_frame_offset() {
    // Arrange
    let query = "SELECT first_value(value) OVER (ORDER BY ordinal ROWS BETWEEN -1 PRECEDING AND CURRENT ROW) FROM window_frame_values";

    // Act
    let error = execute_window_query("window_negative_offset", query)
        .expect_err("negative frame offset should be rejected");

    // Assert
    assert_eq!(error.sql_state(), "22013");
    assert!(error.to_string().contains("must not be negative"));
}

#[test]
fn should_default_deserialized_window_frame_exclusion() {
    // Arrange
    let serialized = r#"{"unit":"Rows","start":"UnboundedPreceding","end":"CurrentRow"}"#;

    // Act
    let frame: cassie::sql::ast::WindowFrame =
        serde_json::from_str(serialized).expect("deserialize legacy frame");

    // Assert
    assert_eq!(frame.exclusion, WindowFrameExclusion::NoOthers);
}

#[test]
fn should_not_return_unsupported_window_frame_sqlstate() {
    // Arrange
    let path = data_dir("window_pgwire_error");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("create Cassie");
        cassie.startup().expect("startup");
        let server = wire::spawn_server(cassie).await;
        let mut config = Config::new();
        config.host("127.0.0.1");
        config.port(server.addr.port());
        config.user("root");
        config.dbname("postgres");
        config.password(crate::support_sql::test_root_password());
        let (client, connection) = config.connect(NoTls).await.expect("connect pgwire");
        let connection = tokio::spawn(async move {
            let _ = connection.await;
        });

        // Act
        let error = client
            .query(
                "SELECT first_value(value) OVER (ORDER BY ordinal RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM missing_window_frame_values",
                &[],
            )
            .await
            .expect_err("missing relation should be reported");

        // Assert
        assert_ne!(
            error
                .as_db_error()
                .expect("database error")
                .code()
                .code(),
            "0A000"
        );

        drop(client);
        connection.abort();
        let _ = connection.await;
        server.stop().await;
        let _ = std::fs::remove_dir_all(path);
    });
}
