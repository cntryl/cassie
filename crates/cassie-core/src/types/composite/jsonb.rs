//! Declared JSONB fields use the scalar JSONB comparison token representation.
use std::cmp::Ordering;
use std::mem::size_of;

use serde_json::Value;

use crate::types::extended::TypeInputError;
use crate::types::jsonb_key::{compare_tokens, Number, Token};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct JsonbFieldKey(Vec<Token>);

#[derive(Clone, Copy)]
enum Work<'a> {
    Value(&'a Value),
    Field(&'a str),
}

impl JsonbFieldKey {
    pub(super) fn new(value: &Value) -> Result<Self, TypeInputError> {
        let mut tokens = Vec::new();
        let mut pending = vec![Work::Value(value)];
        while let Some(work) = pending.pop() {
            let token = match work {
                Work::Field(name) => Token::Field(name.to_owned()),
                Work::Value(Value::Null) => Token::Null,
                Work::Value(Value::Bool(value)) => Token::Bool(*value),
                Work::Value(Value::String(text)) => Token::String(text.clone()),
                Work::Value(Value::Number(number)) => {
                    Token::Number(Number::from_validated(number.as_str(), || {
                        Ok::<(), TypeInputError>(())
                    })?)
                }
                Work::Value(Value::Array(values)) => {
                    pending.extend(values.iter().rev().map(Work::Value));
                    Token::Array(values.len())
                }
                Work::Value(Value::Object(fields)) => {
                    let mut ordered = fields.iter().collect::<Vec<_>>();
                    ordered.sort_unstable_by(|(left, _), (right, _)| {
                        left.len().cmp(&right.len()).then_with(|| left.cmp(right))
                    });
                    for (name, value) in ordered.into_iter().rev() {
                        pending.push(Work::Value(value));
                        pending.push(Work::Field(name));
                    }
                    Token::Object(fields.len())
                }
            };
            tokens.push(token);
        }
        Ok(Self(tokens))
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.0.iter().fold(
            self.0.capacity().saturating_mul(size_of::<Token>()),
            |bytes, token| bytes.saturating_add(token.heap_bytes()),
        )
    }
}

impl PartialOrd for JsonbFieldKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for JsonbFieldKey {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_tokens(&self.0, &other.0)
    }
}

pub(super) fn allocation_bound(value: &Value) -> usize {
    // Four slots per token covers initial capacity and old/new Vec backing at growth.
    let slot = 4 * (size_of::<Token>() + size_of::<Work<'_>>());
    let heap = match value {
        Value::String(value) => value.len(),
        Value::Number(value) => value.as_str().len().saturating_mul(8).saturating_add(256),
        Value::Array(values) => values
            .iter()
            .map(allocation_bound)
            .fold(0, usize::saturating_add),
        Value::Object(fields) => fields.iter().fold(0_usize, |bytes, (name, value)| {
            bytes
                .saturating_add(slot + size_of::<(&str, &Value)>())
                .saturating_add(name.len())
                .saturating_add(allocation_bound(value))
        }),
        Value::Null | Value::Bool(_) => 0,
    };
    slot.saturating_add(heap)
}
