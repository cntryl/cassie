//! Eligibility for omitting the negative COPY worker before SQL preflight.

use crate::app::{Cassie, CassieSession, SessionTransactionStatus};

const PREFIX_SPACE_BYTES: usize = 32;
const MAX_TERMINAL_CONTROL_BYTES: usize = 96;

/// The caller passes one already split statement. The negative COPY worker
/// also sweeps deferred schema cleanup, so only omit an observed no-op sweep.
pub(super) fn can_skip_copy_probe(cassie: &Cassie, session: &CassieSession, sql: &str) -> bool {
    let Some(required_status) = required_transaction_status(sql) else {
        return false;
    };
    if session.try_transaction_status_for_copy_probe() != Some(required_status)
        || cassie.check_storage_recovery_required().is_err()
    {
        return false;
    }
    // The debug-injected retryable refusal precedes ordinary SQL preflight.
    #[cfg(debug_assertions)]
    if super::super::blocking::retryable_failure_armed(cassie) {
        return false;
    }
    #[cfg(test)]
    if super::super::wire_lifecycle_tests::read_dispatch::take_clean_observation(cassie) {
        return true;
    }
    cassie.midge.schema_cleanup_check_generation().is_none()
}

fn required_transaction_status(sql: &str) -> Option<SessionTransactionStatus> {
    let statement = skip_prefix_space(sql)?;
    let read = ["SELECT", "WITH"]
        .into_iter()
        .any(|keyword| strip_word(statement, keyword).is_some_and(|rest| !rest.is_empty()));
    if read
        || strip_word(statement, "BEGIN").is_some()
        || compound_tail(statement, "START", "TRANSACTION").is_some()
    {
        return Some(SessionTransactionStatus::Idle);
    }
    let local_setting =
        compound_tail(statement, "SET", "LOCAL").is_some_and(|rest| !rest.is_empty());
    // These fixed transaction forms have short arguments. Use the established
    // grammar after recognizing the whole first token to exclude other forms.
    let ordinary_commit = statement.len() <= MAX_TERMINAL_CONTROL_BYTES
        && (strip_word(statement, "COMMIT").is_some() || strip_word(statement, "END").is_some())
        && crate::sql::parser::parse_terminal_transaction_control(statement).is_some();
    (local_setting || ordinary_commit).then_some(SessionTransactionStatus::InTransaction)
}

fn compound_tail<'a>(sql: &'a str, first: &str, second: &str) -> Option<&'a str> {
    strip_word(skip_prefix_space(strip_word(sql, first)?)?, second)
}

fn skip_prefix_space(sql: &str) -> Option<&str> {
    let start = sql
        .bytes()
        .take(PREFIX_SPACE_BYTES)
        .position(|byte| !byte.is_ascii_whitespace())?;
    sql.get(start..)
}

fn strip_word<'a>(sql: &'a str, keyword: &str) -> Option<&'a str> {
    let (head, tail) = sql.split_at_checked(keyword.len())?;
    (head.eq_ignore_ascii_case(keyword)
        && tail.as_bytes().first().is_none_or(u8::is_ascii_whitespace))
    .then_some(tail)
}

#[cfg(test)]
mod tests {
    use super::required_transaction_status;

    /// Refs #1630
    #[test]
    fn should_require_complete_transaction_keyword_tokens() {
        // Arrange
        let statements = [
            "BEGINNING",
            "START TRANSACTIONAL",
            "SET LOCALIZED x = 1",
            "COMMITTED",
            "ENDPOINT",
            "COMMIT PREPARED 'other'",
            "SET LOCAL",
        ];

        // Act
        let routes = statements.map(required_transaction_status);

        // Assert
        assert_eq!(routes, [None; 7]);
    }
}
