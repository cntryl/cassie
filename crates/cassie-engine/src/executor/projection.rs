use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::batch::RowAccess;
use crate::executor::batch::{Batch, BatchRow};
use crate::executor::filter;
use crate::executor::filter::SearchContext;
use crate::executor::QueryError;
use crate::sql::ast::{Expr, SelectItem};
use crate::types::row_identity::is_row_identity_column;
use crate::types::{ColumnName, Value};
use std::sync::atomic::{AtomicU64, Ordering};

mod character_casts;
#[cfg(test)]
#[path = "projection/json_deletion_owner_tests.rs"]
mod json_deletion_owner_tests;
#[path = "projection/json_object_keys.rs"]
mod json_object_keys;
#[cfg(test)]
#[path = "projection/json_object_keys_chunk_tests.rs"]
mod json_object_keys_chunk_tests;
#[cfg(test)]
#[path = "projection/json_object_keys_owner_tests.rs"]
mod json_object_keys_owner_tests;
#[cfg(test)]
#[path = "projection/operator_memory_tests.rs"]
mod operator_memory_tests;
mod output_row;
pub(crate) use output_row::OutputRows;
#[cfg(test)]
#[path = "projection/scalar_resource_owner_tests.rs"]
mod scalar_resource_owner_tests;
mod scalar_resources;

static OWNED_VALUE_MOVES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static PROJECTION_BUILD_FAILURE_POINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[doc(hidden)]
pub fn set_projection_build_failure_point(enabled: bool) {
    PROJECTION_BUILD_FAILURE_POINT.with(|failure_point| failure_point.set(enabled));
}

