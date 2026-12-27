//! The text of a statement as other sessions may see it (#2073).

use crate::sql::ast::QueryStatement;

/// The most bytes of a statement that are kept.
const LIMIT: usize = 1_024;

/// Shown for a statement that can carry a credential, or whose text has not
/// been checked for one.
pub(crate) const WITHHELD: &str = "<statement text withheld>";

/// Whether the text of `statement` may be kept. A new kind of statement is
/// withheld until it is listed here.
pub(crate) fn shows_text(statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::Explain(explain) => shows_text(&explain.statement.statement),
        QueryStatement::Select(_)
        | QueryStatement::Show(_)
        | QueryStatement::Copy(_)
        | QueryStatement::Insert(_)
        | QueryStatement::Update(_)
        | QueryStatement::Delete(_)
        | QueryStatement::Truncate(_)
        | QueryStatement::Merge(_)
        | QueryStatement::Transaction(_)
        | QueryStatement::CreateTable(_)
        | QueryStatement::DropTable(_)
        | QueryStatement::AlterTable(_)
        | QueryStatement::CreateSequence(_)
        | QueryStatement::AlterSequence(_)
        | QueryStatement::DropSequence(_)
        | QueryStatement::CreateSchema(_)
        | QueryStatement::DropSchema(_)
        | QueryStatement::AlterSchema(_)
        | QueryStatement::CreateView(_)
        | QueryStatement::DropView(_)
        | QueryStatement::CreateIndex(_)
        | QueryStatement::DropIndex(_)
        | QueryStatement::AlterIndex(_)
        | QueryStatement::Reindex(_)
        | QueryStatement::CreateRollup(_)
        | QueryStatement::RefreshRollup(_)
        | QueryStatement::DropRollup(_)
        | QueryStatement::CreateMaterializedView(_)
        | QueryStatement::RefreshMaterializedView(_)
        | QueryStatement::DropMaterializedView(_) => true,
        _ => false,
    }
}

/// `sql` without comments, at most [`LIMIT`] bytes of it.
pub(crate) fn shown(sql: &str) -> String {
    Scanner::new(sql).run(false)
}

/// `sql` without comments and with `$n` in place of each literal, so that
/// statements that differ only in their values have the same text.
pub(crate) fn normalized(sql: &str) -> String {
    Scanner::new(sql).run(true)
}

struct Scanner<'a> {
    rest: &'a str,
    out: String,
    literals: usize,
}

impl<'a> Scanner<'a> {
    fn new(sql: &'a str) -> Self {
        Self {
            rest: sql.trim(),
            out: String::new(),
            literals: 0,
        }
    }

    fn run(mut self, normalize: bool) -> String {
        // An input parameter keeps its number, so literals are counted after it.
        if normalize {
            self.literals = highest_parameter(self.rest);
        }
        while self.out.len() < LIMIT {
            let Some(first) = self.rest.chars().next() else {
                break;
            };
            if let Some(length) = comment(self.rest) {
                self.rest = &self.rest[length..];
                self.space();
            } else if first.is_whitespace() {
                self.rest = self.rest.trim_start();
                self.space();
            } else if let Some(length) = string(self.rest, self.ends_word()) {
                self.literal(length, normalize);
            } else if first == '"' {
                self.copy(quoted(self.rest, '"', false));
            } else if first.is_ascii_digit() && !self.ends_word() {
                self.literal(number(self.rest), normalize);
            } else {
                self.copy(first.len_utf8());
            }
        }
        let mut end = self.out.len().min(LIMIT);
        while !self.out.is_char_boundary(end) {
            end -= 1;
        }
        self.out.truncate(end);
        self.out.truncate(self.out.trim_end().len());
        self.out
    }

    /// Whether the text so far ends inside a name, a parameter or a number.
    fn ends_word(&self) -> bool {
        self.out
            .chars()
            .next_back()
            .is_some_and(|last| last.is_alphanumeric() || matches!(last, '_' | '$'))
    }

    fn space(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with(' ') {
            self.out.push(' ');
        }
    }

    fn literal(&mut self, length: usize, normalize: bool) {
        if normalize {
            self.literals += 1;
            self.out.push('$');
            self.out.push_str(&self.literals.to_string());
            self.rest = &self.rest[length..];
        } else {
            self.copy(length);
        }
    }

    fn copy(&mut self, length: usize) {
        let (part, rest) = self.rest.split_at(length);
        self.out.push_str(part);
        self.rest = rest;
    }
}

