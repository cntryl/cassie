//! Hash lookup of values among the rows of a subquery.

use std::collections::HashMap;
use std::mem::{discriminant, size_of, Discriminant};

use cassie_core::types::semantic::SemanticValue;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};
use cassie_runtime::CassieError;

type Field = SemanticValue<(), (), ()>;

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

/// Rows by the values that `=` compares, with a `V` for all that are equal.
#[derive(Debug)]
pub struct KeyIndex<V> {
    kinds: Vec<Kind>,
    rows: HashMap<Vec<Field>, V>,
    /// The positions of the rows with a NULL field.
    with_null: Vec<usize>,
}

impl<V: Default> KeyIndex<V> {
    /// Indexes `rows` of `width` fields and gives `add` the position of each
    /// one without a NULL. `None` when only comparing the rows one by one can
    /// decide `=`.
    ///
    /// # Errors
    /// Returns an error when the query is interrupted.
    pub fn build(
        rows: &[Vec<Value>],
        width: usize,
        controls: &QueryExecutionControls,
        mut add: impl FnMut(&mut V, usize),
    ) -> Result<Option<Self>, CassieError> {
        let mut kinds: Vec<Option<Kind>> = vec![None; width];
        let mut index = Self {
            kinds: Vec::new(),
            rows: HashMap::with_capacity(rows.len()),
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
                let key = fields.iter().map(Field::from_value).collect();
                add(index.rows.entry(key).or_default(), position);
            }
        }
        // A column of NULLs decides nothing about the values it is asked for.
        let Some(kinds) = kinds.into_iter().collect() else {
            return Ok(None);
        };
        index.kinds = kinds;
        Ok(Some(index))
    }

    /// The memory an index over `rows` can hold, without what is in each `V`.
    ///
    /// # Errors
    /// Returns an error when the size cannot be represented.
    pub fn bytes(rows: &[Vec<Value>], width: usize) -> Result<usize, CassieError> {
        let fields = mul(width, size_of::<Field>())?;
        let mut bytes = add(
            hash_table_bytes::<(Vec<Field>, V)>(rows.len())?,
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

    /// What the rows that equal `values` have, if there are any. `None` when
    /// `values` are not of the kinds that this index can decide.
    #[must_use]
    pub fn find(&self, values: &[Value]) -> Option<Option<&V>> {
        let decidable = values.len() == self.kinds.len()
            && values
                .iter()
                .zip(&self.kinds)
                .all(|(value, kind)| Kind::of(value) == Some(*kind));
        decidable.then(|| {
            let key = values.iter().map(Field::from_value).collect::<Vec<_>>();
            self.rows.get(&key)
        })
    }
}

/// The distinct rows of a subquery.
#[derive(Debug)]
pub struct MembershipIndex(KeyIndex<()>);

impl MembershipIndex {
    /// Indexes `rows` of `width` fields, or returns `None` when only
    /// comparing them one by one can decide `=`.
    ///
    /// # Errors
    /// Returns an error when the query is interrupted.
    pub fn build(
        rows: &[Vec<Value>],
        width: usize,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, CassieError> {
        Ok(KeyIndex::build(rows, width, controls, |(), _| {})?.map(Self))
    }

    /// The memory an index over `rows` can hold.
    ///
    /// # Errors
    /// Returns an error when the size cannot be represented.
    pub fn bytes(rows: &[Vec<Value>], width: usize) -> Result<usize, CassieError> {
        KeyIndex::<()>::bytes(rows, width)
    }

    /// Looks up `values`, or returns `None` when they are not of the kinds
    /// this index can decide.
    #[must_use]
    pub fn find(&self, values: &[Value]) -> Option<Membership> {
        self.0.find(values).map(|found| match found {
            Some(()) => Membership::Found,
            None if self.0.with_null.is_empty() => Membership::Absent,
            None => Membership::Undecided,
        })
    }

    /// The positions of the rows an [`Membership::Undecided`] answer is about.
    #[must_use]
    pub fn rows_with_null(&self) -> &[usize] {
        &self.0.with_null
    }
}
