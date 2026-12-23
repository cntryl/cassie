use std::mem::size_of;

use super::AccountingError;

/// The most one inserted object entry can add: a complete `BTree` node with its unused slots.
///
/// Use this to admit a single insert. [`retained_map_bytes`] sizes a whole object, whose
/// entries share their nodes.
///
/// Rust's `BTree` nodes contain eleven key/value slots. Sixteen pointer-sized words cover
/// the parent/header, alignment and twelve child edges of an internal node. A
/// full internal node per entry also bounds sparse, independently allocated leaf maps.
pub const JSON_MAP_ENTRY_BYTES: usize =
    11 * (size_of::<String>() + size_of::<serde_json::Value>()) + 16 * size_of::<usize>();

/// Conservative serialized-JSON decode bound, separate from owned-value accounting.
/// Use [`decoded_text_bytes`] when the text is at hand.
///
/// A nested empty-key object adds at least five serialized bytes per occupied node.
/// On supported 32/64-bit targets, 192 bytes per serialized byte covers the node bound,
/// value/array slots, decoded key/string buffers and transient decode copies. This
/// factor must be requalified if `serde_json`'s map backend or Rust's node layout changes.
pub const JSON_DECODE_EXPANSION_FACTOR: usize = 192;

/// Estimates an already-owned JSON value, including unused String and Vec capacity.
///
/// The estimate can also reserve a clone before construction: source capacities bound
/// the clone's lengths, and node charges include the map's inline keys and child values.
/// Empty owned maps receive one node allowance because removing their final entry can
/// retain the root allocation. Their public API does not expose that allocation state.
#[doc(hidden)]
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn retained_bytes(value: &serde_json::Value) -> Result<usize, AccountingError> {
    checked_add(
        size_of::<serde_json::Value>(),
        owned_heap_bytes(value, true)?,
    )
}

/// BTreeMap stores at most eleven entries per node. Every non-root node
/// retains at least five entries. An internal root has at least two children,
/// so a map smaller than eleven entries consists of a single leaf.
#[must_use]
#[doc(hidden)]
pub const fn retained_btree_nodes(entries: usize) -> usize {
    if entries < 11 {
        1
    } else {
        1 + (entries - 1) / 5
    }
}

/// Upper bound for backing nodes, excluding the inline map handle.
/// # Errors
/// Returns an accounting error when the estimate exceeds the supported size.
#[doc(hidden)]
pub fn retained_btree_directory_bytes(
    entries: usize,
    slot_bytes: usize,
) -> Result<usize, AccountingError> {
    let header_words = if entries < 11 { 2 } else { 16 };
    let node = checked_add(
        checked_mul(11, slot_bytes)?,
        header_words * size_of::<usize>(),
    )?;
    checked_mul(retained_btree_nodes(entries), node)
}

/// Upper bound for the nodes of one JSON object that holds `entries` names.
/// # Errors
/// Returns an accounting error when the estimate exceeds the supported size.
#[doc(hidden)]
pub fn retained_map_bytes(entries: usize) -> Result<usize, AccountingError> {
    retained_btree_directory_bytes(
        entries,
        size_of::<String>() + size_of::<serde_json::Value>(),
    )
}

/// Estimates fresh parser/reconstruction output whose empty maps were never populated.
///
/// Use this only immediately after decoding raw storage values or constructing a new
/// projected map from those decoded values. Such empty maps have no retained `BTree` root.
/// Arbitrary owned values, including staged state, must use `retained_bytes` instead.
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn retained_decoded_bytes(value: &serde_json::Value) -> Result<usize, AccountingError> {
    checked_add(
        size_of::<serde_json::Value>(),
        owned_heap_bytes(value, false)?,
    )
}

#[doc(hidden)]
/// # Errors
///
/// Returns an accounting error when the estimate exceeds the supported size.
pub fn serialized_decode_bytes(raw_bytes: usize) -> Result<usize, AccountingError> {
    checked_mul(raw_bytes, JSON_DECODE_EXPANSION_FACTOR)
}

