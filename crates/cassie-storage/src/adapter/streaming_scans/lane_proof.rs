//! The page proof for typed lanes: selected fields that all have a lane
//! carrier, and frames whose directory is in strict order.
//!
//! A row of the current, complete schema starts with the same bytes as every
//! other one and is checked against them. Any other row (written before a
//! column was added, renamed or dropped, or without some of the columns) is
//! read by field id. As in a document, a field it does not have is SQL NULL.
//! Any row outside the proof is left to the document cursor, with its own
//! hooks and errors.

use std::collections::HashSet;

use cassie_core::types::lanes::{LaneValidity, RawLanes};
use cassie_core::types::{DataType, ExtendedType, Value};
use cassie_sql::column_identifier::ColumnIdentifierPath;

use crate::row_blob::{
    field_bit, RowSchema, FORMAT_VERSION, MAGIC, TYPE_BOOL, TYPE_DATE, TYPE_EXTENDED, TYPE_F64,
    TYPE_I64, TYPE_NULL, TYPE_STRING, TYPE_TIME, TYPE_TIMESTAMP, TYPE_UUID,
};

/// The most fields one proof selects, so that a word can mark them.
const MAX_SELECTED: usize = 64;
/// The most columns a table can have had for a proof, dropped ones included.
const MAX_FIELDS: usize = 1_600;
const ENTRY_BYTES: usize = 13; // ID, tag, offset, length

/// The cursor's lane proof, resolved on first use.
#[derive(Default)]
pub(super) enum LaneSelection {
    #[default]
    Unresolved,
    Declined,
    Proven(LaneProof),
}

/// How one selected field's stored payload becomes a lane.
#[derive(Clone, Copy)]
enum Kind {
    /// `TYPE_I64`, eight bytes, within the declared integer width.
    Integer { min: i64, max: i64 },
    /// `TYPE_BOOL`, one byte; any non-zero byte is true, as the row decoder reads it.
    Boolean,
    /// `TYPE_F64`, eight bytes.
    Float,
    /// UTF-8 text under the declared type tag.
    Text { tag: u8 },
    /// `TYPE_UUID`, 16 bytes, read as its text.
    Uuid,
    /// `TYPE_EXTENDED`, the type's identity and its binary form.
    Extended(ExtendedType),
}

pub(crate) struct LaneProof {
    /// Selected field ids, ascending, with their lane kinds.
    selected: Vec<(u32, Kind)>,
    /// For each field id, less one, its lane and kind when selected.
    slots: Vec<Option<(usize, Kind)>>,
    /// The selected fields' stored names, in lane order, shared by every page.
    names: std::sync::Arc<[String]>,
    /// The start of every complete row, when no column was dropped.
    complete: Option<CompleteFrame>,
}

struct CompleteFrame {
    /// The exact frame bytes such a row starts with, through the presence bitmap.
    prefix: Vec<u8>,
    bitmap: usize,
    count: [u8; 4],
}

impl CompleteFrame {
    fn of(schema: &RowSchema) -> Option<Self> {
        let width = schema.fields.len();
        let complete = schema.next_field_id == u32::try_from(width + 1).ok()?
            && schema.fields.iter().enumerate().all(|(index, field)| {
                !field.retired && u32::try_from(index + 1).is_ok_and(|id| id == field.field_id)
            });
        if !complete {
            return None;
        }
        let count = u32::try_from(width).ok()?;
        let bitmap = width.div_ceil(8);
        let mut presence = vec![0_u8; bitmap];
        for index in 0..width {
            presence[index / 8] |= 1 << (index % 8);
        }
        let mut prefix = Vec::with_capacity(MAGIC.len() + 13 + bitmap);
        prefix.extend_from_slice(MAGIC);
        prefix.push(FORMAT_VERSION);
        prefix.extend_from_slice(&schema.schema_version.to_be_bytes());
        prefix.extend_from_slice(&count.to_be_bytes());
        prefix.extend_from_slice(&count.div_ceil(8).to_be_bytes());
        prefix.extend_from_slice(&presence);
        Some(Self {
            prefix,
            bitmap,
            count: count.to_be_bytes(),
        })
    }
}

