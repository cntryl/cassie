use super::{black_box, CassieStressRunner, OperationUnit, Sample};
use cassie_sql::{parser, SqlErrorKind};

fn should_skip_sql_quoted_regions(input: &str) {
    // Arrange
    let expected = "SELECT 42, '$83', \"$84\", $$ $85 $$, $tag$ $86 $tag$, col$87 -- $88\n /* $89 */ WHERE id = $12";
    // Act
    let max = parser::max_positional_parameter(input);
    let rewritten = rewrite(input);
    // Assert
    assert_eq!(max, 12);
    assert_eq!(rewritten, expected);
}

fn should_stop_at_the_first_matching_delimiter() {
    // Arrange
    let tagged = "$t$é$not$;$t$";
    let query = format!("SELECT {tagged}; SELECT 2");
    // Act
    let end = parser::dollar_quoted_end(&query, 7);
    // Assert
    assert_eq!(end, Some(7 + tagged.len()));
    assert_eq!(parser::dollar_quoted_content(&query[7..]), None);
}

fn should_check_the_prefix_boundary() {
    // Arrange
    let literal = r"SELECT E'line\n'";
    let identifier = "SELECT some'word'";
    // Act
    let recognized = parser::escape_string_prefix(literal, 8);
    let embedded = parser::escape_string_prefix(identifier, 11);
    // Assert
    assert!(recognized);
    assert!(!embedded);
}

fn rewrite(input: &str) -> String {
    parser::substitute_positional_parameters(input, |slot| (slot == 1).then(|| "42".to_owned()))
}

fn quoting(runner: &mut CassieStressRunner) {
    if let Some(sample) = Sample::enabled(runner, "sql_dollar_long", OperationUnit::Text) {
        let content = "FROM t WHERE id = $1; $bodY$ -- 雪\n".repeat(128);
        let input = format!("$body${content}$body$");
        sample.measure(
            runner,
            128,
            || parser::dollar_quoted_content(black_box(&input)),
            |actual| assert_eq!(actual, Some(content.as_str())),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_dollar_unclosed", OperationUnit::Text) {
        let input = format!("$body${}", "$Body$;".repeat(512));
        sample.measure(
            runner,
            128,
            || parser::dollar_quoted_content(black_box(&input)),
            |actual| assert!(actual.is_none()),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_dollar_end", OperationUnit::Text) {
        should_stop_at_the_first_matching_delimiter();
        let input = "SELECT $t$é$not$;$t$; SELECT 2";
        sample.measure(
            runner,
            4096,
            || parser::dollar_quoted_end(black_box(input), 7),
            |actual| assert_eq!(actual, Some("SELECT $t$é$not$;$t$".len())),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_escape_prefix", OperationUnit::Text) {
        should_check_the_prefix_boundary();
        sample.measure(
            runner,
            16_384,
            || parser::escape_string_prefix(black_box(r"SELECT E'line\n'"), 8),
            |actual| assert!(actual),
        );
    }
}

fn preflight(runner: &mut CassieStressRunner) {
    if let Some(sample) = Sample::enabled(runner, "sql_preflight_comments", OperationUnit::Text) {
        let input =
            "SELECT '/*', \"a--b\", $body$; /* $body$ /* outer /* inner */ */ -- next\nFROM t";
        sample.measure(
            runner,
            2048,
            || parser::preflight_sql(black_box(input)),
            |actual| actual.expect("balanced comments"),
        );
    }
    for (name, depth) in [("sql_preflight_nested", 128), ("sql_preflight_excess", 129)] {
        let Some(sample) = Sample::enabled(runner, name, OperationUnit::Text) else {
            continue;
        };
        let input = format!("SELECT {}1{}", "(".repeat(depth), ")".repeat(depth));
        sample.measure(
            runner,
            512,
            || parser::preflight_sql(black_box(&input)),
            |actual| {
                if depth == 128 {
                    actual.expect("exact nesting limit");
                } else {
                    let error = actual.expect_err("one level above limit");
                    assert_eq!(error.kind(), SqlErrorKind::ResourceLimit);
                    assert_eq!(error.message(), "SQL nesting exceeds 128");
                }
            },
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_preflight_invalid", OperationUnit::Text) {
        let input = "SELECT 1 /* outer /* nested */";
        sample.measure(
            runner,
            2048,
            || parser::preflight_sql(black_box(input)).expect_err("unterminated comment"),
            |error| {
                assert_eq!(error.kind(), SqlErrorKind::Syntax);
                assert_eq!(error.message(), "unterminated block comment");
            },
        );
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    quoting(runner);
    preflight(runner);
    let input = "SELECT $1, '$83', \"$84\", $$ $85 $$, $tag$ $86 $tag$, col$87 -- $88\n /* $89 */ WHERE id = $12";
    if let Some(sample) = Sample::enabled(runner, "sql_parameter_scan", OperationUnit::Text) {
        should_skip_sql_quoted_regions(input);
        sample.measure(
            runner,
            1024,
            || parser::max_positional_parameter(black_box(input)),
            |actual| assert_eq!(actual, 12),
        );
    }
    if let Some(sample) = Sample::enabled(runner, "sql_parameter_rewrite", OperationUnit::Text) {
        should_skip_sql_quoted_regions(input);
        sample.measure(
            runner,
            1024,
            || rewrite(black_box(input)),
            |actual| assert!(actual.starts_with("SELECT 42,")),
        );
    }
}
