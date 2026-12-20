#![allow(unused_imports, dead_code)]

use cassie::app::Cassie;
use cassie::catalog::{canonical_relation_name, CollectionCardinalityStats};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

use super::support_sql as support;
use support::*;

fn vectorized_join_config() -> CassieRuntimeConfig {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    config.limits.vectorized_joins_enabled = true;
    config.limits.vectorized_join_batch_size = 8;
    config.limits.query_memory_budget_bytes = 1024 * 1024;
    config.limits.adaptive_execution_enabled = false;
    config.limits.operator_switching_enabled = cassie::config::OperatorSwitchingEnabled::disabled();
    config
}

fn vectorized_join_budget_config(query_memory_budget_bytes: usize) -> CassieRuntimeConfig {
    let mut config = vectorized_join_config();
    config.limits.query_memory_budget_bytes = query_memory_budget_bytes;
    config
}

fn join_retention_config() -> CassieRuntimeConfig {
    let mut config = vectorized_join_budget_config(64 * 1024);
    // These witnesses measure executor-owned bytes after the result is dropped.
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    config
}

fn canonical_collection(name: &str) -> String {
    canonical_relation_name("postgres", "public", name)
}

fn hydrate_cardinality(cassie: &Cassie, collection: &str) {
    let collection = canonical_collection(collection);
    let stats = cassie
        .midge
        .rebuild_cardinality_stats_for_collection(&collection)
        .expect("cardinality stats");
    cassie.catalog.hydrate_cardinality_stats(&collection, stats);
}

fn hydrate_row_count_only(cassie: &Cassie, collection: &str, row_count: u64) {
    let collection = canonical_collection(collection);
    cassie.catalog.hydrate_cardinality_stats(
        &collection,
        CollectionCardinalityStats {
            row_count,
            ..CollectionCardinalityStats::default()
        },
    );
}

fn clear_cardinality(cassie: &Cassie, collection: &str) {
    cassie
        .catalog
        .clear_cardinality_stats(&canonical_collection(collection));
}

fn metric_delta(after: &serde_json::Value, before: &serde_json::Value, path: &[&str]) -> u64 {
    let after_value = path.iter().fold(after, |value, key| &value[*key]);
    let before_value = path.iter().fold(before, |value, key| &value[*key]);
    after_value.as_u64().unwrap() - before_value.as_u64().unwrap()
}

fn create_join_tables(
    cassie: &Cassie,
    session: &cassie::app::CassieSession,
    users_table: &str,
    orders_table: &str,
) {
    cassie
        .execute_sql(
            session,
            &format!("CREATE TABLE {users_table} (user_key INT, name TEXT)"),
            vec![],
        )
        .unwrap();
    cassie
        .execute_sql(
            session,
            &format!("CREATE TABLE {orders_table} (order_user_key INT, total INT)"),
            vec![],
        )
        .unwrap();
}

fn put_users(cassie: &Cassie, table: &str, count: usize) {
    let table = canonical_collection(table);
    let users = (0..count)
        .map(|index| {
            (
                Some(format!("user-{index:03}")),
                serde_json::json!({
                    "user_key": i64::try_from(index).unwrap(),
                    "name": format!("user-{index:03}"),
                }),
            )
        })
        .collect();
    cassie.midge.put_fresh_documents(&table, users).unwrap();
}

fn put_users_with_keys(cassie: &Cassie, table: &str, keys: &[i64]) {
    let table = canonical_collection(table);
    let users = keys
        .iter()
        .enumerate()
        .map(|(index, key)| {
            (
                Some(format!("user-{index:04}")),
                serde_json::json!({
                    "user_key": *key,
                    "name": format!("user-{index:04}"),
                }),
            )
        })
        .collect();
    cassie.midge.put_fresh_documents(&table, users).unwrap();
}

fn put_orders(cassie: &Cassie, table: &str, keys: &[i64]) {
    let table = canonical_collection(table);
    let orders = keys
        .iter()
        .enumerate()
        .map(|(index, key)| {
            (
                Some(format!("order-{index:03}")),
                serde_json::json!({
                    "order_user_key": *key,
                    "total": *key,
                }),
            )
        })
        .collect();
    cassie.midge.put_fresh_documents(&table, orders).unwrap();
}

