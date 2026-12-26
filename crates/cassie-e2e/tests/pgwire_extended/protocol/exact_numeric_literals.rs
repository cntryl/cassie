//! Primitive wire results and errors for exact transient integer magnitudes.
use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;
use crate::support_type_metadata_contract as fixture;
use crate::support_wire_sessions::{with_wire_fixture, WireSession};

async fn execute_parameterless_statement(
    session: &mut WireSession,
    statement_name: &str,
    portal_name: &str,
    sql: &str,
    describe_portal: bool,
) -> Vec<(u8, Vec<u8>)> {
    let mut frames = vec![
        wire::parse_frame(statement_name, sql),
        wire::describe_statement_frame(statement_name),
        wire::bind_frame(portal_name, statement_name, &[]),
    ];
    if describe_portal {
        frames.push(wire::describe_portal_frame(portal_name));
    }
    frames.extend([wire::execute_frame(portal_name), wire::sync_frame()]);
    session.exchange(frames).await
}

fn assert_successful_numeric_write(success: &[(u8, Vec<u8>)]) {
    assert_eq!(wire::error_code(success), None);
    let parameter_description = success
        .iter()
        .find(|(tag, _)| *tag == b't')
        .map(|(_, payload)| wire::parse_parameter_description(payload))
        .expect("ParameterDescription for the literal-only prepared statement");
    assert_eq!(parameter_description, [] as [i32; 0]);
    assert_eq!(
        wire::data_rows(success),
        vec![vec![
            Some("6".into()),
            Some("5.00".into()),
            Some("5".into()),
            Some("5".into()),
        ]]
    );
}

#[test]
fn should_report_numeric_range_errors_given_live_casts_when_statements_execute() {
    // Arrange
    let sql = [
        "SELECT 9223372036854775808::BIGINT",
        "SELECT -9223372036854775808::BIGINT",
        "SELECT 18446744073709551615::INT",
        "SELECT 18446744073709551615::SMALLINT",
        "SELECT CASE WHEN TRUE THEN 9223372036854775808::BIGINT ELSE 0 END",
    ];
    let steps = sql
        .map(|sql| Step::ThroughReady(vec![wire::simple_query_frame(sql)]))
        .into();
    // Act
    let batches = run_script("exact-integer-live-errors", steps);
    // Assert
    for batch in batches {
        assert_eq!(wire::error_code(&batch).as_deref(), Some("22003"));
        assert!(!batch.iter().any(|frame| frame.0 == b'D'));
    }
}

#[test]
fn should_preserve_text_oid_given_exact_integer_casts_when_result_formats_vary() {
    // Arrange
    let cycles = [0, 1]
        .map(|format| {
            fixture::execute_cycle("SELECT 18446744073709551615::TEXT", None, format, true)
        })
        .into();
    // Act
    let batches = fixture::run_cycles("exact-integer-text-wire", &[], cycles);
    // Assert
    for (batch, format) in batches.iter().zip([0, 1]) {
        fixture::assert_success(batch);
        fixture::assert_single_column_descriptors(batch, (25, -1, -1), format, 2);
        assert_eq!(
            fixture::data_row_payloads(batch),
            vec![fixture::one_field_row(b"18446744073709551615")]
        );
    }
}

#[test]
fn should_preserve_float8_oid_given_exact_integer_casts_when_result_formats_vary() {
    // Arrange
    let cycles = [0, 1]
        .map(|format| {
            fixture::execute_cycle("SELECT 18446744073709551615::FLOAT8", None, format, true)
        })
        .into();
    // Act
    let batches = fixture::run_cycles("exact-integer-float8-wire", &[], cycles);
    // Assert
    for (batch, format) in batches.iter().zip([0, 1]) {
        fixture::assert_success(batch);
        fixture::assert_single_column_descriptors(batch, (701, 8, -1), format, 2);
        let binary = 18_446_744_073_709_552_000_f64.to_be_bytes();
        let body = if format == 0 {
            b"1.8446744073709552e+19".as_slice()
        } else {
            &binary
        };
        assert_eq!(
            fixture::data_row_payloads(batch),
            vec![fixture::one_field_row(body)]
        );
    }
}

#[test]
fn should_recover_after_numeric_range_errors_given_sync_when_the_connection_is_reused() {
    // Arrange
    let steps = vec![
        Step::ThroughReady(vec![wire::simple_query_frame(
            "SELECT 9223372036854775808::BIGINT",
        )]),
        Step::ThroughReady(vec![wire::simple_query_frame(
            "SELECT 9223372036854775808::TEXT",
        )]),
    ];
    // Act
    let batches = run_script("exact-integer-range-recovery", steps);
    // Assert
    assert_eq!(wire::error_code(&batches[0]).as_deref(), Some("22003"));
    fixture::assert_success(&batches[1]);
    assert_eq!(
        wire::data_rows(&batches[1]),
        vec![vec![Some("9223372036854775808".into())]]
    );
}

