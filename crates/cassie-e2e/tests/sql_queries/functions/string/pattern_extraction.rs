//! `name || text` and the pattern extraction functions answer as `PostgreSQL`
//! does (#2136). The expected values are from `PostgreSQL` 18.6.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn patterns(label: &str) -> SqlFixture {
    sql_fixture(label, &[])
}

fn row(fixture: &SqlFixture, sql: &str) -> Vec<Value> {
    fixture.rows(sql).remove(0)
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

#[test]
fn should_concatenate_a_name_with_text() {
    // Arrange
    let fixture = patterns("issue-2136-name-concatenation");
    let sql = "SELECT nspname || '.x', 'x.' || nspname FROM pg_namespace \
               WHERE nspname = 'pg_catalog'";

    // Act
    let joined = row(&fixture, sql);

    // Assert
    assert_eq!(joined, ["pg_catalog.x", "x.pg_catalog"].map(text));
}

#[test]
fn should_return_the_groups_of_the_first_match() {
    // Arrange
    let fixture = patterns("issue-2136-regexp-match");
    let sql = "SELECT regexp_match('abc', 'b')::text, \
               regexp_match('foobarbequebaz', '(bar)(beque)')::text, \
               regexp_match('<a><b>', '<(.*?)>')::text, regexp_match('abc', '(x)?b')::text, \
               regexp_match('ABC', 'b', 'i')::text, regexp_match('abab', '(ab)\\1')::text, \
               regexp_match('abc', 'x'), regexp_match(NULL, 'b'), regexp_match('abc', NULL)";

    // Act
    let matched = row(&fixture, sql);

    // Assert
    let mut expected: Vec<Value> = ["{b}", "{bar,beque}", "{a}", "{NULL}", "{B}", "{ab}"]
        .map(text)
        .into();
    expected.extend([Value::Null, Value::Null, Value::Null]);
    assert_eq!(matched, expected);
}

#[test]
fn should_split_text_at_every_match() {
    // Arrange
    let fixture = patterns("issue-2136-regexp-split");
    let sql = "SELECT regexp_split_to_array('a,b', ',')::text, \
               regexp_split_to_array('the quick', '\\s*')::text, \
               regexp_split_to_array('', ',')::text, \
               regexp_split_to_array(',a,', ',')::text, \
               regexp_split_to_array('abc', '')::text, \
               regexp_split_to_array('aXbxc', 'x', 'i')::text, \
               regexp_split_to_array('abc', 'x*')::text, \
               regexp_split_to_array('123', '\\d*?')::text, \
               regexp_split_to_array(NULL, ',')";

    // Act
    let split = row(&fixture, sql);

    // Assert
    let mut expected: Vec<Value> = [
        "{a,b}",
        "{t,h,e,q,u,i,c,k}",
        "{\"\"}",
        "{\"\",a,\"\"}",
        "{a,b,c}",
        "{a,b,c}",
        "{a,b,c}",
        "{1,2,3}",
    ]
    .map(text)
    .into();
    expected.push(Value::Null);
    assert_eq!(split, expected);
}

#[test]
fn should_return_the_chosen_match_as_text() {
    // Arrange
    let fixture = patterns("issue-2136-regexp-substr");
    let sql = "SELECT regexp_substr('abc', 'b.'), regexp_substr('a1b22c333', '[0-9]+', 1, 2), \
               regexp_substr('foobar', 'o(o)(b)', 1, 1, '', 2), \
               regexp_substr('a1b22', '[0-9]+', 3), regexp_substr('<a><b>', '<.+?>', 1, 2), \
               regexp_substr('abc', '', 4), regexp_substr('abc', 'z'), \
               regexp_substr('abc', 'b', 10), regexp_substr('abc', '(b)', 1, 1, '', 2), \
               regexp_substr('abc', '^b', 2)";
    // Without parentheses the first subexpression is the whole match.
    let whole = "SELECT regexp_substr('abc', 'b', 1, 1, '', 1), \
                 regexp_substr('abc', 'b', 1, 1, '', 2)";

    // Act
    let chosen = row(&fixture, sql);
    let first_subexpression = row(&fixture, whole);

    // Assert
    let mut expected: Vec<Value> = ["bc", "22", "b", "22", "<b>", ""].map(text).into();
    expected.extend([Value::Null, Value::Null, Value::Null, Value::Null]);
    assert_eq!(chosen, expected);
    assert_eq!(first_subexpression, [text("b"), Value::Null]);
}

#[test]
fn should_select_a_substring_by_pattern() {
    // Arrange
    let fixture = patterns("issue-2136-substring-pattern");
    let sql = "SELECT substring('abc' FROM 'b.'), substring('foobar' FROM 'o(.)b'), \
               substring('<a><b>' FROM '<(.*?)>'), substring('abc123' FROM '[0-9]+'), \
               substring('xy' FROM 'x|xy'), substring('aaa' FROM 'a+?'), \
               substring('aaab' FROM 'a*?b'), substring('aaaa' FROM 'a{2,}?'), \
               substring('abc' FROM 'x'), substring('abc', '(x)?c'), substring(NULL FROM 'a')";

    // Act
    let selected = row(&fixture, sql);

    // Assert
    let mut expected: Vec<Value> = ["bc", "o", "a", "123", "xy", "a", "aaab", "aa"]
        .map(text)
        .into();
    expected.extend([Value::Null, Value::Null, Value::Null]);
    assert_eq!(selected, expected);
}

#[test]
fn should_match_patterns_that_arrive_as_parameters() {
    // Arrange
    let fixture = patterns("issue-2136-parameters");
    let sql = "SELECT regexp_match($1, $2)::text, regexp_split_to_array($1, $3)::text, \
               regexp_substr($1, $2), substring($1 FROM $2)";
    let parameters = vec![text("a1,b2"), text("[0-9]"), text(",")];

    // Act
    let result = fixture
        .cassie
        .execute_sql(&fixture.session, sql, parameters)
        .expect("pattern functions over parameters");

    // Assert
    assert_eq!(
        result.rows(),
        [["{1}", "{a1,b2}", "1", "1"].map(text).to_vec()]
    );
}

#[test]
fn should_refuse_arguments_as_the_pattern_functions_do() {
    // Arrange
    let fixture = patterns("issue-2136-refusals");
    let cases = [
        (
            "SELECT regexp_match('abc', 'b', 'g')",
            "regexp_match() does not support the \"global\" option",
        ),
        (
            "SELECT regexp_split_to_array('abc', 'b', 'g')",
            "regexp_split_to_array() does not support the \"global\" option",
        ),
        (
            "SELECT regexp_substr('abc', 'b', 0)",
            "invalid value for parameter \"start\": 0",
        ),
        (
            "SELECT regexp_substr('abc', 'b', 1, 0)",
            "invalid value for parameter \"n\": 0",
        ),
        (
            "SELECT regexp_substr('abc', 'b', 1, 1, 'g')",
            "regexp_substr() does not support the \"global\" option",
        ),
        (
            "SELECT regexp_substr('abc', 'b', 1, 1, '', -1)",
            "invalid value for parameter \"subexpr\": -1",
        ),
    ];

    // Act
    let errors = cases.map(|(sql, _)| fixture.error(sql));

    // Assert
    for ((sql, expected), error) in cases.iter().zip(errors) {
        assert!(error.to_string().contains(expected), "{sql}: {error}");
    }
}

#[test]
fn should_preserve_each_capture_in_a_match_with_mixed_quantifiers() {
    // Arrange
    let fixture = patterns("issue-2136-mixed-quantifiers");

    // Act
    let matched = row(&fixture, "SELECT regexp_match('xyzzy', '(y*?)(z+)')::text");

    // Assert
    assert_eq!(matched, [text("{y,z}")]);
}