impl LaneProof {
    pub(crate) fn resolve(schema: &RowSchema, projection: &HashSet<String>) -> Option<Self> {
        if projection.is_empty()
            || projection.len() > MAX_SELECTED
            || schema.fields.len() > MAX_FIELDS
        {
            return None;
        }
        let mut selected = Vec::with_capacity(projection.len());
        let mut names = Vec::with_capacity(projection.len());
        let mut keys = HashSet::with_capacity(schema.fields.len());
        let mut last = 0;
        for field in &schema.fields {
            if field.field_id <= last
                || usize::try_from(field.field_id).ok()? > MAX_FIELDS
                || field.name.is_empty()
            {
                return None;
            }
            last = field.field_id;
            if field.retired {
                continue;
            }
            if field.normalized_name != ColumnIdentifierPath::stored_field_key(&field.name)
                || !keys.insert(field.normalized_name.as_str())
            {
                return None;
            }
            if projection.contains(&field.normalized_name) {
                selected.push((field.field_id, kind(&field.data_type)?));
                names.push(field.name.clone());
            }
        }
        if selected.len() != projection.len() {
            return None;
        }
        let mut slots = vec![None; usize::try_from(last).ok()?];
        for (lane, (id, kind)) in selected.iter().enumerate() {
            slots[usize::try_from(id - 1).ok()?] = Some((lane, *kind));
        }
        Some(Self {
            selected,
            slots,
            names: names.into(),
            complete: CompleteFrame::of(schema),
        })
    }

    /// A proof for the values of single rows: complete rows of integers,
    /// truth values and text only.
    pub(crate) fn resolve_plain(schema: &RowSchema, projection: &HashSet<String>) -> Option<Self> {
        let renamed = schema.fields.iter().any(|field| !field.aliases.is_empty());
        Self::resolve(schema, projection).filter(|proof| {
            !renamed
                && proof.complete.is_some()
                && proof.selected.iter().all(|(_, kind)| match kind {
                    Kind::Integer { .. } | Kind::Boolean => true,
                    Kind::Text { tag } => matches!(*tag, TYPE_STRING | TYPE_DATE),
                    Kind::Float | Kind::Uuid | Kind::Extended(_) => false,
                })
        })
    }

    /// Identifies this proof's decode: two proofs with equal keys decode
    /// every row blob to the same lanes.
    pub(super) fn cache_key(&self) -> Vec<u8> {
        let prefix = self
            .complete
            .as_ref()
            .map_or(&[][..], |frame| frame.prefix.as_slice());
        let mut key = Vec::with_capacity(prefix.len() + 24 * self.selected.len());
        key.extend_from_slice(
            &u32::try_from(prefix.len())
                .unwrap_or(u32::MAX)
                .to_be_bytes(),
        );
        key.extend_from_slice(prefix);
        for ((id, kind), name) in self.selected.iter().zip(self.names.iter()) {
            key.extend_from_slice(&id.to_be_bytes());
            match kind {
                Kind::Integer { min, max } => {
                    key.push(0);
                    key.extend_from_slice(&min.to_be_bytes());
                    key.extend_from_slice(&max.to_be_bytes());
                }
                Kind::Boolean => key.push(1),
                Kind::Text { tag } => key.extend_from_slice(&[2, *tag]),
                Kind::Float => key.push(3),
                Kind::Uuid => key.push(4),
                Kind::Extended(kind) => {
                    key.push(5);
                    key.extend_from_slice(&kind.type_oid().to_be_bytes());
                    key.extend_from_slice(&kind.typmod().to_be_bytes());
                }
            }
            key.extend_from_slice(&u32::try_from(name.len()).unwrap_or(u32::MAX).to_be_bytes());
            key.extend_from_slice(name.as_bytes());
        }
        key
    }

