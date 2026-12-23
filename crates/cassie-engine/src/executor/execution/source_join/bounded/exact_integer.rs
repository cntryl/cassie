//! Bounded row-store hash joins for exact integer equality.
use cassie_storage::adapter::QueryStorageRequest;
use std::mem::size_of;
use std::sync::Arc;

use super::super::{JoinResult, JoinRows, PendingJoinDiagnostic};
use super::{
    check_timeout, combine_rows, join_field_for_collection, project_source_row, BatchRow,
    JoinRetentionContext, JoinRetentionPhase, JoinSide, QueryError, SourceExecutionEnv,
    SourceRowShape, StreamingJoinSpec,
};
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::semantic_index::{Entry, KeyedMap};
use crate::types::DataType;
use cassie_catalog::CollectionSchema;
use cassie_runtime::accounted::{Accounted, AccountedVec};
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use cassie_runtime::memory::retained::add;
use cassie_storage::adapter::{DocumentRef, RowDecode, RowTraversal};

pub(super) struct IntegerColumns {
    left: IntegerColumn,
    right: IntegerColumn,
}

impl IntegerColumns {
    pub(super) fn for_spec(
        env: &SourceExecutionEnv<'_>,
        spec: &StreamingJoinSpec<'_>,
    ) -> Result<Option<Self>, QueryError> {
        if spec.keys.domain != NumericComparisonDomain::Exact || spec.keys.nulls_equal {
            return Ok(None);
        }
        let Some(left) = IntegerColumn::select(env, spec.left_collection, &spec.keys.left)? else {
            return Ok(None);
        };
        let Some(right) = IntegerColumn::select(env, spec.right_collection, &spec.keys.right)?
        else {
            return Ok(None);
        };
        Ok(Some(Self { left, right }))
    }
}

struct IntegerColumn {
    schema: CollectionSchema,
    index: usize,
    _schema_memory: Option<QueryMemoryReservation>,
}

impl IntegerColumn {
    fn select(
        env: &SourceExecutionEnv<'_>,
        collection: &str,
        key: &str,
    ) -> Result<Option<Self>, QueryError> {
        let Some(key) = join_field_for_collection(key, collection) else {
            return Ok(None);
        };
        let position = |schema: &CollectionSchema| {
            schema.fields.iter().position(|field| {
                matches!(
                    field.data_type,
                    DataType::SmallInt | DataType::Int | DataType::BigInt
                ) && crate::sql::ColumnIdentifierPath::matches_stored_field(&key, &field.name)
            })
        };
        let catalog = &env.cassie.catalog;
        if catalog
            .inspect_collection_schema(collection, position)
            .flatten()
            .is_none()
        {
            return Ok(None);
        }
        let (schema, memory) = catalog.clone_schema_with_controls(collection, env.controls)?;
        Ok(schema.and_then(|schema| {
            let index = position(&schema)?;
            Some(Self {
                schema,
                index,
                _schema_memory: memory,
            })
        }))
    }

    fn input<'a>(&'a self, collection: &'a str, fields: &'a [String]) -> IntegerInput<'a> {
        IntegerInput {
            shape: SourceRowShape {
                collection,
                fields,
                schema: Some(&self.schema),
            },
            key: &self.schema.fields[self.index].name,
        }
    }
}

/// A legacy payload of an unexpected type keeps the compatibility join. The
/// cursor does not publish scan diagnostics until the caller accepts this path.
fn visit_integer_keys(
    env: &SourceExecutionEnv<'_>,
    collection: &str,
    field: &str,
    traversal: RowTraversal<'static>,
    mut visit: impl FnMut(&DocumentRef, Option<i64>) -> Result<bool, QueryError>,
) -> Result<Option<usize>, QueryError> {
    let mut compatible = true;
    let scanned = env
        .cassie
        .midge
        .scan_rows_until_with_traversal::<QueryError, _>(
            collection,
            RowDecode::Full,
            traversal,
            &env.controls.storage_request(),
            |document| {
                let key = match document.payload.get(field) {
                    None | Some(serde_json::Value::Null) => None,
                    Some(value) => {
                        let Some(key) = value.as_i64() else {
                            compatible = false;
                            return Ok(false);
                        };
                        Some(key)
                    }
                };
                visit(&document, key)
            },
        )?;
    Ok(compatible.then_some(scanned))
}

