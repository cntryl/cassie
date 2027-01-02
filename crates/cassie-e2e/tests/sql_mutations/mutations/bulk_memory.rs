//! Bulk TRUNCATE memory boundary (#1605).

use cassie_test_support::support_sql_fixture::sql_fixture_with_config;

#[test]
fn should_truncate_a_large_table_without_materializing_row_ids() {
    // Arrange
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 8 * 1024 * 1024;
    let fixture = sql_fixture_with_config("bulk_truncate_memory", &[], config);
    fixture
        .execute("CREATE TABLE bulk_truncate (id INT PRIMARY KEY, payload TEXT)")
        .unwrap();
    for start in (1..=20_000).step_by(500) {
        let values = (start..=start + 499)
            .map(|id| format!("({id}, 'payload-{id}')"))
            .collect::<Vec<_>>()
            .join(",");
        fixture
            .execute(&format!(
                "INSERT INTO bulk_truncate (id, payload) VALUES {values}"
            ))
            .unwrap();
    }

    // Act
    let result = fixture.execute("TRUNCATE TABLE bulk_truncate");

    // Assert
    assert!(result.is_ok(), "TRUNCATE retained row-ID state: {result:?}");
    assert_eq!(
        fixture.rows("SELECT COUNT(*) FROM bulk_truncate"),
        vec![vec![cassie::types::Value::Int64(0)]]
    );
}

/// Statements may use 16 MiB here, and each result below is over 100 kB.
fn budgeted(label: &str, setup: &[&str]) -> cassie_test_support::support_sql_fixture::SqlFixture {
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 16 * 1024 * 1024;
    let mut statements = vec![
        "CREATE TABLE wide (id BIGINT PRIMARY KEY, n BIGINT, t TEXT)",
        "INSERT INTO wide SELECT i, 0, 'x' FROM generate_series(1, 1000) AS g(i)",
        "CREATE SEQUENCE built",
    ];
    statements.extend(setup);
    sql_fixture_with_config(label, &statements, config)
}

/// Runs a statement the budget refuses, and counts the rows it built first.
/// A sequence keeps its value when the statement that advanced it fails.
fn rows_built_before_refusal(
    fixture: &cassie_test_support::support_sql_fixture::SqlFixture,
    statement: &str,
) -> i64 {
    let refused = fixture.execute(statement).expect_err("over the budget");
    assert!(
        refused.to_string().contains("query memory budget exceeded"),
        "{refused}"
    );
    match &fixture.rows("SELECT nextval('built')")[0][0] {
        cassie::types::Value::Int64(next) => next - 1,
        other => panic!("sequence value {other:?}"),
    }
}

#[test]
fn should_stop_an_update_when_its_new_rows_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("update_prepared_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "UPDATE wide SET t = repeat('x', 100000), n = nextval('built')",
    );

    // Assert
    assert!(built < 200, "{built} rows of 100 kB were built");
}

#[test]
fn should_stop_an_update_when_its_returned_rows_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("update_returning_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "UPDATE wide SET n = 1 RETURNING repeat(t, 100000), nextval('built')",
    );

    // Assert
    assert!(built < 200, "{built} rows of 100 kB were built");
}

#[test]
fn should_stop_an_insert_when_its_returned_rows_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("insert_returning_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "INSERT INTO wide SELECT i, 0, 'x' FROM generate_series(1001, 2000) AS g(i) \
         RETURNING repeat(t, 100000), nextval('built')",
    );

    // Assert
    assert!(built < 200, "{built} rows of 100 kB were built");
}

#[test]
fn should_stop_a_projection_when_large_results_follow_small_ones() {
    // Arrange
    let fixture = budgeted("projection_growth_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "SELECT CASE WHEN id <= 191 THEN t ELSE repeat(t, 4000000) END, nextval('built') \
         FROM wide ORDER BY id",
    );

    // Assert
    assert!(built < 200, "{} rows of 4 MB were built", built - 191);
}

#[test]
fn should_stop_an_array_aggregate_when_its_elements_outgrow_the_budget() {
    // Arrange
    let fixture = budgeted("array_aggregate_memory", &[]);

    // Act
    let built = rows_built_before_refusal(
        &fixture,
        "SELECT array_agg(string_to_array(repeat(',', 9999), ',')) \
         FILTER (WHERE nextval('built') > 0) FROM wide",
    );

    // Assert
    assert!(
        built < 40,
        "{built} arrays of 10,000 elements were collected"
    );
}

