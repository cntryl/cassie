//! A page-local proof for dense heap rows. Any uncertainty leaves the original
//! projected decoder, including its hooks and errors, in charge.

use std::cell::OnceCell;
use std::collections::HashSet;

use cassie_core::types::DataType;
use cassie_sql::column_identifier::ColumnIdentifierPath;
use serde_json::{Map, Value};

use crate::row_blob::{RowSchema, FORMAT_VERSION, MAGIC, TYPE_I64, TYPE_NULL};

#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    static COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DECODED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) const MAX_SELECTED: usize = 8;
const MAX_FIELDS: usize = 64;
const ENTRY_BYTES: usize = 13; // ID, tag, offset, length

#[derive(Default)]
pub(super) struct PageIntegers(OnceCell<Option<Selection>>);

impl PageIntegers {
    // The caller keeps the cursor schema and projection fixed for this page.
    // A declined selection also stays declined. Individual rows may still vary.
    pub(super) fn decode(
        &self,
        schema: &RowSchema,
        fields: &HashSet<String>,
        raw: &[u8],
    ) -> Option<Value> {
        self.selection(schema, fields)?.decode(schema, raw)
    }

    /// The page's proven selection, resolved once.
    pub(super) fn selection(
        &self,
        schema: &RowSchema,
        fields: &HashSet<String>,
    ) -> Option<&Selection> {
        self.0
            .get_or_init(|| Selection::resolve(schema, fields))
            .as_ref()
    }
}

/// The cursor's integer lane proof, resolved on first use.
#[derive(Default)]
pub(super) enum LaneSelection {
    #[default]
    Unresolved,
    Declined,
    Proven(Selection),
}

pub(super) struct Selection {
    positions: [usize; MAX_SELECTED],
    len: usize,
    presence: [u8; MAX_FIELDS / 8],
    /// The exact frame header every proven row carries, up to the directory.
    header: Vec<u8>,
}

impl Selection {
    pub(super) fn resolve(schema: &RowSchema, projection: &HashSet<String>) -> Option<Self> {
        #[cfg(test)]
        COMPILES.set(COMPILES.get() + 1);

        let width = schema.fields.len();
        if width > MAX_FIELDS
            || !(1..=MAX_SELECTED).contains(&projection.len())
            || schema.next_field_id != u32::try_from(width + 1).ok()?
        {
            return None;
        }
        let mut keys = [""; MAX_FIELDS];
        let mut selection = Self {
            positions: [0; MAX_SELECTED],
            len: 0,
            presence: [0; MAX_FIELDS / 8],
            header: Vec::new(),
        };
        for (index, field) in schema.fields.iter().enumerate() {
            if field.retired
                || !field.aliases.is_empty()
                || field.name.is_empty()
                || field.field_id != u32::try_from(index + 1).ok()?
                || !(1..=schema.schema_version).contains(&field.added_version)
                || field.normalized_name != ColumnIdentifierPath::stored_field_key(&field.name)
            {
                return None;
            }
            keys[index] = &field.normalized_name;
            selection.presence[index / 8] |= 1 << (index % 8);
            if projection.contains(&field.normalized_name) {
                if field.data_type != DataType::Int {
                    return None;
                }
                *selection.positions.get_mut(selection.len)? = index;
                selection.len += 1;
            }
        }
        let keys = &mut keys[..width];
        keys.sort_unstable();
        if selection.len != projection.len() || keys.windows(2).any(|pair| pair[0] == pair[1]) {
            return None;
        }
        selection.header = frame_header(schema, selection.presence)?;
        Some(selection)
    }

    /// Selected values in schema field order; the first `len()` are set.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// The stored names of the selected fields, in lane order.
    pub(super) fn names<'a>(&'a self, schema: &'a RowSchema) -> impl Iterator<Item = &'a str> {
        self.positions[..self.len]
            .iter()
            .map(|&index| schema.fields[index].name.as_str())
    }

    fn decode(&self, schema: &RowSchema, raw: &[u8]) -> Option<Value> {
        let values = self.decode_values(schema, raw)?;
        let mut object = Map::new();
        for (&index, value) in self.positions[..self.len].iter().zip(values) {
            object.insert(
                schema.fields[index].name.clone(),
                Value::Number(value.into()),
            );
        }
        #[cfg(test)]
        DECODED_ROWS.set(DECODED_ROWS.get() + 1);
        Some(Value::Object(object))
    }

    /// The selected integers of one row, or `None` when the frame is not
    /// proven dense, current and non-NULL.
    pub(super) fn decode_values(
        &self,
        schema: &RowSchema,
        raw: &[u8],
    ) -> Option<[i64; MAX_SELECTED]> {
        // One comparison proves magic, version, schema version, field
        // counts, full presence and an all-clear NULL bitmap.
        let frame = raw.strip_prefix(self.header.as_slice())?;

        // Strict field order and contiguous ranges prove the complete partition
        // without sorting or allocating a directory. As in projected reads, only
        // requested fields have their payloads interpreted.
        let directory_bytes = schema.fields.len().checked_mul(ENTRY_BYTES)?;
        let directory = frame.get(..directory_bytes)?;
        let payload = &frame[directory_bytes..];
        let positions = &self.positions[..self.len];
        let mut values = [0_i64; MAX_SELECTED];
        let mut selected = 0;
        let mut covered = 0;
        for ((index, field), entry) in schema
            .fields
            .iter()
            .enumerate()
            .zip(directory.as_chunks::<ENTRY_BYTES>().0)
        {
            let word = |at: usize| {
                u32::from_be_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]])
            };
            let tag = entry[4];
            let offset = usize::try_from(word(5)).ok()?;
            let len = usize::try_from(word(9)).ok()?;
            if word(0) != field.field_id || tag == TYPE_NULL || offset != covered {
                return None;
            }
            covered = offset.checked_add(len)?;
            let bytes = payload.get(offset..covered)?;
            if positions.get(selected) == Some(&index) {
                if tag != TYPE_I64 {
                    return None;
                }
                let value = i64::from_be_bytes(bytes.try_into().ok()?);
                i32::try_from(value).ok()?;
                values[selected] = value;
                selected += 1;
            }
        }
        if selected != self.len || covered != payload.len() {
            return None;
        }
        Some(values)
    }
}

/// The header bytes a dense, current, NULL-free frame of `schema` starts with,
/// in the order the row codec writes them.
fn frame_header(schema: &RowSchema, presence: [u8; MAX_FIELDS / 8]) -> Option<Vec<u8>> {
    let count = u32::try_from(schema.fields.len()).ok()?;
    let bitmap = schema.fields.len().div_ceil(8);
    let mut header = Vec::with_capacity(MAGIC.len() + 1 + 16 + 2 * bitmap);
    header.extend_from_slice(MAGIC);
    header.push(FORMAT_VERSION);
    header.extend_from_slice(&schema.schema_version.to_be_bytes());
    header.extend_from_slice(&count.to_be_bytes());
    header.extend_from_slice(&count.div_ceil(8).to_be_bytes());
    header.extend_from_slice(presence.get(..bitmap)?);
    header.resize(header.len() + bitmap, 0);
    header.extend_from_slice(&count.to_be_bytes());
    Some(header)
}