pub(super) fn execute_inner(
    env: &SourceExecutionEnv<'_>,
    spec: &StreamingJoinSpec<'_>,
    columns: &IntegerColumns,
    side: JoinSide,
    retention: &JoinRetentionContext<'_>,
) -> Result<Option<JoinResult>, QueryError> {
    let left = columns
        .left
        .input(spec.left_collection, &spec.left_scan_fields);
    let right = columns
        .right
        .input(spec.right_collection, &spec.right_scan_fields);
    let (build, probe) = match side {
        JoinSide::Left => (left, right),
        JoinSide::Right => (right, left),
    };
    let mut groups = KeyedMap::<i64, AccountedVec<BatchRow>>::new(Some(env.controls))?;
    let Some(build_rows) = visit_integer_keys(
        env,
        build.shape.collection,
        build.key,
        spec.traversal,
        |document, key| {
            if let Some(key) = key {
                append_build_row(
                    env,
                    spec,
                    build.shape,
                    retention,
                    &mut groups,
                    document,
                    key,
                )?;
            }
            Ok(true)
        },
    )?
    else {
        return Ok(None);
    };

    let mut joined = JoinRows::try_new(env.controls)?;
    let probe_rows = if groups.is_empty() {
        0
    } else {
        let Some(scanned) = visit_integer_keys(
            env,
            probe.shape.collection,
            probe.key,
            spec.traversal,
            |document, key| {
                let Some(matches) = key.and_then(|key| groups.get(&key)) else {
                    return Ok(true);
                };
                let row = project_source_row(
                    env,
                    document,
                    probe.shape,
                    JoinRetentionPhase::BoundedSource,
                    retention,
                )?;
                for matched in matches.as_slice() {
                    let (left, right) = match side {
                        JoinSide::Left => (matched, &row),
                        JoinSide::Right => (&row, matched),
                    };
                    append_output(&mut joined, left, right, retention)?;
                    if joined.len() == spec.output_budget {
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )?
        else {
            return Ok(None);
        };
        scanned
    };
    record_reads(env, build.shape, build_rows, probe.shape, probe_rows);
    let matched_rows = joined.len();
    let diagnostic = diagnostic(env, side, build_rows, probe_rows, matched_rows);
    Ok(Some(JoinResult::new(joined, diagnostic)))
}

fn append_build_row(
    env: &SourceExecutionEnv<'_>,
    spec: &StreamingJoinSpec<'_>,
    shape: SourceRowShape<'_>,
    retention: &JoinRetentionContext<'_>,
    groups: &mut KeyedMap<i64, AccountedVec<BatchRow>>,
    document: &DocumentRef,
    key: i64,
) -> Result<(), QueryError> {
    let group = bucket(env, groups, key)?;
    // Every integer in this group is equal to every matching probe. Its
    // first output window in scan order makes any later duplicates irrelevant.
    if group.len() < spec.output_budget {
        let row = project_source_row(
            env,
            document,
            shape,
            JoinRetentionPhase::BoundedBuild,
            retention,
        )?;
        group.try_push_with(0, || row)?;
    }
    Ok(())
}

fn bucket<'a, T>(
    env: &SourceExecutionEnv<'_>,
    groups: &'a mut KeyedMap<i64, AccountedVec<T>>,
    key: i64,
) -> Result<&'a mut AccountedVec<T>, QueryError> {
    Ok(match groups.entry(key)? {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(AccountedVec::try_new(env.controls)?),
    })
}

pub(super) fn execute_left(
    env: &SourceExecutionEnv<'_>,
    spec: &StreamingJoinSpec<'_>,
    columns: &IntegerColumns,
    right_null: &BatchRow,
    retention: &JoinRetentionContext<'_>,
) -> Result<Option<JoinResult>, QueryError> {
    let left = columns
        .left
        .input(spec.left_collection, &spec.left_scan_fields);
    let right = columns
        .right
        .input(spec.right_collection, &spec.right_scan_fields);
    let Some(mut build) = build_left_window(env, spec, left, retention)? else {
        return Ok(None);
    };
    let Some(right_scanned) = match_right_rows(env, spec, right, &mut build, retention)? else {
        return Ok(None);
    };

    let mut joined = JoinRows::try_new(env.controls)?;
    let mut matched_rows = 0;
    for candidate in build.candidates.rows {
        matched_rows += usize::from(candidate.right.is_some());
        let right = candidate
            .right
            .as_deref()
            .map_or(right_null, Accounted::get);
        append_output(
            &mut joined,
            &build.rows.as_slice()[candidate.left],
            right,
            retention,
        )?;
    }
    let left_scanned = build.rows.len();
    record_reads(env, left.shape, left_scanned, right.shape, right_scanned);
    let diagnostic = diagnostic(
        env,
        JoinSide::Left,
        left_scanned,
        right_scanned,
        matched_rows,
    );
    Ok(Some(JoinResult::new(joined, diagnostic)))
}

struct LeftBuild {
    rows: AccountedVec<BatchRow>,
    keys: KeyedMap<i64, AccountedVec<usize>>,
    candidates: LeftWindow,
}

fn build_left_window(
    env: &SourceExecutionEnv<'_>,
    spec: &StreamingJoinSpec<'_>,
    left: IntegerInput<'_>,
    retention: &JoinRetentionContext<'_>,
) -> Result<Option<LeftBuild>, QueryError> {
    let mut build = LeftBuild {
        rows: AccountedVec::try_new(env.controls)?,
        keys: KeyedMap::new(Some(env.controls))?,
        candidates: LeftWindow::new(env, spec.output_budget)?,
    };
    let scanned = visit_integer_keys(
        env,
        left.shape.collection,
        left.key,
        spec.traversal,
        |document, key| {
            let index = build.rows.len();
            let row = project_source_row(
                env,
                document,
                left.shape,
                JoinRetentionPhase::BoundedBuild,
                retention,
            )?;
            build.rows.try_push_with(0, || row)?;
            if let Some(key) = key {
                bucket(env, &mut build.keys, key)?.try_push_with(0, || index)?;
            }
            build.candidates.push_placeholder(index)?;
            Ok(build.rows.len() < spec.output_budget)
        },
    )?;
    Ok(scanned.map(|_| build))
}

fn match_right_rows(
    env: &SourceExecutionEnv<'_>,
    spec: &StreamingJoinSpec<'_>,
    right: IntegerInput<'_>,
    build: &mut LeftBuild,
    retention: &JoinRetentionContext<'_>,
) -> Result<Option<usize>, QueryError> {
    let LeftBuild {
        keys, candidates, ..
    } = build;
    if keys.is_empty() {
        return Ok(Some(0));
    }
    visit_integer_keys(
        env,
        right.shape.collection,
        right.key,
        spec.traversal,
        |document, key| {
            let Some(indices) = key.and_then(|key| keys.get(&key)) else {
                return Ok(true);
            };
            let mut row = None;
            for &index in indices.as_slice() {
                check_timeout(env.controls)?;
                let Some(place) = candidates.match_position(index) else {
                    break;
                };
                if row.is_none() {
                    let retained = project_source_row(
                        env,
                        document,
                        right.shape,
                        JoinRetentionPhase::BoundedSource,
                        retention,
                    )?;
                    let backing = add(size_of::<Accounted<BatchRow>>(), 2 * size_of::<usize>())?;
                    row = Some(Arc::new(Accounted::try_new(env.controls, backing, || {
                        retained
                    })?));
                }
                candidates.add_match(
                    index,
                    place,
                    Arc::clone(row.as_ref().expect("admitted matched row")),
                )?;
            }
            Ok(true)
        },
    )
}

struct LeftMatch {
    left: usize,
    right: Option<Arc<Accounted<BatchRow>>>,
}

struct LeftWindow {
    rows: Vec<LeftMatch>,
    memory: QueryMemoryReservation,
    limit: usize,
}

impl LeftWindow {
    fn new(env: &SourceExecutionEnv<'_>, limit: usize) -> Result<Self, QueryError> {
        Ok(Self {
            rows: Vec::new(),
            memory: env.controls.reserve_query_memory(0)?,
            limit,
        })
    }

    fn push_placeholder(&mut self, left: usize) -> Result<(), QueryError> {
        grow_vec(&mut self.rows, 1, &mut self.memory)?;
        self.rows.push(LeftMatch { left, right: None });
        Ok(())
    }

    // Every left row contributes at least one output. Its first match replaces
    // the placeholder. Further matches can only push later left rows out of
    // the window. Equal-left matches keep the native right cursor order.
    fn match_position(&self, left: usize) -> Option<usize> {
        let next = self.rows.partition_point(|slot| slot.left <= left);
        if next > 0 {
            let preceding = &self.rows[next - 1];
            if preceding.left == left && preceding.right.is_none() {
                return Some(next - 1);
            }
        }
        (next < self.limit).then_some(next)
    }

    fn add_match(
        &mut self,
        left: usize,
        position: usize,
        row: Arc<Accounted<BatchRow>>,
    ) -> Result<(), QueryError> {
        if self
            .rows
            .get(position)
            .is_some_and(|slot| slot.left == left && slot.right.is_none())
        {
            self.rows[position].right = Some(row);
            return Ok(());
        }
        if self.rows.len() == self.limit {
            self.rows.pop();
        }
        grow_vec(&mut self.rows, 1, &mut self.memory)?;
        self.rows.insert(
            position,
            LeftMatch {
                left,
                right: Some(row),
            },
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct IntegerInput<'a> {
    shape: SourceRowShape<'a>,
    key: &'a str,
}

fn record_reads(
    env: &SourceExecutionEnv<'_>,
    build: SourceRowShape<'_>,
    build_rows: usize,
    probe: SourceRowShape<'_>,
    probe_rows: usize,
) {
    env.cassie.runtime.record_read_path_collection_scan(
        build.collection,
        build.fields.len(),
        build_rows,
    );
    if probe_rows != 0 {
        env.cassie.runtime.record_read_path_collection_scan(
            probe.collection,
            probe.fields.len(),
            probe_rows,
        );
    }
}

fn append_output(
    joined: &mut JoinRows,
    left: &BatchRow,
    right: &BatchRow,
    retention: &JoinRetentionContext<'_>,
) -> Result<(), QueryError> {
    retention.enter(JoinRetentionPhase::BoundedOutput);
    joined.try_push_combined(left, right, || {
        retention.before(JoinRetentionPhase::BoundedOutput)?;
        combine_rows(left, right).map(Some)
    })?;
    Ok(())
}

fn diagnostic(
    env: &SourceExecutionEnv<'_>,
    build: JoinSide,
    build_rows: usize,
    probe_rows: usize,
    matched_rows: usize,
) -> PendingJoinDiagnostic {
    let (left_rows, right_rows) = match build {
        JoinSide::Left => (build_rows, probe_rows),
        JoinSide::Right => (probe_rows, build_rows),
    };
    let batch_size = env
        .cassie
        .runtime
        .limits()
        .vectorized_join_batch_size
        .max(1);
    PendingJoinDiagnostic::VectorizedRoles {
        left_rows,
        right_rows,
        build_rows,
        probe_rows,
        matched_rows,
        batch_size,
        batches: probe_rows.div_ceil(batch_size),
    }
}
