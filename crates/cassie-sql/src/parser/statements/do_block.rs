//! `DO [LANGUAGE plpgsql] 'body'`, for a body of SQL statements, `PERFORM`, `NULL`,
//! `IF` and blocks with `EXCEPTION`. Everything else of `PL/pgSQL` is refused by name.

#[path = "do_block/conditions.rs"]
mod conditions;

use crate::ast::{
    DoBlock, DoHandler, DoStep, ParsedStatement, QueryStatement, SessionObjectStatement,
};
use crate::parser::{lexical, SqlError};

/// How deep blocks and `IF` may be nested.
const MAX_DEPTH: usize = 32;
/// The words that begin something of `PL/pgSQL` that is not supported.
const REFUSED: [&str; 22] = [
    "assert", "call", "case", "close", "commit", "continue", "copy", "declare", "do", "execute",
    "exit", "fetch", "for", "foreach", "get", "loop", "move", "open", "raise", "return",
    "rollback", "while",
];

pub(in crate::parser) fn parse_do(sql: &str) -> Result<ParsedStatement, SqlError> {
    let source = sql.trim().trim_end_matches(';').trim();
    let mut rest = lexical::trim_separators(&source["do".len()..]);
    let mut body = None;
    while !rest.is_empty() {
        if let Some(end) = lexical::pattern_end(rest, 0, "LANGUAGE") {
            let language = lexical::trim_separators(&rest[end..]);
            let end = match lexical::quoted_end(language, 0) {
                Some(end) => end,
                None => word(language).len(),
            };
            let name = language[..end].trim_matches(['\'', '"']);
            if !name.eq_ignore_ascii_case("plpgsql") {
                return Err(SqlError::unsupported(format!(
                    "DO supports only LANGUAGE plpgsql, not {name}"
                )));
            }
            rest = lexical::trim_separators(&language[end..]);
            continue;
        }
        let end = lexical::quoted_end(rest, 0)
            .filter(|_| body.is_none() && !rest.starts_with('"'))
            .ok_or_else(|| SqlError::syntax("DO requires one quoted body".into()))?;
        body = Some(match lexical::dollar_quoted_content(&rest[..end]) {
            Some(body) => body.to_owned(),
            None => rest[1..end - 1].replace("''", "'"),
        });
        rest = lexical::trim_separators(&rest[end..]);
    }
    let body = body.ok_or_else(|| SqlError::syntax("DO requires a body".into()))?;
    let mut parser = BodyParser { text: &body, at: 0 };
    if !parser.accept("begin") {
        return Err(refused(parser.word()));
    }
    let block = parser.block(0)?;
    if parser.at < body.len() {
        return Err(near(parser.rest()));
    }
    Ok(ParsedStatement {
        raw_sql: sql.to_owned(),
        statement: QueryStatement::SessionObject(SessionObjectStatement::Do(block)),
    })
}

/// The unquoted word at the start of `text`, or nothing.
fn word(text: &str) -> &str {
    let end = text
        .find(|character| !lexical::identifier_character(character))
        .unwrap_or(text.len());
    &text[..end]
}

fn near(text: &str) -> SqlError {
    let found = if word(text).is_empty() {
        text.chars().take(1).collect()
    } else {
        word(text).to_owned()
    };
    if found.is_empty() {
        return SqlError::syntax("syntax error at end of the DO body".into());
    }
    SqlError::syntax(format!(
        "syntax error at or near \"{found}\" in the DO body"
    ))
}

fn refused(construct: &str) -> SqlError {
    SqlError::unsupported(format!(
        "DO does not support {}: a body can have SQL statements, PERFORM, NULL, IF and EXCEPTION",
        construct.to_uppercase()
    ))
}

