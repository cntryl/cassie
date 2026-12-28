//! Bounded PostgreSQL regular-expression scalar functions over Cassie-owned values.

use regex_automata::{Anchored, Input, Match, MatchKind};

use cassie_core::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use cassie_sql::functions::FunctionId;

mod newline_classes;

pub(crate) mod compiler;

#[cfg(test)]
mod prepared_tests;

pub(crate) mod bounded;

/// SIMILAR TO escape translation.
pub mod similar_pattern;

mod quantified_pattern;

/// Admitted pattern text and syntax scratch memory.
pub mod pattern_memory;

mod regex_assertions;

mod workspace;

mod constraints;

mod matcher;

mod extract;

pub use extract::substring_by_pattern;

use matcher::{Captures, Regex};

/// Evaluates a pattern function over evaluated arguments.
///
/// Returns `None` for functions outside the pattern family.
///
/// # Errors
///
/// Returns invalid-pattern, resource-limit, or cancellation errors.
#[must_use]
pub fn evaluate(
    function: FunctionId,
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Option<Result<Value, CassieError>> {
    match function {
        FunctionId::RegexpLike => Some(regexp_like(arguments, controls)),
        FunctionId::SimilarToEscape => Some(similar_pattern::evaluate(arguments, controls)),
        FunctionId::QuantifiedPattern => Some(quantified_pattern::evaluate(arguments, controls)),
        FunctionId::RegexpCount => Some(regexp_count(arguments, controls)),
        FunctionId::RegexpReplace => Some(regexp_replace(arguments, controls)),
        FunctionId::RegexpMatch => Some(extract::regexp_match(arguments, controls)),
        FunctionId::RegexpSplitToArray => Some(extract::regexp_split_to_array(arguments, controls)),
        FunctionId::RegexpSubstr => Some(extract::regexp_substr(arguments, controls)),
        FunctionId::RegexpInstr => Some(extract::regexp_instr(arguments, controls)),
        _ => None,
    }
}

fn regexp_like(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_like", arguments, 0)?;
    let pattern = text_argument("regexp_like", arguments, 1)?;
    let flags = optional_text_argument("regexp_like", arguments, 2)?.unwrap_or_default();
    regexp_like_text(input, pattern, flags, controls).map(Value::Bool)
}

fn regexp_like_text(
    input: &str,
    pattern: &str,
    flags: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<bool, CassieError> {
    check_interruption(controls)?;
    let regex = compiler::compile(pattern, flags, controls)?;
    check_interruption(controls)?;
    let matched = regex.is_match(input, controls)?;
    regex_search_completed(controls, matched)?;
    check_interruption(controls)?;
    Ok(matched)
}

fn regexp_count(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_count", arguments, 0)?;
    let pattern = text_argument("regexp_count", arguments, 1)?;
    let start = optional_integer_argument("regexp_count", arguments, 2)?.unwrap_or(1);
    let flags = optional_text_argument("regexp_count", arguments, 3)?.unwrap_or_default();
    if start < 1 {
        return Err(CassieError::InvalidParameterValue(
            "regexp_count start must be greater than zero".into(),
        ));
    }
    check_interruption(controls)?;
    let regex = compiler::compile(pattern, flags, controls)?;
    let longest_regex = if extract::prefers_shortest(pattern, flags) {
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
    let start = usize::try_from(start - 1).unwrap_or(usize::MAX);
    let byte_start = if let Some((byte, _)) = input.char_indices().nth(start) {
        byte
    } else if start == input.chars().count() {
        input.len()
    } else {
        return Ok(Value::Int64(0));
    };
    let mut count = 0_i32;
    let mut search_start = byte_start;
    loop {
        check_interruption(controls)?;
        let Some(matched) = find_preferred(
            &regex,
            longest_regex.as_ref(),
            input,
            search_start,
            controls,
        )?
        else {
            break;
        };
        increment_match_count(&mut count)?;
        search_start = if matched.is_empty() {
            let Some(character) = input[matched.end()..].chars().next() else {
                break;
            };
            matched.end() + character.len_utf8()
        } else {
            matched.end()
        };
    }
    check_interruption(controls)?;
    Ok(Value::Int64(i64::from(count)))
}

fn regexp_replace(
    arguments: &[Value],
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    if arguments.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(Value::Null);
    }
    let input = text_argument("regexp_replace", arguments, 0)?;
    let pattern = text_argument("regexp_replace", arguments, 1)?;
    let replacement = text_argument("regexp_replace", arguments, 2)?;
    let (start, occurrence, flags, global_default) = match arguments {
        [_, _, _] => (1, 1, "", false),
        [_, _, _, Value::String(flags)] => (1, 1, flags.as_str(), true),
        [_, _, _, Value::Int64(start)] => (*start, 1, "", false),
        [_, _, _, Value::Int64(start), Value::Int64(occurrence)] => {
            (*start, *occurrence, "", false)
        }
        [_, _, _, Value::Int64(start), Value::Int64(occurrence), Value::String(flags)] => {
            (*start, *occurrence, flags.as_str(), false)
        }
        _ => {
            return Err(CassieError::Execution(
                "function regexp_replace has no matching argument signature".into(),
            ));
        }
    };
    if start < 1 {
        return Err(CassieError::InvalidParameterValue(
            "regexp_replace start must be greater than zero".into(),
        ));
    }
    if occurrence < 0 {
        return Err(CassieError::InvalidParameterValue(
            "regexp_replace occurrence must not be negative".into(),
        ));
    }

    check_interruption(controls)?;
    let (leftmost, longest, global_flag) = compiler::compile_for_replace(pattern, flags, controls)?;
    let preferred = (!extract::prefers_shortest(pattern, flags)).then_some(&longest);
    check_interruption(controls)?;
    let Some(start_byte) = character_start(input, start, controls)? else {
        return copy_input(input, controls);
    };
    let replace_all = occurrence == 0 || global_default && global_flag;
    let occurrence = usize::try_from(occurrence).unwrap_or(usize::MAX);
    let matches = ReplacementWalk {
        input,
        leftmost: &leftmost,
        longest: preferred,
        start: start_byte,
        occurrence,
        replace_all,
        controls,
    };
    let mut check = || check_interruption(controls);

    let mut output_length = 0_usize;
    let cursor = matches.walk(&mut check, |captures, unmatched| {
        output_length = output_length
            .checked_add(unmatched.len())
            .ok_or_else(|| resource_limit("regexp_replace output size overflow"))?;
        output_length = output_length
            .checked_add(replacement_length(replacement, captures, controls)?)
            .ok_or_else(|| resource_limit("regexp_replace output size overflow"))?;
        Ok(())
    })?;
    output_length = output_length
        .checked_add(input.len() - cursor)
        .ok_or_else(|| resource_limit("regexp_replace output size overflow"))?;
    let _memory = reserve_output(controls, output_length)?;
    let mut output = output_string(output_length)?;
    let cursor = matches.walk(&mut check, |captures, unmatched| {
        check_interruption(controls)?;
        output.push_str(&input[unmatched]);
        append_replacement(&mut output, replacement, input, captures, controls)
    })?;
    output.push_str(&input[cursor..]);
    check_interruption(controls)?;
    Ok(Value::String(output))
}

fn increment_match_count(count: &mut i32) -> Result<(), CassieError> {
    *count = count
        .checked_add(1)
        .ok_or_else(|| CassieError::Execution("integer out of range".into()))?;
    Ok(())
}

/// Finds the first match, which is the shortest one without `longest`.
fn find_preferred(
    leftmost: &Regex,
    longest: Option<&Regex>,
    input: &str,
    search_start: usize,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<Match>, CassieError> {
    let Some(first) =
        leftmost.find(Input::new(input).range(search_start..input.len()), controls)?
    else {
        return Ok(None);
    };
    longest.unwrap_or(leftmost).find(
        Input::new(input)
            .range(first.start()..input.len())
            .anchored(Anchored::Yes)
            .earliest(longest.is_none()),
        controls,
    )
}

struct ReplacementWalk<'a> {
    input: &'a str,
    leftmost: &'a Regex,
    /// Absent when the pattern prefers the shortest match.
    longest: Option<&'a Regex>,
    start: usize,
    occurrence: usize,
    replace_all: bool,
    controls: Option<&'a QueryExecutionControls>,
}

impl ReplacementWalk<'_> {
    fn walk(
        &self,
        check: &mut impl FnMut() -> Result<(), CassieError>,
        mut visit: impl FnMut(&Captures, std::ops::Range<usize>) -> Result<(), CassieError>,
    ) -> Result<usize, CassieError> {
        let mut captures = self
            .longest
            .unwrap_or(self.leftmost)
            .create_captures(self.controls)?;
        let mut search_start = self.start;
        let mut output_cursor = 0_usize;
        let mut found = 0_usize;
        loop {
            check()?;
            let Some(matched) = find_preferred_captures(
                self.leftmost,
                self.longest,
                self.input,
                search_start,
                &mut captures,
                self.controls,
            )?
            else {
                break;
            };
            found = found
                .checked_add(1)
                .ok_or_else(|| resource_limit("regexp_replace match count overflow"))?;
            if self.replace_all || found == self.occurrence {
                visit(&captures, output_cursor..matched.start())?;
                output_cursor = matched.end();
                if !self.replace_all {
                    break;
                }
            }
            let Some(next_start) = advance_after_match(self.input, matched) else {
                break;
            };
            search_start = next_start;
        }
        Ok(output_cursor)
    }
}

/// [`find_preferred`] with the groups of the match.
fn find_preferred_captures(
    leftmost: &Regex,
    longest: Option<&Regex>,
    input: &str,
    search_start: usize,
    captures: &mut Captures,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<Match>, CassieError> {
    let Some(first) =
        leftmost.find(Input::new(input).range(search_start..input.len()), controls)?
    else {
        return Ok(None);
    };
    longest.unwrap_or(leftmost).search_captures(
        &Input::new(input)
            .range(first.start()..input.len())
            .anchored(Anchored::Yes)
            .earliest(longest.is_none()),
        captures,
        controls,
    )?;
    Ok(captures.get_match())
}

fn advance_after_match(input: &str, matched: Match) -> Option<usize> {
    if matched.end() > matched.start() {
        Some(matched.end())
    } else {
        input[matched.end()..]
            .chars()
            .next()
            .map(|character| matched.end() + character.len_utf8())
    }
}

fn character_start(
    input: &str,
    start: i64,
    controls: Option<&QueryExecutionControls>,
) -> Result<Option<usize>, CassieError> {
    let requested = usize::try_from(start - 1).unwrap_or(usize::MAX);
    let mut character_count = 0_usize;
    for (byte, _) in input.char_indices() {
        if character_count.is_multiple_of(1024) {
            check_interruption(controls)?;
        }
        if character_count == requested {
            return Ok(Some(byte));
        }
        character_count += 1;
    }
    check_interruption(controls)?;
    Ok((character_count == requested).then_some(input.len()))
}

fn replacement_length(
    replacement: &str,
    captures: &Captures,
    controls: Option<&QueryExecutionControls>,
) -> Result<usize, CassieError> {
    let mut length = 0_usize;
    let mut offset = 0_usize;
    let mut steps = 0_usize;
    while offset < replacement.len() {
        if steps.is_multiple_of(1024) {
            check_interruption(controls)?;
        }
        steps += 1;
        if replacement.as_bytes()[offset] != b'\\' {
            let character = replacement[offset..]
                .chars()
                .next()
                .expect("offset remains within replacement");
            offset += character.len_utf8();
            length = checked_output_length(length, character.len_utf8())?;
            continue;
        }
        offset += 1;
        let Some(character) = replacement[offset..].chars().next() else {
            length = checked_output_length(length, 1)?;
            break;
        };
        offset += character.len_utf8();
        let added = match character {
            '1'..='9' => captures
                .get_group(replacement_group_index(character))
                .map_or(0, |span| span.end - span.start),
            '&' => captures
                .get_match()
                .map_or(0, |matched| matched.end() - matched.start()),
            '\\' => 1,
            _ => 1 + character.len_utf8(),
        };
        length = checked_output_length(length, added)?;
    }
    Ok(length)
}

fn append_replacement(
    output: &mut String,
    replacement: &str,
    input: &str,
    captures: &Captures,
    controls: Option<&QueryExecutionControls>,
) -> Result<(), CassieError> {
    let mut offset = 0_usize;
    let mut steps = 0_usize;
    while offset < replacement.len() {
        if steps.is_multiple_of(1024) {
            check_interruption(controls)?;
        }
        steps += 1;
        if replacement.as_bytes()[offset] != b'\\' {
            let character = replacement[offset..]
                .chars()
                .next()
                .expect("offset remains within replacement");
            output.push(character);
            offset += character.len_utf8();
            continue;
        }
        offset += 1;
        let Some(character) = replacement[offset..].chars().next() else {
            output.push('\\');
            break;
        };
        offset += character.len_utf8();
        match character {
            '1'..='9' => {
                if let Some(span) = captures.get_group(replacement_group_index(character)) {
                    output.push_str(&input[span.start..span.end]);
                }
            }
            '&' => {
                if let Some(matched) = captures.get_match() {
                    output.push_str(&input[matched.start()..matched.end()]);
                }
            }
            '\\' => output.push('\\'),
            _ => {
                output.push('\\');
                output.push(character);
            }
        }
    }
    Ok(())
}

fn replacement_group_index(character: char) -> usize {
    usize::try_from(u32::from(character) - u32::from('0'))
        .expect("single-digit capture group index fits usize")
}

fn checked_output_length(length: usize, addition: usize) -> Result<usize, CassieError> {
    length
        .checked_add(addition)
        .ok_or_else(|| resource_limit("regexp_replace output size overflow"))
}

fn copy_input(
    input: &str,
    controls: Option<&QueryExecutionControls>,
) -> Result<Value, CassieError> {
    check_interruption(controls)?;
    let _memory = reserve_output(controls, input.len())?;
    let mut output = output_string(input.len())?;
    output.push_str(input);
    check_interruption(controls)?;
    Ok(Value::String(output))
}

fn reserve_output(
    controls: Option<&QueryExecutionControls>,
    bytes: usize,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    controls
        .map(|controls| controls.reserve_query_memory(bytes))
        .transpose()
}

fn output_string(capacity: usize) -> Result<String, CassieError> {
    let mut output = String::new();
    output.try_reserve_exact(capacity).map_err(|error| {
        CassieError::ResourceLimit(format!("unable to allocate regexp_replace output: {error}"))
    })?;
    Ok(output)
}

/// Builds the resource-limit error used by bounded pattern work.
#[must_use]
pub fn resource_limit(message: &str) -> CassieError {
    CassieError::ResourceLimit(message.to_owned())
}

fn text_argument<'a>(
    function: &str,
    arguments: &'a [Value],
    index: usize,
) -> Result<&'a str, CassieError> {
    match arguments.get(index) {
        Some(Value::String(value)) => Ok(value),
        _ => Err(CassieError::Execution(format!(
            "function {function}(integer) does not exist"
        ))),
    }
}

