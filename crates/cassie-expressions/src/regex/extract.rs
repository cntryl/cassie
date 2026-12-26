//! `regexp_match`, `regexp_split_to_array`, `regexp_substr`, `regexp_instr` and
//! `substring(... FROM pattern)`.

use std::{iter::Peekable, mem::size_of, str::Chars};

use regex_automata::{Input, Match, MatchKind, Span};

use cassie_core::types::{SqlArray, Value};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

use super::{
    advance_after_match, character_start, check_interruption, compiler,
    find_leftmost_longest_captures, optional_integer_argument, optional_text_argument,
    reserve_output, resource_limit, text_argument, Captures, Regex,
};

/// One pattern, matched as `PostgreSQL`'s preference for it says.
struct Matcher {
    leftmost: Regex,
    /// Absent when the pattern prefers the shortest match.
    longest: Option<Regex>,
}

impl Matcher {
    fn compile(
        pattern: &str,
        flags: &str,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Self, CassieError> {
        let shortest = prefers_shortest(pattern, flags);
        check_interruption(controls)?;
        let leftmost = compiler::compile(pattern, flags, controls)?;
        let longest = if shortest {
            None
        } else {
            Some(compiler::compile_with_match_kind(
                pattern,
                flags,
                Some(MatchKind::All),
                controls,
            )?)
        };
        check_interruption(controls)?;
        Ok(Self { leftmost, longest })
    }

    fn captures(&self, controls: Option<&QueryExecutionControls>) -> Result<Captures, CassieError> {
        self.longest
            .as_ref()
            .unwrap_or(&self.leftmost)
            .create_captures(controls)
    }

    /// Finds the first match at or after the byte `from`.
    fn find(
        &self,
        input: &str,
        from: usize,
        captures: &mut Captures,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Option<Match>, CassieError> {
        check_interruption(controls)?;
        if let Some(longest) = &self.longest {
            return find_leftmost_longest_captures(
                &self.leftmost,
                longest,
                input,
                from,
                captures,
                controls,
            );
        }
        // Determine the leftmost start before requesting the shortest end.
        // An unanchored earliest search could otherwise prefer a later start.
        let Some(first) = self
            .leftmost
            .find(Input::new(input).range(from..input.len()), controls)?
        else {
            return Ok(None);
        };
        self.leftmost.search_captures(
            &Input::new(input)
                .range(first.start()..input.len())
                .anchored(regex_automata::Anchored::Yes)
                .earliest(true),
            captures,
            controls,
        )?;
        Ok(captures.get_match())
    }

    /// Finds match number `occurrence` at or after the character `start`, both
    /// counted from 1, and says whether there is one.
    fn find_nth(
        &self,
        input: &str,
        start: i64,
        occurrence: i64,
        captures: &mut Captures,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<bool, CassieError> {
        let Some(mut from) = character_start(input, start, controls)? else {
            return Ok(false);
        };
        let mut remaining = occurrence;
        loop {
            let Some(span) = self.find(input, from, captures, controls)? else {
                return Ok(false);
            };
            remaining -= 1;
            if remaining == 0 {
                return Ok(true);
            }
            let Some(next) = advance_after_match(input, span) else {
                return Ok(false);
            };
            from = next;
        }
    }

    /// The span of one subexpression of a match, 0 being the whole match.
    /// Without parentheses the first subexpression is the whole match too. Any
    /// other group the pattern does not have captures nothing.
    fn group(&self, captures: &Captures, subexpression: i64) -> Option<Span> {
        let group = match subexpression {
            1 if self.leftmost.capture_groups() == 0 => 0,
            _ => usize::try_from(subexpression).unwrap_or(usize::MAX),
        };
        captures.get_group(group)
    }

    /// Calls `visit` with each piece of `input` between the matches. As in
    /// `PostgreSQL`, an empty match at either end of the text, or right after
    /// the match before it, splits nothing.
    fn split(
        &self,
        input: &str,
        captures: &mut Captures,
        controls: Option<&QueryExecutionControls>,
        mut visit: impl FnMut(&str),
    ) -> Result<(), CassieError> {
        let (mut piece_start, mut previous_end, mut from) = (0, 0, 0);
        while let Some(matched) = self.find(input, from, captures, controls)? {
            if matched.start() < input.len() && matched.end() > previous_end {
                visit(&input[piece_start..matched.start()]);
                piece_start = matched.end();
            }
            previous_end = matched.end();
            let Some(next) = advance_after_match(input, matched) else {
                break;
            };
            from = next;
        }
        visit(&input[piece_start..]);
        Ok(())
    }
}

pub(super) fn regexp_match(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_match", arguments, 0)?;
    let pattern = text_argument("regexp_match", arguments, 1)?;
    let flags = optional_text_argument("regexp_match", arguments, 2)?.unwrap_or_default();
    refuse_global("regexp_match", flags)?;
    let matcher = Matcher::compile(pattern, flags, controls)?;
    let mut captures = matcher.captures(controls)?;
    if matcher.find(input, 0, &mut captures, controls)?.is_none() {
        return Ok(Value::Null);
    }
    let groups = matcher.leftmost.capture_groups();
    // Without parentheses the whole match is the only element.
    let selected = if groups == 0 { 0..=0 } else { 1..=groups };
    let spans = selected
        .map(|group| captures.get_group(group))
        .collect::<Vec<_>>();
    let bytes = spans
        .iter()
        .map(|span| size_of::<Value>() + span.map_or(0, |span| span.end - span.start))
        .sum::<usize>();
    let _memory = reserve_output(controls, bytes)?;
    array(
        spans
            .into_iter()
            .map(|span| {
                span.map_or(Value::Null, |span| {
                    Value::String(input[span.start..span.end].to_owned())
                })
            })
            .collect(),
    )
}

pub(super) fn regexp_split_to_array(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_split_to_array", arguments, 0)?;
    let pattern = text_argument("regexp_split_to_array", arguments, 1)?;
    let flags = optional_text_argument("regexp_split_to_array", arguments, 2)?.unwrap_or_default();
    refuse_global("regexp_split_to_array", flags)?;
    let matcher = Matcher::compile(pattern, flags, controls)?;
    let mut captures = matcher.captures(controls)?;
    // The pieces are counted, and their room admitted, before any is copied.
    let mut count = 0_usize;
    matcher.split(input, &mut captures, controls, |_| count += 1)?;
    let bytes = count
        .saturating_mul(size_of::<Value>())
        .saturating_add(input.len());
    let _memory = reserve_output(controls, bytes)?;
    let mut pieces = Vec::new();
    pieces.try_reserve_exact(count).map_err(|error| {
        resource_limit(&format!(
            "unable to allocate regexp_split_to_array output: {error}"
        ))
    })?;
    matcher.split(input, &mut captures, controls, |piece| {
        pieces.push(Value::String(piece.to_owned()));
    })?;
    array(pieces)
}

pub(super) fn regexp_substr(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_substr", arguments, 0)?;
    let pattern = text_argument("regexp_substr", arguments, 1)?;
    let start = optional_integer_argument("regexp_substr", arguments, 2)?.unwrap_or(1);
    let occurrence = optional_integer_argument("regexp_substr", arguments, 3)?.unwrap_or(1);
    let flags = optional_text_argument("regexp_substr", arguments, 4)?.unwrap_or_default();
    let subexpression = optional_integer_argument("regexp_substr", arguments, 5)?.unwrap_or(0);
    require_parameter("start", start, start > 0)?;
    require_parameter("n", occurrence, occurrence > 0)?;
    require_parameter("subexpr", subexpression, subexpression >= 0)?;
    refuse_global("regexp_substr", flags)?;
    let matcher = Matcher::compile(pattern, flags, controls)?;
    let mut captures = matcher.captures(controls)?;
    if !matcher.find_nth(input, start, occurrence, &mut captures, controls)? {
        return Ok(Value::Null);
    }
    copy(input, matcher.group(&captures, subexpression), controls)
}

/// `regexp_instr`: the character position, counted from 1, where the selected
/// match or subexpression starts, or the position after it when `endoption` is
/// 1. Zero when there is no such match.
pub(super) fn regexp_instr(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_instr", arguments, 0)?;
    let pattern = text_argument("regexp_instr", arguments, 1)?;
    let start = optional_integer_argument("regexp_instr", arguments, 2)?.unwrap_or(1);
    let occurrence = optional_integer_argument("regexp_instr", arguments, 3)?.unwrap_or(1);
    let end_option = optional_integer_argument("regexp_instr", arguments, 4)?.unwrap_or(0);
    let flags = optional_text_argument("regexp_instr", arguments, 5)?.unwrap_or_default();
    let subexpression = optional_integer_argument("regexp_instr", arguments, 6)?.unwrap_or(0);
    require_parameter("start", start, start > 0)?;
    require_parameter("n", occurrence, occurrence > 0)?;
    require_parameter("endoption", end_option, matches!(end_option, 0 | 1))?;
    require_parameter("subexpr", subexpression, subexpression >= 0)?;
    refuse_global("regexp_instr", flags)?;
    let matcher = Matcher::compile(pattern, flags, controls)?;
    let mut captures = matcher.captures(controls)?;
    if !matcher.find_nth(input, start, occurrence, &mut captures, controls)? {
        return Ok(Value::Int64(0));
    }
    let Some(span) = matcher.group(&captures, subexpression) else {
        return Ok(Value::Int64(0));
    };
    let offset = if end_option == 0 {
        span.start
    } else {
        span.end
    };
    let position = input[..offset].chars().count().saturating_add(1);
    i32::try_from(position)
        .map(|position| Value::Int64(i64::from(position)))
        .map_err(|_| resource_limit("regexp_instr position overflow"))
}

/// `substring(string FROM pattern)`: the first parenthesized subexpression of
/// the first match, or the whole match when the pattern has none.
///
/// # Errors
///
/// Returns invalid-pattern, unsupported-pattern, resource-limit, or
/// cancellation errors.
pub fn substring_by_pattern(
    input: &str,
    pattern: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    let matcher = Matcher::compile(pattern, "", controls)?;
    let mut captures = matcher.captures(controls)?;
    if matcher.find(input, 0, &mut captures, controls)?.is_none() {
        return Ok(Value::Null);
    }
    let group = usize::from(matcher.leftmost.capture_groups() > 0);
    copy(input, captures.get_group(group), controls)
}

fn copy(
    input: &str,
    span: Option<Span>,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    let Some(span) = span else {
        return Ok(Value::Null);
    };
    let _memory = reserve_output(controls, span.end - span.start)?;
    Ok(Value::String(input[span.start..span.end].to_owned()))
}

fn array(elements: Vec<Value>) -> Result<Value, CassieError> {
    SqlArray::from_elements(elements)
        .map(Value::Array)
        .map_err(CassieError::Execution)
}

fn refuse_global(function: &str, flags: &str) -> Result<(), CassieError> {
    if flags.contains('g') {
        return Err(CassieError::InvalidParameterValue(format!(
            "{function}() does not support the \"global\" option"
        )));
    }
    Ok(())
}

fn require_parameter(name: &str, value: i64, valid: bool) -> Result<(), CassieError> {
    if valid {
        Ok(())
    } else {
        Err(CassieError::InvalidParameterValue(format!(
            "invalid value for parameter \"{name}\": {value}"
        )))
    }
}

/// Whether `PostgreSQL` takes the shortest of the matches at one start, which it
/// does when the pattern's quantifiers are non-greedy.
///
/// The first quantified part with a preference determines the match length.
pub(super) fn prefers_shortest(pattern: &str, flags: &str) -> bool {
    // Basic, extended and literal patterns have no non-greedy quantifiers.
    if flags.contains(['b', 'e', 'q']) || pattern.starts_with("***=") {
        return false;
    }
    let pattern = pattern.strip_prefix("***:").unwrap_or(pattern);
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' => {
                characters.next();
            }
            '[' => skip_bracket(&mut characters),
            '(' => {
                characters.next_if_eq(&'?');
            }
            '*' | '+' | '?' => {
                return characters.next_if_eq(&'?').is_some();
            }
            '{' if characters.peek().is_some_and(char::is_ascii_digit) => {
                let mut range = false;
                for next in characters.by_ref() {
                    if next == '}' {
                        break;
                    }
                    range |= next == ',';
                }
                // `{m}` repeats a fixed number of times and prefers nothing.
                let non_greedy = characters.next_if_eq(&'?').is_some();
                if range {
                    return non_greedy;
                }
            }
            _ => {}
        }
    }
    false
}

/// Passes over a bracket expression, whose characters are not operators.
fn skip_bracket(characters: &mut Peekable<Chars<'_>>) {
    characters.next_if_eq(&'^');
    // A leading `]` belongs to the set.
    characters.next_if_eq(&']');
    while let Some(character) = characters.next() {
        match character {
            ']' => return,
            '\\' => {
                characters.next();
            }
            '[' => {
                // A class, collating element or equivalence class inside the set.
                if let Some(class) = characters.next_if(|next| matches!(next, ':' | '.' | '=')) {
                    let mut previous = None;
                    for next in characters.by_ref() {
                        if previous == Some(class) && next == ']' {
                            break;
                        }
                        previous = Some(next);
                    }
                }
            }
            _ => {}
        }
    }
}