#[test]
fn should_store_an_array_that_the_budget_can_hold() {
    // Arrange
    let fixture = budgeted("stored_array_memory", &["CREATE TABLE lists (v BIGINT[])"]);

    // Act
    let stored = fixture
        .execute("INSERT INTO lists SELECT array_agg(i) FROM generate_series(1, 5000) AS g(i)");

    // Assert
    assert!(stored.is_ok(), "{stored:?}");
    assert_eq!(
        fixture.rows("SELECT cardinality(v) FROM lists"),
        vec![vec![cassie::types::Value::Int64(5000)]]
    );
}

#[test]
fn should_build_a_jsonb_object_that_the_budget_can_hold() {
    // Arrange
    let fixture = budgeted("jsonb_object_memory", &[]);

    // Act
    let rows = fixture.rows(
        "SELECT length(jsonb_object_agg(i, 'x')::text) FROM generate_series(1, 8000) AS g(i)",
    );

    // Assert
    assert_eq!(rows, vec![vec![cassie::types::Value::Int64(102_893)]]);
}

/// 2,000 rows of 3 kB. The budget holds them once, but not old and new rows
/// of a whole statement together.
const HEAVY: [&str; 2] = [
    "CREATE TABLE heavy (id BIGINT PRIMARY KEY, code BIGINT, mail TEXT, gone TIMESTAMP, n BIGINT, t TEXT)",
    "INSERT INTO heavy SELECT i, i, 'm' || i, NULL, 0, repeat('x', 3000) FROM generate_series(1, 2000) AS g(i)",
];

