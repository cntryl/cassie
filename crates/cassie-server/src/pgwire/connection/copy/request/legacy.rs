//! PostgreSQL's pre-9.0 `COPY` option grammar, which current releases still
//! accept: `CSV HEADER`, `DELIMITER [AS] 'x'`, `FORCE NOT NULL a, b`, and the
//! rest. Each keyword group is rewritten into the `KEY value` item form that
//! the parenthesized option list uses, so both spellings share one semantic
//! path.

use cassie_runtime::CassieError;
use cassie_runtime::DiagnosticError;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Literal(&'a str),
    Identifier(&'a str),
    Star,
    Comma,
}

fn syntax_error(near: Option<&str>) -> CassieError {
    let message = near.map_or_else(
        || "syntax error at end of input".to_owned(),
        |text| format!("syntax error at or near \"{text}\""),
    );
    DiagnosticError::new("42601", message).into()
}

fn tokenize(raw: &str) -> Result<Vec<Token<'_>>, CassieError> {
    let bytes = raw.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        let start = index;
        match byte {
            b'*' => {
                tokens.push(Token::Star);
                index += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                index += 1;
            }
            b'\'' | b'"' => {
                index += 1;
                loop {
                    match bytes.get(index) {
                        None => return Err(syntax_error(Some(&raw[start..]))),
                        Some(&found) if found == byte => {
                            if bytes.get(index + 1) == Some(&byte) {
                                index += 2;
                            } else {
                                index += 1;
                                break;
                            }
                        }
                        Some(_) => index += 1,
                    }
                }
                let text = &raw[start..index];
                tokens.push(if byte == b'\'' {
                    Token::Literal(text)
                } else {
                    Token::Identifier(text)
                });
            }
            b'E' | b'e' if bytes.get(index + 1) == Some(&b'\'') => {
                index += 2;
                loop {
                    match bytes.get(index) {
                        None => return Err(syntax_error(Some(&raw[start..]))),
                        Some(b'\\') => index += 2,
                        Some(b'\'') if bytes.get(index + 1) == Some(&b'\'') => index += 2,
                        Some(b'\'') => {
                            index += 1;
                            break;
                        }
                        Some(_) => index += 1,
                    }
                }
                tokens.push(Token::Literal(&raw[start..index]));
            }
            byte if byte.is_ascii_alphanumeric() || byte == b'_' => {
                while bytes
                    .get(index)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    index += 1;
                }
                tokens.push(Token::Word(&raw[start..index]));
            }
            _ => {
                let end = raw[start..]
                    .char_indices()
                    .nth(1)
                    .map_or(raw.len(), |(offset, _)| start + offset);
                return Err(syntax_error(Some(&raw[start..end])));
            }
        }
    }
    Ok(tokens)
}

fn describe(token: &Token<'_>) -> String {
    match token {
        Token::Word(text) | Token::Literal(text) | Token::Identifier(text) => (*text).to_owned(),
        Token::Star => "*".to_owned(),
        Token::Comma => ",".to_owned(),
    }
}

struct Cursor<'a> {
    tokens: Vec<Token<'a>>,
    position: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<&Token<'a>> {
        self.tokens.get(self.position)
    }

    fn advance(&mut self) -> Option<Token<'a>> {
        let token = self.tokens.get(self.position).cloned();
        self.position += usize::from(token.is_some());
        token
    }

    fn unexpected(&self) -> CassieError {
        syntax_error(self.peek().map(describe).as_deref())
    }

    fn keyword(&mut self, expected: &str) -> Result<(), CassieError> {
        match self.peek() {
            Some(Token::Word(word)) if word.eq_ignore_ascii_case(expected) => {
                self.position += 1;
                Ok(())
            }
            _ => Err(self.unexpected()),
        }
    }

    fn optional_as(&mut self) {
        if matches!(self.peek(), Some(Token::Word(word)) if word.eq_ignore_ascii_case("AS")) {
            self.position += 1;
        }
    }

    fn literal(&mut self) -> Result<&'a str, CassieError> {
        match self.peek() {
            Some(Token::Literal(text)) => {
                let text = *text;
                self.position += 1;
                Ok(text)
            }
            _ => Err(self.unexpected()),
        }
    }

    /// Reads `*` or an unparenthesized, comma-separated column list.
    fn column_selection(&mut self) -> Result<String, CassieError> {
        if self.peek() == Some(&Token::Star) {
            self.position += 1;
            return Ok("*".to_owned());
        }
        let mut columns = Vec::new();
        loop {
            match self.advance() {
                Some(Token::Word(text) | Token::Identifier(text)) => columns.push(text),
                other => {
                    return Err(syntax_error(other.as_ref().map(describe).as_deref()));
                }
            }
            if self.peek() == Some(&Token::Comma) {
                self.position += 1;
            } else {
                break;
            }
        }
        Ok(format!("({})", columns.join(", ")))
    }
}

/// Rewrites a legacy option sequence into `KEY value` items.
pub(super) fn legacy_items(raw: &str) -> Result<Vec<String>, CassieError> {
    let mut cursor = Cursor {
        tokens: tokenize(raw)?,
        position: 0,
    };
    let mut items = Vec::new();
    while let Some(token) = cursor.advance() {
        let Token::Word(word) = token else {
            return Err(syntax_error(Some(&describe(&token))));
        };
        let key = word.to_ascii_uppercase();
        match key.as_str() {
            "BINARY" | "CSV" | "HEADER" | "FREEZE" => items.push(key),
            "DELIMITER" | "NULL" | "QUOTE" | "ESCAPE" => {
                cursor.optional_as();
                items.push(format!("{key} {}", cursor.literal()?));
            }
            "ENCODING" => items.push(format!("{key} {}", cursor.literal()?)),
            "FORCE" => {
                let name = match cursor.advance() {
                    Some(Token::Word(next)) if next.eq_ignore_ascii_case("QUOTE") => "FORCE_QUOTE",
                    Some(Token::Word(next)) if next.eq_ignore_ascii_case("NULL") => "FORCE_NULL",
                    Some(Token::Word(next)) if next.eq_ignore_ascii_case("NOT") => {
                        cursor.keyword("NULL")?;
                        "FORCE_NOT_NULL"
                    }
                    other => return Err(syntax_error(other.as_ref().map(describe).as_deref())),
                };
                items.push(format!("{name} {}", cursor.column_selection()?));
            }
            _ => return Err(syntax_error(Some(word))),
        }
    }
    Ok(items)
}