#[test]
fn should_enforce_numeric_digit_limits_given_dead_integer_conversions_when_statements_are_parsed() {
    // Arrange
    let cases = [131_072, 131_073].map(|digits| {
        format!(
            "SELECT CASE WHEN FALSE THEN {}::BIGINT ELSE 0 END",
            "9".repeat(digits)
        )
    });
    let steps = cases
        .iter()
        .map(|sql| {
            Step::ThroughReadyWithin(
                vec![wire::simple_query_frame(sql)],
                std::time::Duration::from_secs(15),
            )
        })
        .collect();
    // Act
    let batches = run_script("exact-integer-native-digit-limit", steps);
    // Assert
    fixture::assert_success(&batches[0]);
    assert_eq!(wire::data_rows(&batches[0]), vec![vec![Some("0".into())]]);
    assert_eq!(wire::error_code(&batches[1]).as_deref(), Some("22003"));
    assert!(!batches[1].iter().any(|frame| frame.0 == b'D'));
}

/// Refs #2549.
#[test]
fn should_infer_a_quoted_arithmetic_parameter_for_a_prepared_bigint_write() {
    // Arrange
    let result = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE quote_write (id INT PRIMARY KEY, n BIGINT)")
            .await;
        session.rows("INSERT INTO quote_write VALUES (1, 4)").await;
        session
            .described_rows(
                "UPDATE quote_write SET n = n + $1 WHERE id = $2 RETURNING n",
                &[],
                &["2", "1"],
            )
            .await
    });

    // Act
    let (parameter_types, rows) = result;

    // Assert
    assert_eq!(parameter_types, vec![20, 23]);
    assert_eq!(rows, vec![vec![Some("6".to_owned())]]);
}

/// Refs #2549.
#[test]
fn should_execute_prepared_quoted_numeric_literals_with_overflow_checks() {
    // Arrange
    let result = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows(
                "CREATE TABLE quote_literal_write (id INT PRIMARY KEY, n BIGINT, \
                   decimal_value NUMERIC(8,2), real_value REAL, double_value DOUBLE PRECISION)",
            )
            .await;
        session
            .rows("INSERT INTO quote_literal_write VALUES (1, 4, 4.25, 4.5, 4.5)")
            .await;
        let success = execute_parameterless_statement(
            &mut session,
            "literal_write",
            "literal_portal",
            "UPDATE quote_literal_write SET n = n + '2', \
             decimal_value = decimal_value + '0.75', \
             real_value = real_value + '0.5', \
             double_value = double_value + '0.5' WHERE id = 1 \
             RETURNING n, decimal_value, real_value, double_value",
            true,
        )
        .await;
        let overflow_statements = [
            (
                "overflow_bigint",
                "UPDATE quote_literal_write SET n = n + '9223372036854775808' WHERE id = 1",
            ),
            (
                "overflow_numeric",
                "UPDATE quote_literal_write SET decimal_value = decimal_value + '1000000' \
                 WHERE id = 1",
            ),
            (
                "overflow_real",
                "UPDATE quote_literal_write SET real_value = real_value + '3.5e38' WHERE id = 1",
            ),
            (
                "overflow_double",
                "UPDATE quote_literal_write SET double_value = double_value + '1.8e308' \
                 WHERE id = 1",
            ),
        ];
        let malformed = execute_parameterless_statement(
            &mut session,
            "malformed_write",
            "malformed_portal",
            "UPDATE quote_literal_write SET n = n + 'not-a-number' WHERE id = 1",
            false,
        )
        .await;
        let mut errors = Vec::with_capacity(overflow_statements.len());
        for (name, statement) in overflow_statements {
            let portal = format!("{name}_portal");
            let frames =
                execute_parameterless_statement(&mut session, name, &portal, statement, false)
                    .await;
            errors.push(wire::error_code(&frames));
        }
        let stored = session
            .rows(
                "SELECT n::text, decimal_value::text, real_value::text, double_value::text \
                  FROM quote_literal_write WHERE id = 1",
            )
            .await;
        (success, wire::error_code(&malformed), errors, stored)
    });

    // Act
    let (success, malformed, errors, stored) = result;

    // Assert
    assert_successful_numeric_write(&success);
    assert_eq!(malformed.as_deref(), Some("22P02"));
    assert_eq!(errors, vec![Some("22003".to_owned()); 4]);
    assert_eq!(
        stored,
        vec![vec![
            Some("6".into()),
            Some("5.00".into()),
            Some("5".into()),
            Some("5".into()),
        ]]
    );
}

