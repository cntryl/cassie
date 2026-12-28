//! Collect exact bound field demand for the ordinary aliased join chain.
//! Unsupported references leave the existing full-row representation in place.

use cassie_storage::adapter::QueryStorageRequest;
use std::collections::HashSet;
use std::mem::size_of;

use crate::catalog::collections::CollectionStorageMode;
use crate::planner::logical::LogicalPlan;
use crate::sql::ast::{FunctionCall, SelectItem};
use cassie_executor::typed_read_policy::ProvenLayout;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};
use cassie_storage::adapter::fulltext_retrieval::PointRow;
use cassie_storage::adapter::{DocumentRef, ProvenValue, RowDecode};

use super::{
    scan, BatchRow, Chain, ColumnIdentifierPath, DataType, Expr, QueryError, Relation,
    RelationPointReader, SourceExecutionEnv,
};

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;

pub(super) struct FieldProjection {
    pub(super) fields: Vec<String>,
    storage_fields: HashSet<String>,
    _memory: QueryMemoryReservation,
}

struct Demand<'a, 'plan> {
    relation: &'a Relation<'plan>,
    fields: Vec<&'a str>,
}

impl FieldProjection {
    fn prepare(
        env: &SourceExecutionEnv<'_>,
        demand: Demand<'_, '_>,
    ) -> Result<Option<Self>, QueryError> {
        let count = demand.fields.len();
        if count == 0 || count == demand.relation.schema.fields.len() {
            return Ok(None);
        }
        let names_bytes = demand
            .fields
            .iter()
            .try_fold(0, |bytes, name| add(bytes, name.len()))?;
        // The field list and point selection stay live through execution.
        // The driver scan may also clone the list and build a cursor's set.
        let copies = add(
            mul(2, mul(count, size_of::<String>())?)?,
            mul(2, hash_table_bytes::<String>(count)?)?,
        )?;
        let memory = env
            .controls
            .reserve_query_memory(add(copies, mul(4, names_bytes)?)?)?;
        let fields: Vec<_> = demand.fields.into_iter().map(str::to_owned).collect();
        let storage_fields = fields.iter().cloned().collect();
        Ok(Some(Self {
            fields,
            storage_fields,
            _memory: memory,
        }))
    }
}

/// The reader keeps its admission alive through the complete visitor call.
pub(super) enum Hit<'a> {
    Proven(Vec<ProvenValue>, &'a ProvenLayout),
    Document(DocumentRef),
}