    /// The stored names of the selected fields, in lane order.
    pub(crate) fn names(&self) -> &std::sync::Arc<[String]> {
        &self.names
    }

    /// Empty lane builders, one per selected field, for up to `capacity` rows.
    pub(super) fn builders(&self, capacity: usize) -> Vec<LaneBuilder> {
        self.selected
            .iter()
            .map(|(_, kind)| LaneBuilder::new(*kind, capacity))
            .collect()
    }

    /// Appends one row's selected values, or leaves every lane unchanged and
    /// returns `false` when the frame is outside the proof.
    pub(super) fn push_row(&self, raw: &[u8], lanes: &mut [LaneBuilder], rows: usize) -> bool {
        if self.decode_complete(raw, &mut Lanes(lanes)).is_some() {
            return true;
        }
        truncate(lanes, rows);
        if self.decode_by_id(raw, &mut Lanes(lanes)).is_some() {
            return true;
        }
        truncate(lanes, rows);
        false
    }

    /// One complete row's selected values in lane order, or `None` when the
    /// frame must take the document path. For a proof of `resolve_plain`.
    pub(crate) fn decode_row(&self, raw: &[u8]) -> Option<Vec<ProvenValue>> {
        let mut row = Row(Vec::with_capacity(self.selected.len()));
        self.decode_complete(raw, &mut row)?;
        Some(row.0)
    }

    fn decode_complete<S: Sink>(&self, raw: &[u8], lanes: &mut S) -> Option<()> {
        let complete = self.complete.as_ref()?;
        let frame = raw.strip_prefix(complete.prefix.as_slice())?;
        let (nulls, frame) = frame.split_at_checked(complete.bitmap)?;
        let frame = frame.strip_prefix(complete.count.as_slice())?;
        let directory_bytes = self.slots.len().checked_mul(ENTRY_BYTES)?;
        let (directory, payload) = frame.split_at_checked(directory_bytes)?;
        let mut covered = 0;
        for (index, entry) in directory.as_chunks::<ENTRY_BYTES>().0.iter().enumerate() {
            let entry = Entry::read(entry, payload, &mut covered)?;
            if entry.id != u32::try_from(index + 1).ok()? {
                return None;
            }
            let null = nulls[index / 8] & (1 << (index % 8)) != 0;
            // The row decoder reads a NULL bit before the tag; only agreeing
            // frames are proven, so a disagreement keeps its document error.
            if null != (entry.tag == TYPE_NULL) || (null && !entry.bytes.is_empty()) {
                return None;
            }
            if let Some((lane, kind)) = self.slots[index] {
                if null {
                    lanes.push_null(lane)?;
                } else {
                    lanes.push(lane, kind, entry.tag, entry.bytes)?;
                }
            }
        }
        // The directory holds exactly one entry per field, so every selected
        // position was visited.
        (covered == payload.len()).then_some(())
    }

    /// Reads a row of any schema version. As in the document decoder, only the
    /// field ids and the presence and NULL bits decide what the row has.
    fn decode_by_id<S: Sink>(&self, raw: &[u8], lanes: &mut S) -> Option<()> {
        let frame = raw.strip_prefix(MAGIC.as_slice())?;
        let (&version, frame) = frame.split_first()?;
        if version != FORMAT_VERSION {
            return None;
        }
        // The schema version and the highest field id.
        let frame = frame.get(8..)?;
        let (bitmap, frame) = split_length(frame)?;
        let (presence, frame) = frame.split_at_checked(bitmap)?;
        let (nulls, frame) = frame.split_at_checked(bitmap)?;
        let (fields, frame) = split_length(frame)?;
        let (directory, payload) = frame.split_at_checked(fields.checked_mul(ENTRY_BYTES)?)?;
        let mut filled = 0_u64;
        let mut covered = 0;
        let mut previous = 0;
        for entry in directory.as_chunks::<ENTRY_BYTES>().0 {
            let entry = Entry::read(entry, payload, &mut covered)?;
            if entry.id <= previous {
                return None;
            }
            previous = entry.id;
            let slot = self.slots.get(usize::try_from(entry.id - 1).ok()?);
            let Some((lane, kind)) = slot.copied().flatten() else {
                continue;
            };
            if field_bit(presence, entry.id) && !field_bit(nulls, entry.id) {
                lanes.push(lane, kind, entry.tag, entry.bytes)?;
                filled |= 1 << lane;
            }
        }
        if covered != payload.len() {
            return None;
        }
        for (lane, (id, _)) in self.selected.iter().enumerate() {
            if filled & (1 << lane) == 0 {
                // A value that is present, but has no entry, is damaged.
                if field_bit(presence, *id) && !field_bit(nulls, *id) {
                    return None;
                }
                lanes.push_null(lane)?;
            }
        }
        Some(())
    }
}

