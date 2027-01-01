//! A JSON document in one allocation.
//!
//! A `serde_json::Value` keeps a tree node for every few names and a heap block for
//! every name and text, which makes a wide row ten times as large as its contents. Rows
//! that wait for a commit are held in this form and unpacked one at a time.

use serde_json::{Map, Number, Value};

use crate::request::accounted::{json::retained_bytes, AccountingError};

const NULL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
const UNSIGNED: u8 = 3;
const NEGATIVE: u8 = 4;
const FLOAT: u8 = 5;
const TEXT: u8 = 6;
const ARRAY: u8 = 7;
const OBJECT: u8 = 8;

/// A document that [`PackedDocument::unpack`] gives back exactly, with the same number
/// representations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackedDocument {
    bytes: Box<[u8]>,
    unpacked_bytes: usize,
}

impl PackedDocument {
    /// # Errors
    ///
    /// Returns an accounting error when the size of `value` exceeds the supported size.
    pub fn pack(value: &Value) -> Result<Self, AccountingError> {
        let unpacked_bytes = retained_bytes(value)?;
        let mut size = Size(0);
        write_value(&mut size, value);
        let mut bytes = Vec::with_capacity(size.0);
        write_value(&mut bytes, value);
        Ok(Self {
            bytes: bytes.into_boxed_slice(),
            unpacked_bytes,
        })
    }

    #[must_use]
    pub fn unpack(&self) -> Value {
        Reader(&self.bytes).value()
    }

    /// The heap memory of the packed document.
    #[must_use]
    pub fn heap_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// The most memory that the unpacked document takes.
    #[must_use]
    pub const fn unpacked_bytes(&self) -> usize {
        self.unpacked_bytes
    }
}

trait Output {
    fn put(&mut self, bytes: &[u8]);

    fn tag(&mut self, tag: u8) {
        self.put(&[tag]);
    }

    /// Seven bits a byte, lowest first.
    fn number(&mut self, mut number: u64) {
        while number >= 0x80 {
            self.put(&[number.to_le_bytes()[0] | 0x80]);
            number >>= 7;
        }
        self.put(&[number.to_le_bytes()[0]]);
    }

    fn text(&mut self, text: &str) {
        self.number(text.len() as u64);
        self.put(text.as_bytes());
    }
}

/// Counts what packing writes, so that the document gets one exact allocation.
struct Size(usize);

impl Output for Size {
    fn put(&mut self, bytes: &[u8]) {
        self.0 += bytes.len();
    }
}

impl Output for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

fn write_value(out: &mut impl Output, value: &Value) {
    match value {
        Value::Null => out.tag(NULL),
        Value::Bool(false) => out.tag(FALSE),
        Value::Bool(true) => out.tag(TRUE),
        Value::Number(number) => write_number(out, number),
        Value::String(text) => {
            out.tag(TEXT);
            out.text(text);
        }
        Value::Array(values) => {
            out.tag(ARRAY);
            out.number(values.len() as u64);
            for value in values {
                write_value(out, value);
            }
        }
        Value::Object(fields) => {
            out.tag(OBJECT);
            out.number(fields.len() as u64);
            for (name, value) in fields {
                out.text(name);
                write_value(out, value);
            }
        }
    }
}

fn write_number(out: &mut impl Output, number: &Number) {
    if let Some(number) = number.as_u64() {
        out.tag(UNSIGNED);
        out.number(number);
    } else if let Some(number) = number.as_i64() {
        out.tag(NEGATIVE);
        out.number(number.unsigned_abs());
    } else {
        out.tag(FLOAT);
        out.put(&number.as_f64().unwrap_or_default().to_le_bytes());
    }
}

/// Reads what [`write_value`] wrote. Only `pack` makes the bytes, so they are well formed.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(count);
        self.0 = rest;
        taken
    }

    fn number(&mut self) -> u64 {
        let mut number = 0;
        let mut shift = 0;
        loop {
            let byte = self.take(1)[0];
            number |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return number;
            }
            shift += 7;
        }
    }

    fn count(&mut self) -> usize {
        usize::try_from(self.number()).unwrap_or(usize::MAX)
    }

    fn text(&mut self) -> String {
        let count = self.count();
        String::from_utf8_lossy(self.take(count)).into_owned()
    }

    fn value(&mut self) -> Value {
        match self.take(1)[0] {
            FALSE => Value::Bool(false),
            TRUE => Value::Bool(true),
            UNSIGNED => Value::from(self.number()),
            NEGATIVE => Value::from(0_i64.wrapping_sub_unsigned(self.number())),
            FLOAT => {
                let mut bytes = [0; 8];
                bytes.copy_from_slice(self.take(8));
                Number::from_f64(f64::from_le_bytes(bytes)).map_or(Value::Null, Value::Number)
            }
            TEXT => Value::String(self.text()),
            ARRAY => {
                let count = self.count();
                Value::Array((0..count).map(|_| self.value()).collect())
            }
            OBJECT => {
                let count = self.count();
                let fields = (0..count).map(|_| (self.text(), self.value()));
                Value::Object(fields.collect::<Map<_, _>>())
            }
            _ => Value::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::PackedDocument;

    #[test]
    fn should_give_back_every_kind_of_value() {
        // Arrange
        let long = "é\u{0}\"".repeat(200);
        let values = [
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(127),
            json!(128),
            json!(u64::MAX),
            json!(-1),
            json!(i64::MIN),
            json!(i64::MAX),
            json!(0.1),
            json!(-0.0),
            json!(1.0),
            json!(5e-324),
            json!(f64::MAX),
            json!(""),
            json!(long),
            json!([]),
            json!({}),
            json!([[], {}, [null, [1, 2.5]], {"": {"a": []}}]),
            json!({"id": 1, "b": "x", "a": {"z": -3, "y": [true]}, "é": null}),
        ];

        // Act
        let unpacked = values
            .iter()
            .map(|value| PackedDocument::pack(value).expect("packed").unpack());

        // Assert
        for (value, unpacked) in values.iter().zip(unpacked) {
            assert_eq!(*value, unpacked);
            assert_eq!(value.to_string(), unpacked.to_string());
        }
    }

    #[test]
    fn should_take_a_fraction_of_the_memory_of_a_wide_row() {
        // Arrange
        let row: Value = (0..16)
            .map(|column| (format!("l_column_{column}"), json!("1996-03-13")))
            .collect::<serde_json::Map<_, _>>()
            .into();

        // Act
        let packed = PackedDocument::pack(&row).expect("packed row");

        // Assert
        assert_eq!(packed.heap_bytes(), 2 + 16 * (1 + 10 + 2 + 10) + 6);
        assert!(packed.unpacked_bytes() > 6 * packed.heap_bytes());
    }
}