fn select_inner_sql(users_table: &str, orders_table: &str, limit: usize) -> String {
    format!(
        "SELECT {users_table}.name, {orders_table}.total \
     FROM {users_table} JOIN {orders_table} \
     ON {users_table}.user_key = {orders_table}.order_user_key \
     LIMIT {limit}"
    )
}

#[test]
fn should_sample_row_count_stats_to_reduce_larger_bounded_join_without_field_stats() {
    // Arrange
    let path = data_dir("row_count_sample_bounded_inner_join");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        // The 1,000-row build retains its full converted body while qualified rows,
        // hash state, and 500 joined outputs overlap; preserve the bounded probe assertions.
        let cassie =
            Cassie::new_in_memory_with_config(vectorized_join_budget_config(8 * 1024 * 1024))
                .unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(
            &cassie,
            &session,
            "row_count_sample_users",
            "row_count_sample_orders",
        );
        let user_keys = (0..1_000)
            .map(|index| i64::from(index % 10))
            .collect::<Vec<_>>();
        let order_keys = (0..3_000)
            .map(|index| i64::from(index % 10))
            .collect::<Vec<_>>();
        put_users_with_keys(&cassie, "row_count_sample_users", &user_keys);
        put_orders(&cassie, "row_count_sample_orders", &order_keys);
        hydrate_row_count_only(&cassie, "row_count_sample_users", 1_000);
        hydrate_row_count_only(&cassie, "row_count_sample_orders", 3_000);
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("row_count_sample_users", "row_count_sample_orders", 500),
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(result.rows().len(), 500);
        assert_eq!(
            metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]),
            1_000
        );
        assert!(metric_delta(&after, &before, &["joins", "vectorized_probe_rows_total"]) <= 5);
        let expected_orders = canonical_collection("row_count_sample_orders");
        assert_eq!(
            after["read_paths"]["last_collection_scan_collection"].as_str(),
            Some(expected_orders.as_str())
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_use_fanout_stats_to_reduce_larger_bounded_join_build_side() {
    // Arrange
    let path = data_dir("fanout_stats_bounded_inner_join");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        // The 1,000-row build retains its full converted body while qualified rows,
        // hash state, and 500 joined outputs overlap; preserve the bounded probe assertions.
        let cassie =
            Cassie::new_in_memory_with_config(vectorized_join_budget_config(8 * 1024 * 1024))
                .unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(
            &cassie,
            &session,
            "fanout_small_users",
            "fanout_large_orders",
        );
        let user_keys = (0..1_000)
            .map(|index| i64::from(index % 10))
            .collect::<Vec<_>>();
        let order_keys = (0..3_000)
            .map(|index| i64::from(index % 10))
            .collect::<Vec<_>>();
        put_users_with_keys(&cassie, "fanout_small_users", &user_keys);
        put_orders(&cassie, "fanout_large_orders", &order_keys);
        hydrate_cardinality(&cassie, "fanout_small_users");
        hydrate_cardinality(&cassie, "fanout_large_orders");
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("fanout_small_users", "fanout_large_orders", 500),
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(result.rows().len(), 500);
        assert_eq!(
            metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]),
            1_000
        );
        assert!(metric_delta(&after, &before, &["joins", "vectorized_probe_rows_total"]) <= 5);
        let expected_orders = canonical_collection("fanout_large_orders");
        assert_eq!(
            after["read_paths"]["last_collection_scan_collection"].as_str(),
            Some(expected_orders.as_str())
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_probe_indexed_right_source_for_bounded_inner_join() {
    // Arrange
    let path = data_dir("right_indexed_bounded_inner_join");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_in_memory_with_config(vectorized_join_config()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(
            &cassie,
            &session,
            "bounded_right_idx_users",
            "bounded_right_idx_orders",
        );
        put_users(&cassie, "bounded_right_idx_users", 4);
        put_orders(&cassie, "bounded_right_idx_orders", &[0, 1, 2, 3]);
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX bounded_right_idx_orders_key_idx \
             ON bounded_right_idx_orders USING btree (order_user_key)",
                vec![],
            )
            .unwrap();
        hydrate_cardinality(&cassie, "bounded_right_idx_users");
        hydrate_cardinality(&cassie, "bounded_right_idx_orders");
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("bounded_right_idx_users", "bounded_right_idx_orders", 2),
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(
            result.rows(),
            vec![
                vec![Value::String("user-000".to_string()), Value::Int64(0)],
                vec![Value::String("user-001".to_string()), Value::Int64(1)],
            ]
        );
        let expected_orders = canonical_collection("bounded_right_idx_orders");
        let expected_index = canonical_collection("bounded_right_idx_orders_key_idx");
        assert_eq!(
            after["read_paths"]["last_index_scan_collection"].as_str(),
            Some(expected_orders.as_str())
        );
        assert_eq!(
            after["read_paths"]["last_index_scan_index"].as_str(),
            Some(expected_index.as_str())
        );
        assert!(metric_delta(&after, &before, &["read_paths", "index_seek_scans"]) > 0);
        assert!(metric_delta(&after, &before, &["read_paths", "collection_scan_rows"]) <= 2);

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_keep_existing_left_index_probe_when_estimates_tie() {
    // Arrange
    let path = data_dir("indexed_bounded_tie");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_in_memory_with_config(vectorized_join_config()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(&cassie, &session, "bounded_tie_users", "bounded_tie_orders");
        put_users(&cassie, "bounded_tie_users", 4);
        put_orders(&cassie, "bounded_tie_orders", &[0, 1, 2, 3]);
        for sql in [
            "CREATE INDEX bounded_tie_users_key_idx \
         ON bounded_tie_users USING btree (user_key)",
            "CREATE INDEX bounded_tie_orders_key_idx \
         ON bounded_tie_orders USING btree (order_user_key)",
        ] {
            cassie.execute_sql(&session, sql, vec![]).unwrap();
        }
        hydrate_cardinality(&cassie, "bounded_tie_users");
        hydrate_cardinality(&cassie, "bounded_tie_orders");

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("bounded_tie_users", "bounded_tie_orders", 2),
                vec![],
            )
            .unwrap();
        let metrics = cassie.metrics();

        // Assert
        assert_eq!(result.rows().len(), 2);
        let expected_users = canonical_collection("bounded_tie_users");
        let expected_index = canonical_collection("bounded_tie_users_key_idx");
        assert_eq!(
            metrics["read_paths"]["last_index_scan_collection"].as_str(),
            Some(expected_users.as_str())
        );
        assert_eq!(
            metrics["read_paths"]["last_index_scan_index"].as_str(),
            Some(expected_index.as_str())
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_select_smaller_build_side_for_late_match_bounded_inner_join() {
    // Arrange
    let path = data_dir("late_match_bounded_inner_join");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_in_memory_with_config(vectorized_join_config()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(&cassie, &session, "late_small_users", "late_large_orders");
        put_users(&cassie, "late_small_users", 2);
        let order_keys = std::iter::repeat_n(99_i64, 198)
            .chain([0_i64, 1_i64])
            .collect::<Vec<_>>();
        put_orders(&cassie, "late_large_orders", &order_keys);
        hydrate_cardinality(&cassie, "late_small_users");
        hydrate_cardinality(&cassie, "late_large_orders");
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("late_small_users", "late_large_orders", 2),
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(
            result.rows(),
            vec![
                vec![Value::String("user-000".to_string()), Value::Int64(0)],
                vec![Value::String("user-001".to_string()), Value::Int64(1)],
            ]
        );
        assert!(metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]) <= 2);
        let expected_orders = canonical_collection("late_large_orders");
        assert_eq!(
            after["read_paths"]["last_collection_scan_collection"].as_str(),
            Some(expected_orders.as_str())
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_use_bounded_row_count_probe_when_cardinality_stats_are_missing() {
    // Arrange
    let path = data_dir("missing_stats_bounded_row_count_probe");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_in_memory_with_config(vectorized_join_config()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(
            &cassie,
            &session,
            "missing_probe_users",
            "missing_probe_orders",
        );
        put_users(&cassie, "missing_probe_users", 2);
        let order_keys = std::iter::repeat_n(99_i64, 198)
            .chain([0_i64, 1_i64])
            .collect::<Vec<_>>();
        put_orders(&cassie, "missing_probe_orders", &order_keys);
        clear_cardinality(&cassie, "missing_probe_users");
        clear_cardinality(&cassie, "missing_probe_orders");
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("missing_probe_users", "missing_probe_orders", 2),
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(
            result.rows(),
            vec![
                vec![Value::String("user-000".to_string()), Value::Int64(0)],
                vec![Value::String("user-001".to_string()), Value::Int64(1)],
            ]
        );
        assert_eq!(
            metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]),
            2
        );
        assert_eq!(
            metric_delta(&after, &before, &["joins", "vectorized_probe_rows_total"]),
            200
        );
        // Count each of the bounded count/sample passes as well as the join's input rows.
        assert_eq!(
            metric_delta(&after, &before, &["read_paths", "collection_scan_rows"]),
            220
        );
        assert_eq!(
            metric_delta(&after, &before, &["read_paths", "index_seek_scans"]),
            0
        );
        let expected_orders = canonical_collection("missing_probe_orders");
        assert_eq!(
            after["read_paths"]["last_collection_scan_collection"].as_str(),
            Some(expected_orders.as_str())
        );
        assert_eq!(
            after["joins"]["last_bounded_side_selection_reason"].as_str(),
            Some("left_build_bounded_row_count_probe")
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_keep_existing_streaming_join_when_missing_stats_do_not_prove_smaller_left() {
    // Arrange
    let path = data_dir("ambiguous_missing_stats_bounded_inner_join");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_in_memory_with_config(vectorized_join_config()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(
            &cassie,
            &session,
            "ambiguous_missing_stats_users",
            "ambiguous_missing_stats_orders",
        );
        put_users(&cassie, "ambiguous_missing_stats_users", 4);
        put_orders(
            &cassie,
            "ambiguous_missing_stats_orders",
            &[0, 1, 2, 3, 99, 99],
        );
        clear_cardinality(&cassie, "ambiguous_missing_stats_users");
        clear_cardinality(&cassie, "ambiguous_missing_stats_orders");
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql(
                    "ambiguous_missing_stats_users",
                    "ambiguous_missing_stats_orders",
                    2,
                ),
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(result.rows().len(), 2);
        assert_eq!(
            metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]),
            6
        );
        let expected_users = canonical_collection("ambiguous_missing_stats_users");
        assert_eq!(
            after["read_paths"]["last_collection_scan_collection"].as_str(),
            Some(expected_users.as_str())
        );
        assert_eq!(
            after["joins"]["last_bounded_side_selection_reason"].as_str(),
            Some("right_build_kept_unproven")
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_keep_existing_streaming_join_when_left_probe_exceeds_temp_budget() {
    // Arrange
    let path = data_dir("bounded_probe_temp_budget");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        // The count-only build cutoff is 64 KiB / 512 = 128 rows.
        // Row 129 must decline the left build while the bounded result still fits.
        let cassie =
            Cassie::new_in_memory_with_config(vectorized_join_budget_config(64 * 1024)).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(
            &cassie,
            &session,
            "budget_probe_users",
            "budget_probe_orders",
        );
        put_users(&cassie, "budget_probe_users", 129);
        let order_keys = std::iter::repeat_n(9999_i64, 98)
            .chain([0_i64, 1_i64])
            .collect::<Vec<_>>();
        put_orders(&cassie, "budget_probe_orders", &order_keys);
        clear_cardinality(&cassie, "budget_probe_users");
        clear_cardinality(&cassie, "budget_probe_orders");
        let before = cassie.metrics();

        // Act
        let result = cassie
            .execute_sql(
                &session,
                &select_inner_sql("budget_probe_users", "budget_probe_orders", 2),
                vec![],
            )
            .unwrap();
        let metrics = cassie.metrics();

        // Assert
        assert_eq!(
            result.rows(),
            vec![
                vec![Value::String("user-000".to_string()), Value::Int64(0)],
                vec![Value::String("user-001".to_string()), Value::Int64(1)],
            ]
        );
        assert_eq!(
            metrics["joins"]["last_bounded_side_selection_reason"].as_str(),
            Some("left_build_budget_exceeded")
        );
        assert_eq!(
            metric_delta(&metrics, &before, &["joins", "vectorized_probe_rows_total"]),
            2,
            "dense fallback must stop after its two matching left rows"
        );
        assert_eq!(
            metric_delta(&metrics, &before, &["read_paths", "collection_scan_rows"]),
            129 + 2 + 200,
            "count-only decline plus bounded dense source reads"
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_not_apply_bounded_side_selection_to_left_join_or_ordered_join() {
    // Arrange
    let path = data_dir("bounded_selection_exclusions");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = Cassie::new_in_memory_with_config(vectorized_join_config()).unwrap();
        cassie.startup().unwrap();
        let session = cassie.create_session("tester", None);
        create_join_tables(&cassie, &session, "exclude_users", "exclude_orders");
        put_users(&cassie, "exclude_users", 4);
        put_orders(&cassie, "exclude_orders", &[0, 1, 2, 3]);
        cassie
            .execute_sql(
                &session,
                "CREATE INDEX exclude_orders_key_idx \
             ON exclude_orders USING btree (order_user_key)",
                vec![],
            )
            .unwrap();
        hydrate_cardinality(&cassie, "exclude_users");
        hydrate_cardinality(&cassie, "exclude_orders");
        let before = cassie.metrics();

        // Act
        let left_join = cassie
            .execute_sql(
                &session,
                "SELECT exclude_users.name, exclude_orders.total \
             FROM exclude_users LEFT JOIN exclude_orders \
             ON exclude_users.user_key = exclude_orders.order_user_key \
             LIMIT 2",
                vec![],
            )
            .unwrap();
        let ordered_join = cassie
            .execute_sql(
                &session,
                "SELECT exclude_users.name, exclude_orders.total \
             FROM exclude_users JOIN exclude_orders \
             ON exclude_users.user_key = exclude_orders.order_user_key \
             ORDER BY exclude_users.name \
             LIMIT 2",
                vec![],
            )
            .unwrap();
        let after = cassie.metrics();

        // Assert
        assert_eq!(left_join.rows().len(), 2);
        assert_eq!(ordered_join.rows().len(), 2);
        assert_eq!(
            metric_delta(&after, &before, &["read_paths", "index_seek_scans"]),
            0
        );

        let _ = std::fs::remove_dir_all(path);
    });
}

#[test]
fn should_preserve_the_limited_left_window_given_larger_right_input() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(join_retention_config())
        .expect("low-budget join fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    create_join_tables(&cassie, &session, "window_users", "window_orders");
    put_users(&cassie, "window_users", 4);
    cassie
        .execute_sql(
            &session,
            "ALTER TABLE window_orders ADD COLUMN padding TEXT",
            vec![],
        )
        .expect("wide right relation");
    let right = |id: String, key, total, bytes| {
        (
            Some(id),
            serde_json::json!({"order_user_key": key, "total": total, "padding": "x".repeat(bytes)}),
        )
    };
    let mut orders = vec![right("a".to_string(), 2, 99, 0)];
    orders.extend((0..20).map(|row| right(format!("m-{row:02}"), 99, row, 4_096)));
    orders.extend((0..3).map(|row| right(format!("z-{row}"), 0, row, 0)));
    cassie
        .midge
        .put_fresh_documents(&canonical_collection("window_orders"), orders)
        .expect("seed right rows");
    hydrate_row_count_only(&cassie, "window_orders", 24);
    let before = cassie.metrics();

    // Act
    let result = cassie
        .execute_sql(
            &session,
            "SELECT window_users.name, window_orders.total FROM window_users LEFT JOIN window_orders ON window_users.user_key = window_orders.order_user_key LIMIT 4",
            vec![],
        )
        .expect("left window fits without retaining the unrelated right payload");
    let after = cassie.metrics();

    // Assert
    let user = |idx| Value::String(format!("user-{idx:03}"));
    assert_eq!(
        result.rows(),
        [
            vec![user(0), Value::Int64(0)],
            vec![user(0), Value::Int64(1)],
            vec![user(0), Value::Int64(2)],
            vec![user(1), Value::Null],
        ]
    );
    assert_eq!(
        metric_delta(&after, &before, &["joins", "vectorized_joins"]),
        1
    );
    assert_eq!(
        metric_delta(&after, &before, &["read_paths", "collection_scan_rows"]),
        28
    );
    drop(result);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_bound_retained_fanout_groups_given_a_small_output_window() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(join_retention_config())
        .expect("low-budget join fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    create_join_tables(&cassie, &session, "fanout_users", "fanout_orders");
    let labels = |row| format!("{row:02}-{}", "wide".repeat(1024));
    cassie
        .midge
        .put_fresh_documents(
            &canonical_collection("fanout_users"),
            (0..20)
                .map(|row| {
                    (
                        Some(format!("u-{row:02}")),
                        serde_json::json!({"user_key": 0, "name": labels(row)}),
                    )
                })
                .collect(),
        )
        .expect("seed repeated build key");
    put_orders(&cassie, "fanout_orders", &[0; 60]);
    hydrate_cardinality(&cassie, "fanout_users");
    hydrate_cardinality(&cassie, "fanout_orders");
    let before = cassie.metrics();

    // Act
    let result = cassie
        .execute_sql(
            &session,
            &select_inner_sql("fanout_users", "fanout_orders", 2),
            vec![],
        )
        .expect("retain only the first two equal build rows");
    let after = cassie.metrics();

    // Assert
    assert_eq!(
        result.rows(),
        [
            vec![Value::String(labels(0)), Value::Int64(0)],
            vec![Value::String(labels(1)), Value::Int64(0)],
        ]
    );
    assert_eq!(
        after["joins"]["last_bounded_side_selection_reason"],
        "left_build_fanout_stats"
    );
    assert_eq!(
        metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]),
        20
    );
    assert_eq!(
        metric_delta(&after, &before, &["joins", "vectorized_probe_rows_total"]),
        1
    );
    drop(result);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_keep_sparse_build_admitted_during_a_late_probe() {
    // Arrange
    let cassie = Cassie::new_in_memory_with_config(join_retention_config())
        .expect("low-budget join fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    create_join_tables(&cassie, &session, "sparse_users", "sparse_orders");
    cassie
        .midge
        .put_fresh_documents(
            &canonical_collection("sparse_users"),
            (0..24)
                .map(|row| {
                    let name = if row < 22 {
                        "x".repeat(4_096)
                    } else {
                        format!("user-{row}")
                    };
                    (
                        Some(format!("u-{row:02}")),
                        serde_json::json!({"user_key": row, "name": name}),
                    )
                })
                .collect(),
        )
        .expect("seed probe source");
    put_orders(&cassie, "sparse_orders", &[22, 23]);
    hydrate_row_count_only(&cassie, "sparse_users", 24);
    hydrate_row_count_only(&cassie, "sparse_orders", 2);
    let before = cassie.metrics();

    // Act
    let result = cassie
        .execute_sql(
            &session,
            &select_inner_sql("sparse_users", "sparse_orders", 2),
            vec![],
        )
        .expect("stream wide nonmatching probe rows");
    let after = cassie.metrics();

    // Assert
    assert_eq!(
        result.rows(),
        [
            vec![Value::String("user-22".to_string()), Value::Int64(22)],
            vec![Value::String("user-23".to_string()), Value::Int64(23)],
        ]
    );
    assert_eq!(
        metric_delta(&after, &before, &["joins", "vectorized_build_rows_total"]),
        2
    );
    assert_eq!(
        metric_delta(&after, &before, &["joins", "vectorized_probe_rows_total"]),
        24
    );
    assert_eq!(
        metric_delta(&after, &before, &["read_paths", "collection_scan_rows"]),
        26
    );
    drop(result);
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"],
        0
    );
}

#[test]
fn should_release_bounded_integer_join_state_when_probe_is_canceled() {
    use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
    use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;
    use cassie_runtime::CassieError;

    let _guard = query_scan_control_test_guard();
    for (join, right_keys) in [
        ("LEFT JOIN", [0, 1, 2, 3, 4, 5, 6, 7, 8].as_slice()),
        ("JOIN", [0, 1].as_slice()),
    ] {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(join_retention_config())
            .expect("low-budget join fixture");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        create_join_tables(&cassie, &session, "cancel_users", "cancel_orders");
        put_users(&cassie, "cancel_users", 2);
        put_orders(&cassie, "cancel_orders", right_keys);
        hydrate_row_count_only(&cassie, "cancel_users", 2);
        hydrate_row_count_only(
            &cassie,
            "cancel_orders",
            u64::try_from(right_keys.len()).expect("small cancellation fixture"),
        );
        let before = cassie.metrics();
        let entries = cassie.midge.query_scan_entries_for_diagnostics();

        // Act
        set_query_scan_cancellation_after_entries(Some(4));
        let result = cassie.execute_sql(
            &session,
            &format!(
                "SELECT cancel_users.name, cancel_orders.total FROM cancel_users {join} cancel_orders ON cancel_users.user_key = cancel_orders.order_user_key LIMIT 2"
            ),
            vec![],
        );
        set_query_scan_cancellation_after_entries(None);

        // Assert
        assert_eq!(
            cassie.midge.query_scan_entries_for_diagnostics() - entries,
            4
        );
        assert!(
            matches!(result, Err(CassieError::QueryCanceled)),
            "{result:?}"
        );
        let after = cassie.metrics();
        assert_eq!(
            metric_delta(&after, &before, &["joins", "vectorized_joins"]),
            0
        );
        assert_eq!(after["query"]["current_accounted_memory_bytes"], 0);
    }
}