/// The outcome of adding one to `n` in every row of `heavy` beside `rule`.
fn update_beside(label: &str, rule: &str) -> Result<(), String> {
    let fixture = budgeted(label, &[HEAVY[0], HEAVY[1], rule]);
    fixture
        .execute("UPDATE heavy SET n = n + 1")
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[test]
fn should_update_every_row_beside_a_unique_index_on_other_columns() {
    // Arrange
    let rules = [
        "CREATE UNIQUE INDEX heavy_code ON heavy (code)",
        "CREATE UNIQUE INDEX heavy_live ON heavy (code) WHERE gone IS NULL",
        "CREATE UNIQUE INDEX heavy_mail ON heavy (lower(mail))",
    ];

    // Act
    let updated = rules.map(|rule| update_beside("update_unrelated_rule", rule));

    // Assert
    assert_eq!(updated, [Ok(()), Ok(()), Ok(())]);
}

#[test]
fn should_update_every_row_when_children_cascade_from_another_column() {
    // Arrange
    let rules = [
        "CREATE TABLE child (id BIGINT PRIMARY KEY, heavy BIGINT, \
         FOREIGN KEY (heavy) REFERENCES heavy (id) ON UPDATE CASCADE)",
        "ALTER TABLE heavy ADD CONSTRAINT itself FOREIGN KEY (code) REFERENCES heavy (id)",
    ];

    // Act
    let updated = rules.map(|rule| update_beside("update_unrelated_cascade", rule));

    // Assert
    assert_eq!(updated, [Ok(()), Ok(())]);
}

/// How many rows each statement returns, or why the budget refused it. Every
/// statement runs on its own copy of `heavy`.
fn returned_rows(statements: &[&str]) -> Vec<Result<usize, String>> {
    statements
        .iter()
        .map(|statement| {
            let fixture = budgeted("returning_wide_rows", &HEAVY);
            fixture
                .execute(statement)
                .map(|result| result.rows().len())
                .map_err(|error| format!("{statement}: {error}"))
        })
        .collect()
}

#[test]
fn should_return_a_key_from_every_written_row() {
    // Arrange
    let statements = [
        "INSERT INTO heavy SELECT i, i, 'm', NULL, 0, repeat('y', 3000) \
         FROM generate_series(2001, 4000) AS g(i) RETURNING id",
        "UPDATE heavy SET n = 1 RETURNING id",
        "UPDATE heavy SET n = 1 RETURNING id + n, upper(mail)",
        "DELETE FROM heavy RETURNING id",
        "UPDATE heavy SET n = v.x FROM (VALUES (0, 7)) AS v(n, x) WHERE heavy.n = v.n \
         RETURNING heavy.id, v.x",
        "DELETE FROM heavy USING (VALUES (0)) AS v(n) WHERE heavy.n = v.n RETURNING heavy.id",
        "MERGE INTO heavy USING (SELECT i FROM generate_series(1, 2000) AS g(i)) AS s \
         ON heavy.id = s.i WHEN MATCHED THEN UPDATE SET n = 1 RETURNING heavy.id",
    ];

    // Act
    let returned = returned_rows(&statements);

    // Assert
    assert_eq!(returned, statements.map(|_| Ok(2000)));
}

#[test]
fn should_charge_a_returned_row_once_while_a_function_reads_it() {
    // Arrange
    let fixture = budgeted(
        "returning_function_of_large_rows",
        &[
            "CREATE FUNCTION next_of(v BIGINT) RETURNS BIGINT AS 'SELECT v + 1' LANGUAGE sql",
            "CREATE TABLE pages (id BIGINT PRIMARY KEY, n BIGINT, t TEXT)",
            "INSERT INTO pages SELECT i, i, repeat('x', 100000) FROM generate_series(1, 35) AS g(i)",
            "INSERT INTO pages SELECT i, i, repeat('x', 100000) FROM generate_series(36, 70) AS g(i)",
        ],
    );

    // Act
    let returned = fixture
        .execute("DELETE FROM pages RETURNING next_of(n)")
        .map(|result| result.rows().len())
        .map_err(|error| error.to_string());

    // Assert
    assert_eq!(returned, Ok(70));
}

#[test]
fn should_return_what_each_large_value_becomes() {
    // Arrange
    let statements = [
        "UPDATE heavy SET n = 1 RETURNING length(t)",
        "DELETE FROM heavy RETURNING length(t)",
    ];

    // Act
    let returned = returned_rows(&statements);

    // Assert
    assert_eq!(returned, statements.map(|_| Ok(2000)));
}

/// Refs #2766.
#[test]
fn should_stage_wide_rows_within_a_few_times_their_size() {
    // Arrange
    const ROWS: usize = 2_000;
    let columns = (0..16).map(|column| format!("c{column}"));
    let columns = columns.collect::<Vec<_>>();
    let declared = columns.join(" TEXT, ");
    let csv = (0..ROWS).fold(String::new(), |csv, row| {
        csv + &vec![format!("{row}"); columns.len()].join(",") + "\n"
    });
    let mut config = cassie::config::CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = 6 * 1024 * 1024;
    let fixture = sql_fixture_with_config("bulk-wide-rows", &[], config);
    let create = format!("CREATE TABLE wide ({declared} TEXT)");
    fixture.execute(&create).expect("create table");
    let copy = |csv: &str| {
        let statement = cassie::sql::ast::CopyStatement {
            table: "wide".to_owned(),
            columns: Vec::new(),
            format: cassie::sql::ast::CopyFormat::Csv,
            header: false,
        };
        fixture
            .cassie
            .copy_from_csv_stdin(&fixture.session, &statement, csv.as_bytes())
    };

    // Act
    let refused = copy(&format!("{csv}too,few\n"));
    let after_refusal = fixture.rows("SELECT count(*) FROM wide");
    let copied = copy(&csv);
    let statements = [
        "UPDATE wide SET c1 = c1 || '!'",
        "CREATE TABLE made AS SELECT * FROM wide",
        "INSERT INTO made SELECT * FROM wide",
    ]
    .map(|statement| fixture.execute(statement).map(|_| ()));

    // Assert
    assert!(refused.is_err());
    assert_eq!(after_refusal, [[cassie::types::Value::Int64(0)]]);
    assert_eq!(copied.expect("copy"), ROWS);
    for statement in statements {
        statement.expect("bulk statement within the budget");
    }
    assert_eq!(
        fixture.rows("SELECT count(*), min(c1), max(c15) FROM made"),
        [[
            cassie::types::Value::Int64(4_000),
            cassie::types::Value::String("0!".to_owned()),
            cassie::types::Value::String("999".to_owned())
        ]]
    );
}

/// Refs #2766.
#[test]
fn should_reserve_staged_owner_decode_before_duplicate_key_copy() {
    // Arrange
    let fixture = sql_fixture_with_config(
        "copy_staged_unique_owner_decode_memory",
        &[
            "CREATE TABLE copy_owner (id INT PRIMARY KEY, payload JSONB)",
            "INSERT INTO copy_owner VALUES (1, '{\"before\":true}'::jsonb)",
        ],
        cassie::config::CassieRuntimeConfig::default(),
    );
    let fields = (0..20_000)
        .map(|field| format!("\"field-{field}\":\"value\""))
        .collect::<Vec<_>>()
        .join(",");
    let large_payload = format!("{{{fields}}}");
    let update = format!("UPDATE copy_owner SET payload = '{large_payload}'::jsonb WHERE id = 1");
    let statement = cassie::sql::ast::CopyStatement {
        table: "copy_owner".to_owned(),
        columns: vec!["id".to_owned()],
        format: cassie::sql::ast::CopyFormat::Csv,
        header: false,
    };
    let copy_within = |budget: usize| {
        fixture.execute("BEGIN").expect("begin transaction");
        fixture
            .execute(&update)
            .expect("stage an unrelated update to the stored unique-key row");
        let limits = cassie::config::CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..cassie::config::CassieRuntimeLimits::default()
        };
        let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
            &limits,
            std::time::Instant::now(),
        );
        let scope = cassie::midge::adapter::PublicationControlScope::enter(Some(&controls));
        let copied = fixture
            .cassie
            .copy_from_csv_stdin(&fixture.session, &statement, b"1\n");
        drop(scope);
        fixture
            .execute("ROLLBACK")
            .expect("rollback failed COPY transaction");
        copied
            .expect_err("the staged row still owns the key")
            .to_string()
    };

    // Act
    let refused = copy_within(2 * 1024 * 1024);
    let compared = copy_within(8 * 1024 * 1024);
    let rows = fixture.rows("SELECT id, payload->>'before' FROM copy_owner");

    // Assert
    assert!(
        refused.contains("query memory budget exceeded"),
        "{refused}"
    );
    assert!(compared.contains("copy_owner_pkey"), "{compared}");
    assert_eq!(
        rows,
        vec![vec![
            cassie::types::Value::Int64(1),
            cassie::types::Value::String("true".to_owned())
        ]]
    );
}