fn optional_text_argument<'a>(
    function: &str,
    arguments: &'a [Value],
    index: usize,
) -> Result<Option<&'a str>, CassieError> {
    arguments
        .get(index)
        .map(|value| match value {
            Value::String(value) => Ok(value.as_str()),
            _ => Err(CassieError::Execution(format!(
                "function {function}(integer) does not exist"
            ))),
        })
        .transpose()
}

fn optional_integer_argument(
    function: &str,
    arguments: &[Value],
    index: usize,
) -> Result<Option<i64>, CassieError> {
    arguments
        .get(index)
        .map(|value| match value {
            Value::Int64(value) => Ok(*value),
            _ => Err(CassieError::Execution(format!(
                "function {function}(text, text, integer) does not exist"
            ))),
        })
        .transpose()
}

/// Checks query cancellation and deadlines when controls are present.
///
/// # Errors
///
/// Returns the cancellation or deadline error when the query was interrupted.
pub fn check_interruption(controls: Option<&QueryExecutionControls>) -> Result<(), CassieError> {
    if let Some(controls) = controls {
        controls.check_interruption()?;
    }
    Ok(())
}

fn regex_search_completed(
    controls: Option<&QueryExecutionControls>,
    matched: bool,
) -> Result<(), CassieError> {
    if let Some(controls) = controls {
        controls.regex_search_completed(matched)?;
    }
    Ok(())
}