fn truncate(lanes: &mut [LaneBuilder], rows: usize) {
    for lane in lanes {
        lane.truncate(rows);
    }
}

/// Splits a big-endian length from the start of `frame`.
fn split_length(frame: &[u8]) -> Option<(usize, &[u8])> {
    let (length, frame) = frame.split_first_chunk::<4>()?;
    Some((usize::try_from(u32::from_be_bytes(*length)).ok()?, frame))
}

/// One directory entry with its payload.
struct Entry<'a> {
    id: u32,
    tag: u8,
    bytes: &'a [u8],
}

impl<'a> Entry<'a> {
    /// Requires that the payload continues at `covered`, and moves it on.
    fn read(entry: &[u8; ENTRY_BYTES], payload: &'a [u8], covered: &mut usize) -> Option<Self> {
        let word = |at: usize| {
            u32::from_be_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]])
        };
        let offset = usize::try_from(word(5)).ok()?;
        if offset != *covered {
            return None;
        }
        *covered = offset.checked_add(usize::try_from(word(9)).ok()?)?;
        Some(Self {
            id: word(0),
            tag: entry[4],
            bytes: payload.get(offset..*covered)?,
        })
    }
}

/// One proven field of a single row, decoded as its lane would hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvenValue {
    Null,
    Integer(i64),
    Boolean(bool),
    /// UTF-8 text stored under the field's text or DATE tag.
    Text(String),
}

/// Where a proven frame's selected values go, in lane order.
trait Sink {
    fn push_null(&mut self, lane: usize) -> Option<()>;
    fn push(&mut self, lane: usize, kind: Kind, tag: u8, payload: &[u8]) -> Option<()>;
}

struct Lanes<'a>(&'a mut [LaneBuilder]);

impl Sink for Lanes<'_> {
    fn push_null(&mut self, lane: usize) -> Option<()> {
        self.0.get_mut(lane)?.push_null();
        Some(())
    }

    fn push(&mut self, lane: usize, kind: Kind, tag: u8, payload: &[u8]) -> Option<()> {
        self.0.get_mut(lane)?.push(kind, tag, payload)
    }
}

/// A single row's values; lanes arrive in ascending order.
struct Row(Vec<ProvenValue>);

impl Sink for Row {
    fn push_null(&mut self, lane: usize) -> Option<()> {
        (lane == self.0.len()).then(|| self.0.push(ProvenValue::Null))
    }

    fn push(&mut self, lane: usize, kind: Kind, tag: u8, payload: &[u8]) -> Option<()> {
        if lane != self.0.len() {
            return None;
        }
        // The same checks as `LaneBuilder::push`.
        let value = match kind {
            Kind::Integer { min, max } if tag == TYPE_I64 => {
                let value = i64::from_be_bytes(payload.try_into().ok()?);
                (min..=max)
                    .contains(&value)
                    .then_some(ProvenValue::Integer(value))?
            }
            Kind::Boolean if tag == TYPE_BOOL => {
                let [byte] = payload else {
                    return None;
                };
                ProvenValue::Boolean(*byte != 0)
            }
            Kind::Text { tag: expected } if tag == expected => {
                ProvenValue::Text(std::str::from_utf8(payload).ok()?.to_owned())
            }
            _ => return None,
        };
        self.0.push(value);
        Some(())
    }
}

