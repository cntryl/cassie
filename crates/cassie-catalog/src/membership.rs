//! Hash lookup of a value among the rows of a subquery.

use std::collections::HashSet;
use std::mem::{discriminant, size_of, Discriminant};

use cassie_core::types::semantic::SemanticValue;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};
use cassie_runtime::CassieError;

type Field = SemanticValue<(), (), ()>;

/// Fewer rows than this are compared one by one.
const INDEXED_ROWS: usize = 9;

/// A kind of value for which SQL `=` holds exactly when the semantic values
/// are equal. Values of two kinds can be equal as well, by a rule of their
/// own, so an index answers only for the kind it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Integer,
    Text,
    Boolean,
    Typed(Discriminant<TypedValue>),
}

impl Kind {
    fn of(value: &Value) -> Option<Self> {
        match value {
            Value::Int64(_) => Some(Self::Integer),
            Value::String(_) => Some(Self::Text),
            Value::Bool(_) => Some(Self::Boolean),
            Value::Typed(
                typed @ (TypedValue::Numeric(_)
                | TypedValue::Date(_)
                | TypedValue::Time(_)
                | TypedValue::Timestamp(_)
                | TypedValue::TimestampTz(_)
                | TypedValue::Enum(_)),
            ) => Some(Self::Typed(discriminant(typed))),
            _ => None,
        }
    }
}

/// What a [`MembershipIndex`] knows about a row of values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Membership {
    /// Some row equals the values.
    Found,
    /// No row equals them, and every row was decided.
    Absent,
    /// No row equals them, but the rows with a NULL are undecided.
    Undecided,
}

/// The distinct rows of a subquery, by the values that `=` compares.
#[derive(Debug)]
pub struct MembershipIndex {
    kinds: Vec<Kind>,
    rows: HashSet<Vec<Field>>,
    /// The positions of the rows with a NULL field.
    with_null: Vec<usize>,
}

impl MembershipIndex {
    /// Indexes `rows` of `width` fields, or returns `None` when comparing
    /// them one by one is as cheap, or is the only way to decide `=`.
    ///
    /// # Errors
    /// Returns an error when the query is interrupted.
    pub fn build(
        rows: &[Vec<Value>],
        width: usize,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, CassieError> {
        if rows.len() < INDEXED_ROWS {
            return Ok(None);
        }
        let mut kinds: Vec<Option<Kind>> = vec![None; width];
        let mut index = Self {
            kinds: Vec::new(),
            rows: HashSet::with_capacity(rows.len()),
            with_null: Vec::new(),
        };
        for (position, fields) in rows.iter().enumerate() {
            controls.check_interruption()?;
            for (field, kind) in fields.iter().zip(&mut kinds) {
                if matches!(field, Value::Null) {
                    continue;
                }
                let Some(found) = Kind::of(field) else {
                    return Ok(None);
                };
                if *kind.get_or_insert(found) != found {
                    return Ok(None);
                }
            }
            if fields.iter().any(|field| matches!(field, Value::Null)) {
                index.with_null.push(position);
            } else {
                index
                    .rows
                    .insert(fields.iter().map(Field::from_value).collect());
            }
        }
        // A column of NULLs decides nothing about the values it is asked for.
        let Some(kinds) = kinds.into_iter().collect() else {
            return Ok(None);
        };
        index.kinds = kinds;
        Ok(Some(index))
    }

    /// The memory an index over `rows` can hold.
    ///
    /// # Errors
    /// Returns an error when the size cannot be represented.
    pub fn bytes(rows: &[Vec<Value>], width: usize) -> Result<usize, CassieError> {
        if rows.len() < INDEXED_ROWS {
            return Ok(0);
        }
        let fields = mul(width, size_of::<Field>())?;
        let mut bytes = add(
            hash_table_bytes::<Vec<Field>>(rows.len())?,
            mul(rows.len(), add(fields, size_of::<usize>())?)?,
        )?;
        for value in rows.iter().flatten() {
            bytes = add(
                bytes,
                match value {
                    // Timestamps in text are widened for comparison.
                    Value::String(text) => add(text.len(), 32)?,
                    Value::Typed(_) => 64,
                    _ => 0,
                },
            )?;
        }
        Ok(bytes)
    }

    /// Looks up `values`, or returns `None` when they are not of the kinds
    /// this index can decide.
    #[must_use]
    pub fn find(&self, values: &[Value]) -> Option<Membership> {
        let decidable = values.len() == self.kinds.len()
            && values
                .iter()
                .zip(&self.kinds)
                .all(|(value, kind)| Kind::of(value) == Some(*kind));
        if !decidable {
            return None;
        }
        let key = values.iter().map(Field::from_value).collect::<Vec<_>>();
        Some(if self.rows.contains(&key) {
            Membership::Found
        } else if self.with_null.is_empty() {
            Membership::Absent
        } else {
            Membership::Undecided
        })
    }

    /// The positions of the rows an [`Membership::Undecided`] answer is about.
    #[must_use]
    pub fn rows_with_null(&self) -> &[usize] {
        &self.with_null
    }
}
