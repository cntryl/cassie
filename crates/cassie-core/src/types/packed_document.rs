//! A JSON document in one allocation.
//!
//! A `serde_json::Value` keeps a tree node for every few names and a heap block for
//! every name and text, which makes a wide row ten times as large as its contents. Rows
//! that wait for a commit are held in this form and unpacked one at a time.

use std::borrow::Cow;

use serde_json::{Map, Number, Value};

use crate::request::accounted::{json::retained_bytes, AccountingError};

const NULL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
const UNSIGNED: u8 = 3;
const NEGATIVE: u8 = 4;
const DECIMAL: u8 = 5;
const TEXT: u8 = 6;
const ARRAY: u8 = 7;
const OBJECT: u8 = 8;

/// A document that [`PackedDocument::unpack`] gives back exactly, with the same number
/// representations.
#[derive(Debug, Clone)]
pub struct PackedDocument {
    form: Form,
    unpacked_bytes: usize,
}

#[derive(Debug, Clone)]
enum Form {
    Packed(Box<[u8]>),
    /// Mostly one long text, which packing would only copy.
    Value(Value),
}

impl PackedDocument {
    /// # Errors
    ///
    /// Returns an accounting error when the size of `value` exceeds the supported size.
    pub fn pack(value: &Value) -> Result<Self, AccountingError> {
        let mut size = Size(0);
        write_value(&mut size, value);
        let unpacked_bytes = retained_bytes(value)?;
        let form = if unpacked_bytes / 2 < size.0 {
            Form::Value(value.clone())
        } else {
            let mut bytes = Vec::with_capacity(size.0);
            write_value(&mut bytes, value);
            Form::Packed(bytes.into_boxed_slice())
        };
        Ok(Self {
            form,
            unpacked_bytes,
        })
    }

    /// Takes ownership of a document and avoids cloning its value when packing would not save
    /// enough memory.
    ///
    /// # Errors
    ///
    /// Returns an accounting error when the size of `value` exceeds the supported size.
    pub fn pack_owned(value: Value) -> Result<Self, AccountingError> {
        let mut size = Size(0);
        write_value(&mut size, &value);
        let unpacked_bytes = retained_bytes(&value)?;
        let form = if keep_value(unpacked_bytes, size.0) {
            Form::Value(value)
        } else {
            let mut bytes = Vec::with_capacity(size.0);
            write_value(&mut bytes, &value);
            Form::Packed(bytes.into_boxed_slice())
        };
        Ok(Self {
            form,
            unpacked_bytes,
        })
    }

    /// The heap bytes [`Self::pack_owned`] will retain for `value`.
    ///
    /// Call this before packing when the retained bytes must be admitted before allocation.
    ///
    /// # Errors
    ///
    /// Returns an accounting error when the size of `value` exceeds the supported size.
    pub fn heap_bytes_for(value: &Value) -> Result<usize, AccountingError> {
        let mut size = Size(0);
        write_value(&mut size, value);
        let unpacked_bytes = retained_bytes(value)?;
        Ok(if keep_value(unpacked_bytes, size.0) {
            unpacked_bytes
        } else {
            size.0
        })
    }

    /// The document, without a copy when it was not worth packing.
    #[must_use]
    pub fn unpack(&self) -> Cow<'_, Value> {
        match &self.form {
            Form::Packed(bytes) => Cow::Owned(Reader(bytes).value()),
            Form::Value(value) => Cow::Borrowed(value),
        }
    }

    /// The memory that the document takes beside this handle.
    #[must_use]
    pub const fn heap_bytes(&self) -> usize {
        match &self.form {
            Form::Packed(bytes) => bytes.len(),
            Form::Value(_) => self.unpacked_bytes,
        }
    }

    /// The most memory that the unpacked document takes.
    #[must_use]
    pub const fn unpacked_bytes(&self) -> usize {
        self.unpacked_bytes
    }

    /// The most memory that [`Self::unpack`] allocates.
    #[must_use]
    pub const fn unpacking_bytes(&self) -> usize {
        match &self.form {
            Form::Packed(_) => self.unpacked_bytes,
            Form::Value(_) => 0,
        }
    }
}

fn keep_value(unpacked_bytes: usize, packed_bytes: usize) -> bool {
    unpacked_bytes / 2 < packed_bytes
}

impl PartialEq for PackedDocument {
    fn eq(&self, other: &Self) -> bool {
        match (&self.form, &other.form) {
            (Form::Packed(left), Form::Packed(right)) => left == right,
            _ => self.unpack() == other.unpack(),
        }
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

/// A number keeps the text that it was written with, such as `1.10` or `-0`. Only an
/// integer in its shortest form has a shorter encoding.
fn write_number(out: &mut impl Output, number: &Number) {
    let text = number.as_str();
    let shortest = text == "0" || !text.trim_start_matches('-').starts_with('0');
    match (number.as_u64(), number.as_i64()) {
        (Some(number), _) if shortest => {
            out.tag(UNSIGNED);
            out.number(number);
        }
        (None, Some(number)) if shortest => {
            out.tag(NEGATIVE);
            out.number(number.unsigned_abs());
        }
        _ => {
            out.tag(DECIMAL);
            out.text(text);
        }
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
            DECIMAL => self.text().parse().map_or(Value::Null, Value::Number),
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
    use std::borrow::Cow;

    use serde_json::{json, Value};

    use super::PackedDocument;

    /// A number as JSON input writes it.
    fn exact(text: &str) -> Value {
        serde_json::from_str(text).expect("number")
    }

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
            exact("-0"),
            exact("0.0"),
            exact("1.10"),
            exact("1e2"),
            exact("-1E+400"),
            exact("123456789012345678901234567890.0123456789"),
            exact("18446744073709551616"),
            exact("-9223372036854775809"),
            json!(""),
            json!(long),
            json!([]),
            json!({}),
            json!([[], {}, [null, [1, 2.5]], {"": {"a": []}}]),
            json!({"id": 1, "b": "x", "a": {"z": -3, "y": [true]}, "é": null}),
        ];

        // Act
        let unpacked = values.iter().map(|value| {
            let mut bytes = Vec::new();
            super::write_value(&mut bytes, value);
            super::Reader(&bytes).value()
        });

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

    #[test]
    fn should_move_a_long_text_without_copying_it() {
        // Arrange
        let mut text = String::with_capacity(20_000);
        text.push_str(&"x".repeat(10_000));
        let value = json!({"id": 1, "text": text});
        let text_address = value["text"].as_str().expect("text value").as_ptr();
        let expected = value.clone();

        // Act
        let packed = PackedDocument::pack_owned(value).expect("long text");
        let same = PackedDocument::pack_owned(expected.clone()).expect("second long text");

        // Assert
        assert!(matches!(
            packed.unpack(),
            Cow::Borrowed(value)
                if *value == expected
                    && value["text"].as_str().expect("stored text").as_ptr() == text_address
        ));
        assert_eq!(packed.unpacking_bytes(), 0);
        assert_eq!(packed.heap_bytes(), packed.unpacked_bytes());
        assert_eq!(packed, same);
    }
}
