//! The page proof for typed lanes: a dense, current, alias-free schema whose
//! selected fields all have a native lane carrier, and frames that carry
//! every field in strict order. A selected field may be SQL NULL. Any row
//! outside the proof is left to the document cursor, with its own hooks,
//! errors and NULL semantics.

use std::collections::HashSet;

use cassie_core::types::lanes::{LaneValidity, RawLanes};
use cassie_core::types::DataType;
use cassie_sql::column_identifier::ColumnIdentifierPath;

use crate::row_blob::{
    RowSchema, FORMAT_VERSION, MAGIC, TYPE_BOOL, TYPE_DATE, TYPE_I64, TYPE_NULL, TYPE_STRING,
};

const MAX_FIELDS: usize = 64;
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
    /// UTF-8 text under the declared type tag.
    Text { tag: u8 },
}

pub(crate) struct LaneProof {
    /// Selected schema positions, ascending, with their lane kinds.
    selected: Vec<(usize, Kind)>,
    /// For each schema position, its lane and kind when selected.
    slots: Vec<Option<(usize, Kind)>>,
    /// The selected fields' stored names, in lane order, shared by every page.
    names: std::sync::Arc<[String]>,
    width: usize,
    /// The exact frame bytes every proven row starts with, through the presence bitmap.
    prefix: Vec<u8>,
    bitmap: usize,
    count: [u8; 4],
}

impl LaneProof {
    pub(crate) fn resolve(schema: &RowSchema, projection: &HashSet<String>) -> Option<Self> {
        let width = schema.fields.len();
        if width > MAX_FIELDS
            || projection.is_empty()
            || schema.next_field_id != u32::try_from(width + 1).ok()?
        {
            return None;
        }
        let mut keys = Vec::with_capacity(width);
        let mut selected = Vec::with_capacity(projection.len());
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
            keys.push(field.normalized_name.as_str());
            if projection.contains(&field.normalized_name) {
                selected.push((index, kind(&field.data_type)?));
            }
        }
        keys.sort_unstable();
        if selected.len() != projection.len() || keys.windows(2).any(|pair| pair[0] == pair[1]) {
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
        let names = selected
            .iter()
            .map(|(index, _)| schema.fields[*index].name.clone())
            .collect();
        let mut slots = vec![None; width];
        for (lane, (index, kind)) in selected.iter().enumerate() {
            slots[*index] = Some((lane, *kind));
        }
        Some(Self {
            selected,
            slots,
            names,
            width,
            prefix,
            bitmap,
            count: count.to_be_bytes(),
        })
    }

    /// Identifies this proof's decode: two proofs with equal keys decode
    /// every row blob to the same lanes.
    pub(super) fn cache_key(&self) -> Vec<u8> {
        let mut key = Vec::with_capacity(self.prefix.len() + 24 * self.selected.len());
        key.extend_from_slice(
            &u32::try_from(self.prefix.len())
                .unwrap_or(u32::MAX)
                .to_be_bytes(),
        );
        key.extend_from_slice(&self.prefix);
        for ((index, kind), name) in self.selected.iter().zip(self.names.iter()) {
            key.extend_from_slice(&u32::try_from(*index).unwrap_or(u32::MAX).to_be_bytes());
            match kind {
                Kind::Integer { min, max } => {
                    key.push(0);
                    key.extend_from_slice(&min.to_be_bytes());
                    key.extend_from_slice(&max.to_be_bytes());
                }
                Kind::Boolean => key.push(1),
                Kind::Text { tag } => key.extend_from_slice(&[2, *tag]),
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
        if self.decode_into(raw, &mut Lanes(lanes)).is_some() {
            return true;
        }
        for lane in lanes {
            lane.truncate(rows);
        }
        false
    }

    /// One row's selected values in lane order, or `None` when the frame is
    /// outside the proof and must take the document path.
    pub(crate) fn decode_row(&self, raw: &[u8]) -> Option<Vec<ProvenValue>> {
        let mut row = Row(Vec::with_capacity(self.selected.len()));
        self.decode_into(raw, &mut row)?;
        Some(row.0)
    }

    fn decode_into(&self, raw: &[u8], lanes: &mut impl Sink) -> Option<()> {
        let frame = raw.strip_prefix(self.prefix.as_slice())?;
        let (nulls, frame) = frame.split_at_checked(self.bitmap)?;
        let frame = frame.strip_prefix(self.count.as_slice())?;
        let directory_bytes = self.width.checked_mul(ENTRY_BYTES)?;
        let directory = frame.get(..directory_bytes)?;
        let payload = &frame[directory_bytes..];
        let mut covered = 0;
        for (index, entry) in directory.as_chunks::<ENTRY_BYTES>().0.iter().enumerate() {
            let word = |at: usize| {
                u32::from_be_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]])
            };
            let tag = entry[4];
            let offset = usize::try_from(word(5)).ok()?;
            let len = usize::try_from(word(9)).ok()?;
            if word(0) != u32::try_from(index + 1).ok()? || offset != covered {
                return None;
            }
            covered = offset.checked_add(len)?;
            let bytes = payload.get(offset..covered)?;
            let null = nulls[index / 8] & (1 << (index % 8)) != 0;
            // The row decoder reads a NULL bit before the tag; only agreeing
            // frames are proven, so a disagreement keeps its document error.
            if null != (tag == TYPE_NULL) || (null && len != 0) {
                return None;
            }
            if let Some((lane, kind)) = self.slots[index] {
                if null {
                    lanes.push_null(lane)?;
                } else {
                    lanes.push(lane, kind, tag, bytes)?;
                }
            }
        }
        // The directory holds exactly `width` entries, so every selected
        // position was visited.
        (covered == payload.len()).then_some(())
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
        DataType::Text => Kind::Text { tag: TYPE_STRING },
        DataType::Date => Kind::Text { tag: TYPE_DATE },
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
            Kind::Text { .. } => {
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

    /// Text bytes held so far, beyond the fixed per-lane slots.
    pub(super) fn text_bytes(&self) -> usize {
        match self {
            Self::Text { bytes, .. } => bytes.len(),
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
