//! Checked selection of borrowed spans from a syntax-validated raw document.
use crate::executor::filter::binary_expr::JsonOperator;
use cassie_runtime::accounted::compact_json::{
    self, OwnedJsonText, Progress as SinkProgress, Sink,
};
use cassie_runtime::accounted::json_arena::raw_decode;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

use super::{object, render, scan, scan_observing, Progress};

#[cfg(test)]
#[path = "json_extract_raw_tests.rs"]
mod tests;

#[cfg(test)]
thread_local! {
    static CANCEL_FUNCTION_SCAN: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
    static CANCEL_FUNCTION_COPY: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(in crate::executor::filter) fn cancel_function_scan_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    CANCEL_FUNCTION_SCAN.with(|slot| *slot.borrow_mut() = Some(handle));
}
#[cfg(test)]
pub(in crate::executor::filter) fn cancel_function_copy_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    CANCEL_FUNCTION_COPY.with(|slot| *slot.borrow_mut() = Some(handle));
}
#[cfg(test)]
fn function_scan_progress(progress: Progress) {
    if matches!(progress, Progress::Input) {
        CANCEL_FUNCTION_SCAN.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
    }
}
#[cfg(not(test))]
fn function_scan_progress(_: Progress) {}
#[cfg(test)]
fn function_copy_progress(progress: SinkProgress) {
    if matches!(progress, SinkProgress::Copy) {
        CANCEL_FUNCTION_COPY.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
    }
}
#[cfg(not(test))]
fn function_copy_progress(_: SinkProgress) {}

pub(in crate::executor::filter) fn evaluate_function_path(
    document: &str,
    segments: &[crate::types::Value],
    as_text: bool,
    jsonb: bool,
    controls: &QueryExecutionControls,
    owner: &crate::executor::filter::EvaluationMemory,
) -> Result<crate::executor::filter::ScalarValue, crate::executor::QueryError> {
    use crate::executor::filter::ScalarValue;
    let range = scan_observing(document, controls, function_scan_progress)
        .map_err(render::RenderError::from)
        .map_err(render::RenderError::into_query_error)?;
    let selected = follow(
        Document::Text(&document[range]),
        segments.len(),
        |index| {
            Ok(match &segments[index] {
                crate::types::Value::String(text) => Some(text.as_str()),
                _ => None,
            })
        },
        jsonb,
        controls,
    )?;
    let Some(Document::Text(value)) = selected else {
        return Ok(ScalarValue::Null);
    };
    let output = render_selected_observing(value, as_text, jsonb, controls, function_copy_progress)
        .map_err(render::RenderError::into_query_error)?;
    adopt_output(
        output,
        as_text,
        controls,
        owner,
        "JSON path owner uses a different query tracker",
    )
}

/// A document, or a part of one, that selectors are applied to.
#[derive(Clone, Copy)]
pub(crate) enum Document<'a> {
    Text(&'a str),
    Parsed(&'a serde_json::Value),
}

/// The part of a document that a selector names.
pub(crate) enum Selection<'a> {
    /// The selector does not apply to documents. Evaluation without controls reports why.
    Unsupported,
    Missing,
    Part(Document<'a>),
}

impl<'a> From<Option<Document<'a>>> for Selection<'a> {
    fn from(part: Option<Document<'a>>) -> Self {
        part.map_or(Self::Missing, Self::Part)
    }
}

