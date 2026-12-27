//! `PostgreSQL` storage parameters of a table. They tune its heap and its
//! vacuum, which Cassie does not have: they are checked and then ignored.

use super::SqlError;

const ON_OR_OFF: [&str; 3] = [
    "autovacuum_enabled",
    "vacuum_truncate",
    "user_catalog_table",
];
const NUMBERS: [&str; 19] = [
    "autovacuum_analyze_scale_factor",
    "autovacuum_analyze_threshold",
    "autovacuum_freeze_max_age",
    "autovacuum_freeze_min_age",
    "autovacuum_freeze_table_age",
    "autovacuum_multixact_freeze_max_age",
    "autovacuum_multixact_freeze_min_age",
    "autovacuum_multixact_freeze_table_age",
    "autovacuum_vacuum_cost_delay",
    "autovacuum_vacuum_cost_limit",
    "autovacuum_vacuum_insert_scale_factor",
    "autovacuum_vacuum_insert_threshold",
    "autovacuum_vacuum_max_threshold",
    "autovacuum_vacuum_scale_factor",
    "autovacuum_vacuum_threshold",
    "log_autovacuum_min_duration",
    "parallel_workers",
    "toast_tuple_target",
    "vacuum_max_eager_freeze_failure_rate",
];

/// Whether `name` is a storage parameter that Cassie accepts and ignores.
fn check(name: &str, value: &str) -> Result<(), SqlError> {
    let short = name
        .strip_prefix("toast.")
        .filter(|short| short.contains("vacuum"))
        .unwrap_or(name);
    let valid = if short == "fillfactor" {
        value
            .parse::<u8>()
            .is_ok_and(|percent| (10..=100).contains(&percent))
    } else if ON_OR_OFF.contains(&short) {
        ["on", "off", "true", "false", "yes", "no", "1", "0"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
    } else if NUMBERS.contains(&short) {
        value.parse::<f64>().is_ok_and(f64::is_finite)
    } else {
        return Err(SqlError::invalid_parameter_value(format!(
            "unrecognized parameter \"{name}\""
        )));
    };
    if valid {
        Ok(())
    } else {
        Err(SqlError::invalid_parameter_value(format!(
            "invalid value for storage parameter \"{name}\": {value}"
        )))
    }
}

/// The names of the ignored parameters in `options`.
pub(super) fn ignored<'a>(
    options: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Result<Vec<String>, SqlError> {
    options
        .into_iter()
        .map(|(name, value)| check(name, value).map(|()| name.clone()))
        .collect()
}

/// The names in the list of `ALTER TABLE ... RESET (...)`.
pub(super) fn reset(list: &str) -> Result<Vec<String>, SqlError> {
    crate::parser::expr::split_csv(list)
        .iter()
        .map(|name| {
            let name = name.trim().to_lowercase();
            let value = if name == "fillfactor" { "100" } else { "0" };
            check(&name, value).map(|()| name)
        })
        .collect()
}
