//! The rows that a search reads by itself, with the types of the table's
//! columns. Names and types are resolved once for a query, not for each row.

use std::mem::size_of;
use std::sync::Arc;

use super::super::{
    source::SourceExecutionEnv, subquery_runs::Subqueries, CteContext, QuerySource,
};
use super::fulltext_read::SearchProjection;
use super::{
    filter, scan, AnalyzerConfig, BatchRow, Cassie, CassieSession, CollectionSchema, DataType,
    Expr, FulltextFilteredReadSpec, FunctionMeta, HashMap, QueryError, Value,
};
use crate::types::row_identity::is_identity_reference;
use crate::types::ColumnName;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul};
use cassie_runtime::CassieError;

/// What the evaluation of a condition needs besides the row.
#[derive(Clone, Copy)]
pub(super) struct Evaluation<'a> {
    pub(super) session: Option<&'a CassieSession>,
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) params: &'a [Value],
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) source: Option<(&'a SourceExecutionEnv<'a>, &'a QuerySource)>,
}

impl<'a> Evaluation<'a> {
    pub(super) fn for_source(env: &'a SourceExecutionEnv<'a>, source: &'a QuerySource) -> Self {
        Self {
            session: env.session,
            user_functions: env.user_functions,
            params: env.params,
            controls: env.controls,
            source: Some((env, source)),
        }
    }
}

/// Tests the candidates of a search on the condition beside it, if there is
/// one. The tested rows hold the columns that it reads and nothing else.
pub(super) struct ConditionRows<'a> {
    condition: Option<&'a Expr>,
    evaluation: Evaluation<'a>,
    rows: scan::RowTemplate,
    subqueries: Option<Subqueries<'a>>,
    _memory: QueryMemoryReservation,
}

impl<'a> ConditionRows<'a> {
    pub(super) fn new(
        condition: Option<&'a Expr>,
        schema: Option<&CollectionSchema>,
        evaluation: Evaluation<'a>,
    ) -> Result<Self, QueryError> {
        let subqueries = condition
            .filter(|expr| {
                super::super::exists_correlated::contains_exists_or_routine_subquery(
                    expr,
                    evaluation.user_functions,
                )
            })
            .and_then(|expr| {
                evaluation
                    .source
                    .map(|(_, source)| Subqueries::of(source, [expr]))
            });
        let rows = if subqueries.is_some() {
            // A correlated reference can be inside the subquery, beyond the
            // columns visible in the surrounding predicate.
            scan::RowTemplate::whole(schema)
        } else {
            let columns = condition.map_or_else(Vec::new, condition_columns);
            scan::RowTemplate::projected(&columns, schema)
        };
        let memory = evaluation
            .controls
            .reserve_query_memory(rows.shared_bytes()?)?;
        Ok(Self {
            condition,
            evaluation,
            rows,
            subqueries,
            _memory: memory,
        })
    }

    /// Whether the condition holds for the stored row.
    pub(super) fn holds(&self, id: &str, payload: &serde_json::Value) -> Result<bool, QueryError> {
        let Some(condition) = self.condition else {
            return Ok(true);
        };
        let Evaluation {
            session,
            user_functions,
            params,
            controls,
            source,
        } = self.evaluation;
        let (_memory, row) = scan::own_payload(id, payload, &self.rows, controls)?;
        if let (Some(subqueries), Some((env, _))) = (&self.subqueries, source) {
            let value = super::super::exists_phase::evaluate(
                env,
                &CteContext::new(),
                subqueries,
                &row,
                condition,
                None,
            )?;
            return match value {
                Value::Bool(value) => Ok(value),
                Value::Null => Ok(false),
                _ => Err(QueryError::General(
                    "Boolean expression requires BOOLEAN or SQL NULL".into(),
                )),
            };
        }
        let kept =
            filter::filter_rows(vec![row], condition, params, None, user_functions, session)?;
        Ok(!kept.is_empty())
    }
}

/// The columns that `condition` reads, without the row identity.
pub(super) fn condition_columns(condition: &Expr) -> Vec<String> {
    let mut columns = Vec::new();
    super::super::index_read::collect_expression_columns(condition, &mut columns);
    columns
}

/// Tests the rows that a full-text read found and builds its output of them.
pub(super) struct FoundRows<'a> {
    condition: ConditionRows<'a>,
    output: OutputRows<'a>,
    controls: &'a QueryExecutionControls,
}

impl<'a> FoundRows<'a> {
    pub(super) fn new(
        cassie: &Cassie,
        spec: &'a FulltextFilteredReadSpec,
        evaluation: Evaluation<'a>,
    ) -> Result<Self, QueryError> {
        let schema = cassie.catalog.get_schema(&spec.collection);
        let condition = spec.residual_filter.as_ref();
        Ok(Self {
            condition: ConditionRows::new(condition, schema.as_ref(), evaluation)?,
            output: OutputRows::new(spec, schema.as_ref(), evaluation.controls)?,
            controls: evaluation.controls,
        })
    }

    /// Whether the condition beside the search holds for the stored row.
    pub(super) fn keeps(&self, id: &str, payload: &serde_json::Value) -> Result<bool, QueryError> {
        self.condition.holds(id, payload)
    }

