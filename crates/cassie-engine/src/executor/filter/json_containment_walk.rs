//! Iterative containment: each live parser frame owns its admitted workspace.

use std::collections::{btree_map, BTreeMap};

use serde_json::value::RawValue;

use super::{json_document, kind_text, JsonKind, QueryError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};
use cassie_runtime::CassieError;

#[cfg(test)]
thread_local! {
    static CANCEL_AFTER_PAIR: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn cancel_after_pair_once(handle: cassie_runtime::controls::QueryCancellationHandle) {
    CANCEL_AFTER_PAIR.with(|slot| *slot.borrow_mut() = Some(handle));
}

use cassie_expressions::json::containment_number as numbers;
#[cfg(test)]
pub(super) use numbers::{cancel_after_number_compare_once, cancel_after_number_format_once};

#[cfg(test)]
thread_local! {
    static CANCEL_AFTER_STRING_COPY: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
    static CANCEL_AFTER_STRING_COMPARE: std::cell::RefCell<Option<cassie_runtime::controls::QueryCancellationHandle>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn cancel_after_string_copy_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    CANCEL_AFTER_STRING_COPY.with(|slot| *slot.borrow_mut() = Some(handle));
}

#[cfg(test)]
pub(super) fn cancel_after_string_compare_once(
    handle: cassie_runtime::controls::QueryCancellationHandle,
) {
    CANCEL_AFTER_STRING_COMPARE.with(|slot| *slot.borrow_mut() = Some(handle));
}

enum RawToken {
    Legacy(Box<RawValue>),
    Controlled(String),
}

impl RawToken {
    fn get(&self) -> &str {
        match self {
            Self::Legacy(value) => value.get(),
            Self::Controlled(value) => value,
        }
    }
    fn into_controlled(self) -> String {
        match self {
            Self::Controlled(value) => value,
            Self::Legacy(_) => unreachable!("controlled pair"),
        }
    }
    fn into_legacy(self) -> Box<RawValue> {
        match self {
            Self::Legacy(value) => value,
            Self::Controlled(_) => unreachable!("legacy pair"),
        }
    }
}

struct Pair {
    candidate: RawToken,
    required: RawToken,
    memory: Option<QueryMemoryReservation>,
}

struct Work<'a> {
    controls: Option<&'a QueryExecutionControls>,
}

impl Work<'_> {
    fn check(&self) -> Result<(), QueryError> {
        self.controls
            .map_or(Ok(()), QueryExecutionControls::check_interruption)
            .map_err(Into::into)
    }

    fn reserve(&self, bytes: usize) -> Result<Option<QueryMemoryReservation>, QueryError> {
        self.check()?;
        self.controls
            .map(|controls| controls.reserve_query_memory(bytes))
            .transpose()
            .map_err(Into::into)
    }

    fn pair(&self, candidate: &str, required: &str) -> Result<Pair, QueryError> {
        let decode = add(
            cassie_runtime::accounted::json::decoded_text_bytes(candidate.as_bytes())?,
            cassie_runtime::accounted::json::decoded_text_bytes(required.as_bytes())?,
        )?;
        let memory = self.reserve(add(decode, std::mem::size_of::<Frame>())?)?;
        // The existing pair reservation covers both bounded String capacities.
        let (candidate, required) = if let Some(controls) = self.controls {
            let candidate = RawToken::Controlled(super::super::json_delete::containment_raw_copy(
                candidate, controls,
            )?);
            let required = RawToken::Controlled(super::super::json_delete::containment_raw_copy(
                required, controls,
            )?);
            (candidate, required)
        } else {
            let candidate = RawToken::Legacy(json_document::parse_value(candidate)?);
            let required = RawToken::Legacy(json_document::parse_value(required)?);
            (candidate, required)
        };
        self.check()?;
        Ok(Pair {
            candidate,
            required,
            memory,
        })
    }

    fn scalar_equal(&self, candidate: &RawToken, required: &RawToken) -> Result<bool, QueryError> {
        self.check()?;
        if let Some(controls) = self.controls {
            if kind_text(candidate.get()) == JsonKind::String
                && kind_text(required.get()) == JsonKind::String
            {
                return string_equal(candidate.get(), required.get(), controls);
            }
            if kind_text(candidate.get()) == JsonKind::Number
                && kind_text(required.get()) == JsonKind::Number
            {
                return numbers::equal(candidate.get(), required.get(), controls).map_err(
                    |error| match error {
                        numbers::NumberError::Overflow => {
                            QueryError::General("value overflows numeric format".into())
                        }
                        numbers::NumberError::Control(error) => error.into(),
                    },
                );
            }
            return Ok(candidate.get() == required.get());
        }
        let (RawToken::Legacy(candidate), RawToken::Legacy(required)) = (candidate, required)
        else {
            unreachable!("legacy pair")
        };
        let _numbers = if kind_text(candidate.get()) == JsonKind::Number
            && kind_text(required.get()) == JsonKind::Number
        {
            let bound = |value: &RawValue| {
                if let Ok(bound) = crate::types::jsonb::input_text_len(value.get()) {
                    return Ok::<usize, QueryError>(bound);
                }
                // Admission does not choose a new semantic error for legacy
                // JSON. Reserve the representable coefficient bound and let
                // the existing numeric parser report the original error.
                let scale = usize::try_from(crate::types::extended::numeric::MAX_DSCALE)
                    .map_err(|_| CassieError::ResourceLimit("numeric workspace overflow".into()))?;
                Ok(add(
                    add(crate::types::extended::numeric::MAX_INTEGER_DIGITS, scale)?,
                    value.get().len(),
                )?)
            };
            // Exponents can make a short numeric token allocate a wide integer.
            // Inspect only visited scalar comparisons: unrelated legacy JSON
            // numbers retain their existing lazy containment behavior.
            self.reserve(mul(add(bound(candidate)?, bound(required)?)?, 8)?)?
        } else {
            None
        };
        super::scalar_equal(candidate, required)
    }
}

