//! Separate stored names, raw references and already parsed paths.
use super::{black_box, CassieStressRunner, OperationUnit, Sample};
use cassie_sql::{
    ast::IdentifierPath,
    column_identifier::ColumnIdentifierPath as Path,
    projection_slot::{self, ProjectionSlot},
};

fn should_preserve_each_component(parsed: &Path) {
    // Arrange
    let expected = [
        r#"db.public.sales.Total"Price"#,
        r#"public.sales.Total"Price"#,
        r#"sales.Total"Price"#,
        r#"Total"Price"#,
    ];
    // Act
    let candidates = parsed.row_lookup_candidates();
    // Assert
    assert_eq!(candidates, expected);
    assert_eq!(parsed.final_name(), r#"Total"Price"#);
    assert!(parsed.is_qualified());
}

fn should_stop_before_the_split_character(raw: &str) {
    // Arrange
    let expected = "x".repeat(62);
    // Act
    let sql = Path::parse_sql(raw).expect("valid SQL path");
    let stored = Path::parse(raw).expect("internal path");
    // Assert
    assert_eq!(sql.final_name(), expected);
    assert_eq!(stored.final_name(), format!("{expected}雪z"));
}

fn should_reject_the_missing_terminator(input: &str) {
    // Arrange
    let expected = format!("unterminated quoted identifier '{input}'");
    // Act
    let error = Path::parse_sql(input).expect_err("missing closing quote");
    // Assert
    assert_eq!(error, expected);
}

const QUALIFIED: &str = r#"DB.Public."Sales"."Total""Price""#;

fn stored(runner: &mut CassieStressRunner) {
    for (name, raw, expected) in [
        ("sql_stored_lower", "total", "total"),
        ("sql_stored_mixed", "TotalPrice", r#""TotalPrice""#),
        ("sql_stored_escaped", r#"a."b c"#, r#""a.""b c""#),
    ] {
        if let Some(sample) = Sample::enabled(runner, name, OperationUnit::Key) {
            sample.measure(
                runner,
                4096,
                || Path::stored_field_key(black_box(raw)),
                |key| assert_eq!(key, expected),
            );
        }
    }
    if let Some(sample) = Sample::enabled(runner, "sql_stored_unicode_long", OperationUnit::Key) {
        let stored = "é雪".repeat(64);
        sample.measure(
            runner,
            512,
            || Path::stored_field_key(black_box(&stored)),
            |key| assert_eq!(key, stored),
        );
    }
}

fn fields(runner: &mut CassieStressRunner) {
    for (name, raw, expected) in [
        ("sql_field_plain", "title", "title"),
        ("sql_field_fold", "PUBLIC.Items.TITLE", "title"),
        (
            "sql_field_delimited",
            r#"a."TotalPrice""#,
            r#""TotalPrice""#,
        ),
        ("sql_field_escaped", QUALIFIED, r#""Total""Price""#),
    ] {
        let Some(sample) = Sample::enabled(runner, name, OperationUnit::Key) else {
            continue;
        };
        let field = Path::parse(raw).expect("field");
        sample.measure(
            runner,
            4096,
            || black_box(&field).field_lookup_key(),
            |key| assert_eq!(key, expected),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_field_long", OperationUnit::Key) {
        let field = Path::parse(&format!("orders.{}Code", "ITEM_".repeat(48)))
            .expect("unbounded internal name");
        let expected = format!("{}code", "item_".repeat(48));
        sample.measure(
            runner,
            1024,
            || black_box(&field).field_lookup_key(),
            |key| assert_eq!(key, expected),
        );
    }
}

fn path_key(
    runner: &mut CassieStressRunner,
    name: &str,
    raw: &str,
    operation: impl Fn(&Path) -> String,
    expected: &str,
) {
    if let Some(sample) = Sample::enabled(runner, name, OperationUnit::Key) {
        let path = Path::parse(raw).expect("prebuilt path");
        sample.measure(
            runner,
            2048,
            || operation(black_box(&path)),
            |key| assert_eq!(key, expected),
        );
    }
}

fn paths(runner: &mut CassieStressRunner) {
    path_key(runner, "sql_full_plain", "TOTAL", Path::lookup_key, "total");
    path_key(
        runner,
        "sql_full_qualified",
        QUALIFIED,
        Path::lookup_key,
        r#"db.public.sales."Total""Price""#,
    );
    path_key(
        runner,
        "sql_namespace_quoted",
        QUALIFIED,
        Path::namespace_key,
        r#"db.public."Sales"."Total""Price""#,
    );
    path_key(
        runner,
        "sql_label_quoted",
        QUALIFIED,
        Path::implicit_output_label,
        r#"Total"Price"#,
    );
    path_key(
        runner,
        "sql_display_path",
        QUALIFIED,
        Path::display_name,
        r#"DB.Public.Sales.Total"Price"#,
    );
    path_key(
        runner,
        "sql_canonical_sql",
        QUALIFIED,
        Path::canonical_sql,
        r#"db.public.sales."Total""Price""#,
    );
    if let Some(sample) = Sample::enabled(runner, "sql_namespace_prefixes", OperationUnit::Key) {
        let input = Path::parse("DB.Public.Sales.amount").expect("four components");
        sample.measure(
            runner,
            512,
            || black_box(&input).namespace_prefix_keys(),
            |actual| assert_eq!(actual, ["db.public.sales", "public.sales", "sales"]),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_row_candidates", OperationUnit::Key) {
        let input = Path::parse(QUALIFIED).expect("candidate path");
        sample.measure(
            runner,
            512,
            || black_box(&input).row_lookup_candidates(),
            |actual| {
                assert_eq!(
                    actual,
                    [
                        r#"db.public.sales.Total"Price"#,
                        r#"public.sales.Total"Price"#,
                        r#"sales.Total"Price"#,
                        r#"Total"Price"#
                    ]
                );
            },
        );
    }
}

fn references(runner: &mut CassieStressRunner) {
    if let Some(sample) = Sample::enabled(runner, "sql_stored_row_lookup", OperationUnit::Key) {
        sample.measure(
            runner,
            1024,
            || Path::stored_row_lookup_key(black_box("Public.Items.Total")),
            |key| assert_eq!(key, r#"public.items."Total""#),
        );
    }
    for (name, raw, expected) in [
        ("sql_raw_folded", "Public.Items.Total", "total"),
        ("sql_raw_escaped", QUALIFIED, r#""Total""Price""#),
    ] {
        if let Some(sample) = Sample::enabled(runner, name, OperationUnit::Key) {
            sample.measure(
                runner,
                1024,
                || Path::reference_field_key(black_box(raw)),
                |key| assert_eq!(key, expected),
            );
        }
    }
    for (name, raw, stored) in [
        ("sql_match_short", "TOTAL", "total"),
        ("sql_match_fallback", r#"Orders."Amount.USD""#, "Amount.USD"),
    ] {
        if let Some(sample) = Sample::enabled(runner, name, OperationUnit::Key) {
            assert!(!Path::reference_matches_stored(raw, "missing"));
            sample.measure(
                runner,
                2048,
                || Path::reference_matches_stored(black_box(raw), black_box(stored)),
                |matched| assert!(matched),
            );
        }
    }
    if let Some(sample) = Sample::enabled(runner, "sql_projection_slot", OperationUnit::Key) {
        let encoded = projection_slot::encode("q.id", 1);
        let slot = ProjectionSlot::parse(&encoded).expect("bound slot");
        let fields = [("id", 0), ("q.id", 1), ("other.id", 2), ("q.id", 3)];
        sample.measure(
            runner,
            256,
            || black_box(&slot).schema_field(black_box(&fields), |entry| entry.0),
            |field| assert_eq!(field, Some(&("q.id", 3))),
        );
    }
}

fn parsing(runner: &mut CassieStressRunner) {
    if let Some(sample) = Sample::enabled(runner, "sql_parse_path", OperationUnit::Text) {
        sample.measure(
            runner,
            2048,
            || Path::parse(black_box(QUALIFIED)).expect("path"),
            |path| should_preserve_each_component(&path),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_parse_sql_limit", OperationUnit::Text) {
        let input = format!(r#"s."{}雪z""#, "x".repeat(62));
        should_stop_before_the_split_character(&input);
        sample.measure(
            runner,
            1024,
            || Path::parse_sql(black_box(&input)).expect("bounded SQL path"),
            |path| assert_eq!(path.final_name().len(), 62),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_parse_unterminated", OperationUnit::Text) {
        let input = format!("s.\"{}", "x".repeat(4096));
        should_reject_the_missing_terminator(&input);
        sample.measure(
            runner,
            64,
            || Path::parse_sql(black_box(&input)).expect_err("truncation cannot close the quote"),
            |message| assert!(message.starts_with("unterminated quoted identifier")),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_identifier_path", OperationUnit::Text) {
        let input = r#"Main."Sales"."Order.Items""#;
        sample.measure(
            runner,
            1024,
            || IdentifierPath::parse(black_box(input)).expect("object name"),
            |path| {
                assert_eq!(path.as_str(), r#"main."Sales"."Order.Items""#);
                assert_eq!(path.components().len(), 3);
                assert!(path.components()[2].is_delimited());
            },
        );
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    stored(runner);
    fields(runner);
    paths(runner);
    references(runner);
    parsing(runner);
}