fn kind(data_type: &DataType) -> Option<Kind> {
    Some(match data_type {
        DataType::SmallInt => Kind::Integer {
            min: i16::MIN.into(),
            max: i16::MAX.into(),
        },
        DataType::Int => Kind::Integer {
            min: i32::MIN.into(),
            max: i32::MAX.into(),
        },
        DataType::BigInt => Kind::Integer {
            min: i64::MIN,
            max: i64::MAX,
        },
        DataType::Boolean => Kind::Boolean,
        DataType::Float => Kind::Float,
        DataType::Text | DataType::Varchar { .. } | DataType::Char { .. } => {
            Kind::Text { tag: TYPE_STRING }
        }
        DataType::Date => Kind::Text { tag: TYPE_DATE },
        DataType::Time => Kind::Text { tag: TYPE_TIME },
        DataType::Timestamp => Kind::Text {
            tag: TYPE_TIMESTAMP,
        },
        DataType::Uuid => Kind::Uuid,
        DataType::Extended(
            kind @ (ExtendedType::Real
            | ExtendedType::Numeric(_)
            | ExtendedType::TimestampTz { .. }),
        ) => Kind::Extended(*kind),
        _ => return None,
    })
}

/// Per-row validity, recorded only once a lane holds a NULL.
#[derive(Default)]
pub(super) struct Validity(Option<Vec<bool>>);

impl Validity {
    fn push_valid(&mut self) {
        if let Some(valid) = &mut self.0 {
            valid.push(true);
        }
    }

    /// Records a NULL after `rows` earlier rows, all valid unless recorded.
    fn push_null(&mut self, rows: usize) {
        self.0.get_or_insert_with(|| vec![true; rows]).push(false);
    }

    fn truncate(&mut self, rows: usize) {
        if let Some(valid) = &mut self.0 {
            valid.truncate(rows);
        }
    }

    fn finish(self) -> LaneValidity {
        match self.0 {
            Some(valid) if valid.iter().any(|valid| !*valid) => LaneValidity::Flags(valid),
            _ => LaneValidity::AllValid,
        }
    }
}

/// One selected field's lane under construction.
pub(super) enum LaneBuilder {
    Integer(Vec<i64>, Validity),
    Boolean(Vec<u8>, Validity),
    Float(Vec<f64>, Validity),
    /// Typed values and the heap bytes they hold.
    Values(Vec<Value>, usize),
    Text {
        bytes: String,
        offsets: Vec<usize>,
        valid: Validity,
    },
}

impl LaneBuilder {
    fn new(kind: Kind, capacity: usize) -> Self {
        match kind {
            Kind::Integer { .. } => {
                Self::Integer(Vec::with_capacity(capacity), Validity::default())
            }
            Kind::Boolean => Self::Boolean(Vec::with_capacity(capacity), Validity::default()),
            Kind::Float => Self::Float(Vec::with_capacity(capacity), Validity::default()),
            Kind::Extended(_) => Self::Values(Vec::with_capacity(capacity), 0),
            Kind::Text { .. } | Kind::Uuid => {
                let mut offsets = Vec::with_capacity(capacity + 1);
                offsets.push(0);
                Self::Text {
                    bytes: String::new(),
                    offsets,
                    valid: Validity::default(),
                }
            }
        }
    }

    fn push_null(&mut self) {
        match self {
            Self::Integer(values, valid) => {
                valid.push_null(values.len());
                values.push(0);
            }
            Self::Boolean(values, valid) => {
                valid.push_null(values.len());
                values.push(0);
            }
            Self::Float(values, valid) => {
                valid.push_null(values.len());
                values.push(0.0);
            }
            Self::Values(values, _) => values.push(Value::Null),
            Self::Text {
                bytes,
                offsets,
                valid,
            } => {
                valid.push_null(offsets.len() - 1);
                offsets.push(bytes.len());
            }
        }
    }