fn string_equal(
    candidate: &str,
    required: &str,
    controls: &QueryExecutionControls,
) -> Result<bool, QueryError> {
    let candidate = decode_string(candidate, controls)?;
    let required = decode_string(required, controls)?;
    if candidate.get().len() != required.get().len() {
        return Ok(false);
    }
    for (left, right) in candidate
        .get()
        .as_bytes()
        .chunks(1024)
        .zip(required.get().as_bytes().chunks(1024))
    {
        controls.check_interruption()?;
        let equal = left == right;
        #[cfg(test)]
        CANCEL_AFTER_STRING_COMPARE.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
        controls.check_interruption()?;
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

fn decode_string(
    source: &str,
    controls: &QueryExecutionControls,
) -> Result<cassie_runtime::accounted::Accounted<String>, QueryError> {
    use cassie_runtime::accounted::json_arena::raw_decode;
    #[cfg(not(test))]
    let decoded = raw_decode::decode(source, controls);
    #[cfg(test)]
    let decoded = raw_decode::decode_observing(source, controls, || {
        CANCEL_AFTER_STRING_COPY.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
    });
    decoded.map_err(|error| match error.into_control() {
        Ok(control) => control.into(),
        Err(error) => QueryError::General(error.to_string()),
    })
}

enum State {
    ControlledArrays(super::super::json_delete::ArrayPair),
    ControlledObjects(super::super::json_delete::ObjectPair),
    Objects {
        candidate: BTreeMap<String, Box<RawValue>>,
        required: btree_map::IntoIter<String, Box<RawValue>>,
    },
    Arrays {
        candidate: Vec<Box<RawValue>>,
        required: std::vec::IntoIter<Box<RawValue>>,
        current: Option<Box<RawValue>>,
        next_candidate: usize,
    },
}

struct Frame {
    state: State,
    parent: Option<Box<Self>>,
    _memory: Option<QueryMemoryReservation>,
}

enum Next {
    Child(Pair),
    Complete(bool),
}

impl Frame {
    fn advance(&mut self, previous: Option<bool>, work: &Work<'_>) -> Result<Next, QueryError> {
        work.check()?;
        match &mut self.state {
            State::ControlledArrays(arrays) => {
                let controls = work.controls.expect("controlled array frame");
                match arrays.next(previous, controls)? {
                    super::super::json_delete::ArrayStep::Child(candidate, required) => {
                        work.pair(candidate, required).map(Next::Child)
                    }
                    super::super::json_delete::ArrayStep::Missing => Ok(Next::Complete(false)),
                    super::super::json_delete::ArrayStep::Done => Ok(Next::Complete(true)),
                }
            }
            State::ControlledObjects(objects) => {
                if previous == Some(false) {
                    return Ok(Next::Complete(false));
                }
                let controls = work.controls.expect("controlled object frame");
                match objects.next(controls)? {
                    super::super::json_delete::ObjectStep::Child(candidate, required) => {
                        work.pair(candidate, required).map(Next::Child)
                    }
                    super::super::json_delete::ObjectStep::Missing => Ok(Next::Complete(false)),
                    super::super::json_delete::ObjectStep::Done => Ok(Next::Complete(true)),
                }
            }
            State::Objects {
                candidate,
                required,
            } => {
                if previous == Some(false) {
                    return Ok(Next::Complete(false));
                }
                let Some((key, required)) = required.next() else {
                    return Ok(Next::Complete(true));
                };
                let Some(candidate) = candidate.get(&key) else {
                    return Ok(Next::Complete(false));
                };
                work.pair(candidate.get(), required.get()).map(Next::Child)
            }
            State::Arrays {
                candidate,
                required,
                current,
                next_candidate,
            } => {
                if previous == Some(true) {
                    *current = None;
                }
                if current.is_none() {
                    *current = required.next();
                    *next_candidate = 0;
                }
                let Some(required) = current else {
                    return Ok(Next::Complete(true));
                };
                let Some(candidate) = candidate.get(*next_candidate) else {
                    return Ok(Next::Complete(false));
                };
                *next_candidate += 1;
                work.pair(candidate.get(), required.get()).map(Next::Child)
            }
        }
    }
}

#[derive(Default)]
struct Frames(Option<Box<Frame>>);

impl Frames {
    fn push(&mut self, mut frame: Box<Frame>) {
        frame.parent = self.0.take();
        self.0 = Some(frame);
    }

    fn pop(&mut self) -> Option<Box<Frame>> {
        let mut frame = self.0.take()?;
        self.0 = frame.parent.take();
        Some(frame)
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        // Error/cancellation cleanup must not recursively drop a linked stack.
        while self.pop().is_some() {}
    }
}

enum Comparison {
    Container(Box<Frame>),
    Result { matched: bool, scalar: bool },
}

fn compare(pair: Pair, root: bool, work: &Work<'_>) -> Result<Comparison, QueryError> {
    work.check()?;
    #[cfg(test)]
    {
        CANCEL_AFTER_PAIR.with(|slot| {
            if let Some(handle) = slot.borrow_mut().take() {
                handle.cancel();
            }
        });
        work.check()?;
    }
    let state = match (
        kind_text(pair.candidate.get()),
        kind_text(pair.required.get()),
    ) {
        (JsonKind::Object, JsonKind::Object) => {
            if let Some(controls) = work.controls {
                State::ControlledObjects(super::super::json_delete::ObjectPair::build(
                    pair.candidate.into_controlled(),
                    pair.required.into_controlled(),
                    controls,
                )?)
            } else {
                State::Objects {
                    candidate: json_document::parse_object(pair.candidate.get())?.0,
                    required: json_document::parse_object(pair.required.get())?
                        .0
                        .into_iter(),
                }
            }
        }
        (JsonKind::Array, required_kind)
            if required_kind == JsonKind::Array || (root && required_kind.is_scalar()) =>
        {
            if let Some(controls) = work.controls {
                State::ControlledArrays(super::super::json_delete::ArrayPair::build(
                    pair.candidate.into_controlled(),
                    pair.required.into_controlled(),
                    required_kind == JsonKind::Array,
                    controls,
                )?)
            } else {
                let required = if required_kind == JsonKind::Array {
                    json_document::parse_array(pair.required.get())?
                } else {
                    vec![pair.required.into_legacy()]
                };
                State::Arrays {
                    candidate: json_document::parse_array(pair.candidate.get())?,
                    required: required.into_iter(),
                    current: None,
                    next_candidate: 0,
                }
            }
        }
        (JsonKind::Number, JsonKind::Number)
        | (JsonKind::String, JsonKind::String)
        | (JsonKind::Boolean, JsonKind::Boolean)
        | (JsonKind::Null, JsonKind::Null) => {
            return work
                .scalar_equal(&pair.candidate, &pair.required)
                .map(|matched| Comparison::Result {
                    matched,
                    scalar: true,
                });
        }
        _ => {
            return Ok(Comparison::Result {
                matched: false,
                scalar: false,
            })
        }
    };
    Ok(Comparison::Container(Box::new(Frame {
        state,
        parent: None,
        _memory: pair.memory,
    })))
}

pub(super) fn evaluate(
    candidate: &str,
    required: &str,
    controls: Option<&QueryExecutionControls>,
    mut after_scalar: impl FnMut(bool),
) -> Result<bool, QueryError> {
    if let Some(controls) = controls {
        if let Some(result) = super::super::json_delete::controlled_containment_objects(
            candidate,
            required,
            controls,
            &mut after_scalar,
        )? {
            return Ok(result);
        }
    }
    evaluate_from(candidate, required, controls, true, after_scalar)
}

pub(super) fn evaluate_nested(
    candidate: &str,
    required: &str,
    controls: &QueryExecutionControls,
    after_scalar: &mut impl FnMut(bool),
) -> Result<bool, QueryError> {
    evaluate_from(candidate, required, Some(controls), false, after_scalar)
}

fn evaluate_from(
    candidate: &str,
    required: &str,
    controls: Option<&QueryExecutionControls>,
    root: bool,
    mut after_scalar: impl FnMut(bool),
) -> Result<bool, QueryError> {
    let work = Work { controls };
    let mut frames = Frames::default();
    let mut comparison = compare(work.pair(candidate, required)?, root, &work)?;
    loop {
        work.check()?;
        let (mut frame, previous) = match comparison {
            Comparison::Container(frame) => (frame, None),
            Comparison::Result {
                matched: result,
                scalar,
            } => {
                if scalar {
                    after_scalar(result);
                    work.check()?;
                }
                let Some(frame) = frames.pop() else {
                    return Ok(result);
                };
                (frame, Some(result))
            }
        };
        match frame.advance(previous, &work)? {
            Next::Child(pair) => {
                frames.push(frame);
                comparison = compare(pair, false, &work)?;
            }
            Next::Complete(result) => {
                comparison = Comparison::Result {
                    matched: result,
                    scalar: false,
                }
            }
        }
    }
}
