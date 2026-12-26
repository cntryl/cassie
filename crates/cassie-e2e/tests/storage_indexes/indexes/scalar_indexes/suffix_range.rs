use super::*;
pub(super) fn suffix_range_cassie(
    table: &str,
    leading_definition: &str,
    leading_values: &[i64],
) -> (Cassie, cassie::app::CassieSession) {
    suffix_range_cassie_with_budget(table, leading_definition, leading_values, None)
}

pub(super) fn suffix_range_cassie_with_budget(
    table: &str,
    leading_definition: &str,
    leading_values: &[i64],
    query_memory_budget_bytes: Option<usize>,
) -> (Cassie, cassie::app::CassieSession) {
    let mut config = cassie::config::CassieRuntimeConfig::from_env().unwrap();
    config.limits.execution_result_cache_enabled =
        cassie::config::ExecutionResultCacheEnabled::disabled();
    if let Some(budget) = query_memory_budget_bytes {
        config.limits.query_memory_budget_bytes = budget;
    }
    let cassie =
        Cassie::new_in_memory_with_config(crate::support_sql::with_test_root_password(config))
            .unwrap();
    let session = cassie.create_session("tester", None);
    for name in [table.to_string(), format!("{table}_plain")] {
        cassie
            .execute_sql(
                &session,
                &format!("CREATE TABLE {name} (id INTEGER PRIMARY KEY, region_id {leading_definition}, day_id INTEGER NOT NULL, amount INTEGER NOT NULL)"),
                vec![],
            )
            .unwrap();
        for (id, region) in leading_values.iter().enumerate() {
            for day in [1, 5, 10, 15, 20] {
                cassie
                    .execute_sql(
                        &session,
                        &format!(
                            "INSERT INTO {name} VALUES ({}, {region}, {day}, {})",
                            id * 100 + day,
                            day * 3
                        ),
                        vec![],
                    )
                    .unwrap();
            }
        }
    }
    cassie
        .execute_sql(
            &session,
            &format!("CREATE INDEX {table}_idx ON {table} USING btree (region_id, day_id)"),
            vec![],
        )
        .unwrap();
    (cassie, session)
}

pub(super) fn suffix_range_plan(
    cassie: &Cassie,
    session: &cassie::app::CassieSession,
    sql: &str,
) -> String {
    let result = cassie
        .execute_sql(session, &format!("EXPLAIN {sql}"), vec![])
        .unwrap();
    let Value::String(plan) = &result.rows()[0][0] else {
        panic!("expected textual plan");
    };
    plan.clone()
}

#[test]
fn should_explain_suffix_range_scan_when_leading_key_is_open() {
    // Arrange
    let (cassie, session) = suffix_range_cassie("suffix_explain", "INTEGER NOT NULL", &[1, 2, 3]);

    // Act
    let plan = suffix_range_plan(
        &cassie,
        &session,
        "SELECT SUM(amount), COUNT(*) FROM suffix_explain WHERE day_id BETWEEN 5 AND 15",
    );

    // Assert
    assert!(plan.contains("access_path=suffix_range_scan"), "{plan}");
    assert!(plan.contains("index=suffix_explain_idx"), "{plan}");
}

#[test]
fn should_match_collection_scan_for_suffix_ranges() {
    // Arrange
    let leading: Vec<i64> = vec![-7, 0, 3, 4, 90];
    let (cassie, session) = suffix_range_cassie("suffix_match", "INTEGER NOT NULL", &leading);
    let predicates = [
        "day_id BETWEEN 5 AND 15",
        "day_id > 5 AND day_id < 15",
        "day_id >= 20",
        "day_id < 1",
        "day_id > 20",
        "day_id BETWEEN 6 AND 9",
        "day_id <= 10",
    ];

    for predicate in predicates {
        // Act
        let indexed = cassie
            .execute_sql(
                &session,
                &format!("SELECT SUM(amount), COUNT(*) FROM suffix_match WHERE {predicate}"),
                vec![],
            )
            .unwrap();
        let plain = cassie
            .execute_sql(
                &session,
                &format!("SELECT SUM(amount), COUNT(*) FROM suffix_match_plain WHERE {predicate}"),
                vec![],
            )
            .unwrap();
        let indexed_ids = cassie
            .execute_sql(
                &session,
                &format!("SELECT id FROM suffix_match WHERE {predicate} ORDER BY id"),
                vec![],
            )
            .unwrap();
        let plain_ids = cassie
            .execute_sql(
                &session,
                &format!("SELECT id FROM suffix_match_plain WHERE {predicate} ORDER BY id"),
                vec![],
            )
            .unwrap();

        // Assert
        assert_eq!(indexed.rows(), plain.rows(), "{predicate}");
        assert_eq!(indexed_ids.rows(), plain_ids.rows(), "{predicate}");
    }
}

