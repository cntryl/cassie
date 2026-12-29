//! A step in a terminal-only DISTINCT chain can use a verified integer
//! directly. A declined hit still belongs to the ordinary row converter.

use crate::types::ColumnName;
use std::mem::size_of;

use crate::types::row_identity::is_row_identity_column;
use cassie_executor::typed_read_policy::ProvenLayout;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::memory::retained::{add, lookup_bytes, mul};
use cassie_runtime::CassieError;
use cassie_storage::adapter::ProvenValue;

use super::projection::{simple_qualified_field, Hit};
use super::{
    integer_type, BatchRow, ChainOutput, DataType, JoinRows, Probe, QueryError, Relation,
    SourceExecutionEnv, Value,
};

pub(super) enum Shape {
    General,
    Link {
        incoming: usize,
        outgoing: usize,
    },
    Terminal {
        incoming: usize,
        fields: AccountedVec<usize>,
        fixed: usize,
    },
}

pub(super) enum Action {
    /// Convert and check this same read with the ordinary visitor.
    Qualify,
    /// A rejected hit, a NULL link, or a completed terminal row.
    Done,
    Follow(i64),
}

fn key_position(relation: &Relation<'_>, column: &str) -> Option<usize> {
    let (qualifier, name) = simple_qualified_field(column)?;
    if qualifier != relation.qualifier
        || is_row_identity_column(name)
        || relation
            .schema
            .fields
            .iter()
            .any(|field| field.name == column)
    {
        return None;
    }
    relation
        .schema
        .fields
        .iter()
        .position(|field| field.name == name && integer_type(&field.data_type))
}

impl Shape {
    /// Bind catalog positions once. Only a proven hit may map them to stored
    /// lanes. For projected links both fields must be present by exact name.
    pub(super) fn bind(
        env: &SourceExecutionEnv<'_>,
        probe: &Probe<'_>,
        next: Option<&Probe<'_>>,
        kept: Option<&ChainOutput>,
    ) -> Result<Self, CassieError> {
        let relation = &probe.relation;
        if !relation.predicates.is_empty()
            || !matches!(relation.rows.borrow().qualifiers(), [only] if only == &relation.qualifier)
        {
            return Ok(Self::General);
        }
        let Some(incoming) = key_position(relation, probe.right) else {
            return Ok(Self::General);
        };
        if let Some(next) = next {
            let Some(outgoing) = key_position(relation, next.left) else {
                return Ok(Self::General);
            };
            if let Some(projection) = &relation.projection {
                let selected = |index: usize| {
                    projection
                        .fields
                        .contains(&relation.schema.fields[index].name)
                };
                if !selected(incoming) || !selected(outgoing) {
                    return Ok(Self::General);
                }
            }
            return Ok(Self::Link { incoming, outgoing });
        }
        let Some(kept) = kept.filter(|_| relation.projection.is_none()) else {
            return Ok(Self::General);
        };
        // Plain integer and text rows carry no extra type metadata. The
        // output uses one exact qualified alias per field, in demand order.
        let mut fields = AccountedVec::try_new(env.controls)?;
        let mut names = 0;
        for (_, name) in &kept.fields {
            let Some(index) = relation.schema.fields.iter().position(|field| {
                field.name == *name
                    && (integer_type(&field.data_type) || field.data_type == DataType::Text)
            }) else {
                return Ok(Self::General);
            };
            fields.try_push_with(0, || index)?;
            let alias = add(add(relation.qualifier.len(), 1)?, name.len())?;
            names = add(names, add(name.len(), alias)?)?;
        }
        let slots = mul(
            fields.len(),
            size_of::<(ColumnName, Value)>() + size_of::<(String, usize)>(),
        )?;
        let fixed = add(
            add(slots, names)?,
            lookup_bytes(mul(2, fields.len())?, names)?,
        )?;
        Ok(Self::Terminal {
            incoming,
            fields,
            fixed,
        })
    }