    /// Appends the output row of the stored row to `rows`, which pays for it.
    pub(super) fn push(
        &self,
        rows: &mut AccountedVec<BatchRow>,
        (id, payload): (&str, &serde_json::Value),
        score: f64,
        highlight: (&filter::PreparedSearch, &AnalyzerConfig),
    ) -> Result<(), QueryError> {
        rows.try_push_with_result(self.output.row_bytes(id, payload)?, || {
            let row = self.output.row((id, payload), score, highlight);
            scan::hydrate_character_arrays(row, self.controls)
        })?;
        Ok(())
    }
}

/// The projected columns, the snippets and the score of a full-text read.
struct OutputRows<'a> {
    spec: &'a FulltextFilteredReadSpec,
    declares_id: bool,
    /// The row identity, then the projected columns that are not the identity.
    columns: scan::RowTemplate,
    names: Vec<ColumnName>,
    /// The types of the output, if the rows of this table carry types.
    types: Option<Arc<Vec<DataType>>>,
    _memory: QueryMemoryReservation,
}

impl<'a> OutputRows<'a> {
    fn new(
        spec: &'a FulltextFilteredReadSpec,
        schema: Option<&CollectionSchema>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let declares_id = schema.is_some_and(CollectionSchema::declares_id);
        let sources = spec
            .projection
            .iter()
            .filter_map(|item| match item {
                SearchProjection::Column { name, .. } => Some(name.clone()),
                SearchProjection::Snippet { .. } => None,
            })
            .collect::<Vec<_>>();
        let columns = scan::RowTemplate::projected(&sources, schema);
        let names = spec
            .projection
            .iter()
            .map(SearchProjection::output_name)
            .chain([&spec.score_column])
            .map(ColumnName::from)
            .collect::<Vec<_>>();
        let types = columns
            .data_types()
            .map(|types| Arc::new(output_types(spec, declares_id, types)));
        let memory = controls.reserve_query_memory(add(
            columns.shared_bytes()?,
            header_bytes(&names, types.as_deref().map_or_default(Vec::as_slice))?,
        )?)?;
        Ok(Self {
            spec,
            declares_id,
            columns,
            names,
            types,
            _memory: memory,
        })
    }

    /// Bytes of the row that [`Self::row`] builds, without what rows share.
    fn row_bytes(&self, id: &str, payload: &serde_json::Value) -> Result<usize, CassieError> {
        let entry = size_of::<(ColumnName, Value)>();
        let mut bytes = add(self.columns.row_bytes(id, payload)?, entry)?;
        for item in &self.spec.projection {
            let content = match item {
                SearchProjection::Column { name, .. }
                    if is_identity_reference(name, self.declares_id) =>
                {
                    id.len()
                }
                SearchProjection::Column { .. } => continue,
                SearchProjection::Snippet { field, .. } => {
                    snippet_source(payload, field).map_or(0, str::len)
                }
            };
            bytes = add(bytes, add(entry, content)?)?;
        }
        Ok(bytes)
    }

    fn row(
        &self,
        (id, payload): (&str, &serde_json::Value),
        score: f64,
        (search, analyzer): (&filter::PreparedSearch, &AnalyzerConfig),
    ) -> BatchRow {
        let mut columns = self.columns.row(id, payload).into_values().into_iter();
        let identity = columns.next().unwrap_or(Value::Null);
        let mut values = Vec::with_capacity(self.names.len());
        for item in &self.spec.projection {
            values.push(match item {
                SearchProjection::Column { name, .. }
                    if is_identity_reference(name, self.declares_id) =>
                {
                    identity.clone()
                }
                SearchProjection::Column { .. } => columns.next().unwrap_or(Value::Null),
                SearchProjection::Snippet { field, .. } => snippet_source(payload, field)
                    .map_or(Value::Null, |source| {
                        Value::String(search.snippet(source, analyzer))
                    }),
            });
        }
        values.push(Value::Float64(score));
        BatchRow::from_projected_values(self.names.iter().cloned().zip(values).collect())
            .with_optional_data_types(self.types.clone())
    }
}

/// The types of the output columns, from those of the row identity and of the
/// projected columns.
fn output_types(
    spec: &FulltextFilteredReadSpec,
    declares_id: bool,
    columns: &[DataType],
) -> Vec<DataType> {
    let mut columns = columns.iter().skip(1).cloned();
    let mut types = Vec::with_capacity(spec.projection.len() + 1);
    for item in &spec.projection {
        types.push(match item {
            SearchProjection::Column { name, .. } if !is_identity_reference(name, declares_id) => {
                columns.next().unwrap_or(DataType::Null)
            }
            _ => DataType::Text,
        });
    }
    types.push(DataType::Float);
    types
}

/// The names and types that the output rows share.
fn header_bytes(names: &[ColumnName], types: &[DataType]) -> Result<usize, CassieError> {
    let mut bytes = add(
        mul(names.len(), size_of::<ColumnName>())?,
        mul(types.len(), size_of::<DataType>())?,
    )?;
    for name in names {
        bytes = add(bytes, ColumnName::text_bytes(name.len()))?;
    }
    for data_type in types {
        bytes = add(bytes, data_type_clone_bytes(data_type)?)?;
    }
    Ok(bytes)
}

fn snippet_source<'a>(payload: &'a serde_json::Value, field: &str) -> Option<&'a str> {
    scan::projected_field_value(payload.as_object()?, field)?.as_str()
}

#[cfg(test)]
#[path = "found_rows_tests.rs"]
mod tests;