    fn push(&mut self, kind: Kind, tag: u8, payload: &[u8]) -> Option<()> {
        match (self, kind) {
            (Self::Integer(values, valid), Kind::Integer { min, max }) if tag == TYPE_I64 => {
                let value = i64::from_be_bytes(payload.try_into().ok()?);
                if !(min..=max).contains(&value) {
                    return None;
                }
                values.push(value);
                valid.push_valid();
            }
            (Self::Boolean(values, valid), Kind::Boolean) if tag == TYPE_BOOL => {
                let [byte] = payload else {
                    return None;
                };
                values.push(u8::from(*byte != 0));
                valid.push_valid();
            }
            (Self::Float(values, valid), Kind::Float) if tag == TYPE_F64 => {
                values.push(f64::from_be_bytes(payload.try_into().ok()?));
                valid.push_valid();
            }
            (Self::Values(values, heap), Kind::Extended(kind)) if tag == TYPE_EXTENDED => {
                let (oid, binary) = payload.split_first_chunk::<4>()?;
                if u32::from_be_bytes(*oid) != kind.type_oid() {
                    return None;
                }
                let value = Value::Typed(kind.receive_binary(binary).ok()?);
                // The binary form of a number is about as long as its digits.
                *heap = heap.saturating_add(binary.len());
                values.push(value);
            }
            (
                Self::Text {
                    bytes,
                    offsets,
                    valid,
                },
                Kind::Uuid,
            ) if tag == TYPE_UUID => {
                let uuid = uuid::Uuid::from_slice(payload).ok()?;
                bytes.push_str(
                    uuid.hyphenated()
                        .encode_lower(&mut uuid::Uuid::encode_buffer()),
                );
                offsets.push(bytes.len());
                valid.push_valid();
            }
            (
                Self::Text {
                    bytes,
                    offsets,
                    valid,
                },
                Kind::Text { tag: expected },
            ) if tag == expected => {
                bytes.push_str(std::str::from_utf8(payload).ok()?);
                offsets.push(bytes.len());
                valid.push_valid();
            }
            _ => return None,
        }
        Some(())
    }

    /// Drops lanes past `rows`, undoing a partially decoded row.
    fn truncate(&mut self, rows: usize) {
        match self {
            Self::Integer(values, valid) => {
                values.truncate(rows);
                valid.truncate(rows);
            }
            Self::Boolean(values, valid) => {
                values.truncate(rows);
                valid.truncate(rows);
            }
            Self::Float(values, valid) => {
                values.truncate(rows);
                valid.truncate(rows);
            }
            Self::Values(values, _) => values.truncate(rows),
            Self::Text {
                bytes,
                offsets,
                valid,
            } => {
                offsets.truncate(rows + 1);
                bytes.truncate(offsets[rows]);
                valid.truncate(rows);
            }
        }
    }

    /// Bytes held so far, beyond the fixed per-lane slots.
    pub(super) fn variable_bytes(&self) -> usize {
        match self {
            Self::Text { bytes, .. } => bytes.len(),
            Self::Values(values, heap) => (values.len() * size_of::<Value>()).saturating_add(*heap),
            _ => 0,
        }
    }

    pub(super) fn finish(self) -> RawLanes {
        match self {
            Self::Integer(values, valid) => RawLanes::I64 {
                values,
                validity: valid.finish(),
            },
            Self::Boolean(values, valid) => RawLanes::Bool {
                values,
                validity: valid.finish(),
            },
            Self::Float(values, valid) => RawLanes::F64 {
                values,
                validity: valid.finish(),
            },
            Self::Values(values, _) => RawLanes::Values(values),
            Self::Text {
                bytes,
                offsets,
                valid,
            } => RawLanes::Utf8 {
                bytes,
                offsets,
                validity: valid.finish(),
            },
        }
    }
}
