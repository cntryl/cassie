//! Seek a generated join's unique integer key or share a single growing
//! directory of scanned rows. In both cases the caller still evaluates ON.
use super::super::super::super::{
    row_lookup_columns, source_shape, BatchRow, JoinKind, QueryError, QuerySource,
    SourceExecutionEnv, Value,
};
use super::{
    probe, visit_index, IndexMeta, PreparedScalarIndexScan, Relation, Seek, LOCATOR_BYTES,
};
use crate::catalog::{CatalogQueryIndexes, IndexKind};
use crate::executor::execution::statement_snapshot;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::semantic_index::KeyedMap;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, mul};
use std::cell::OnceCell;
use std::mem::size_of;

struct Unique {
    index: IndexMeta,
    prepared: OnceCell<PreparedScalarIndexScan>,
    hit: Option<BatchRow>,
}

enum Access {
    Unique(Box<Unique>),
    Scan {
        groups: KeyedMap<i64, AccountedVec<BatchRow>>,
        position: usize,
        exhausted: bool,
    },
}

pub(in crate::executor::execution) struct PullLookup {
    left_key: String,
    right_key: String,
    key: Option<i64>,
    access: Access,
    _memory: QueryMemoryReservation,
}

fn relation<'a>(
    env: &SourceExecutionEnv<'_>,
    source: &'a QuerySource,
) -> Result<Option<(Relation<'a>, Option<QueryMemoryReservation>)>, QueryError> {
    let (collection, qualifier) = match source {
        QuerySource::Collection(name) => (name.as_str(), name.as_str().to_owned()),
        QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } if column_aliases.is_empty() => {
            let QuerySource::Collection(name) = source.as_ref() else {
                return Ok(None);
            };
            (name.as_str(), cassie_binder::aliases::qualifier(alias))
        }
        _ => return Ok(None),
    };
    let (schema, memory) = env
        .cassie
        .catalog
        .clone_schema_with_controls(collection, env.controls)?;
    Ok(schema.and_then(|schema| {
        Relation::from_schema(env, collection, qualifier, schema).map(|relation| (relation, memory))
    }))
}

// The retained locator and prepared scan each copy the descriptor. Admit
// both before cloning, including option nodes and normalized key scratch.
fn unique_index(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation<'_>,
    field: &str,
    memory: &mut QueryMemoryReservation,
) -> Result<Option<IndexMeta>, QueryError> {
    let indexes = env.cassie.catalog.list_query_indexes(relation.collection);
    let Some(index) = indexes.iter().find(|index| {
        index.kind == IndexKind::Scalar
            && probe::single_unique_key(index)
            && index.predicate.is_none()
            && index.expressions.is_empty()
            && index.include_fields.is_empty()
            && crate::sql::ColumnIdentifierPath::matches_stored_field(
                field,
                index.fields.first().unwrap_or(&index.field),
            )
    }) else {
        return Ok(None);
    };
    let mut bytes = add(
        index.collection.len(),
        add(index.name.len(), index.field.len())?,
    )?;
    if let Some(key) = index.fields.first() {
        bytes = add(bytes, add(size_of::<String>(), key.len())?)?;
    }
    for (name, value) in &index.options {
        let node = 32 * size_of::<(String, String)>();
        bytes = add(bytes, add(node, add(name.len(), value.len())?)?)?;
    }
    memory.try_grow(mul(3, bytes)?)?;
    Ok(relation
        .can_use_integer_index(env, index)
        .then(|| index.clone()))
}