    pub(super) fn apply(
        &self,
        relation: &Relation<'_>,
        hit: &mut Hit<'_>,
        key: i64,
        output: &mut JoinRows,
    ) -> Result<Action, QueryError> {
        let action = match (self, hit) {
            (Self::Link { incoming, outgoing }, Hit::Proven(values, layout)) => follow(
                &values[layout.lane(*incoming)],
                &values[layout.lane(*outgoing)],
                key,
            ),
            (Self::Link { incoming, outgoing }, Hit::Document(doc))
                if relation.projection.is_some() =>
            {
                let read = |index: usize| {
                    projected_integer(&doc.payload, &relation.schema.fields[index].name)
                };
                match (read(*incoming), read(*outgoing)) {
                    (Some(right), Some(next)) => follow(&right, &next, key),
                    _ => Action::Qualify,
                }
            }
            (
                Self::Terminal {
                    incoming,
                    fields,
                    fixed,
                },
                Hit::Proven(values, layout),
            ) => match values[layout.lane(*incoming)] {
                ProvenValue::Integer(actual) if actual == key => {
                    return emit(relation, values, layout, fields.as_slice(), *fixed, output);
                }
                ProvenValue::Integer(_) | ProvenValue::Null => Action::Done,
                _ => Action::Qualify,
            },
            _ => Action::Qualify,
        };
        Ok(action)
    }
}

/// The ordinary projected reader looks up an exact name before any parsed
/// alternatives. Missing, historical and coerced fields need that reader.
pub(super) fn projected_integer(payload: &serde_json::Value, name: &str) -> Option<ProvenValue> {
    let value = payload.as_object()?.get(name)?;
    if value.is_null() {
        Some(ProvenValue::Null)
    } else {
        value.as_i64().map(ProvenValue::Integer)
    }
}

fn follow(right: &ProvenValue, next: &ProvenValue, key: i64) -> Action {
    match (right, next) {
        (ProvenValue::Integer(actual), ProvenValue::Integer(next)) if *actual == key => {
            Action::Follow(*next)
        }
        (
            ProvenValue::Integer(_) | ProvenValue::Null,
            ProvenValue::Integer(_) | ProvenValue::Null,
        ) => Action::Done,
        _ => Action::Qualify,
    }
}

/// Verify the whole output before moving any value. The join admission
/// covers the text allocation after the point reader's reservation drops.
fn emit(
    relation: &Relation<'_>,
    values: &mut [ProvenValue],
    layout: &ProvenLayout,
    fields: &[usize],
    mut bytes: usize,
    output: &mut JoinRows,
) -> Result<Action, QueryError> {
    for &index in fields {
        let kind = &relation.schema.fields[index].data_type;
        match &values[layout.lane(index)] {
            ProvenValue::Null => {}
            ProvenValue::Integer(_) if integer_type(kind) => {}
            ProvenValue::Text(text) if *kind == DataType::Text => {
                bytes = add(bytes, text.capacity())?;
            }
            _ => return Ok(Action::Qualify),
        }
    }
    output.try_push_payload(bytes, || {
        #[cfg(test)]
        super::compact_tests::alias_build();
        let mut entries = Vec::with_capacity(fields.len());
        let mut aliases = Vec::with_capacity(fields.len());
        for &index in fields {
            let name = &relation.schema.fields[index].name;
            let value = match std::mem::replace(&mut values[layout.lane(index)], ProvenValue::Null)
            {
                ProvenValue::Integer(value) => Value::Int64(value),
                ProvenValue::Text(text) => Value::String(text),
                ProvenValue::Null => Value::Null,
                ProvenValue::Boolean(_) => unreachable!("verified integer or text"),
            };
            let mut alias = String::with_capacity(relation.qualifier.len() + 1 + name.len());
            alias.push_str(&relation.qualifier);
            alias.push('.');
            alias.push_str(name);
            aliases.push((alias.into(), entries.len()));
            entries.push((name.into(), value));
        }
        BatchRow::with_aliases(entries, aliases)
    })?;
    Ok(Action::Done)
}