impl Document<'_> {
    /// Validates the text of a document that comes from outside. Parsed ones are valid.
    fn validated(
        self,
        controls: &QueryExecutionControls,
    ) -> Result<Self, crate::executor::QueryError> {
        match self {
            Self::Parsed(_) => Ok(self),
            Self::Text(text) => {
                let range = scan(text, controls)
                    .map_err(render::RenderError::from)
                    .map_err(render::RenderError::into_query_error)?;
                Ok(Self::Text(&text[range]))
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Selector<'a> {
    Key(&'a str),
    Index(i64),
    Path(&'a str),
}

enum Output {
    Null,
    Text(OwnedJsonText),
}

pub(in crate::executor::filter) fn evaluate(
    document: &crate::executor::filter::ScalarValue,
    selector: &crate::executor::filter::ScalarValue,
    operator: JsonOperator,
    controls: &QueryExecutionControls,
    owner: &crate::executor::filter::EvaluationMemory,
) -> Result<Option<crate::executor::filter::ScalarValue>, crate::executor::QueryError> {
    use crate::executor::filter::ScalarValue;
    if matches!(document, ScalarValue::Null) || matches!(selector, ScalarValue::Null) {
        return Ok(Some(ScalarValue::Null));
    }
    let ScalarValue::Json(document) = document else {
        return Ok(None);
    };
    match select_part(Document::Text(document), selector, operator, controls)? {
        Selection::Unsupported => Ok(None),
        Selection::Missing => Ok(Some(ScalarValue::Null)),
        Selection::Part(part) => output(part, operator, controls, owner).map(Some),
    }
}

/// Applies the selector of one operator. Neither operand is NULL.
pub(in crate::executor::filter) fn select_part<'a>(
    document: Document<'a>,
    selector: &crate::executor::filter::ScalarValue,
    operator: JsonOperator,
    controls: &QueryExecutionControls,
) -> Result<Selection<'a>, crate::executor::QueryError> {
    use crate::executor::filter::ScalarValue;
    let selector = match selector {
        ScalarValue::Str(text) => ConstantSelector::Text(text),
        ScalarValue::Int(index) => ConstantSelector::Index(*index),
        ScalarValue::Json(text) if operator.path => ConstantSelector::Text(text),
        ScalarValue::Array(segments) if operator.path => {
            return select_array_path(document, segments.elements(), operator.jsonb, controls);
        }
        _ => return Ok(Selection::Unsupported),
    };
    select_constant(document, selector, operator, controls)
}

/// A selector that is known without evaluating an expression.
#[derive(Clone, Copy)]
pub(in crate::executor::filter) enum ConstantSelector<'a> {
    Text(&'a str),
    Index(i64),
}

/// [`select_part`] for a selector that the caller only borrows.
pub(in crate::executor::filter) fn select_constant<'a>(
    document: Document<'a>,
    selector: ConstantSelector<'_>,
    operator: JsonOperator,
    controls: &QueryExecutionControls,
) -> Result<Selection<'a>, crate::executor::QueryError> {
    let selector = match selector {
        ConstantSelector::Text(text) if operator.path => {
            return select_text_path(document, text, operator.jsonb, controls);
        }
        ConstantSelector::Index(_) if operator.path => return Ok(Selection::Unsupported),
        ConstantSelector::Text(key) => Selector::Key(key),
        ConstantSelector::Index(index) => Selector::Index(index),
    };
    let document = document.validated(controls)?;
    select_validated(document, selector, operator.jsonb, controls)
        .map(Selection::from)
        .map_err(render::RenderError::into_query_error)
}

/// Follows a path written as the text of a `TEXT[]`.
fn select_text_path<'a>(
    document: Document<'a>,
    text: &str,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Selection<'a>, crate::executor::QueryError> {
    let document = document.validated(controls)?;
    let parsed = match super::super::owned_path::parse(text, controls) {
        Ok(path) => path,
        Err(crate::executor::QueryError::Cassie(CassieError::ArrayInput(_))) => {
            return Ok(Selection::Unsupported)
        }
        Err(error) => return Err(error),
    };
    if let Some(path) = parsed {
        super::super::after_owned_path(controls)?;
        let values = path.values();
        let segment = |index: usize| Ok(values[index].as_deref());
        return follow(document, values.len(), segment, jsonb, controls).map(Selection::from);
    }
    if let Some(path) =
        cassie_runtime::accounted::json_arena::parse_text_array_candidate(text, controls)?
    {
        super::super::after_owned_path(controls)?;
        let segment = |index| path.get(index);
        return follow(document, path.len(), segment, jsonb, controls).map(Selection::from);
    }
    Ok(Selection::Unsupported)
}

fn select_array_path<'a>(
    document: Document<'a>,
    segments: &[crate::types::Value],
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Selection<'a>, crate::executor::QueryError> {
    use crate::types::Value;
    for value in segments {
        controls.check_interruption()?;
        if !matches!(value, Value::String(_) | Value::Null) {
            return Ok(Selection::Unsupported);
        }
    }
    let document = document.validated(controls)?;
    let segment = |index: usize| {
        Ok(match &segments[index] {
            Value::String(text) => Some(text.as_str()),
            _ => None,
        })
    };
    follow(document, segments.len(), segment, jsonb, controls).map(Selection::from)
}

