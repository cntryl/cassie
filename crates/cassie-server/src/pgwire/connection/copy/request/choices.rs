//! Enumerated and numeric `COPY` option values with PostgreSQL's diagnostics.

use super::{diagnostic, values, CopyHeader, CopyLogVerbosity, CopyOnError};
use cassie_runtime::CassieError;

fn parameter_required(name: &str) -> CassieError {
    diagnostic("42601", format!("{name} requires a parameter"))
}

pub(super) fn header(value: Option<&str>) -> Result<CopyHeader, CassieError> {
    let invalid = || diagnostic("42601", "header requires a Boolean value or \"match\"");
    if value.is_some_and(|value| values::word(value).text.eq_ignore_ascii_case("match")) {
        return Ok(CopyHeader::Match);
    }
    if values::boolean(value).ok_or_else(invalid)? {
        Ok(CopyHeader::Skip)
    } else {
        Ok(CopyHeader::None)
    }
}

pub(super) fn on_error(value: Option<&str>) -> Result<CopyOnError, CassieError> {
    let value = value.ok_or_else(|| parameter_required("on_error"))?;
    let word = values::word(value).text;
    match word.to_ascii_lowercase().as_str() {
        "stop" => Ok(CopyOnError::Stop),
        "ignore" => Ok(CopyOnError::Ignore),
        _ => Err(diagnostic(
            "22023",
            format!("COPY ON_ERROR \"{word}\" not recognized"),
        )),
    }
}

pub(super) fn reject_limit(value: Option<&str>) -> Result<usize, CassieError> {
    let value = value.ok_or_else(|| parameter_required("reject_limit"))?;
    let limit: usize = values::word(value).text.parse().map_err(|_| {
        CassieError::Parse("COPY REJECT_LIMIT must be a non-negative integer".into())
    })?;
    if limit == 0 {
        return Err(diagnostic(
            "22023",
            "REJECT_LIMIT (0) must be greater than zero",
        ));
    }
    Ok(limit)
}

pub(super) fn log_verbosity(value: Option<&str>) -> Result<CopyLogVerbosity, CassieError> {
    let word = value.map_or_else(String::new, |value| values::word(value).text);
    match word.to_ascii_lowercase().as_str() {
        "verbose" => Ok(CopyLogVerbosity::Verbose),
        "default" | "silent" => Ok(CopyLogVerbosity::Default),
        _ => Err(diagnostic(
            "22023",
            format!("COPY LOG_VERBOSITY \"{word}\" not recognized"),
        )),
    }
}