fn check_projection_build_failure_point() -> Result<(), QueryError> {
    let injected =
        PROJECTION_BUILD_FAILURE_POINT.with(|failure_point| failure_point.replace(false));
    if injected {
        return Err(QueryError::General(
            "injected projection build failure".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn project_rows<R>(
    rows: Vec<R>,
    projection: &[SelectItem],
    params: &[Value],
    search_context: Option<&SearchContext>,
    user_functions: &std::collections::HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
) -> Result<Vec<BatchRow>, QueryError>
where
    R: RowAccess,
{
    project_rows_charging(
        rows,
        projection,
        &filter::evaluation::ProjectionValueContext {
            params,
            search: search_context,
            functions: user_functions,
            session,
            resolver: None,
        },
        &mut |_| Ok(()),
    )
}

/// Told of each value an expression computes before the next one is computed.
pub(crate) type ValueCharge<'a> = dyn FnMut(&Value) -> Result<(), QueryError> + 'a;

fn project_rows_charging<R>(
    rows: Vec<R>,
    projection: &[SelectItem],
    evaluation: &filter::evaluation::ProjectionValueContext<'_>,
    charge: &mut ValueCharge<'_>,
) -> Result<Vec<BatchRow>, QueryError>
where
    R: RowAccess,
{
    let compiled = CompiledProjection::of(projection);
    // Collecting could keep the larger allocation of the input, which the
    // memory reserved for the output does not cover.
    let mut out = Vec::with_capacity(rows.len());
    let mut output = OutputRows::default();
    for row in rows {
        out.push(compiled.project(&row, evaluation, &mut output, charge)?);
    }
    Ok(out)
}

/// A select list that is prepared once for all rows.
pub(crate) struct CompiledProjection {
    ops: Vec<ProjectionOp>,
    retain_evaluation_memory: bool,
    retain_object_keys: bool,
}

impl CompiledProjection {
    pub(crate) fn of(projection: &[SelectItem]) -> Self {
        let ops = compile_projection_ops(projection);
        Self {
            retain_evaluation_memory: character_casts::required(&ops)
                || scalar_resources::requires_owner(&ops),
            retain_object_keys: json_object_keys::requires_owner(projection),
            ops,
        }
    }

    /// The expressions that are evaluated for every row.
    pub(crate) fn expressions(&self) -> impl Iterator<Item = &Expr> {
        self.ops.iter().filter_map(|op| match op {
            ProjectionOp::ScalarFunction { expr, .. } => Some(expr),
            _ => None,
        })
    }

    pub(crate) fn project<R: RowAccess>(
        &self,
        row: &R,
        evaluation: &filter::evaluation::ProjectionValueContext<'_>,
        output: &mut OutputRows,
        charge: &mut ValueCharge<'_>,
    ) -> Result<BatchRow, QueryError> {
        let retain_deletion_memory = self.retain_object_keys
            || character_casts::deletion_required(
                &self.ops,
                row,
                evaluation.params,
                evaluation.functions,
            );
        let cast_memory = character_casts::Memory::new(
            self.retain_evaluation_memory,
            retain_deletion_memory,
            evaluation.session,
        )?;
        let data_types = super::projection_types::projected(row, &self.ops, evaluation.functions);
        let mut projected = Vec::with_capacity(output_row::width(&self.ops, row.entries().len()));
        for op in &self.ops {
            match op {
                ProjectionOp::Wildcard => {
                    // Relation binding expands carried wildcards. The wildcard
                    // that reaches this path reads a physical table row, where
                    // `_id` is working state rather than SQL output.
                    projected.extend(row.entries().iter().enumerate().filter_map(
                        |(index, (name, value))| {
                            if name.starts_with('\0')
                                || is_window_value_key(name)
                                || hidden_wildcard_entry(index, name)
                            {
                                None
                            } else {
                                Some((name.clone(), value.clone()))
                            }
                        },
                    ));
                }
                ProjectionOp::Column { source, key } => {
                    let value = row.get(source).cloned().unwrap_or(Value::Null);
                    projected.push((key.clone(), value));
                }
                ProjectionOp::AggregateFunction { key, lookups } => {
                    let value = lookups
                        .iter()
                        .find_map(|lookup| row.get(lookup))
                        .cloned()
                        .unwrap_or(Value::Null);
                    projected.push((key.clone(), value));
                }
                ProjectionOp::ScalarFunction {
                    key,
                    expr,
                    precomputed_key,
                } => {
                    let value = scalar_projection_value(
                        row,
                        expr,
                        precomputed_key.as_deref(),
                        &cast_memory,
                        evaluation,
                    )?;
                    charge(&value)?;
                    projected.push((key.clone(), value));
                }
                ProjectionOp::WindowFunction { key, source } => {
                    projected.push((key.clone(), row.get(source).cloned().unwrap_or(Value::Null)));
                }
            }
        }
        cast_memory.retain(
            output
                .row(projected, data_types)
                .with_query_memory(row.query_memory())
                .with_operator_memory(row.operator_memory()),
        )
    }
}

fn scalar_projection_value<R: RowAccess>(
    row: &R,
    expr: &Expr,
    precomputed_key: Option<&str>,
    cast_memory: &character_casts::Memory<'_>,
    evaluation: &filter::evaluation::ProjectionValueContext<'_>,
) -> Result<Value, QueryError> {
    precomputed_key
        .and_then(|key| {
            row.entries()
                .iter()
                .find_map(|(name, value)| (name == key).then_some(value))
        })
        .cloned()
        .map_or_else(
            || {
                if let Some(result) = cast_memory.evaluate(row, expr, evaluation) {
                    return result;
                }
                if let Some(resolver) = evaluation.resolver {
                    filter::evaluate_resolving_exists(
                        row,
                        expr,
                        filter::ExistsValueContext {
                            params: evaluation.params,
                            search: evaluation.search,
                            functions: evaluation.functions,
                            session: evaluation.session,
                            resolver,
                        },
                    )
                } else {
                    filter::evaluate_expr_value(
                        row,
                        expr,
                        evaluation.params,
                        evaluation.search,
                        evaluation.functions,
                        evaluation.session,
                        None,
                    )
                }
            },
            Ok,
        )
}

fn compile_projection_ops(projection: &[SelectItem]) -> Vec<ProjectionOp> {
    let mut window_index = 0;
    projection
        .iter()
        .filter(|item| !crate::sql::binder::is_hidden_window_helper(item))
        .map(|item| match item {
            SelectItem::Wildcard => ProjectionOp::Wildcard,
            SelectItem::Column { name, alias } => {
                let key = alias.clone().unwrap_or_else(|| {
                    crate::sql::ColumnIdentifierPath::parse(name)
                        .map_or_else(|_| name.clone(), |column| column.implicit_output_label())
                });
                ProjectionOp::Column {
                    source: name.clone(),
                    key: key.into(),
                }
            }
            SelectItem::Function { function, alias } => {
                let key = alias.as_deref().unwrap_or(function.name.as_str()).into();
                if crate::sql::functions::is_aggregate_function(&function.name) {
                    let mut lookups =
                        vec![crate::executor::execution::aggregate_signature(function)];
                    lookups.extend(alias.iter().cloned());
                    lookups.push(function.name.clone());
                    ProjectionOp::AggregateFunction { key, lookups }
                } else {
                    ProjectionOp::ScalarFunction {
                        key,
                        expr: Expr::Function(Box::new(function.clone())),
                        precomputed_key: Some(crate::executor::execution::expr_key(
                            &Expr::Function(Box::new(function.clone())),
                        )),
                    }
                }
            }
            SelectItem::Expr { expr, alias } => ProjectionOp::ScalarFunction {
                key: alias
                    .clone()
                    .unwrap_or_else(|| expr.implicit_output_name())
                    .into(),
                expr: expr.clone(),
                precomputed_key: Some(crate::executor::execution::expr_key(expr)),
            },
            SelectItem::WindowFunction { function, alias } => {
                let source = window_value_key(window_index);
                window_index += 1;
                ProjectionOp::WindowFunction {
                    key: alias.as_deref().unwrap_or(function.name.as_str()).into(),
                    source,
                }
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn project_batches(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    params: &[Value],
    search_context: Option<&SearchContext>,
    user_functions: &std::collections::HashMap<String, FunctionMeta>,
    session: Option<&CassieSession>,
) -> Result<Vec<Batch>, QueryError> {
    project_batches_charging(
        batches,
        projection,
        &filter::evaluation::ProjectionValueContext {
            params,
            search: search_context,
            functions: user_functions,
            session,
            resolver: None,
        },
        &mut |_| Ok(()),
    )
}

pub(crate) fn project_batches_charging(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    evaluation: &filter::evaluation::ProjectionValueContext<'_>,
    charge: &mut ValueCharge<'_>,
) -> Result<Vec<Batch>, QueryError> {
    check_projection_build_failure_point()?;
    let ops = compile_projection_ops(projection);
    if evaluation.resolver.is_none()
        && ops.iter().all(ProjectionOp::can_move_owned)
        && owned_sources_are_distinct(&ops)
        && batches.iter().all(|batch| {
            batch
                .iter()
                .all(|row| row.aliases().is_empty() && !row.has_outer_scope())
        })
    {
        return Ok(batches
            .into_iter()
            .map(|batch| project_owned_batch(batch, &ops))
            .collect());
    }

    batches
        .into_iter()
        .map(|batch| project_rows_charging(batch, projection, evaluation, charge))
        .collect()
}

#[cfg(test)]
pub(crate) use json_object_keys::cancel_expand_once as cancel_object_key_expansion_once;
pub(crate) use json_object_keys::{OwnedExpanded, OwnedExpandedIter};

/// Whether [`expand_json_object_keys`] turns each row of `projection` into
/// one row per key.
pub(crate) fn expands_json_object_keys(projection: &[SelectItem]) -> bool {
    json_object_keys::requires_owner(projection)
}

pub(crate) fn expand_json_object_keys(
    batches: Vec<Batch>,
    projection: &[SelectItem],
    controls: &cassie_runtime::controls::QueryExecutionControls,
) -> Result<OwnedExpanded, QueryError> {
    json_object_keys::expand(batches, projection, controls)
}

/// Moving values out of a row is only sound when no entry is read twice. A
/// column referenced more than once or next to a wildcard needs the cloning
/// path so every
/// output keeps its value.
fn owned_sources_are_distinct(ops: &[ProjectionOp]) -> bool {
    if ops.len() > 1 && ops.iter().any(|op| matches!(op, ProjectionOp::Wildcard)) {
        return false;
    }
    let mut sources = std::collections::HashSet::new();
    ops.iter().all(|op| match op {
        ProjectionOp::Column { source, .. } | ProjectionOp::WindowFunction { source, .. } => {
            sources.insert(crate::sql::ColumnIdentifierPath::reference_field_key(
                source,
            ))
        }
        _ => true,
    })
}

fn project_owned_batch(batch: Batch, ops: &[ProjectionOp]) -> Batch {
    let mut out = Vec::with_capacity(batch.len());
    let mut output = OutputRows::default();
    for row in batch {
        out.push(project_owned_row(row, ops, &mut output));
    }
    out
}

fn project_owned_row(row: BatchRow, ops: &[ProjectionOp], output: &mut OutputRows) -> BatchRow {
    let operator_memory = row.operator_memory();
    let query_memory = row.query_memory();
    let data_types =
        super::projection_types::projected(&row, ops, &std::collections::HashMap::new());
    let mut entries = row
        .into_entries()
        .into_iter()
        .map(|(name, value)| (name, Some(value)))
        .collect::<Vec<_>>();
    let mut projected = Vec::with_capacity(output_row::width(ops, entries.len()));

    for op in ops {
        match op {
            ProjectionOp::Wildcard => {
                // Keep the two projection paths identical in width.
                for (index, (name, value)) in entries.iter_mut().enumerate() {
                    if name.starts_with('\0')
                        || is_window_value_key(name)
                        || hidden_wildcard_entry(index, name)
                    {
                        continue;
                    }

                    let value = value.take().unwrap_or(Value::Null);
                    OWNED_VALUE_MOVES.fetch_add(1, Ordering::Relaxed);
                    projected.push((name.clone(), value));
                }
            }
            ProjectionOp::Column { source, key } => {
                let column = crate::sql::ColumnIdentifierPath::parse(source).ok();
                let value = entries
                    .iter()
                    .position(|(name, _)| name == source)
                    .or_else(|| {
                        column.as_ref().and_then(|column| {
                            column.row_lookup_candidates().iter().find_map(|candidate| {
                                entries.iter().position(|(name, _)| name == candidate)
                            })
                        })
                    })
                    .and_then(|index| entries[index].1.take())
                    .unwrap_or(Value::Null);
                if !matches!(value, Value::Null) {
                    OWNED_VALUE_MOVES.fetch_add(1, Ordering::Relaxed);
                }
                projected.push((key.clone(), value));
            }
            ProjectionOp::WindowFunction { key, source } => {
                let value = entries
                    .iter_mut()
                    .find(|(name, _)| name == source)
                    .and_then(|(_, value)| value.take())
                    .unwrap_or(Value::Null);
                if !matches!(value, Value::Null) {
                    OWNED_VALUE_MOVES.fetch_add(1, Ordering::Relaxed);
                }
                projected.push((key.clone(), value));
            }
            ProjectionOp::AggregateFunction { .. } | ProjectionOp::ScalarFunction { .. } => {
                unreachable!()
            }
        }
    }

    output
        .row(projected, data_types)
        .with_query_memory(query_memory)
        .with_operator_memory(operator_memory)
}

pub(super) fn hidden_wildcard_entry(index: usize, name: &str) -> bool {
    // Physical scans always place their identity in slot zero. A projected
    // `_id` value in any later slot is SQL-visible, even under the same key.
    index == 0 && is_row_identity_column(name)
}

pub(super) enum ProjectionOp {
    Wildcard,
    Column {
        source: String,
        key: ColumnName,
    },
    AggregateFunction {
        key: ColumnName,
        /// Read the aggregate's expression identity before its output label
        /// and the bare name supplied by some producers.
        lookups: Vec<String>,
    },
    ScalarFunction {
        key: ColumnName,
        expr: Expr,
        precomputed_key: Option<String>,
    },
    WindowFunction {
        key: ColumnName,
        source: String,
    },
}

pub(crate) fn window_value_key(index: usize) -> String {
    format!("\0cassie_window_value_{index}")
}

pub(crate) fn is_window_value_key(name: &str) -> bool {
    name.starts_with("\0cassie_window_value_")
}

impl ProjectionOp {
    fn can_move_owned(&self) -> bool {
        matches!(
            self,
            ProjectionOp::Wildcard
                | ProjectionOp::Column { .. }
                | ProjectionOp::WindowFunction { .. }
        )
    }
}

#[cfg(test)]
pub(crate) fn owned_value_moves_for_tests() -> u64 {
    OWNED_VALUE_MOVES.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use crate::sql::ast::BinaryOp;

    #[test]
    fn should_project_column_aliases() {
        // Arrange
        let rows = vec![vec![
            ("id".into(), Value::String("doc-1".to_string())),
            ("title".into(), Value::String("alpha".to_string())),
        ]];
        let projection = vec![SelectItem::Column {
            name: "title".to_string(),
            alias: Some("headline".to_string()),
        }];

        // Act
        let projected = project_rows::<Vec<(ColumnName, Value)>>(
            rows,
            projection.as_slice(),
            &[],
            None,
            &HashMap::new(),
            None,
        )
        .expect("project rows");

        // Assert
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].entries()[0].0, "headline");
        assert_eq!(
            projected[0].get("headline"),
            Some(&Value::String("alpha".to_string()))
        );
    }

    #[test]
    fn should_hide_only_the_provenance_identity_from_star() {
        // Arrange
        let rows = vec![vec![
            ("_id".into(), Value::String("row-1".to_string())),
            ("value".into(), Value::Int64(7)),
            ("_id".into(), Value::String("visible".to_string())),
        ]];

        // Act
        let projected = project_rows::<Vec<(ColumnName, Value)>>(
            rows,
            &[SelectItem::Wildcard],
            &[],
            None,
            &HashMap::new(),
            None,
        )
        .expect("project rows");

        // Assert
        assert_eq!(projected[0].entries().len(), 2);
        assert_eq!(projected[0].entries()[0].0, "value");
        assert_eq!(projected[0].entries()[1].0, "_id");
        assert_eq!(
            projected[0].entries()[1].1,
            Value::String("visible".to_owned())
        );
    }

    #[test]
    fn should_evaluate_expression_when_alias_matches_source_column() {
        // Arrange
        let rows = vec![vec![("n".into(), Value::Int64(1))]];
        let projection = vec![SelectItem::Expr {
            expr: Expr::Binary {
                left: Box::new(Expr::Column("n".to_string())),
                op: BinaryOp::Add,
                right: Box::new(Expr::IntegerLiteral(1)),
            },
            alias: Some("n".to_string()),
        }];

        // Act
        let projected = project_rows::<Vec<(ColumnName, Value)>>(
            rows,
            projection.as_slice(),
            &[],
            None,
            &HashMap::new(),
            None,
        )
        .expect("project expression");

        // Assert
        assert_eq!(projected[0].get("n"), Some(&Value::Int64(2)));
    }

    #[test]
    fn should_move_owned_values_for_simple_projection() {
        // Arrange
        let before = owned_value_moves_for_tests();
        let batches = vec![vec![BatchRow::new(vec![
            ("id".into(), Value::String("doc-1".to_string())),
            ("title".into(), Value::String("alpha".to_string())),
        ])]];
        let projection = vec![SelectItem::Column {
            name: "title".to_string(),
            alias: Some("headline".to_string()),
        }];

        // Act
        let projected = project_batches(
            batches,
            projection.as_slice(),
            &[],
            None,
            &HashMap::new(),
            None,
        )
        .expect("project batches");
        let after = owned_value_moves_for_tests();

        // Assert
        assert_eq!(
            projected[0][0].get("headline"),
            Some(&Value::String("alpha".to_string()))
        );
        assert!(after > before);
    }

    #[test]
    fn should_keep_moved_complex_values_owned() {
        // Arrange
        let payload = serde_json::json!({"nested": ["alpha", "beta"]});
        let vector = crate::types::Vector::new(vec![1.0, 2.0]);
        let batches = vec![vec![BatchRow::new(vec![
            ("payload".into(), Value::Json(payload.clone())),
            ("embedding".into(), Value::Vector(vector.clone())),
        ])]];
        let projection = vec![
            SelectItem::Column {
                name: "payload".to_string(),
                alias: None,
            },
            SelectItem::Column {
                name: "embedding".to_string(),
                alias: None,
            },
        ];

        // Act
        let mut projected = project_batches(
            batches,
            projection.as_slice(),
            &[],
            None,
            &HashMap::new(),
            None,
        )
        .expect("project batches");
        let row = projected.remove(0).remove(0);

        // Assert
        assert_eq!(row.get("payload"), Some(&Value::Json(payload)));
        assert_eq!(row.get("embedding"), Some(&Value::Vector(vector)));
    }

    #[test]
    fn should_fallback_from_owned_projection_for_alias_backed_rows() {
        // Arrange
        let batches = vec![vec![BatchRow::with_aliases(
            vec![
                ("id".into(), Value::String("doc-1".to_string())),
                ("name".into(), Value::String("alpha".to_string())),
            ],
            vec![("users.name".into(), 1)],
        )]];
        let projection = vec![SelectItem::Column {
            name: "users.name".to_string(),
            alias: None,
        }];

        // Act
        let projected = project_batches(
            batches,
            projection.as_slice(),
            &[],
            None,
            &HashMap::new(),
            None,
        )
        .expect("project batches");

        // Assert
        assert_eq!(
            projected[0][0].get("users.name"),
            Some(&Value::String("alpha".to_string()))
        );
    }
}