impl Relation<'_> {
    pub(super) fn project_pulled(
        &mut self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<(), QueryError> {
        let Some(columns) = env.columns else {
            return Ok(());
        };
        let _scratch = env
            .controls
            .reserve_query_memory(mul(self.schema.fields.len(), size_of::<&str>())?)?;
        let fields: Vec<_> = self
            .schema
            .fields
            .iter()
            .filter(|field| columns.reads(&field.name))
            .map(|field| field.name.as_str())
            .collect();
        let projection = FieldProjection::prepare(
            env,
            Demand {
                relation: self,
                fields,
            },
        )?;
        self.set_projection(projection);
        Ok(())
    }

    pub(super) fn decode(&self) -> RowDecode {
        self.projection
            .as_ref()
            .map_or(RowDecode::Full, |projection| {
                RowDecode::Projected(projection.fields.clone())
            })
    }

    pub(super) fn scan_field_count(&self) -> usize {
        self.projection
            .as_ref()
            .map_or(self.schema.fields.len(), |projection| {
                projection.fields.len()
            })
    }

    /// The point reader every indexed read of this relation shares, opened
    /// on first use with the relation's settled projection.
    fn point_reader(
        &self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<&RelationPointReader, QueryError> {
        if let Some(reader) = self.point_reader.get() {
            return Ok(reader);
        }
        let projection = self
            .projection
            .as_ref()
            .map(|projection| projection.storage_fields.clone());
        let reader = env
            .cassie
            .midge
            .open_relation_point_reader(self.collection, projection)?;
        Ok(self.point_reader.get_or_init(|| reader))
    }

    pub(super) fn read_indexed(
        &self,
        env: &SourceExecutionEnv<'_>,
        id: &str,
        visit: impl FnOnce(Hit<'_>) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        let controls = env.controls.storage_request();
        let reader = self.point_reader(env)?;
        let layout = self.proven.get_or_init(|| {
            reader.proven_names().and_then(|names| {
                ProvenLayout::resolve(
                    names,
                    self.schema
                        .fields
                        .iter()
                        .map(|field| (field.name.as_str(), &field.data_type)),
                )
            })
        });
        let read = if layout.is_some() {
            reader.read_typed(id, &controls)?
        } else {
            reader.read(id, &controls)?.map(PointRow::Document)
        };
        let (hit, _memory) = match (read, layout) {
            (Some(PointRow::Proven { values, memory, .. }), Some(layout)) => {
                (Hit::Proven(values, layout), memory)
            }
            (Some(PointRow::Document(source)), _) => {
                let (document, memory) = source.into_parts();
                #[cfg(test)]
                crate::executor::execution::source::source_set_function::probe::after_point_document(
                    document.payload.as_object().map_or(0, serde_json::Map::len),
                );
                (Hit::Document(document), memory)
            }
            (Some(PointRow::Proven { .. }), None) => {
                return Err(QueryError::General(
                    "proven point read without a row layout".to_owned(),
                ))
            }
            (None, _) => return Ok(()),
        };
        visit(hit)
    }

    pub(super) fn visit_qualified(
        &self,
        env: &SourceExecutionEnv<'_>,
        id: &str,
        hit: Hit<'_>,
        visit: impl FnOnce(BatchRow, bool) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        let row = match hit {
            Hit::Proven(values, layout) => self.project_proven(env, id, values, layout)?,
            Hit::Document(document) => self.project(env, &document)?,
        };
        let accepted = self.accepts(env, &row)?;
        visit(row, accepted)
    }
}

impl Chain<'_> {
    pub(super) fn project_fields(
        &mut self,
        env: &SourceExecutionEnv<'_>,
        plan: &LogicalPlan,
    ) -> Result<(), QueryError> {
        if !plan.distinct_on.is_empty() {
            return Ok(());
        }
        let anchored = self.anchor.is_some();
        let can_project = |relation: &Relation<'_>| {
            anchored
                || env
                    .cassie
                    .catalog
                    .collection_storage_mode(relation.collection)
                    .is_some_and(CollectionStorageMode::uses_column_store_storage)
        };
        let relations =
            std::iter::once(&self.first).chain(self.probes.iter().map(|probe| &probe.relation));
        // Heap projection still traverses each row blob. Keep the full-row
        // conversion when an unanchored chain has no column-authoritative input.
        if !relations.clone().any(can_project) {
            return Ok(());
        }
        let bookkeeping = relations.clone().try_fold(0, |bytes, relation| {
            add(
                bytes,
                add(
                    size_of::<Demand<'_, '_>>() + size_of::<Option<FieldProjection>>(),
                    mul(relation.schema.fields.len(), size_of::<&str>())?,
                )?,
            )
        })?;
        let _scratch = env.controls.reserve_query_memory(bookkeeping)?;
        let mut demand: Vec<_> = relations
            .map(|relation| Demand {
                relation,
                fields: Vec::with_capacity(relation.schema.fields.len()),
            })
            .collect();
        let mut require = |column: &str| require_field(env, &mut demand, column);
        for probe in &self.probes {
            if !require(probe.left)? || !require(probe.right)? {
                return Ok(());
            }
        }
        if !query_fields(plan, &mut require)? {
            return Ok(());
        }
        let mut projections = demand
            .into_iter()
            .map(|fields| {
                if can_project(fields.relation) {
                    FieldProjection::prepare(env, fields)
                } else {
                    Ok(None)
                }
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter();
        self.first.set_projection(projections.next().flatten());
        for (probe, projection) in self.probes.iter_mut().zip(projections) {
            probe.relation.set_projection(projection);
        }
        Ok(())
    }
}

// Simple bound identifiers already have their namespace and stored spelling.
pub(super) fn simple_qualified_field(column: &str) -> Option<(&str, &str)> {
    let (qualifier, field) = column.split_once('.')?;
    let simple = |name: &str| {
        let mut bytes = name.bytes();
        bytes
            .next()
            .is_some_and(|byte| byte == b'_' || byte.is_ascii_lowercase())
            && bytes.all(|byte| byte == b'_' || byte.is_ascii_lowercase() || byte.is_ascii_digit())
    };
    (simple(qualifier) && simple(field)).then_some((qualifier, field))
}

fn require_field(
    env: &SourceExecutionEnv<'_>,
    demand: &mut [Demand<'_, '_>],
    column: &str,
) -> Result<bool, QueryError> {
    if let Some((qualifier, key)) = simple_qualified_field(column) {
        return Ok(include_field(demand, qualifier, key));
    }
    Ok(qualified_field(env, column)?
        .is_some_and(|(qualifier, key)| include_field(demand, &qualifier, &key)))
}

/// The qualifier and stored field key a bound column names, or `None` when
/// it is not a plain qualified field.
pub(super) fn qualified_field(
    env: &SourceExecutionEnv<'_>,
    column: &str,
) -> Result<Option<(String, String)>, QueryError> {
    if let Some((qualifier, key)) = simple_qualified_field(column) {
        return Ok(Some((qualifier.to_owned(), key.to_owned())));
    }
    let _scratch = env
        .controls
        .reserve_query_memory(scan::identifier_scratch_bytes(column.len(), None)?)?;
    let Ok(path) = ColumnIdentifierPath::parse(column) else {
        return Ok(None);
    };
    let Some(qualifier) = path.namespace_qualifier() else {
        return Ok(None);
    };
    let key = path.field_lookup_key();
    Ok((ColumnIdentifierPath::stored_field_key(&key) == key).then_some((qualifier, key)))
}

fn include_field(demand: &mut [Demand<'_, '_>], qualifier: &str, key: &str) -> bool {
    let Some(input) = demand
        .iter_mut()
        .find(|input| input.relation.qualifier == qualifier)
    else {
        return false;
    };
    let Some(field) = input.relation.schema.field(key) else {
        return false;
    };
    if !matches!(
        field.data_type,
        DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Boolean | DataType::Text
    ) {
        return false;
    }
    if !input.fields.contains(&field.name.as_str()) {
        input.fields.push(&field.name);
    }
    true
}

/// Fields the plan reads from joined rows, `WHERE` included. Once the
/// chain has applied `WHERE` itself, [`after_filter_fields`] is the demand.
fn query_fields(
    plan: &LogicalPlan,
    require: &mut impl FnMut(&str) -> Result<bool, QueryError>,
) -> Result<bool, QueryError> {
    plan_fields(plan, true, require)
}

/// Fields the phases after `WHERE` read: projection, grouping, `HAVING`
/// and ordering. `DISTINCT ON` is not inspected, so it is unsupported.
pub(super) fn after_filter_fields(
    plan: &LogicalPlan,
    require: &mut impl FnMut(&str) -> Result<bool, QueryError>,
) -> Result<bool, QueryError> {
    Ok(plan.distinct_on.is_empty() && plan_fields(plan, false, require)?)
}

fn plan_fields(
    plan: &LogicalPlan,
    with_filter: bool,
    require: &mut impl FnMut(&str) -> Result<bool, QueryError>,
) -> Result<bool, QueryError> {
    for item in &plan.projection {
        let supported = match item {
            SelectItem::Column { name, .. } => require(name)?,
            SelectItem::Function { function, .. } => function_fields(function, require)?,
            SelectItem::Expr { expr, .. } => expression_fields(expr, require)?,
            SelectItem::Wildcard | SelectItem::WindowFunction { .. } => false,
        };
        if !supported {
            return Ok(false);
        }
    }
    for expression in plan
        .filter
        .iter()
        .filter(|_| with_filter)
        .chain(&plan.group_by)
        .chain(plan.having.iter())
    {
        if !expression_fields(expression, require)? {
            return Ok(false);
        }
    }
    for order in &plan.order {
        // The sorter resolves an output alias before consulting base rows.
        // The matching select item was already inspected above.
        if crate::executor::sort::alias_item(&order.expr, &plan.projection).is_none()
            && !expression_fields(&order.expr, require)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn function_fields(
    function: &FunctionCall,
    require: &mut impl FnMut(&str) -> Result<bool, QueryError>,
) -> Result<bool, QueryError> {
    let count_star = function.name.eq_ignore_ascii_case("count")
        && matches!(function.args.as_slice(), [Expr::Column(field)] if field == "*");
    let args = if count_star {
        &[]
    } else {
        function.args.as_slice()
    };
    for expression in args
        .iter()
        .chain(function.filter.as_deref())
        .chain(function.order_by.iter().map(|order| &order.expr))
    {
        if !expression_fields(expression, require)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn expression_fields(
    expression: &Expr,
    require: &mut impl FnMut(&str) -> Result<bool, QueryError>,
) -> Result<bool, QueryError> {
    match expression {
        Expr::Column(name) => require(name),
        Expr::Function(function) => function_fields(function, require),
        Expr::Exists(_) | Expr::Subquery(_) => Ok(false),
        _ => {
            let mut result = Ok(true);
            expression.for_each_child(|child| {
                if matches!(result, Ok(true)) {
                    result = expression_fields(child, require);
                }
            });
            result
        }
    }
}