/// Upper bound for decoding `text`, from the values and strings it holds.
///
/// [`serialized_decode_bytes`] bounds text that nobody has read, as if every few bytes
/// were an object of their own. This one reads the text once, so an ordinary document is
/// admitted for a few times its size. Malformed text is bounded up to its error.
/// # Errors
/// Returns an accounting error when the bound exceeds the supported size.
#[doc(hidden)]
pub fn decoded_text_bytes(text: &[u8]) -> Result<usize, AccountingError> {
    let mut bound = TextBound {
        // Each string is copied once, from a buffer that grows by doubling.
        bytes: checked_add(size_of::<serde_json::Value>(), checked_mul(text.len(), 3)?)?,
        open: [Container::default(); TRACKED_DEPTH],
        depth: 0,
    };
    let (mut quoted, mut escaped, mut number) = (false, false, false);
    for byte in text {
        if quoted {
            quoted = escaped || *byte != b'"';
            escaped = !escaped && *byte == b'\\';
            continue;
        }
        let digit = byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E');
        if digit && !number && (byte.is_ascii_digit() || *byte == b'-') {
            bound.add(NUMBER_BYTES)?;
        }
        number = digit;
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => bound.open(*byte == b'{')?,
            b',' => bound.next_member()?,
            b'}' | b']' => bound.close()?,
            _ => {}
        }
    }
    while bound.depth > 0 {
        bound.close()?;
    }
    Ok(bound.bytes)
}

/// Upper bound for decoding JSON text that lies somewhere within `raw`, such as one
/// column of a stored row.
///
/// The other bytes can look like quotes, so every byte that separates JSON values counts
/// wherever it stands.
/// # Errors
/// Returns an accounting error when the bound exceeds the supported size.
#[doc(hidden)]
pub fn embedded_text_bytes(raw: &[u8]) -> Result<usize, AccountingError> {
    let slot = size_of::<serde_json::Value>();
    // An object starts with one node, and each node after it holds five entries.
    let entry = retained_map_bytes(6)?.max(JSON_MAP_ENTRY_BYTES);
    let member = (entry.div_ceil(5)).max(3 * slot) + NUMBER_BYTES;
    let base = checked_add(slot + NUMBER_BYTES, checked_mul(raw.len(), 3)?)?;
    raw.iter().try_fold(base, |bytes, byte| {
        checked_add(
            bytes,
            match byte {
                b'{' => entry,
                b'[' => 4 * slot + NUMBER_BYTES,
                b',' => member,
                b':' => NUMBER_BYTES,
                _ => return Ok(bytes),
            },
        )
    })
}

/// What an exact number keeps beside its digits.
const NUMBER_BYTES: usize = 64;
/// Containers whose members are counted. Deeper ones are charged per member.
const TRACKED_DEPTH: usize = 64;

#[derive(Clone, Copy, Default)]
struct Container {
    object: bool,
    separators: usize,
}

struct TextBound {
    bytes: usize,
    open: [Container; TRACKED_DEPTH],
    depth: usize,
}

impl TextBound {
    fn add(&mut self, bytes: usize) -> Result<(), AccountingError> {
        self.bytes = checked_add(self.bytes, bytes)?;
        Ok(())
    }

    fn open(&mut self, object: bool) -> Result<(), AccountingError> {
        if let Some(container) = self.open.get_mut(self.depth) {
            *container = Container {
                object,
                separators: 0,
            };
        } else {
            self.add(JSON_MAP_ENTRY_BYTES)?;
        }
        self.depth = checked_add(self.depth, 1)?;
        Ok(())
    }

    fn next_member(&mut self) -> Result<(), AccountingError> {
        match self.depth.checked_sub(1) {
            Some(index) if index < TRACKED_DEPTH => {
                self.open[index].separators += 1;
                Ok(())
            }
            Some(_) => self.add(JSON_MAP_ENTRY_BYTES),
            None => Ok(()),
        }
    }

    fn close(&mut self) -> Result<(), AccountingError> {
        let Some(index) = self.depth.checked_sub(1) else {
            return Ok(());
        };
        self.depth = index;
        let Some(container) = self.open.get(index) else {
            return Ok(());
        };
        let members = checked_add(container.separators, 1)?;
        let bytes = if container.object {
            retained_map_bytes(members)?
        } else {
            // The old and the doubled buffer are both held while an array grows.
            checked_mul(
                checked_mul(members, 3)?.max(4),
                size_of::<serde_json::Value>(),
            )?
        };
        self.add(bytes)
    }
}

/// Upper bound for decoding the text of `value` again, without the text itself.
/// # Errors
/// Returns an accounting error when the bound exceeds the supported size.
#[doc(hidden)]
pub fn decoded_copy_bytes(value: &serde_json::Value) -> Result<usize, AccountingError> {
    checked_add(retained_bytes(value)?, array_growth_bytes(value)?)
}