fn follow<'a, 'b>(
    mut current: Document<'a>,
    length: usize,
    mut segment: impl FnMut(usize) -> Result<Option<&'b str>, CassieError>,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<Document<'a>>, crate::executor::QueryError> {
    for index in 0..length {
        controls.check_interruption()?;
        let Some(segment) = segment(index)? else {
            return Ok(None);
        };
        let Some(next) = select_validated(current, Selector::Path(segment), jsonb, controls)
            .map_err(render::RenderError::into_query_error)?
        else {
            return Ok(None);
        };
        current = next;
    }
    Ok(Some(current))
}

fn output(
    part: Document<'_>,
    operator: JsonOperator,
    controls: &QueryExecutionControls,
    owner: &crate::executor::filter::EvaluationMemory,
) -> Result<crate::executor::filter::ScalarValue, crate::executor::QueryError> {
    let output = match part {
        Document::Parsed(value) => {
            return render_part(value, operator.as_text, operator.jsonb, controls, owner)
        }
        Document::Text(text) => render_selected(text, operator.as_text, operator.jsonb, controls)
            .map_err(render::RenderError::into_query_error)?,
    };
    adopt_output(
        output,
        operator.as_text,
        controls,
        owner,
        "JSON extraction owner uses a different query tracker",
    )
}

/// The result for a selected part of a parsed document. Only this part becomes text, in the
/// spelling of JSONB when `canonical`.
pub(in crate::executor::filter) fn render_part(
    value: &serde_json::Value,
    as_text: bool,
    canonical: bool,
    controls: &QueryExecutionControls,
    owner: &crate::executor::filter::EvaluationMemory,
) -> Result<crate::executor::filter::ScalarValue, crate::executor::QueryError> {
    let output = match value {
        serde_json::Value::Null if as_text => Output::Null,
        serde_json::Value::String(text) if as_text => {
            let mut sink = Sink::for_arena(controls)?;
            sink.write(text, &mut |_| {})?;
            Output::Text(sink.finish_output())
        }
        _ => {
            let text = compact_json::serialize(value, controls)?;
            Output::Text(if canonical {
                render::render_value(text.as_str(), controls)
                    .map_err(render::RenderError::into_query_error)?
            } else {
                text
            })
        }
    };
    adopt_output(
        output,
        as_text,
        controls,
        owner,
        "JSON extraction owner uses a different query tracker",
    )
}

fn adopt_output(
    output: Output,
    as_text: bool,
    controls: &QueryExecutionControls,
    owner: &crate::executor::filter::EvaluationMemory,
    mismatch: &'static str,
) -> Result<crate::executor::filter::ScalarValue, crate::executor::QueryError> {
    use crate::executor::filter::ScalarValue;
    match output {
        Output::Null => Ok(ScalarValue::Null),
        Output::Text(output) => {
            let (text, memory) = output.into_parts();
            if !memory.belongs_to(controls) || !owner.belongs_to(controls) {
                drop(text);
                drop(memory);
                return Err(CassieError::ResourceLimit(mismatch.into()).into());
            }
            owner.adopt(memory);
            Ok(if as_text {
                ScalarValue::Str(text)
            } else {
                ScalarValue::Json(text)
            })
        }
    }
}

fn render_selected(
    raw: &str,
    as_text: bool,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Output, render::RenderError> {
    render_selected_observing(raw, as_text, jsonb, controls, |_| {})
}

fn render_selected_observing(
    raw: &str,
    as_text: bool,
    jsonb: bool,
    controls: &QueryExecutionControls,
    mut observe: impl FnMut(SinkProgress),
) -> Result<Output, render::RenderError> {
    if as_text && raw.starts_with('n') {
        return Ok(Output::Null);
    }
    if as_text && raw.starts_with('"') {
        let decoded =
            raw_decode::decode(raw, controls).map_err(|error| match error.into_control() {
                Ok(error) => render::RenderError::Control(error),
                Err(error) => render::RenderError::Path(crate::executor::QueryError::General(
                    error.to_string(),
                )),
            })?;
        let mut sink = Sink::for_arena(controls)?;
        sink.write(decoded.get(), &mut observe)?;
        return Ok(Output::Text(sink.finish_output()));
    }
    if jsonb {
        return render::render_value(raw, controls).map(Output::Text);
    }
    let mut sink = Sink::for_arena(controls)?;
    sink.write(raw, &mut observe)?;
    Ok(Output::Text(sink.finish_output()))
}

#[cfg(test)]
fn select<'a>(
    source: &'a str,
    selector: Selector<'_>,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<&'a str>, render::RenderError> {
    select_observing(source, selector, jsonb, controls, |_| {})
}

#[cfg(test)]
fn select_observing<'a>(
    source: &'a str,
    selector: Selector<'_>,
    jsonb: bool,
    controls: &QueryExecutionControls,
    observe: impl FnMut(Progress),
) -> Result<Option<&'a str>, render::RenderError> {
    let range = scan_observing(source, controls, observe)?;
    select_token(&source[range], selector, jsonb, controls)
}

