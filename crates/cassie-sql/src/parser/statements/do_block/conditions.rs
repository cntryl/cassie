//! The conditions of `EXCEPTION WHEN`.

use super::{lexical, SqlError};
use crate::ast::DoCondition;

/// The names of `PostgreSQL` for the errors that Cassie can report. A state that
/// ends in `000` is the name of its class.
const NAMES: [(&str, &str); 56] = [
    ("cardinality_violation", "21000"),
    ("data_exception", "22000"),
    ("array_subscript_error", "2202E"),
    ("character_not_in_repertoire", "22021"),
    ("datetime_field_overflow", "22008"),
    ("division_by_zero", "22012"),
    ("interval_field_overflow", "22015"),
    ("invalid_datetime_format", "22007"),
    ("invalid_escape_sequence", "22025"),
    ("invalid_parameter_value", "22023"),
    ("invalid_regular_expression", "2201B"),
    ("invalid_text_representation", "22P02"),
    ("invalid_time_zone_displacement_value", "22009"),
    ("null_value_not_allowed", "22004"),
    ("numeric_value_out_of_range", "22003"),
    ("string_data_right_truncation", "22001"),
    ("substring_error", "22011"),
    ("integrity_constraint_violation", "23000"),
    ("restrict_violation", "23001"),
    ("not_null_violation", "23502"),
    ("foreign_key_violation", "23503"),
    ("unique_violation", "23505"),
    ("check_violation", "23514"),
    ("exclusion_violation", "23P01"),
    ("invalid_transaction_state", "25000"),
    ("active_sql_transaction", "25001"),
    ("read_only_sql_transaction", "25006"),
    ("no_active_sql_transaction", "25P01"),
    ("dependent_objects_still_exist", "2BP01"),
    ("transaction_rollback", "40000"),
    ("serialization_failure", "40001"),
    ("deadlock_detected", "40P01"),
    ("syntax_error_or_access_rule_violation", "42000"),
    ("syntax_error", "42601"),
    ("insufficient_privilege", "42501"),
    ("cannot_coerce", "42846"),
    ("grouping_error", "42803"),
    ("wrong_object_type", "42809"),
    ("datatype_mismatch", "42804"),
    ("undefined_column", "42703"),
    ("undefined_function", "42883"),
    ("undefined_table", "42P01"),
    ("undefined_object", "42704"),
    ("duplicate_column", "42701"),
    ("duplicate_database", "42P04"),
    ("duplicate_function", "42723"),
    ("duplicate_schema", "42P06"),
    ("duplicate_table", "42P07"),
    ("duplicate_alias", "42712"),
    ("duplicate_object", "42710"),
    ("ambiguous_column", "42702"),
    ("ambiguous_function", "42725"),
    ("invalid_schema_name", "3F000"),
    ("feature_not_supported", "0A000"),
    ("lock_not_available", "55P03"),
    ("query_canceled", "57014"),
];

/// `condition [OR condition ...]`.
pub(super) fn parse(text: &str) -> Result<Vec<DoCondition>, SqlError> {
    let text = lexical::without_comments(text);
    let mut words = text.split_whitespace();
    let mut conditions = Vec::new();
    loop {
        let name = words.next().ok_or_else(|| super::near(""))?;
        conditions.push(if name.eq_ignore_ascii_case("sqlstate") {
            let state = words.next().unwrap_or_default().trim_matches('\'');
            if state.len() != 5 || !state.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                return Err(SqlError::syntax("invalid SQLSTATE code".into()));
            }
            named(state)
        } else {
            condition(name)?
        });
        match words.next() {
            None => return Ok(conditions),
            Some(or) if or.eq_ignore_ascii_case("or") => {}
            Some(other) => return Err(super::near(other)),
        }
    }
}

fn condition(name: &str) -> Result<DoCondition, SqlError> {
    let name = name.to_ascii_lowercase();
    if name == "others" {
        return Ok(DoCondition::Others);
    }
    NAMES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, state)| named(state))
        .ok_or_else(|| {
            SqlError::undefined_object(format!("unrecognized exception condition \"{name}\""))
        })
}

fn named(state: &str) -> DoCondition {
    let state = state.to_ascii_uppercase();
    match state.strip_suffix("000") {
        Some(class) => DoCondition::Class(class.to_owned()),
        None => DoCondition::State(state),
    }
}