fn highest_parameter(sql: &str) -> usize {
    sql.split('$')
        .skip(1)
        .filter_map(|part| {
            let digits = part.len() - part.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            part[..digits].parse().ok()
        })
        .filter(|number| u16::try_from(*number).is_ok())
        .max()
        .unwrap_or(0)
}

/// The length of the comment that `text` starts with.
fn comment(text: &str) -> Option<usize> {
    if text.starts_with("--") {
        return Some(text.find('\n').unwrap_or(text.len()));
    }
    if !text.starts_with("/*") {
        return None;
    }
    let bytes = text.as_bytes();
    let (mut at, mut depth) = (0, 0_usize);
    while at < bytes.len() {
        if bytes[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if bytes[at..].starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return Some(at);
            }
        } else {
            at += 1;
        }
    }
    Some(text.len())
}

/// The length of the string literal that `text` starts with.
fn string(text: &str, inside_word: bool) -> Option<usize> {
    if text.starts_with('\'') {
        return Some(quoted(text, '\'', false));
    }
    if inside_word {
        return None;
    }
    let bytes = text.as_bytes();
    if bytes.get(1) == Some(&b'\'') && matches!(bytes[0], b'e' | b'E' | b'b' | b'B' | b'x' | b'X') {
        return Some(1 + quoted(&text[1..], '\'', matches!(bytes[0], b'e' | b'E')));
    }
    dollar_quoted(text)
}

fn dollar_quoted(text: &str) -> Option<usize> {
    let tag_end = text.strip_prefix('$')?.find('$')? + 2;
    let tag = &text[..tag_end];
    let name = &tag[1..tag_end - 1];
    if name.starts_with(|c: char| c.is_ascii_digit())
        || !name.chars().all(|c| c.is_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(
        text[tag_end..]
            .find(tag)
            .map_or(text.len(), |end| tag_end + end + tag.len()),
    )
}

/// The length of a text in `quote`s. A doubled quote does not end it.
fn quoted(text: &str, quote: char, escapes: bool) -> usize {
    let mut characters = text.char_indices().skip(1).peekable();
    while let Some((at, character)) = characters.next() {
        if escapes && character == '\\' {
            characters.next();
        } else if character == quote {
            if characters.peek().is_some_and(|(_, next)| *next == quote) {
                characters.next();
            } else {
                return at + 1;
            }
        }
    }
    text.len()
}

fn number(text: &str) -> usize {
    let mut previous = ' ';
    for (at, character) in text.char_indices() {
        let exponent_sign = matches!(character, '+' | '-') && matches!(previous, 'e' | 'E');
        if !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_') || exponent_sign) {
            return at;
        }
        previous = character;
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::{normalized, shown, shows_text, LIMIT};

    /// Refs #2073.
    #[test]
    fn should_drop_comments_from_the_shown_statement() {
        // Arrange
        let sql = "/* key=/* nested */ 1 */ SELECT '--kept', \"a/*b\" -- secret\n FROM  t";

        // Act
        let text = shown(sql);

        // Assert
        assert_eq!(text, "SELECT '--kept', \"a/*b\" FROM t");
    }

    /// Refs #2073.
    #[test]
    fn should_replace_each_literal_of_a_normalized_statement() {
        // Arrange
        let sql = "SELECT c1, $1, 'it''s', E'a\\'b', $x$ y $x$, 1.5e-3, -2 FROM t2 WHERE n=10";

        // Act
        let text = normalized(sql);

        // Assert
        assert_eq!(
            text,
            "SELECT c1, $1, $2, $3, $4, $5, -$6 FROM t2 WHERE n=$7"
        );
    }

    /// Refs #2073.
    #[test]
    fn should_limit_the_kept_text_at_a_character_boundary() {
        // Arrange
        let sql = format!("SELECT '{}'", "é".repeat(LIMIT));

        // Act
        let text = shown(&sql);

        // Assert
        assert!(text.len() <= LIMIT, "{}", text.len());
        assert!(sql.starts_with(&text));
    }

    /// Refs #2073.
    #[test]
    fn should_withhold_statements_that_can_carry_a_credential() {
        // Arrange
        let shows = |sql: &str| {
            let parsed = crate::sql::parser::parse_statement(sql).expect(sql);
            shows_text(&parsed.statement)
        };

        // Act
        let seen = [
            "SELECT 1",
            "EXPLAIN SELECT 1",
            "CREATE ROLE r LOGIN PASSWORD 'x'",
            "ALTER ROLE r PASSWORD 'x'",
            "SET application_name = 'x'",
        ]
        .map(shows);

        // Assert
        assert_eq!(seen, [true, true, false, false, false]);
    }
}
