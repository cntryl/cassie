use super::*;
#[test]
fn should_report_conflicting_finite_builtin_collations_with_sqlstate_42p21() {
    // Arrange
    let batches = run_script(
        "issue-796-collation-conflict-wire",
        vec![
            Step::ThroughReady(vec![wire::simple_query_frame(
                "CREATE TABLE issue_796_collation_conflict (left_value TEXT, right_value TEXT)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT left_value COLLATE \"C\" < right_value COLLATE \"POSIX\" FROM issue_796_collation_conflict",
            )]),
        ],
    );

    // Act
    let result = &batches[1];

    // Assert
    assert_eq!(wire::error_code(result).as_deref(), Some("42P21"));
}

#[test]
fn should_reject_unparenthesized_parameter_arithmetic_in_offset_with_syntax_sqlstate() {
    // Arrange
    let batches = run_script(
        "issue-800-unparenthesized-offset-arithmetic",
        vec![Step::ParseFlush(wire::parse_frame(
            "bad_offset",
            "SELECT 1 OFFSET $1 + 1 ROWS",
        ))],
    );

    // Act
    let result = &batches[0];

    // Assert
    assert_eq!(wire::error_code(result).as_deref(), Some("42601"));
    let error = result
        .iter()
        .find(|frame| frame.0 == b'E')
        .expect("unparenthesized OFFSET Parse error");
    let fields = wire::parse_error_fields(&error.1);
    assert_eq!(
        fields
            .iter()
            .find(|(kind, _)| *kind == 'M')
            .map(|(_, value)| value.as_str()),
        Some("syntax error at or near \"ROWS\"")
    );
}

#[test]
fn should_report_malformed_unicode_identifier_escape_with_syntax_sqlstate() {
    // Arrange
    let batches = run_script(
        "issue-796-malformed-unicode-identifier",
        vec![Step::ThroughReady(vec![wire::simple_query_frame(
            "SELECT U&\"bad!00G0\" UESCAPE '!'",
        )])],
    );

    // Act
    let result = &batches[0];
    let error = result
        .iter()
        .find(|frame| frame.0 == b'E')
        .expect("malformed Unicode identifier ErrorResponse");
    let fields = wire::parse_error_fields(&error.1);

    // Assert
    assert_eq!(wire::error_code(result).as_deref(), Some("42601"));
    assert_eq!(
        fields
            .iter()
            .find(|(kind, _)| *kind == 'M')
            .map(|(_, value)| value.as_str()),
        Some("invalid Unicode escape")
    );
}

#[test]
fn should_report_unsupported_comparison_for_empty_rows_with_0a000() {
    // Arrange
    let batches = run_script(
        "issue-800-empty-row-equality-sqlstate",
        vec![Step::ThroughReady(vec![wire::simple_query_frame(
            "SELECT ROW() = ROW()",
        )])],
    );

    // Act
    let result = &batches[0];

    // Assert
    assert_eq!(wire::error_code(result).as_deref(), Some("0A000"));
}

#[test]
fn should_report_invalid_table_sample_percentages_with_2202h() {
    // Arrange
    let batches = run_script(
        "issue-800-tablesample-range-sqlstate",
        vec![
            Step::ThroughReady(vec![wire::simple_query_frame(
                "CREATE TABLE issue_800_sample_error_rows (id INT)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "INSERT INTO issue_800_sample_error_rows VALUES (1)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT id FROM issue_800_sample_error_rows TABLESAMPLE BERNOULLI (-1)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT id FROM issue_800_sample_error_rows TABLESAMPLE SYSTEM (101)",
            )]),
        ],
    );

    // Act
    let created = &batches[0];
    let inserted = &batches[1];
    let negative_rate = &batches[2];
    let overfull_rate = &batches[3];

    // Assert
    assert_eq!(wire::error_code(created), None);
    assert_eq!(wire::error_code(inserted), None);
    assert_eq!(wire::error_code(negative_rate).as_deref(), Some("2202H"));
    assert_eq!(wire::error_code(overfull_rate).as_deref(), Some("2202H"));
}

