use std::mem::size_of;
use std::str::Chars;

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SplitError {
    Syntax(String),
    Unsupported(String),
    NumericRange(String),
    DuplicateColumn(String),
    ResourceLimit(String),
    UndefinedFunction(String),
    UndefinedObject(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexState {
    Normal,
    SingleQuoted(bool),
    DoubleQuoted,
    LineComment,
    BlockComment(usize),
}

pub(super) struct SplitStatements {
    pub(super) text: Vec<String>,
    pub(super) character_offsets: Vec<usize>,
}

pub(super) fn split_admitted_query(
    sql: &str,
    input: &mut QueryMemoryReservation,
) -> Result<SplitStatements, SplitError> {
    let original = input.bytes();
    let header = size_of::<String>() + size_of::<QueryMemoryReservation>() + 4 * size_of::<usize>();
    let workspace = split_workspace_bytes(sql).map_err(split_resource_error)?;
    input
        .try_grow(add(workspace, header).map_err(split_resource_error)?)
        .map_err(split_resource_error)?;
    let statements = split_with_positions(sql, true)?;
    let slots = add(
        mul(statements.text.capacity(), size_of::<String>()).map_err(split_resource_error)?,
        mul(statements.character_offsets.capacity(), size_of::<usize>())
            .map_err(split_resource_error)?,
    )
    .map_err(split_resource_error)?;
    let retained = statements.text.iter().try_fold(
        add(add(original, slots).map_err(split_resource_error)?, header)
            .map_err(split_resource_error)?,
        |total, statement| add(total, statement.capacity()).map_err(split_resource_error),
    )?;
    if retained > input.bytes() {
        return Err(SplitError::ResourceLimit(
            "simple query split exceeded admission".into(),
        ));
    }
    input.shrink_to(retained);
    Ok(statements)
}

pub(super) fn split_workspace_bytes(sql: &str) -> Result<usize, cassie_runtime::CassieError> {
    let max_statements = sql.matches(';').count() + 1;
    // Growing a temporary String and the directory can briefly overlap their
    // replacement. The normalized output also owns at most the source text size.
    add(
        mul(sql.len().max(8), 4)?,
        mul(
            max_statements.max(4),
            3 * (size_of::<String>() + size_of::<usize>()),
        )?,
    )
}

fn split_resource_error(error: cassie_runtime::CassieError) -> SplitError {
    let message = match error {
        cassie_runtime::CassieError::ResourceLimit(message) => message,
        other => other.to_string(),
    };
    SplitError::ResourceLimit(message)
}

pub(super) fn split_simple_query(sql: &str) -> Result<Vec<String>, SplitError> {
    split_with_positions(sql, false).map(|statements| statements.text)
}

fn split_with_positions(sql: &str, capture_positions: bool) -> Result<SplitStatements, SplitError> {
    preflight(sql)?;
    let mut state = LexState::Normal;
    let mut current = String::new();
    let mut statements = SplitStatements {
        text: Vec::new(),
        character_offsets: Vec::new(),
    };
    let mut statement_byte = 0;
    let mut statement_character = 0;
    let mut requires_normalization = false;
    let mut chars = sql.chars();

    loop {
        let start = sql.len() - chars.as_str().len();
        let Some(character) = chars.next() else {
            break;
        };
        if matches!(state, LexState::Normal) && character == ';' {
            requires_normalization = true;
            statements.push(
                &mut current,
                capture_positions.then_some(statement_character),
            );
            if capture_positions {
                statement_character += sql[statement_byte..=start].chars().count();
                statement_byte = start + 1;
            }
            continue;
        }
        if matches!(state, LexState::Normal) && character == '$' {
            if let Some(end) = crate::sql::parser::dollar_quoted_end(sql, start) {
                let literal = &sql[start..end];
                if crate::sql::parser::dollar_quoted_content(literal).is_none() {
                    return Err(SplitError::Syntax(
                        "unterminated dollar-quoted string in simple query".to_owned(),
                    ));
                }
                current.push_str(literal);
                chars = sql[end..].chars();
                continue;
            }
        }
        consume_character(
            character,
            &mut chars,
            &mut state,
            &mut current,
            &mut requires_normalization,
        );
    }

    match state {
        LexState::Normal | LexState::LineComment => {}
        LexState::SingleQuoted(_) => {
            return Err(SplitError::Syntax(
                "unterminated quoted string in simple query".to_string(),
            ));
        }
        LexState::DoubleQuoted => {
            return Err(SplitError::Syntax(
                "unterminated quoted identifier in simple query".to_string(),
            ));
        }
        LexState::BlockComment(_) => {
            return Err(SplitError::Syntax(
                "unterminated block comment in simple query".to_string(),
            ));
        }
    }
    statements.push(
        &mut current,
        capture_positions.then_some(statement_character),
    );
    if statements.text.len() > 256 {
        return Err(SplitError::ResourceLimit(
            "simple query statement count exceeds 256".to_string(),
        ));
    }

    if !requires_normalization {
        if let Some(statement) = statements.text.first_mut() {
            sql.clone_into(statement);
            if let Some(offset) = statements.character_offsets.first_mut() {
                *offset = 0;
            }
        }
        return Ok(statements);
    }

    if statements.text.len() > 1
        && statements
            .text
            .iter()
            .any(|statement| is_streaming_copy(statement))
    {
        return Err(SplitError::Unsupported(
            "COPY, BACKUP, and RESTORE cannot be combined with other simple-query statements"
                .to_string(),
        ));
    }

    Ok(statements)
}

fn preflight(sql: &str) -> Result<(), SplitError> {
    crate::sql::parser::preflight_sql(sql).map_err(|error| match error.kind() {
        crate::sql::SqlErrorKind::ResourceLimit => SplitError::ResourceLimit(error.to_string()),
        crate::sql::SqlErrorKind::NumericRange => SplitError::NumericRange(error.to_string()),
        crate::sql::SqlErrorKind::DuplicateColumn => SplitError::DuplicateColumn(error.to_string()),
        crate::sql::SqlErrorKind::UndefinedFunction => {
            SplitError::UndefinedFunction(error.to_string())
        }
        crate::sql::SqlErrorKind::UndefinedObject => SplitError::UndefinedObject(error.to_string()),
        crate::sql::SqlErrorKind::Syntax
        | crate::sql::SqlErrorKind::InvalidParameterValue
        | crate::sql::SqlErrorKind::DatatypeMismatch
        | crate::sql::SqlErrorKind::Diagnostic(_) => SplitError::Syntax(error.to_string()),
        crate::sql::SqlErrorKind::Unsupported => SplitError::Unsupported(error.to_string()),
    })
}

fn consume_character(
    character: char,
    chars: &mut Chars<'_>,
    state: &mut LexState,
    current: &mut String,
    requires_normalization: &mut bool,
) {
    match *state {
        LexState::Normal => {
            consume_normal_character(character, chars, state, current, requires_normalization);
        }
        LexState::SingleQuoted(escapes) => {
            consume_quoted_character(character, chars, state, current, '\'', escapes);
        }
        LexState::DoubleQuoted => {
            consume_quoted_character(character, chars, state, current, '"', false);
        }
        // Replace every removed character with a separator. This keeps
        // error positions in the submitted character domain, even for UTF-8.
        LexState::LineComment => {
            if matches!(character, '\n' | '\r') {
                current.push(character);
                *state = LexState::Normal;
            } else {
                current.push(' ');
            }
        }
        LexState::BlockComment(depth) => {
            if character == '/' && consume_if(chars, '*') {
                current.push_str("  ");
                *state = LexState::BlockComment(depth.saturating_add(1));
            } else if character == '*' && consume_if(chars, '/') {
                current.push_str("  ");
                *state = if depth == 1 {
                    LexState::Normal
                } else {
                    LexState::BlockComment(depth - 1)
                };
            } else {
                current.push(' ');
            }
        }
    }
}

fn consume_normal_character(
    character: char,
    chars: &mut Chars<'_>,
    state: &mut LexState,
    current: &mut String,
    requires_normalization: &mut bool,
) {
    match character {
        '\'' => {
            let escapes = crate::sql::parser::escape_string_prefix(current, current.len());
            current.push(character);
            *state = LexState::SingleQuoted(escapes);
        }
        '"' => {
            current.push(character);
            *state = LexState::DoubleQuoted;
        }
        '-' if consume_if(chars, '-') => {
            current.push_str("  ");
            *requires_normalization = true;
            *state = LexState::LineComment;
        }
        '/' if consume_if(chars, '*') => {
            current.push_str("  ");
            *requires_normalization = true;
            *state = LexState::BlockComment(1);
        }
        _ => current.push(character),
    }
}

fn consume_quoted_character(
    character: char,
    chars: &mut Chars<'_>,
    state: &mut LexState,
    current: &mut String,
    quote: char,
    escapes: bool,
) {
    current.push(character);
    if escapes && character == '\\' {
        if let Some(escaped) = chars.next() {
            current.push(escaped);
        }
    } else if character == quote {
        if consume_if(chars, quote) {
            current.push(quote);
        } else {
            *state = LexState::Normal;
        }
    }
}

fn consume_if(chars: &mut Chars<'_>, expected: char) -> bool {
    chars.as_str().starts_with(expected) && chars.next().is_some()
}

pub(super) fn is_streaming_copy(statement: &str) -> bool {
    statement
        .split_ascii_whitespace()
        .next()
        .and_then(|word| word.split('(').next())
        .is_some_and(|keyword| {
            keyword.eq_ignore_ascii_case("copy")
                || keyword.eq_ignore_ascii_case("backup")
                || keyword.eq_ignore_ascii_case("restore")
        })
}

impl SplitStatements {
    fn push(&mut self, current: &mut String, source_offset: Option<usize>) {
        let statement = current.trim();
        if !statement.is_empty() {
            self.text.push(statement.to_string());
            if let Some(source_offset) = source_offset {
                let leading = current.len() - current.trim_start().len();
                let trimmed_chars = current[..leading].chars().count();
                self.character_offsets.push(source_offset + trimmed_chars);
            }
        }
        current.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{split_simple_query, SplitError};

    #[test]
    fn should_reject_simple_query_batches_over_two_hundred_fifty_six_statements() {
        // Arrange
        let sql = "SELECT 1;".repeat(257);

        // Act
        let error = split_simple_query(&sql).expect_err("statement count limit");

        // Assert
        assert!(matches!(
            error,
            SplitError::ResourceLimit(message) if message.contains("statement count")
        ));
    }

    #[test]
    fn should_ignore_statement_delimiters_inside_sql_regions() {
        // Arrange
        let sql = "SELECT ';' /* ; */; SELECT 2 -- ;\n";

        // Act
        let statements = split_simple_query(sql).expect("split query");

        // Assert
        assert_eq!(statements, vec!["SELECT ';'", "SELECT 2"]);
    }

    #[test]
    fn should_preserve_dollar_quoted_regions_given_literal_delimiters_when_splitting_real_statements(
    ) {
        // Arrange
        let sql = "SELECT $té$it's; /* untouched */ (END)$té$ AS value; \
                   SELECT $$next; ' -- literal$$";

        // Act
        let statements = split_simple_query(sql).expect("split outside dollar-quoted literals");

        // Assert
        assert_eq!(
            statements,
            vec![
                "SELECT $té$it's; /* untouched */ (END)$té$ AS value",
                "SELECT $$next; ' -- literal$$",
            ]
        );
    }

    #[test]
    fn should_reject_unterminated_dollar_quotes_given_an_earlier_statement_when_splitting_the_batch(
    ) {
        // Arrange
        let sql = "SELECT 1; SELECT $tag$unterminated";

        // Act
        let result = split_simple_query(sql);

        // Assert
        assert!(matches!(
            result,
            Err(SplitError::Syntax(message)) if message.contains("unterminated dollar-quoted")
        ));
    }
}