fn select_validated<'a>(
    document: Document<'a>,
    selector: Selector<'_>,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<Document<'a>>, render::RenderError> {
    match document {
        Document::Text(token) => {
            Ok(select_token(token, selector, jsonb, controls)?.map(Document::Text))
        }
        Document::Parsed(value) => {
            Ok(select_value(value, selector, jsonb, controls)?.map(Document::Parsed))
        }
    }
}

/// [`select_token`] for a parsed document.
fn select_value<'a>(
    document: &'a serde_json::Value,
    selector: Selector<'_>,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<&'a serde_json::Value>, CassieError> {
    use serde_json::Value;
    controls.check_interruption()?;
    let (values, index) = match (document, selector) {
        (Value::Object(fields), Selector::Key(key) | Selector::Path(key)) => {
            return Ok(fields.get(key))
        }
        (Value::Array(values), Selector::Index(index)) => (values, index),
        (Value::Array(values), Selector::Path(index)) => match parse_index(index, controls)? {
            Some(index) => (values, i64::from(index)),
            None => return Ok(None),
        },
        (Value::Array(_) | Value::Object(_), _) => return Ok(None),
        (_, Selector::Index(0 | -1)) if jsonb => return Ok(Some(document)),
        _ => return Ok(None),
    };
    Ok(array_position(index, values.len()).and_then(|position| values.get(position)))
}

fn select_token<'a>(
    token: &'a str,
    selector: Selector<'_>,
    jsonb: bool,
    controls: &QueryExecutionControls,
) -> Result<Option<&'a str>, render::RenderError> {
    match (token.as_bytes().first(), selector) {
        (Some(b'{'), Selector::Key(key) | Selector::Path(key)) => {
            let fields = object::parse(token, controls)?;
            Ok(fields.last_value(key, controls)?)
        }
        (Some(b'['), Selector::Index(index)) => array_element(token, index, controls),
        (Some(b'['), Selector::Path(index)) => match parse_index(index, controls)? {
            Some(index) => array_element(token, i64::from(index), controls),
            None => Ok(None),
        },
        (Some(byte), Selector::Index(0 | -1)) if jsonb && *byte != b'{' && *byte != b'[' => {
            Ok(Some(token))
        }
        _ => Ok(None),
    }
}

fn array_element<'a>(
    source: &'a str,
    index: i64,
    controls: &QueryExecutionControls,
) -> Result<Option<&'a str>, render::RenderError> {
    let Some(target) = array_position(index, render::array_count(source, controls)?) else {
        return Ok(None);
    };
    let mut scanner = render::array_scanner(source, controls)?;
    let _consumed = scanner.next()?;
    for position in 0..=target {
        scanner.whitespace()?;
        if position > 0 {
            let _consumed = scanner.next()?;
        }
        let range = scanner.value_span()?;
        if position == target {
            return Ok(Some(&source[range]));
        }
    }
    Ok(None)
}

/// The position that `index` names in an array of `length`; negative ones count from its end.
fn array_position(index: i64, length: usize) -> Option<usize> {
    let position = if index < 0 {
        index.checked_add(i64::try_from(length).unwrap_or(i64::MAX))?
    } else {
        index
    };
    usize::try_from(position)
        .ok()
        .filter(|position| *position < length)
}

fn parse_index(text: &str, controls: &QueryExecutionControls) -> Result<Option<i32>, CassieError> {
    controls.check_interruption()?;
    let bytes = text.as_bytes();
    let mut cursor = 0;
    while matches!(
        bytes.get(cursor),
        Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c')
    ) {
        controls.check_interruption()?;
        cursor += 1;
    }
    let negative = match bytes.get(cursor) {
        Some(b'-') => {
            cursor += 1;
            true
        }
        Some(b'+') => {
            cursor += 1;
            false
        }
        _ => false,
    };
    let start = cursor;
    let mut value = 0_i64;
    let maximum = if negative {
        2_147_483_648
    } else {
        2_147_483_647
    };
    while let Some(byte) = bytes.get(cursor) {
        controls.check_interruption()?;
        if !byte.is_ascii_digit() {
            return Ok(None);
        }
        let Some(next) = value
            .checked_mul(10)
            .and_then(|n| n.checked_add(i64::from(*byte - b'0')))
            .filter(|n| *n <= maximum)
        else {
            return Ok(None);
        };
        value = next;
        cursor += 1;
    }
    if cursor == start {
        return Ok(None);
    }
    let signed = if negative { -value } else { value };
    Ok(i32::try_from(signed).ok())
}