#[test]
fn should_report_values_relation_error_sqlstates() {
    // Arrange
    let cases = [
        ("VALUES (1, 2), (3)", "42601"),
        ("SELECT * FROM (VALUES (1, 2)) AS v(x, y, z)", "42P10"),
        ("SELECT * FROM (VALUES (1), (TRUE)) AS v(value)", "42804"),
    ];
    let steps = cases
        .iter()
        .map(|(sql, _)| Step::ThroughReady(vec![wire::simple_query_frame(sql)]))
        .collect();

    // Act
    let batches = run_script("issue-800-values-relation-errors", steps);
    let actual = batches
        .iter()
        .map(|batch| wire::error_code(batch))
        .collect::<Vec<_>>();
    let expected = cases
        .iter()
        .map(|(_, state)| Some((*state).to_owned()))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_report_mismatched_row_constructor_arity() {
    // Arrange
    let batches = run_script(
        "issue-800-row-constructor-arity-error",
        vec![Step::ThroughReady(vec![wire::simple_query_frame(
            "SELECT ROW(1, 2) = ROW(1)",
        )])],
    );

    // Act
    let result = &batches[0];

    // Assert
    assert_eq!(wire::error_code(result).as_deref(), Some("42601"));
}

pub(super) fn submitted_clause_position(sql: &str, clause: &str) -> String {
    let byte = sql
        .rfind(clause)
        .expect("expected error token in submitted SQL");
    (sql[..byte].chars().count() + 1).to_string()
}

pub(super) fn diagnostic_field(fields: &[(char, String)], code: char) -> Option<&str> {
    fields
        .iter()
        .find(|(field, _)| *field == code)
        .map(|(_, value)| value.as_str())
}

#[test]
fn should_locate_an_unsupported_sql_clause_given_simple_or_extended_protocol() {
    // Arrange
    let join = " \n/* private café */ SELECT 'é' AS note                 FROM (SELECT 1 AS k) l RIGHT JOIN (SELECT 1 AS k) r /* privée */ USING (k)";
    let key = " \n-- private très secret\n ALTER TABLE key_timing ADD CONSTRAINT \"clé\"                PRIMARY KEY (k) /* privée */ DEFERRABLE INITIALLY DEFERRED";
    let cte = " /* préfixe */ WITH c AS (SELECT 'é' AS label, 1 AS k) \
               SELECT c.label FROM c RIGHT JOIN (SELECT 1 AS k) r USING (k)";
    let derived = "SELECT 'é' FROM ( /* café */ SELECT * FROM (SELECT 1 AS k) l \
                   RIGHT JOIN (SELECT 1 AS k) r USING (k)) AS nested";
    let cte_body = "WITH nested AS ( /* café */ SELECT * FROM (SELECT 1 AS k) l \
                    RIGHT JOIN (SELECT 1 AS k) r USING (k)) SELECT * FROM nested";
    let cases = [
        (join, "USING"),
        (key, "DEFERRABLE"),
        (cte, "USING"),
        (derived, "USING"),
        (cte_body, "USING"),
    ];
    let steps = cases
        .iter()
        .enumerate()
        .flat_map(|(index, (sql, _))| {
            [
                Step::ThroughReady(vec![wire::simple_query_frame(sql)]),
                Step::ThroughReady(vec![
                    wire::parse_frame(&format!("unsupported_{index}"), sql),
                    wire::sync_frame(),
                ]),
            ]
        })
        .chain([
            Step::ThroughReady(vec![wire::simple_query_frame(
                "CREATE TABLE key_timing (k INT)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "ALTER TABLE key_timing ADD CONSTRAINT immediate_key PRIMARY KEY (k)",
            )]),
            Step::ThroughReady(vec![wire::simple_query_frame(
                "SELECT l.k FROM (SELECT 1 AS k) l RIGHT JOIN (SELECT 1 AS k) r ON l.k = r.k",
            )]),
        ])
        .collect();

    // Act
    let batches = run_script("unsupported-clause-positions", steps);

    // Assert
    let diagnostics_end = cases.len() * 2;
    let (modes, _) = batches[..diagnostics_end].as_chunks::<2>();
    for ((sql, clause), modes) in cases.into_iter().zip(modes) {
        for frames in modes {
            assert_eq!(wire::error_code(frames).as_deref(), Some("0A000"));
            let error = frames
                .iter()
                .find(|frame| frame.0 == b'E')
                .expect("ErrorResponse");
            let fields = wire::parse_error_fields(&error.1);
            assert_eq!(
                diagnostic_field(&fields, 'P'),
                Some(submitted_clause_position(sql, clause).as_str()),
            );
            assert!(diagnostic_field(&fields, 'M')
                .expect("message")
                .contains(clause));
            for code in ['D', 'H'] {
                let guidance = diagnostic_field(&fields, code).expect("fixed diagnostic guidance");
                assert!(!guidance.contains("private"));
                assert!(!guidance.contains("privée"));
                assert!(!guidance.contains("clé"));
                assert!(!guidance.contains("'é'"));
            }
        }
    }
    assert!(batches[diagnostics_end..]
        .iter()
        .all(|frames| wire::error_code(frames).is_none()));
    assert_eq!(
        wire::data_rows(&batches[diagnostics_end + 2]),
        [vec![Some("1".to_owned())]]
    );
}

#[test]
fn should_point_to_the_submitted_character_given_a_malformed_projection() {
    // Arrange
    let sql = "  \n/* préfixe */ SELECT '😀', 2 AS x /* naïve */ y";
    let batch = format!("/* α */ SELECT 0; -- β\n {sql}");
    let steps = vec![
        Step::ThroughReady(vec![wire::simple_query_frame(sql)]),
        Step::ThroughReady(vec![
            wire::parse_frame("ordinary_syntax", sql),
            wire::sync_frame(),
        ]),
        Step::ThroughReady(vec![wire::simple_query_frame(&batch)]),
    ];

    // Act
    let batches = run_script("ordinary-syntax-submitted-position", steps);

    // Assert
    for (source, frames) in [sql, sql, batch.as_str()].into_iter().zip(batches) {
        assert_eq!(wire::error_code(&frames).as_deref(), Some("42601"));
        let error = frames
            .iter()
            .find(|frame| frame.0 == b'E')
            .expect("ErrorResponse");
        let fields = wire::parse_error_fields(&error.1);
        assert_eq!(
            diagnostic_field(&fields, 'P'),
            Some(submitted_clause_position(source, "y").as_str()),
        );
        assert_eq!(
            diagnostic_field(&fields, 'M'),
            Some("syntax error at or near \"y\"")
        );
        assert_eq!(diagnostic_field(&fields, 'D'), None);
        assert_eq!(diagnostic_field(&fields, 'H'), None);
    }
}

#[test]
fn should_report_invalid_using_syntax_given_an_unsupported_join_kind() {
    // Arrange
    let sql = "SELECT * FROM (SELECT 1 AS k) l RIGHT JOIN (SELECT 1 AS k) r USING ()";
    let steps = vec![
        Step::ThroughReady(vec![wire::simple_query_frame(sql)]),
        Step::ThroughReady(vec![
            wire::parse_frame("empty_using", sql),
            wire::sync_frame(),
        ]),
    ];

    // Act
    let batches = run_script("malformed-unsupported-using", steps);

    // Assert
    for frames in batches {
        assert_eq!(wire::error_code(&frames).as_deref(), Some("42601"));
        let error = frames
            .iter()
            .find(|frame| frame.0 == b'E')
            .expect("ErrorResponse");
        let fields = wire::parse_error_fields(&error.1);
        assert_eq!(diagnostic_field(&fields, 'D'), None);
        assert_eq!(diagnostic_field(&fields, 'H'), None);
    }
}