/// Refs #2766.
#[test]
fn should_reserve_expanded_staged_unique_key_derivation_before_copy() {
    // Arrange
    let body = "x".repeat(786_432);
    let fixture = sql_fixture_with_config(
        "copy_expanded_unique_owner_memory",
        &[
            "CREATE TABLE copy_expr_owner (id INT PRIMARY KEY, body TEXT, marker TEXT)",
            "INSERT INTO copy_expr_owner VALUES (1, repeat('x', 786432), 'before')",
            "CREATE UNIQUE INDEX copy_expr_owner_expanded ON copy_expr_owner \
             ((concat(body, body, body)))",
        ],
        cassie::config::CassieRuntimeConfig::default(),
    );
    let statement = cassie::sql::ast::CopyStatement {
        table: "copy_expr_owner".to_owned(),
        columns: vec!["id".to_owned(), "body".to_owned()],
        format: cassie::sql::ast::CopyFormat::Csv,
        header: false,
    };
    let csv = format!("2,{body}\n");
    let copy_within = |budget: usize, staged: bool| {
        fixture.execute("BEGIN").expect("begin transaction");
        if staged {
            fixture
                .execute("UPDATE copy_expr_owner SET marker = 'after' WHERE id = 1")
                .expect("stage an unrelated update to the owner of the key");
        }
        let limits = cassie::config::CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..cassie::config::CassieRuntimeLimits::default()
        };
        let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
            &limits,
            std::time::Instant::now(),
        );
        let scope = cassie::midge::adapter::PublicationControlScope::enter(Some(&controls));
        let copied =
            fixture
                .cassie
                .copy_from_csv_stdin(&fixture.session, &statement, csv.as_bytes());
        drop(scope);
        fixture
            .execute("ROLLBACK")
            .expect("rollback failed COPY transaction");
        copied.expect_err("another row owns the key").to_string()
    };

    // Act
    let stored_owner = copy_within(54 * 1024 * 1024, false);
    let refused = copy_within(54 * 1024 * 1024, true);
    let compared = copy_within(64 * 1024 * 1024, true);
    let rows = fixture.rows("SELECT id, marker FROM copy_expr_owner");

    // Assert
    assert!(
        stored_owner.contains("copy_expr_owner_expanded"),
        "{stored_owner}"
    );
    assert!(
        refused.contains("query memory budget exceeded"),
        "{refused}"
    );
    assert!(compared.contains("copy_expr_owner_expanded"), "{compared}");
    assert_eq!(
        rows,
        vec![vec![
            cassie::types::Value::Int64(1),
            cassie::types::Value::String("before".to_owned())
        ]]
    );
}

/// Refs #2766.
#[test]
fn should_index_an_expression_of_a_row_with_a_large_unrelated_column() {
    // Arrange
    let fixture = sql_fixture_with_config(
        "unique_expression_beside_large_column",
        &[
            "CREATE TABLE wide_owner (id INT PRIMARY KEY, email TEXT, active BOOLEAN, doc JSONB)",
            "CREATE UNIQUE INDEX wide_owner_email ON wide_owner (lower(email)) WHERE active",
        ],
        cassie::config::CassieRuntimeConfig::default(),
    );
    let document = format!("[{}]", vec![r#"{"k":"v"}"#; 50_000].join(","));

    // Act
    let first = fixture.execute(&format!(
        "INSERT INTO wide_owner VALUES (1, 'A@example.com', true, '{document}')"
    ));
    let second = fixture.execute(&format!(
        "INSERT INTO wide_owner VALUES (2, 'a@example.com', true, '{document}')"
    ));

    // Assert
    first.expect("a large column that the index does not read fits the default budget");
    let error = second.expect_err("the email is taken");
    assert_eq!(error.sql_state(), "23505", "{error}");
}