#[test]
fn should_match_collection_scan_when_leading_values_exceed_the_visit_cap() {
    // Arrange
    let leading: Vec<i64> = (0..70).collect();
    let (cassie, session) = suffix_range_cassie("suffix_cap", "INTEGER NOT NULL", &leading);
    let sql = "SELECT SUM(amount), COUNT(*) FROM suffix_cap WHERE day_id BETWEEN 5 AND 15";

    // Act
    let indexed = cassie.execute_sql(&session, sql, vec![]).unwrap();
    let plain = cassie
        .execute_sql(
            &session,
            &sql.replace("suffix_cap", "suffix_cap_plain"),
            vec![],
        )
        .unwrap();

    // Assert
    assert_eq!(indexed.rows(), plain.rows());
    assert_eq!(indexed.rows()[0][1], Value::Int64(210));
}

#[test]
fn should_keep_collection_scan_when_leading_key_can_be_null() {
    // Arrange
    let (cassie, session) = suffix_range_cassie("suffix_nullable", "INTEGER", &[1, 2]);
    for name in ["suffix_nullable", "suffix_nullable_plain"] {
        cassie
            .execute_sql(
                &session,
                &format!("INSERT INTO {name} VALUES (900, NULL, 5, 100)"),
                vec![],
            )
            .unwrap();
    }
    let sql = "SELECT SUM(amount), COUNT(*) FROM suffix_nullable WHERE day_id BETWEEN 5 AND 15";

    // Act
    let explained = suffix_range_plan(&cassie, &session, sql);
    let indexed = cassie.execute_sql(&session, sql, vec![]).unwrap();
    let plain = cassie
        .execute_sql(
            &session,
            &sql.replace("suffix_nullable", "suffix_nullable_plain"),
            vec![],
        )
        .unwrap();

    // Assert
    assert!(
        !explained.contains("access_path=suffix_range_scan"),
        "{explained}"
    );
    assert_eq!(indexed.rows(), plain.rows());
}

#[test]
fn should_keep_windowed_suffix_reads_off_the_suffix_range_path() {
    // Arrange
    let (cassie, session) = suffix_range_cassie("suffix_window", "INTEGER NOT NULL", &[1, 2, 3]);

    for sql in [
        "SELECT id FROM suffix_window WHERE day_id BETWEEN 5 AND 15 ORDER BY id",
        "SELECT id FROM suffix_window WHERE day_id BETWEEN 5 AND 15 LIMIT 2",
    ] {
        // Act
        let plan = suffix_range_plan(&cassie, &session, sql);

        // Assert
        assert!(
            !plan.contains("access_path=suffix_range_scan"),
            "{sql}: {plan}"
        );
    }
}

pub(super) const SUFFIX_LOW_SQL: &str =
    "SELECT SUM(amount), COUNT(*) FROM suffix_low WHERE day_id BETWEEN 5 AND 15";

#[test]
fn should_refuse_a_suffix_range_read_that_exceeds_the_query_memory_budget() {
    // Arrange
    let leading: Vec<i64> = (0..40).collect();
    let (cassie, session) =
        suffix_range_cassie_with_budget("suffix_low", "INTEGER NOT NULL", &leading, Some(32_768));

    // Act
    let error = cassie
        .execute_sql(&session, SUFFIX_LOW_SQL, vec![])
        .expect_err("a 32 KiB budget cannot hold the suffix range read");

    // Assert
    assert!(
        matches!(error, cassie_runtime::CassieError::ResourceLimit(_)),
        "{error:?}"
    );
    assert_eq!(
        cassie.metrics()["query"]["current_accounted_memory_bytes"].as_u64(),
        Some(0)
    );
}

#[test]
fn should_match_collection_scan_for_suffix_ranges_within_a_small_query_memory_budget() {
    // Arrange
    let leading: Vec<i64> = (0..40).collect();
    let (cassie, session) =
        suffix_range_cassie_with_budget("suffix_low", "INTEGER NOT NULL", &leading, Some(65_536));

    // Act
    let indexed = cassie
        .execute_sql(&session, SUFFIX_LOW_SQL, vec![])
        .unwrap();
    let plain = cassie
        .execute_sql(
            &session,
            &SUFFIX_LOW_SQL.replace("suffix_low", "suffix_low_plain"),
            vec![],
        )
        .unwrap();

    // Assert
    assert_eq!(indexed.rows(), plain.rows());
    assert_eq!(indexed.rows()[0][1], Value::Int64(120));
}