impl PullLookup {
    pub(in crate::executor::execution) fn select(
        env: &SourceExecutionEnv<'_>,
        source: &QuerySource,
        left_row: &BatchRow,
        template: &BatchRow,
    ) -> Result<Option<Box<Self>>, QueryError> {
        let QuerySource::Join {
            left,
            right,
            on,
            using,
            kind,
        } = source
        else {
            return Ok(None);
        };
        if !using.is_empty()
            || !matches!(kind, JoinKind::Inner | JoinKind::Left)
            || !matches!(on, super::Expr::Binary { op: super::BinaryOp::Eq, left, right }
                if matches!(left.as_ref(), super::Expr::Column(_)) && matches!(right.as_ref(), super::Expr::Column(_)))
            || !matches!(source_shape::unaliased(left), QuerySource::TableFunction {function, ..}
                if crate::sql::table_sources::is_unnest(&function.name))
        {
            return Ok(None);
        }
        let QuerySource::Collection(name) = source_shape::unaliased(right) else {
            return Ok(None);
        };
        if env.session.is_none()
            || !statement_snapshot::covers(env, [name.as_str()])?
            || !super::scan::uses_controlled_row_scan(env.cassie, name)
        {
            return Ok(None);
        }
        let mut memory = env.controls.reserve_query_memory(add(
            add(size_of::<Self>() + size_of::<Unique>(), LOCATOR_BYTES)?,
            super::super::super::combined_row_bytes(left_row, template)?,
        )?)?;
        let Some((relation, _schema)) = relation(env, right)? else {
            return Ok(None);
        };
        let left_columns = row_lookup_columns(std::slice::from_ref(left_row));
        let right_columns = row_lookup_columns(std::slice::from_ref(template));
        let Some(keys) = super::super::merge_join_keys(on, &left_columns, &right_columns) else {
            return Ok(None);
        };
        if keys.nulls_equal || keys.domain != NumericComparisonDomain::Exact {
            return Ok(None);
        }
        let Some(field) = super::super::join_field_for_collection(&keys.right, &relation.qualifier)
        else {
            return Ok(None);
        };
        if relation.key_type(&field).is_none() {
            return Ok(None);
        }
        let mut index = unique_index(env, &relation, &field, &mut memory)?;
        if !relation.verify_index_locator(env, index.as_mut())? {
            return Ok(None);
        }
        let access = match index {
            Some(index) => Access::Unique(Box::new(Unique {
                index,
                prepared: OnceCell::new(),
                hit: None,
            })),
            None => Access::Scan {
                groups: KeyedMap::new(Some(env.controls))?,
                position: 0,
                exhausted: false,
            },
        };
        Ok(Some(Box::new(Self {
            left_key: keys.left,
            right_key: keys.right,
            key: None,
            access,
            _memory: memory,
        })))
    }

    /// A mixed carrier cannot be narrowed to an integer probe. The caller
    /// returns to the ordinary cursor if the value is outside this domain.
    pub(in crate::executor::execution) fn start(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        source: &QuerySource,
        left: &BatchRow,
    ) -> Result<bool, QueryError> {
        self.key = match left.get(&self.left_key) {
            Some(Value::Int64(key)) => Some(*key),
            Some(Value::Null) => None,
            _ => return Ok(false),
        };
        match &mut self.access {
            Access::Scan { position, .. } => *position = 0,
            Access::Unique(unique) => {
                unique.hit = None;
                if let Some(key) = self.key {
                    let Some((mut relation, _schema)) = relation(env, source)? else {
                        return Ok(false);
                    };
                    relation.project_pulled(env)?;
                    let entries = visit_index(
                        env,
                        &relation,
                        (&unique.index, &unique.prepared),
                        Seek::Equality(key),
                        |row, accepted| {
                            #[cfg(test)]
                            crate::executor::execution::source::source_set_function::probe::after_index_row();
                            if accepted
                                && matches!(row.get(&self.right_key), Some(Value::Int64(actual)) if *actual == key)
                            {
                                unique.hit = Some(row);
                            }
                            Ok(())
                        },
                    )?;
                    if entries > 1 || (entries == 1 && unique.hit.is_none()) {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    pub(in crate::executor::execution) fn needs_scan(&self) -> bool {
        self.key.is_some()
            && matches!(
                self.access,
                Access::Scan {
                    exhausted: false,
                    ..
                }
            )
    }

    pub(in crate::executor::execution) fn next(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        mut read: impl FnMut() -> Result<Option<BatchRow>, QueryError>,
    ) -> Result<Option<&BatchRow>, QueryError> {
        let Some(key) = self.key else { return Ok(None) };
        let (groups, position, exhausted) = match &mut self.access {
            Access::Unique(unique) => {
                self.key = None;
                return Ok(unique.hit.as_ref());
            }
            Access::Scan {
                groups,
                position,
                exhausted,
            } => (groups, position, exhausted),
        };
        while !*exhausted && groups.get(&key).is_none_or(|rows| rows.len() <= *position) {
            env.controls.check_interruption()?;
            let Some(row) = read()? else {
                *exhausted = true;
                break;
            };
            let value = match row.get(&self.right_key) {
                Some(Value::Int64(value)) => *value,
                Some(Value::Null) => continue,
                _ => {
                    return Err(QueryError::General(
                        "integer join column has an incompatible value".into(),
                    ))
                }
            };
            super::super::exact_integer::bucket(env, groups, value)?.try_push_with(0, || row)?;
        }
        let row = groups
            .get(&key)
            .and_then(|rows| rows.as_slice().get(*position));
        if row.is_some() {
            *position += 1;
        }
        Ok(row)
    }
}