/// Refs #2549.
#[test]
fn should_execute_quoted_arithmetic_examples_over_extended_protocol() {
    // Arrange
    let result = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE extended_quotes (id INT PRIMARY KEY, n INT)")
            .await;
        session
            .rows("INSERT INTO extended_quotes VALUES (1, 5), (2, 6)")
            .await;
        let addition = execute_parameterless_statement(
            &mut session,
            "extended_addition",
            "extended_addition_portal",
            "SELECT '1' + 1",
            true,
        )
        .await;
        let subtraction = execute_parameterless_statement(
            &mut session,
            "extended_subtraction",
            "extended_subtraction_portal",
            "SELECT 10 - '-1'",
            true,
        )
        .await;
        let inserted = execute_parameterless_statement(
            &mut session,
            "extended_insert",
            "extended_insert_portal",
            "INSERT INTO extended_quotes VALUES (3, '2' * 4) RETURNING *",
            true,
        )
        .await;
        let deleted = execute_parameterless_statement(
            &mut session,
            "extended_delete",
            "extended_delete_portal",
            "DELETE FROM extended_quotes WHERE n + '1' IS NULL RETURNING id",
            true,
        )
        .await;
        let stored = session
            .rows("SELECT id, n FROM extended_quotes ORDER BY id")
            .await;
        (addition, subtraction, inserted, deleted, stored)
    });

    // Act
    let (addition, subtraction, inserted, deleted, stored) = result;

    // Assert
    for frames in [&addition, &subtraction, &inserted, &deleted] {
        assert_eq!(wire::error_code(frames), None);
    }
    assert_eq!(wire::data_rows(&addition), vec![vec![Some("2".into())]]);
    assert_eq!(wire::data_rows(&subtraction), vec![vec![Some("11".into())]]);
    assert_eq!(
        wire::data_rows(&inserted),
        vec![vec![Some("3".into()), Some("8".into())]]
    );
    assert_eq!(wire::data_rows(&deleted), Vec::<Vec<Option<String>>>::new());
    assert_eq!(
        stored,
        vec![
            vec![Some("1".into()), Some("5".into())],
            vec![Some("2".into()), Some("6".into())],
            vec![Some("3".into()), Some("8".into())],
        ]
    );
}

#[test]
fn should_preserve_varchar_typmods_given_exact_numeric_casts_when_result_formats_vary() {
    // Arrange
    let cycles = [0, 1]
        .map(|format| {
            fixture::execute_cycle("SELECT 9223372036854775808::VARCHAR(5)", None, format, true)
        })
        .into();
    // Act
    let batches = fixture::run_cycles("exact-integer-varchar-wire", &[], cycles);
    // Assert
    for (batch, format) in batches.iter().zip([0, 1]) {
        fixture::assert_success(batch);
        fixture::assert_single_column_descriptors(batch, (1043, -1, 9), format, 2);
        assert_eq!(
            fixture::data_row_payloads(batch),
            vec![fixture::one_field_row(b"92233")]
        );
    }
}

#[test]
fn should_preserve_supplied_parameter_slots_given_exact_numeric_casts_when_statements_are_described(
) {
    // Arrange
    let steps = vec![
        Step::ParseFlush(wire::parse_frame_with_types(
            "p",
            "SELECT 9223372036854775808::TEXT",
            &[23, 20],
        )),
        Step::ThroughReady(vec![
            wire::describe_statement_frame("p"),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![
            wire::bind_frame_with_formats(
                "out",
                "p",
                &[],
                &[Some(b"7"), Some(b"9007199254740993")],
                &[1],
            ),
            wire::describe_portal_frame("out"),
            wire::execute_frame("out"),
            wire::sync_frame(),
        ]),
    ];
    // Act
    let batches = run_script("exact-integer-trailing-slots", steps);
    // Assert
    assert_eq!(wire::error_code(&batches[0]), None);
    fixture::assert_success(&batches[1]);
    fixture::assert_success(&batches[2]);
    let parameters = batches[1]
        .iter()
        .find(|frame| frame.0 == b't')
        .expect("ParameterDescription");
    assert_eq!(
        wire::parse_parameter_description(&parameters.1),
        vec![23, 20]
    );
    fixture::assert_single_column_descriptors(&batches[2], (25, -1, -1), 1, 1);
    assert_eq!(
        fixture::data_row_payloads(&batches[2]),
        vec![fixture::one_field_row(b"9223372036854775808")]
    );
}
