use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;
use std::mem::size_of;

use cassie_core::request::accounted::retained::{add, hash_table_bytes, mul};
use cassie_core::types::DataType;

use super::SnapshotControls;

/// Heap backing in addition to a value's inline slot. Source capacities bound
/// the corresponding clone, including sparse containers and nested buffers.
pub trait HeapBytes<C: SnapshotControls> {
    /// Returns the recursively owned heap bytes, excluding the value's inline slot.
    ///
    /// # Errors
    /// Returns the caller's interruption or accounting error.
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error>;
}

macro_rules! copy_heap {
    ($($kind:ty),* $(,)?) => {$ (
        impl<C: SnapshotControls> HeapBytes<C> for $kind {
            fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
                fn require_copy<T: Copy>(_: &T) {}
                require_copy(self);
                controls.check_interruption()?;
                Ok(0)
            }
        }
    )*};
}

copy_heap!(
    bool,
    u8,
    u16,
    u32,
    u64,
    i64,
    usize,
    f32,
    f64,
    cassie_sql::declarations::DefaultSequenceOwnership,
    cassie_core::types::ObjectIdKind,
    cassie_core::types::extended::ExtendedType,
);

impl<C: SnapshotControls> HeapBytes<C> for String {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        Ok(self.capacity())
    }
}

impl<C: SnapshotControls, T: HeapBytes<C>> HeapBytes<C> for Option<T> {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        self.as_ref()
            .map_or(Ok(0), |value| value.heap_bytes(controls))
    }
}

impl<C: SnapshotControls, T: HeapBytes<C>> HeapBytes<C> for Box<T> {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        add(size_of::<T>(), self.as_ref().heap_bytes(controls)?).map_err(Into::into)
    }
}

impl<C: SnapshotControls, T: HeapBytes<C>> HeapBytes<C> for Vec<T> {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        let backing = mul(self.capacity(), size_of::<T>())?;
        self.iter().try_fold(backing, |bytes, item| {
            add(bytes, item.heap_bytes(controls)?).map_err(Into::into)
        })
    }
}

impl<C: SnapshotControls, K: HeapBytes<C>, V: HeapBytes<C>, S: BuildHasher> HeapBytes<C>
    for HashMap<K, V, S>
{
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        self.iter().try_fold(
            hash_table_bytes::<(K, V)>(self.capacity())?,
            |bytes, (key, value)| {
                add(
                    add(bytes, key.heap_bytes(controls)?)?,
                    value.heap_bytes(controls)?,
                )
                .map_err(Into::into)
            },
        )
    }
}

// This is the existing retained JSON BTree bound generalized to typed maps:
// eleven occupied/unused slots and sixteen pointer words per entry. An empty
// map may retain a root after deletion. Requalify with Rust's BTree layout.
fn tree_backing<K, V>(
    entries: usize,
) -> Result<usize, cassie_core::request::accounted::AccountingError> {
    mul(
        entries.max(1),
        add(
            mul(11, add(size_of::<K>(), size_of::<V>())?)?,
            16 * size_of::<usize>(),
        )?,
    )
}

impl<C: SnapshotControls, K: HeapBytes<C> + Ord, V: HeapBytes<C>> HeapBytes<C> for BTreeMap<K, V> {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        self.iter()
            .try_fold(tree_backing::<K, V>(self.len())?, |bytes, (key, value)| {
                add(
                    add(bytes, key.heap_bytes(controls)?)?,
                    value.heap_bytes(controls)?,
                )
                .map_err(Into::into)
            })
    }
}

impl<C: SnapshotControls, T: HeapBytes<C> + Ord> HeapBytes<C> for BTreeSet<T> {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        self.iter()
            .try_fold(tree_backing::<T, ()>(self.len())?, |bytes, value| {
                add(bytes, value.heap_bytes(controls)?).map_err(Into::into)
            })
    }
}

impl<C: SnapshotControls> HeapBytes<C> for serde_json::Value {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        match self {
            Self::String(value) => value.heap_bytes(controls),
            Self::Array(values) => values.heap_bytes(controls),
            Self::Object(values) => values.iter().try_fold(
                mul(
                    values.len().max(1),
                    cassie_core::request::accounted::json::JSON_MAP_ENTRY_BYTES,
                )?,
                |bytes, (key, value)| {
                    add(
                        add(bytes, key.heap_bytes(controls)?)?,
                        value.heap_bytes(controls)?,
                    )
                    .map_err(Into::into)
                },
            ),
            Self::Number(value) => add(mul(value.as_str().len(), 2)?, 64).map_err(Into::into),
            Self::Null | Self::Bool(_) => Ok(0),
        }
    }
}

impl<C: SnapshotControls> HeapBytes<C> for DataType {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        controls.check_interruption()?;
        match self {
            Self::Array(inner) => inner.heap_bytes(controls),
            Self::Char { length } | Self::Varchar { length } => length.heap_bytes(controls),
            Self::Vector(width) => width.heap_bytes(controls),
            Self::ObjectId(kind) => kind.heap_bytes(controls),
            Self::Extended(kind) => kind.heap_bytes(controls),
            // A composite descriptor is shared behind an `Arc`; a clone
            // retains no copy.
            Self::Composite(_)
            | Self::Domain(_)
            | Self::Enum(_)
            | Self::Null
            | Self::SmallInt
            | Self::Int
            | Self::BigInt
            | Self::Float
            | Self::Boolean
            | Self::Name
            | Self::Text
            | Self::Uuid
            | Self::Bytea
            | Self::Date
            | Self::Time
            | Self::Timestamp
            | Self::Json
            | Self::Jsonb
            | Self::JsonPath => Ok(0),
        }
    }
}

impl<C: SnapshotControls> HeapBytes<C> for cassie_sql::ast::Expr<C::ExpressionAttachment> {
    fn heap_bytes(&self, controls: &C) -> Result<usize, C::Error> {
        // The clone footprint includes the inline root; Box<T> owns that slot.
        Ok(controls
            .expression_clone_bytes(self)?
            .saturating_sub(size_of::<Self>()))
    }
}
