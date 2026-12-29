//! Snapshot and field proof for the diagnostic grouped join. Consumers
//! re-bind both contributors, then run any remaining dimension normally.

use super::{
    check_controls, dimension, filter, fold, BinaryOp, DataType, Expr, QueryError, Relation,
    SourceExecutionEnv, StarJoin, TypedBatch, TypedScanStream, DEFAULT_BATCH_SIZE,
};
use crate::runtime::finished_inputs::partials::{Identity, View, DECODE_HEADROOM};
use crate::types::{ColumnName, Value};
use std::mem::size_of;

type Version = (u32, u64, u32, u64);

/// A producer groups by the dimension attribute, then by a fact key.
/// A reader restricts one of those keys and groups by the other, possibly
/// joining that surviving key to a fresh dimension first.
pub(in super::super) struct Plan<'a> {
    join: &'a StarJoin,
    attribute: &'a str,
    key: &'a str,
    measure: &'a str,
    pub(in super::super) identity: Identity,
}

fn int_field(relation: &Relation, reference: &str) -> Option<usize> {
    let name = reference
        .strip_prefix(&relation.qualifier)?
        .strip_prefix('.')?;
    relation.schema.fields.iter().position(|field| {
        field.name == name && field.data_type == DataType::Int && field.domain.is_none()
    })
}

fn primary_key(env: &SourceExecutionEnv<'_>, relation: &Relation, column: &str) -> bool {
    let Some(index) = int_field(relation, column) else {
        return false;
    };
    let constraints = env.cassie.catalog.get_constraints(&relation.collection);
    let mut keys = constraints.iter().filter(|entry| entry.primary_key);
    keys.next().is_some_and(|key| {
        key.field == relation.schema.fields[index].name
            && keys.next().is_none()
            && !crate::catalog::is_composite_primary_key_member(key, &constraints)
    })
}

/// Only total comparisons over the retained column and integer constants.
/// Keep evaluation on the regular typed predicate path.
fn restricted_column(terms: &[Expr]) -> Option<&str> {
    let [term] = terms else { return None };
    match term {
        Expr::Between {
            expr, low, high, ..
        } if matches!(low.as_ref(), Expr::IntegerLiteral(_))
            && matches!(high.as_ref(), Expr::IntegerLiteral(_)) =>
        {
            let Expr::Column(name) = expr.as_ref() else {
                return None;
            };
            Some(name)
        }
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => {
            let (Expr::Column(name), Expr::IntegerLiteral(_)) = (left.as_ref(), right.as_ref())
            else {
                return None;
            };
            Some(name)
        }
        _ => None,
    }
}

fn version(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation,
) -> Result<Option<Version>, QueryError> {
    let Some(mut stream) = TypedScanStream::open(
        env.cassie,
        env.session,
        &relation.collection,
        &relation.fields,
        env.controls,
    )?
    else {
        return Ok(None);
    };
    Ok(stream.prepare_finished_input())
}

impl<'a> Plan<'a> {
    /// The caller has verified statement-snapshot coverage for the complete
    /// join and rejected selected, distinct and non-additive plans.
    pub(in super::super) fn prepare(
        env: &SourceExecutionEnv<'_>,
        join: &'a StarJoin,
        keys: &'a [String],
        measure: &'a str,
    ) -> Result<Option<Self>, QueryError> {
        if join
            .relations
            .iter()
            .any(|r| !super::plain_identifier(&r.qualifier))
            || !join.joined_filter.is_empty()
            || join.search.is_some()
        {
            return Ok(None);
        }
        let Some((attribute, key)) = Self::roles(env, join, keys) else {
            return Ok(None);
        };
        let fact = &join.relations[0];
        let first = &join.relations[1];
        let edge = &join.edges[0];
        let (Some(probe), Some(build), Some(bucket), Some(other), Some(value)) = (
            int_field(fact, &edge.probe_key),
            int_field(first, &edge.dimension_key),
            int_field(first, attribute),
            int_field(fact, key),
            int_field(fact, measure),
        ) else {
            return Ok(None);
        };
        if probe == other
            || value == probe
            || value == other
            || bucket == build
            || !primary_key(env, first, &edge.dimension_key)
        {
            return Ok(None);
        }
        // These cursors and any subsequent producer scan read the very same
        // statement snapshot. Only complete heap cursors can supply a version.
        let Some(fact) = version(env, fact)? else {
            return Ok(None);
        };
        let Some(dimension) = version(env, first)? else {
            return Ok(None);
        };
        if fact.0 != dimension.0 || fact.1 == dimension.1 {
            return Ok(None);
        }
        Ok(Some(Self {
            join,
            attribute,
            key,
            measure,
            identity: Identity {
                fact,
                dimension,
                probe,
                build,
                attribute: bucket,
                key: other,
                measure: value,
            },
        }))
    }

