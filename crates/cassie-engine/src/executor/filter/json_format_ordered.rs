//! Ordered SQL JSON formatting over checked literal tokens.
use crate::config::CassieRuntimeLimits;
use crate::executor::QueryError;
use crate::runtime::accounted::compact_json::Sink;
use crate::runtime::accounted::json_arena::raw_decode::{self, RawPosition};
use crate::runtime::accounted::Accounted;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;

use super::{scan, Progress, ScanError, Scanner};

#[derive(Clone, Copy)]
pub(in crate::executor::filter) enum Format {
    Pretty,
    StripNulls { arrays: bool },
}

pub(in crate::executor::filter) fn format(
    text: &str,
    format: Format,
    controls: Option<&QueryExecutionControls>,
) -> Result<String, QueryError> {
    let fallback;
    let controls = if let Some(controls) = controls {
        controls
    } else {
        fallback = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: usize::MAX,
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            std::time::Instant::now(),
        );
        &fallback
    };
    // Validate the full input before the formatter starts consuming separators.
    // Object names stay literal, including names used internally by Serde.
    scan(text, controls).map_err(scan_error)?;
    let mut output = Formatter {
        text,
        format,
        scanner: Scanner {
            input: text.as_bytes(),
            position: 0,
            line: 1,
            column: 0,
            controls,
            observe: |_| {},
        },
        sink: Sink::for_arena(controls)?,
        frames: Vec::new(),
        frame_memory: controls.reserve_query_memory(0)?,
    };
    output.value()?;
    while let Some(frame) = output.frames.last().copied() {
        output.next_member(frame)?;
    }
    Ok(output.sink.finish_output().into_parts().0)
}

#[derive(Clone, Copy)]
enum Container {
    Array,
    Object,
}

#[derive(Clone, Copy)]
struct Frame {
    container: Container,
    emitted: bool,
}

struct Formatter<'a> {
    text: &'a str,
    format: Format,
    scanner: Scanner<'a, fn(Progress)>,
    sink: Sink<'a>,
    frames: Vec<Frame>,
    frame_memory: QueryMemoryReservation,
}

impl Formatter<'_> {
    fn value(&mut self) -> Result<(), QueryError> {
        self.scanner.whitespace().map_err(scan_error)?;
        let (container, opening) = match self.scanner.peek() {
            Some(b'{') => (Container::Object, "{"),
            Some(b'[') => (Container::Array, "["),
            _ => {
                let span = self.scanner.value_span().map_err(scan_error)?;
                self.sink.write(&self.text[span], &mut |_| {})?;
                return Ok(());
            }
        };
        let _ = self.scanner.next().map_err(scan_error)?;
        self.sink.write(opening, &mut |_| {})?;
        grow_vec(&mut self.frames, 1, &mut self.frame_memory)?;
        self.frames.push(Frame {
            container,
            emitted: false,
        });
        Ok(())
    }

    fn next_member(&mut self, frame: Frame) -> Result<(), QueryError> {
        self.scanner.whitespace().map_err(scan_error)?;
        let (closing_byte, closing) = match frame.container {
            Container::Array => (b']', "]"),
            Container::Object => (b'}', "}"),
        };
        if self.scanner.peek() == Some(closing_byte) {
            let _ = self.scanner.next().map_err(scan_error)?;
            let _ = self.frames.pop();
            if frame.emitted {
                self.indent()?;
            }
            self.sink.write(closing, &mut |_| {})?;
            return Ok(());
        }
        if self.scanner.peek() == Some(b',') {
            let _ = self.scanner.next().map_err(scan_error)?;
            self.scanner.whitespace().map_err(scan_error)?;
        }
        let key = match frame.container {
            Container::Object => Some(self.key()?),
            Container::Array => None,
        };
        let strip = matches!(
            (self.format, frame.container),
            (Format::StripNulls { .. }, Container::Object)
                | (Format::StripNulls { arrays: true }, Container::Array)
        );
        if strip && self.scanner.peek() == Some(b'n') {
            self.scanner.literal(b"null").map_err(scan_error)?;
            return Ok(());
        }
        if frame.emitted {
            self.sink.write(",", &mut |_| {})?;
        }
        self.indent()?;
        if let Some(key) = key {
            self.sink.quoted(key.get(), &mut |_| {})?;
            let colon = if matches!(self.format, Format::Pretty) {
                ": "
            } else {
                ":"
            };
            self.sink.write(colon, &mut |_| {})?;
        }
        self.frames.last_mut().expect("current container").emitted = true;
        self.value()
    }

    fn key(&mut self) -> Result<Accounted<String>, QueryError> {
        let position = RawPosition {
            offset: self.scanner.position,
            line: self.scanner.line,
            column: self.scanner.column,
        };
        let key =
            raw_decode::decode_at(self.text, position, self.scanner.controls).map_err(|error| {
                match error.into_control() {
                    Ok(control) => control.into(),
                    Err(error) => invalid_document(&error),
                }
            })?;
        self.scanner.string().map_err(scan_error)?;
        self.scanner.whitespace().map_err(scan_error)?;
        let _ = self.scanner.next().map_err(scan_error)?;
        self.scanner.whitespace().map_err(scan_error)?;
        Ok(key)
    }

    fn indent(&mut self) -> Result<(), QueryError> {
        if matches!(self.format, Format::Pretty) {
            self.sink.write("\n", &mut |_| {})?;
            for _ in &self.frames {
                self.sink.write("    ", &mut |_| {})?;
            }
        }
        Ok(())
    }
}

fn scan_error(error: ScanError) -> QueryError {
    match error {
        ScanError::Control(error) => error.into(),
        syntax @ ScanError::Syntax { .. } => invalid_document(&syntax),
    }
}

fn invalid_document(error: &impl std::fmt::Display) -> QueryError {
    QueryError::General(format!("invalid JSON document: {error}"))
}