fn invalid_regular_expression(message: &str) -> CassieError {
    CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
        "2201B",
        format!("invalid regular expression: {message}"),
    )))
}

#[cfg(test)]
mod tests {
    use super::{
        find_preferred, increment_match_count, regexp_count, regexp_like, regexp_replace,
        ReplacementWalk,
    };
    use cassie_core::types::Value;
    use cassie_runtime::controls::QueryCancellationHandle;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;
    use regex_automata::MatchKind;

    fn compile(pattern: &str, flags: &str) -> Result<super::Regex, CassieError> {
        super::compiler::compile(pattern, flags, None)
    }

    fn compile_with_match_kind(
        pattern: &str,
        flags: &str,
        kind: Option<MatchKind>,
    ) -> Result<super::Regex, CassieError> {
        super::compiler::compile_with_match_kind(pattern, flags, kind, None)
    }

    fn canceled_controls() -> (QueryExecutionControls, QueryCancellationHandle) {
        let cancellation = QueryCancellationHandle::new();
        let controls = QueryExecutionControls::with_cancellation(
            cassie_runtime::controls::ExecutionSettings::default(),
            std::time::Instant::now(),
            cancellation.clone(),
        );
        (controls, cancellation)
    }

    #[test]
    fn should_reject_regex_automata_outside_the_query_memory_budget() {
        // Arrange
        let limits = cassie_runtime::controls::ExecutionSettings {
            query_memory_budget_bytes: 1,
            ..cassie_runtime::controls::ExecutionSettings::default()
        };
        let controls = QueryExecutionControls::from_limits(limits, std::time::Instant::now());
        let arguments = [Value::String("x".into()), Value::String("x".into())];

        // Act
        let result = regexp_like(&arguments, Some(&controls));

        // Assert
        assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_find_preferred_alternatives_at_each_search_position() {
        // Arrange
        let input = "aaa";
        let leftmost = compile("a|aa", "").expect("leftmost regex compiles");
        let longest = compile_with_match_kind("a|aa", "", Some(MatchKind::All))
            .expect("longest regex compiles");

        // Act
        let first = find_preferred(&leftmost, Some(&longest), input, 0, None)
            .expect("search succeeds")
            .expect("first match");
        let second = find_preferred(&leftmost, Some(&longest), input, first.end(), None)
            .expect("search succeeds")
            .expect("second match");

        // Assert
        assert_eq!(second.start()..second.end(), 2..3);
    }

    #[test]
    fn should_preserve_regex_input_nesting_admission_after_class_rewrite() {
        // Arrange
        let depths = [140, 249, 250, 251];

        // Act
        let observations = depths.map(|depth| {
            let pattern = format!("{}a{}", "[^".repeat(depth), "]".repeat(depth));
            (
                compile(&pattern, "w").and_then(|regex| regex.is_match("b", None)),
                compile(&pattern, "n").and_then(|regex| regex.is_match("b", None)),
            )
        });

        // Assert
        for (depth, (ordinary, corrected)) in depths.into_iter().zip(observations) {
            if depth <= 250 {
                assert_eq!(
                    corrected.expect("generated wrappers preserve admitted nesting"),
                    ordinary.expect("original pattern fits the backend nesting limit"),
                    "depth {depth}"
                );
            } else {
                for result in [ordinary, corrected] {
                    assert!(
                        matches!(result, Err(CassieError::Diagnostic(ref error)) if error.sql_state == "2201B"),
                        "original input beyond the backend nesting limit remains rejected: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn should_report_22003_when_regexp_count_would_exceed_int4() {
        // Arrange
        let mut count = i32::MAX - 1;

        // Act
        increment_match_count(&mut count).expect("last valid INT4 count");
        let error = increment_match_count(&mut count).expect_err("INT4 overflow");

        // Assert
        assert_eq!(count, i32::MAX);
        assert_eq!(error.descriptor().sql_state, "22003");
    }

    #[test]
    fn should_stop_regexp_like_before_compiling_when_query_is_canceled() {
        // Arrange
        let (controls, cancellation) = canceled_controls();
        cancellation.cancel();
        let arguments = [
            Value::String("value".to_owned()),
            Value::String("(".to_owned()),
        ];

        // Act
        let error = regexp_like(&arguments, Some(&controls)).expect_err("query is canceled");

        // Assert
        assert_eq!(error.descriptor().sql_state, "57014");
    }

    #[test]
    fn should_report_the_completed_regex_match_before_active_cancellation() {
        // Arrange
        let cases = [
            ("b", true),
            ("z", false),
            ("(?=b)b", true),
            (r"(b)\1", false),
        ];

        for (pattern, expected) in cases {
            let (guard, selected, resume) =
                cassie_runtime::controls::test_pause::regex::pause_next_query_after_regex_search();
            let (controls, cancellation) = canceled_controls();
            drop(guard);
            let arguments = [
                Value::String("abc".to_owned()),
                Value::String(pattern.to_owned()),
            ];
            let worker = std::thread::spawn(move || regexp_like(&arguments, Some(&controls)));

            // Act
            let matched = selected
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("target regex finishes its search");
            cancellation.cancel();
            resume.send(()).expect("resume after completed match");
            let error = worker
                .join()
                .expect("regex worker")
                .expect_err("active cancellation precedes publication");

            // Assert
            assert_eq!(matched, expected, "pattern {pattern}");
            assert_eq!(error.descriptor().sql_state, "57014");
        }
    }

    #[test]
    fn should_stop_regexp_count_before_compiling_when_query_is_canceled() {
        // Arrange
        let (controls, cancellation) = canceled_controls();
        cancellation.cancel();
        let arguments = [
            Value::String("value".to_owned()),
            Value::String("(".to_owned()),
        ];

        // Act
        let error = regexp_count(&arguments, Some(&controls)).expect_err("query is canceled");

        // Assert
        assert_eq!(error.descriptor().sql_state, "57014");
    }

    #[test]
    fn should_stop_regexp_replace_when_cancellation_arrives_during_match_iteration() {
        // Arrange
        let leftmost = compile("a", "").expect("leftmost regex compiles");
        let longest =
            compile_with_match_kind("a", "", Some(MatchKind::All)).expect("longest regex compiles");
        let mut checks = 0;
        let mut check = || {
            checks += 1;
            if checks == 3 {
                Err(CassieError::QueryCanceled)
            } else {
                Ok(())
            }
        };

        let matches = ReplacementWalk {
            input: "aaaa",
            leftmost: &leftmost,
            longest: Some(&longest),
            start: 0,
            occurrence: 0,
            replace_all: true,
            controls: None,
        };

        // Act
        let error = matches
            .walk(&mut check, |_, _| Ok(()))
            .expect_err("cancellation during iteration is observed");

        // Assert
        assert_eq!(error.descriptor().sql_state, "57014");
    }

    #[test]
    fn should_stop_regexp_replace_before_compiling_when_query_is_canceled() {
        // Arrange
        let (controls, cancellation) = canceled_controls();
        cancellation.cancel();
        let arguments = [
            Value::String("value".to_owned()),
            Value::String("(".to_owned()),
            Value::String("replacement".to_owned()),
        ];

        // Act
        let error = regexp_replace(&arguments, Some(&controls)).expect_err("query is canceled");

        // Assert
        assert_eq!(error.descriptor().sql_state, "57014");
    }
}