    fn roles(
        env: &SourceExecutionEnv<'_>,
        join: &'a StarJoin,
        keys: &'a [String],
    ) -> Option<(&'a str, &'a str)> {
        match (keys, join.relations.as_slice()) {
            ([attribute, key], [fact, first])
                if fact.filter.is_empty() && first.filter.is_empty() =>
            {
                Some((attribute, key))
            }
            ([attribute], [fact, first]) if first.filter.is_empty() => {
                Some((attribute, restricted_column(&fact.filter)?))
            }
            ([label], [fact, first, last]) if fact.filter.is_empty() && last.filter.is_empty() => {
                let edge = &join.edges[1];
                if join.resolve(label)?.0 != 2 || !primary_key(env, last, &edge.dimension_key) {
                    return None;
                }
                Some((restricted_column(&first.filter)?, &edge.probe_key))
            }
            _ => None,
        }
    }

    pub(in super::super) fn replay(
        &self,
        env: &SourceExecutionEnv<'_>,
        view: &View,
        mut consume: impl FnMut(&TypedBatch) -> Result<(), QueryError>,
    ) -> Result<bool, QueryError> {
        let join = self.join;
        let last_stream = if let Some(last) = join.relations.get(2) {
            let Some(stream) = TypedScanStream::open(
                env.cassie,
                env.session,
                &last.collection,
                &last.fields,
                env.controls,
            )?
            else {
                return Ok(false);
            };
            Some((last, stream))
        } else {
            None
        };
        let rows = view.groups();
        let names = [self.attribute, self.key, self.measure, ""];
        let Some(text) = names.iter().try_fold(0usize, |bytes, name| {
            bytes.checked_add(ColumnName::text_bytes(name.len()))
        }) else {
            return Ok(false);
        };
        let values_bytes = rows.len() * names.len() * size_of::<Value>();
        // Recheck after opening the surviving stream. Allow for both the
        // scratch values and any dictionary entries, plus both name charges.
        // At most 4 x 256 integer lanes need offsets, codes, validity and
        // payload. Allow 64 bytes per lane and 64 KiB for batch owners.
        let memory = env.controls.request_memory();
        let scratch_bytes = values_bytes.saturating_add(text);
        let workspace = scratch_bytes.saturating_mul(2).saturating_add(128 * 1024);
        if !memory.has_headroom(workspace.max(DECODE_HEADROOM)) {
            return Ok(false);
        }
        let Some(mut scratch) = memory.reserve_optional(scratch_bytes) else {
            return Ok(false);
        };
        let schema = [
            (self.attribute.into(), DataType::Int),
            (self.key.into(), DataType::Int),
            (self.measure.into(), DataType::BigInt),
            ("".into(), DataType::BigInt),
        ];
        let mut values: [_; 4] = std::array::from_fn(|_| Vec::with_capacity(rows.len()));
        for (lane, row) in rows.iter().enumerate() {
            env.controls.check_interruption_at(lane)?;
            values[0].push(
                row.attribute
                    .map_or(Value::Null, |v| Value::Int64(i64::from(v))),
            );
            values[1].push(row.key.map_or(Value::Null, |v| Value::Int64(i64::from(v))));
            values[2].push(row.sum.map_or(Value::Null, Value::Int64));
            values[3].push(Value::Int64(row.count));
        }
        let batch = TypedBatch::from_columns(env.controls, &schema, &values, rows.len(), None)?;
        drop(values);
        drop(schema);
        // The batch still shares the names we created, including their Arc
        // headers. Only the temporary value vectors have been released.
        scratch.shrink_to(text);

        let predicate = join.relations[..2].iter().find_map(|r| r.filter.first());
        let batch = filter(env, batch, predicate, None)?;
        let Some((last, mut stream)) = last_stream else {
            #[cfg(test)]
            crate::executor::execution::statement_visibility::after_left_source_read();
            check_controls(env.controls)?;
            consume(&batch)?;
            return Ok(true);
        };
        let dimensions = [dimension::load(env, &mut stream, last, None)?];
        #[cfg(test)]
        crate::executor::execution::statement_visibility::after_left_source_read();
        let builds = dimension::build(env, &join.edges[1..], &dimensions)?;
        fold(
            env,
            &batch,
            &builds,
            (None, None),
            DEFAULT_BATCH_SIZE,
            None,
            &mut consume,
        )?;
        check_controls(env.controls)?;
        dimensions[0].publish();
        Ok(true)
    }
}
