//! Capacity-coupled CSV COPY decoding for wire and embedded commands.

use super::CopyCsvOptions;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

#[cfg(test)]
#[path = "copy_csv_tests.rs"]
mod tests;

fn next_char(bytes: &[u8], offset: usize) -> Result<(char, usize), CassieError> {
    let first = bytes[offset];
    let length = if first < 0x80 {
        1
    } else if first < 0xe0 {
        2
    } else if first < 0xf0 {
        3
    } else {
        4
    };
    let end = offset
        .checked_add(length)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| CassieError::Parse("COPY payload must be UTF-8".into()))?;
    let text = std::str::from_utf8(&bytes[offset..end])
        .map_err(|_| CassieError::Parse("COPY payload must be UTF-8".into()))?;
    Ok((text.chars().next().expect("nonempty UTF-8 character"), end))
}

/// Inside a quoted field the escape character makes the quote or escape
/// character that follows it literal.
fn is_quote_or_escape(character: char, options: CopyCsvOptions<'_>) -> bool {
    character == options.quote || character == options.escape
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnding {
    Lf,
    Crlf,
    Cr,
}

fn unquoted_error(what: &str, hint: &str) -> CassieError {
    cassie_runtime::DiagnosticError::new("22P04", format!("unquoted {what} found in data"))
        .with_hint(format!("Use quoted CSV field to represent {hint}."))
        .into()
}

/// Length and style of the record terminator at `index`. As in PostgreSQL the
/// first terminator fixes the payload's style and any other unquoted newline
/// or carriage return afterwards is an error.
fn terminator_at(
    payload: &[u8],
    index: usize,
    ending: Option<LineEnding>,
) -> Result<(usize, LineEnding), CassieError> {
    if payload[index] == b'\n' {
        return match ending {
            None | Some(LineEnding::Lf) => Ok((1, LineEnding::Lf)),
            Some(_) => Err(unquoted_error("newline", "newline")),
        };
    }
    let crlf = payload.get(index + 1) == Some(&b'\n');
    match ending {
        None | Some(LineEnding::Crlf) if crlf => Ok((2, LineEnding::Crlf)),
        None | Some(LineEnding::Cr) => Ok((1, LineEnding::Cr)),
        Some(_) => Err(unquoted_error("carriage return", "carriage return")),
    }
}

type ParsedCsvRows = (Vec<Vec<Option<String>>>, QueryMemoryReservation);

#[doc(hidden)]
pub fn parse_csv_payload(
    payload: &[u8],
    options: CopyCsvOptions<'_>,
    empty_unquoted_is_null: bool,
    controls: &QueryExecutionControls,
) -> Result<ParsedCsvRows, CassieError> {
    super::copy_decode::validate_payload_utf8(payload, controls)?;
    let mut memory = controls.reserve_query_memory(0)?;
    let mut row_memory = controls.reserve_query_memory(0)?;
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut start = 0;
    let mut index = 0;
    let mut next_check = 0;
    let mut in_quotes = false;
    let mut quoted = false;
    let mut started = false;
    let mut ending = None;
    while index < payload.len() {
        if index >= next_check {
            controls.check_interruption()?;
            next_check = index.saturating_add(4096);
        }
        let (character, next) = next_char(payload, index)?;
        let escaped_quote = in_quotes
            && character == options.escape
            && next < payload.len()
            && is_quote_or_escape(next_char(payload, next)?.0, options);
        if escaped_quote {
            index = next_char(payload, next)?.1;
            continue;
        }
        if character == options.quote {
            in_quotes = !in_quotes;
            quoted = true;
            started = true;
            index = next;
            continue;
        }
        let delimiter = character == options.delimiter && !in_quotes;
        let newline = (character == '\n' || character == '\r') && !in_quotes;
        let terminator = if newline {
            Some(terminator_at(payload, index, ending)?)
        } else {
            None
        };
        if delimiter || newline {
            push_field(
                &mut row,
                &mut row_memory,
                &payload[start..index],
                quoted,
                options,
                empty_unquoted_is_null,
                controls,
            )?;
            index = next;
            if let Some((length, style)) = terminator {
                index = index - 1 + length;
                ending = Some(style);
            }
            start = index;
            quoted = false;
            started = false;
            if newline {
                super::copy_decode::grow_text_vec(&mut rows, &mut memory, controls)?;
                rows.push(std::mem::take(&mut row));
                memory.absorb(row_memory);
                row_memory = controls.reserve_query_memory(0)?;
            }
        } else {
            started = true;
            index = next;
        }
    }
    if in_quotes {
        return Err(
            cassie_runtime::DiagnosticError::new("22P04", "unterminated CSV quoted field").into(),
        );
    }
    if started || !row.is_empty() {
        push_field(
            &mut row,
            &mut row_memory,
            &payload[start..],
            quoted,
            options,
            empty_unquoted_is_null,
            controls,
        )?;
        super::copy_decode::grow_text_vec(&mut rows, &mut memory, controls)?;
        rows.push(row);
        memory.absorb(row_memory);
    }
    Ok((rows, memory))
}

fn push_field(
    row: &mut Vec<Option<String>>,
    memory: &mut QueryMemoryReservation,
    raw: &[u8],
    quoted: bool,
    options: CopyCsvOptions<'_>,
    empty_unquoted_is_null: bool,
    controls: &QueryExecutionControls,
) -> Result<(), CassieError> {
    super::copy_decode::grow_text_vec(row, memory, controls)?;
    let field_memory = controls.reserve_query_memory(raw.len())?;
    let mut field = String::new();
    field
        .try_reserve_exact(raw.len())
        .map_err(|error| cassie_runtime::memory::owned::allocation_error(&error))?;
    if field.capacity() > raw.len() {
        return Err(CassieError::ResourceLimit(
            "allocator exceeded admitted COPY CSV field capacity".into(),
        ));
    }
    let mut index = 0;
    let mut next_check = 0;
    let mut in_quotes = false;
    while index < raw.len() {
        if index >= next_check {
            controls.check_interruption()?;
            next_check = index.saturating_add(4096);
        }
        let (character, next) = next_char(raw, index)?;
        if in_quotes
            && character == options.escape
            && next < raw.len()
            && is_quote_or_escape(next_char(raw, next)?.0, options)
        {
            let (literal, after) = next_char(raw, next)?;
            field.push(literal);
            index = after;
        } else if character == options.quote {
            in_quotes = !in_quotes;
            index = next;
        } else {
            field.push(character);
            index = next;
        }
    }
    let mut marker_match = field.len() == options.null_marker.len();
    if marker_match {
        for (left, right) in field
            .as_bytes()
            .chunks(4096)
            .zip(options.null_marker.as_bytes().chunks(4096))
        {
            controls.check_interruption()?;
            if left != right {
                marker_match = false;
                break;
            }
        }
    }
    let empty_match = empty_unquoted_is_null && field.is_empty() && !quoted;
    let null = if quoted {
        marker_match && options.force_null.contains(&row.len())
    } else {
        (marker_match || empty_match) && !options.force_not_null.contains(&row.len())
    };
    if null {
        drop(field);
        drop(field_memory);
        row.push(None);
    } else {
        memory.absorb(field_memory);
        row.push(Some(field));
    }
    Ok(())
}