/// What the arrays of `value` need beyond their own slots while they grow by doubling.
fn array_growth_bytes(value: &serde_json::Value) -> Result<usize, AccountingError> {
    match value {
        serde_json::Value::Array(values) => values.iter().try_fold(
            checked_mul(
                checked_mul(values.len(), 2)?.max(4),
                size_of::<serde_json::Value>(),
            )?,
            |bytes, value| checked_add(bytes, array_growth_bytes(value)?),
        ),
        serde_json::Value::Object(values) => values.values().try_fold(0, |bytes, value| {
            checked_add(bytes, array_growth_bytes(value)?)
        }),
        _ => Ok(0),
    }
}

fn owned_heap_bytes(
    value: &serde_json::Value,
    charge_empty_roots: bool,
) -> Result<usize, AccountingError> {
    match value {
        serde_json::Value::String(text) => Ok(text.capacity()),
        serde_json::Value::Array(values) => values.iter().try_fold(
            checked_mul(values.capacity(), size_of::<serde_json::Value>())?,
            |bytes, value| checked_add(bytes, owned_heap_bytes(value, charge_empty_roots)?),
        ),
        serde_json::Value::Object(values) => values.iter().try_fold(
            if values.is_empty() && !charge_empty_roots {
                0
            } else {
                retained_map_bytes(values.len())?
            },
            |bytes, (key, value)| {
                checked_add(
                    bytes,
                    checked_add(key.capacity(), owned_heap_bytes(value, charge_empty_roots)?)?,
                )
            },
        ),
        serde_json::Value::Number(value) => {
            // Exact Number text owns parser/clone backing, unlike primitive scalars.
            checked_add(checked_mul(value.as_str().len(), 2)?, 64)
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) => Ok(0),
    }
}

fn checked_add(left: usize, right: usize) -> Result<usize, AccountingError> {
    left.checked_add(right)
        .ok_or(AccountingError::JsonSizeOverflow)
}

fn checked_mul(left: usize, right: usize) -> Result<usize, AccountingError> {
    left.checked_mul(right)
        .ok_or(AccountingError::JsonSizeOverflow)
}

#[cfg(test)]
mod tests {
    use super::{
        decoded_text_bytes, embedded_text_bytes, retained_bytes, retained_decoded_bytes,
        retained_map_bytes, serialized_decode_bytes,
    };

    fn bound(text: &str) -> usize {
        decoded_text_bytes(text.as_bytes()).expect("decode bound")
    }

    #[test]
    fn should_bound_the_decoded_size_of_every_document_shape() {
        // Arrange
        let long = "x".repeat(300);
        let mut texts = [
            "",
            "null",
            "-12.5e+3",
            "\"\"",
            "{}",
            "[]",
            "[[[[]]]]",
            "{\"\":{\"\":{\"\":0}}}",
            "[1,2,3,4,5]",
            "[{},{},{}]",
            r#"{"a\"{[,":"]}\\","b":[true,null]}"#,
            "[\"\\u0041\",\"{\"]",
        ]
        .map(str::to_owned)
        .to_vec();
        texts.push(format!("[\"{long}\",\"{long}\"]"));
        texts.push(format!("{}1{}", "[".repeat(100), "]".repeat(100)));
        texts.push(format!("{}1{}", "{\"k\":".repeat(100), "}".repeat(100)));
        for members in [1, 4, 5, 10, 11, 12, 60, 500] {
            let list = (0..members)
                .map(|index| index.to_string())
                .collect::<Vec<_>>();
            let object = list
                .iter()
                .map(|index| format!("\"{index}\":{index}"))
                .collect::<Vec<_>>();
            texts.push(format!("[{}]", list.join(",")));
            texts.push(format!("{{{}}}", object.join(",")));
            texts.push(format!("[{{{}}},1]", object.join(",")));
        }

        // Act / Assert
        for text in texts {
            let decoded = serde_json::from_str::<serde_json::Value>(&text)
                .map_or(0, |value| retained_decoded_bytes(&value).expect("retained"));
            assert!(
                bound(&text) >= decoded,
                "{text}: {} < {decoded}",
                bound(&text)
            );
            let row = [b"\x01\"", text.as_bytes(), b"\"\x00"].concat();
            let embedded = embedded_text_bytes(&row).expect("embedded bound");
            assert!(embedded >= decoded, "{text}: {embedded} < {decoded}");
        }
    }