struct BodyParser<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> BodyParser<'a> {
    /// What is left, from the next word or sign.
    fn rest(&mut self) -> &'a str {
        self.at = lexical::separator_end(self.text, self.at);
        &self.text[self.at..]
    }

    fn word(&mut self) -> &'a str {
        word(self.rest())
    }

    fn is_at(&mut self, words: &[&str]) -> bool {
        let next = self.word();
        words.iter().any(|word| next.eq_ignore_ascii_case(word))
    }

    fn accept(&mut self, expected: &str) -> bool {
        let found = self.is_at(&[expected]);
        if found {
            self.at += expected.len();
        }
        found
    }

    fn expect(&mut self, expected: &str) -> Result<(), SqlError> {
        if self.accept(expected) {
            return Ok(());
        }
        Err(near(self.rest()))
    }

    fn semicolon(&mut self) -> Result<(), SqlError> {
        if !self.rest().starts_with(';') {
            return Err(near(self.rest()));
        }
        self.at += 1;
        self.rest();
        Ok(())
    }

    /// The text before the next `pattern` outside of quotes and parentheses.
    fn until(&mut self, pattern: &str) -> Result<&'a str, SqlError> {
        let start = self.at;
        let (position, end) =
            lexical::find_next_top_level_span(self.text, start, pattern).ok_or_else(|| near(""))?;
        self.at = end;
        let text = lexical::trim_separators(&self.text[start..position]);
        if text.is_empty() {
            return Err(near(&self.text[position..]));
        }
        Ok(text)
    }

    /// The rest of a block after `BEGIN`, with its `END`.
    fn block(&mut self, depth: usize) -> Result<DoBlock, SqlError> {
        let steps = self.steps(&["end", "exception"], depth)?;
        let mut handlers = Vec::new();
        if self.accept("exception") {
            while self.accept("when") {
                let conditions = conditions::parse(self.until("then")?)?;
                let steps = self.steps(&["end", "when"], depth)?;
                handlers.push(DoHandler { conditions, steps });
            }
            if handlers.is_empty() {
                return Err(near(self.rest()));
            }
        }
        self.expect("end")?;
        // The end of the body needs no semicolon.
        if depth > 0 || !self.rest().is_empty() {
            self.semicolon()?;
        }
        Ok(DoBlock { steps, handlers })
    }

    fn steps(&mut self, ends: &[&str], depth: usize) -> Result<Vec<DoStep>, SqlError> {
        if depth > MAX_DEPTH {
            return Err(SqlError::resource_limit(format!(
                "DO supports at most {MAX_DEPTH} nested blocks"
            )));
        }
        let mut steps = Vec::new();
        while !self.is_at(ends) {
            if self.accept("begin") {
                steps.push(DoStep::Block(self.block(depth + 1)?));
            } else if self.accept("if") {
                steps.push(self.branches(depth + 1)?);
            } else if self.accept("null") {
                self.semicolon()?;
            } else if self.accept("perform") {
                let query = self.until(";")?;
                check(&format!("SELECT {query}"))?;
                steps.push(DoStep::Perform(query.to_owned()));
            } else {
                steps.push(self.statement()?);
            }
        }
        Ok(steps)
    }

    /// `condition THEN ... [ELSIF condition THEN ...] [ELSE ...] END IF;`
    fn branches(&mut self, depth: usize) -> Result<DoStep, SqlError> {
        let mut branches = Vec::new();
        loop {
            let condition = self.until("then")?;
            check(&format!("SELECT (\n{condition}\n)"))?;
            let steps = self.steps(&["elsif", "elseif", "else", "end"], depth)?;
            branches.push((condition.to_owned(), steps));
            if !self.accept("elsif") && !self.accept("elseif") {
                break;
            }
        }
        let otherwise = if self.accept("else") {
            self.steps(&["end"], depth)?
        } else {
            Vec::new()
        };
        self.expect("end")?;
        self.expect("if")?;
        self.semicolon()?;
        Ok(DoStep::If {
            branches,
            otherwise,
        })
    }

    fn statement(&mut self) -> Result<DoStep, SqlError> {
        let first = self.word();
        if first.is_empty() || REFUSED.iter().any(|word| first.eq_ignore_ascii_case(word)) {
            return Err(if self.rest().starts_with("<<") {
                refused("labels")
            } else if first.is_empty() {
                near(self.rest())
            } else {
                refused(first)
            });
        }
        let after = lexical::skip_separators(&self.text[self.at + first.len()..]);
        if after.starts_with(":=") || after.starts_with('=') {
            return Err(refused("variables"));
        }
        let sql = self.until(";")?;
        let statement = check(sql)?;
        if matches!(statement.statement, QueryStatement::Select(_)) {
            if lexical::find_top_level_span(sql, 0, "into").is_some() {
                return Err(refused("SELECT INTO"));
            }
            return Err(SqlError::syntax(
                "query has no destination for result data: use PERFORM to discard the rows".into(),
            ));
        }
        Ok(DoStep::Sql(sql.to_owned()))
    }
}

/// A body is refused before any of it runs when one of its statements has no
/// valid syntax.
fn check(sql: &str) -> Result<ParsedStatement, SqlError> {
    crate::parser::parse_statement(sql)
}

#[cfg(test)]
#[path = "do_block/tests.rs"]
mod tests;