    #[test]
    fn should_bound_an_ordinary_document_by_a_small_multiple_of_its_decoded_size() {
        // Arrange
        let members = (0..200)
            .map(|index| format!("{{\"id\": {index}, \"name\": \"member {index}\"}}"))
            .collect::<Vec<_>>();
        let text = format!("{{\"members\": [{}]}}", members.join(", "));
        let value: serde_json::Value = serde_json::from_str(&text).expect("document");

        // Act
        let bound = bound(&text);

        // Assert
        let decoded = retained_decoded_bytes(&value).expect("retained");
        assert!(bound >= decoded);
        assert!(bound < 2 * decoded);
        assert!(bound < serialized_decode_bytes(text.len()).expect("unread bound") / 4);
        let embedded = embedded_text_bytes(text.as_bytes()).expect("embedded bound");
        assert!(embedded < 3 * decoded);
    }

    #[test]
    fn should_bound_text_that_closes_more_than_it_opens() {
        // Arrange
        let text = "]]}},,\"";

        // Act / Assert
        assert!(bound(text) > text.len());
    }

    #[test]
    fn should_admit_exact_number_backing_given_wide_json_numbers_when_values_are_retained() {
        // Arrange
        let input = "12345678901234567890123456789012345678901234567890";
        let value = serde_json::from_str(input).expect("wide exact number");
        // Act
        let retained = retained_bytes(&value).expect("owned JSON accounting");
        // Assert
        assert!(retained >= input.len() + std::mem::size_of::<serde_json::Value>());
    }

    #[test]
    fn should_keep_freshly_decoded_empty_object_accounting_at_its_inline_size() {
        // Arrange
        let value: serde_json::Value = serde_json::from_str("{}").expect("fresh empty object");

        // Act
        let retained = retained_decoded_bytes(&value).expect("fresh decode estimate");

        // Assert
        assert_eq!(retained, std::mem::size_of::<serde_json::Value>());
        assert!(
            retained_bytes(&value).expect("unknown provenance estimate")
                >= retained_map_bytes(0).expect("one node")
        );
    }

    #[test]
    fn should_include_a_retained_empty_object_node_after_removing_the_last_entry() {
        // Arrange
        let mut map = serde_json::Map::new();
        map.insert("one".to_owned(), serde_json::Value::Null);
        map.remove("one");
        let value = serde_json::Value::Object(map);

        // Act
        let retained = retained_bytes(&value).expect("owned empty object estimate");

        // Assert
        assert!(
            retained >= retained_map_bytes(0).expect("one node"),
            "empty maps can retain an allocated BTree root"
        );
    }

    #[test]
    fn should_include_sparse_object_nodes_in_retained_json_memory() {
        // Arrange
        let mut nested = serde_json::json!(0);
        for _ in 0..32 {
            nested = serde_json::json!({"a": nested});
        }

        // Act
        let retained = retained_bytes(&nested).expect("JSON estimate");

        // Assert
        assert!(retained >= 32 * retained_map_bytes(1).expect("one node"));
        assert!(retained > 16 * 1_024);
    }

    #[test]
    fn should_charge_a_small_object_for_the_one_node_its_entries_share() {
        // Arrange
        let row = serde_json::json!({"a": true, "b": true, "c": true, "d": true});

        // Act
        let retained = retained_bytes(&row).expect("JSON estimate");

        // Assert
        let node = retained_map_bytes(1).expect("one node");
        assert!(retained >= node);
        assert!(retained < 2 * node);
    }

    #[test]
    fn should_include_unused_buffer_capacity_in_owned_json_memory() {
        // Arrange
        let mut text = String::with_capacity(1_024);
        text.push('x');
        let mut values = Vec::with_capacity(128);
        values.push(serde_json::Value::String(text));
        let value = serde_json::Value::Array(values);

        // Act
        let retained = retained_bytes(&value).expect("JSON estimate");

        // Assert
        assert!(retained >= 128 * std::mem::size_of::<serde_json::Value>() + 1_024);
    }

    #[test]
    fn should_reject_serialized_json_accounting_overflow() {
        // Arrange
        let serialized_bytes = usize::MAX;

        // Act
        let result = serialized_decode_bytes(serialized_bytes);

        // Assert
        assert!(result.is_err());
    }
}
