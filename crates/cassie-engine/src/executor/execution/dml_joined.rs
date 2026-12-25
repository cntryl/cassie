//! Rows of a mutation target joined to its source (`UPDATE ... FROM`,
//! `DELETE ... USING`, `MERGE`).
//!
//! The target is read once from the statement snapshot and the bound source
//! query is run once; matching then pairs them, using a hash of equality
//! conjuncts when every key is a plain scalar and evaluating the full condition
//! on each candidate pair.

use crate::types::ColumnName;
use std::collections::{BTreeSet, HashMap as StdHashMap};
use std::mem::size_of;
use std::sync::Arc;

use super::{
    batch, check_timeout, execute_plan, filter, scan, settle_batches, BatchRow, Cassie,
    CassieSession, CollectionSchema, CteContext, Expr, FieldMeta, FunctionMeta, HashMap,
    LogicalPlan, QueryError, QuerySource, Value,
};
use crate::executor::execution::subquery_runs::Subqueries;
use crate::executor::execution::volatile_plan_inspection::expression_evaluates_volatile;
use crate::sql::ast::{MutationSource, MutationSourceField, ReturningAliases, SelectStatement};
use crate::types::row_identity::{LEGACY_ID_COLUMN, ROW_IDENTITY_COLUMN};
use crate::types::DataType;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};

/// How often matching loops observe cancellation and deadlines.
const CHECK_INTERVAL: usize = 1024;

/// The target side of a joined mutation.
pub(super) struct JoinedTarget<'a> {
    pub(super) table: &'a str,
    pub(super) qualifier: &'a str,
    pub(super) schema: &'a CollectionSchema,
    /// The types of a joined row without and with a target row.
    types: [Arc<Vec<DataType>>; 2],
    /// The names of the row identity as `id`, for a target that declares none.
    identity_names: Option<[ColumnName; 2]>,
}

impl<'a> JoinedTarget<'a> {
    pub(super) fn new(
        table: &'a str,
        qualifier: &'a str,
        schema: &'a CollectionSchema,
        source: Option<&MutationSource>,
    ) -> Self {
        let columns = schema.fields.iter().map(|field| &field.data_type);
        let types = columns
            .chain(
                source
                    .iter()
                    .flat_map(|source| &source.fields)
                    .map(|field| &field.data_type),
            )
            .cloned()
            .collect::<Vec<_>>();
        let identity = std::iter::once(DataType::Text);
        let with_target = identity.chain(types.iter().cloned()).collect();
        Self {
            table,
            qualifier,
            schema,
            types: [Arc::new(types), Arc::new(with_target)],
            identity_names: (!schema.declares_id()).then(|| {
                [
                    format!("{qualifier}.{LEGACY_ID_COLUMN}").into(),
                    LEGACY_ID_COLUMN.into(),
                ]
            }),
        }
    }
}

pub(super) struct SourceRows {
    pub(super) fields: Vec<MutationSourceField>,
    pub(super) rows: Vec<Vec<Value>>,
}

impl SourceRows {
    pub(super) fn use_derived_statistics(
        &self,
        source: &MutationSource,
        controls: &QueryExecutionControls,
    ) -> Result<(), QueryError> {
        if source
            .query
            .as_ref()
            .is_some_and(|query| super::super::source::is_derived_search_source(&query.source))
        {
            filter::SearchScope::use_source_rows(&self.fields, &self.rows, controls)?;
        }
        Ok(())
    }

    /// A source of one empty row, for single-table statements that still bind
    /// through the joined path.
    pub(super) fn single_empty_row() -> Self {
        Self {
            fields: Vec::new(),
            rows: vec![Vec::new()],
        }
    }

    /// Source values are detached from the SELECT row owners during materialization.
    /// Account for that backing when holding them past target admission.
    pub(super) fn retained_bytes(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<usize, QueryError> {
        let slots = add(
            mul(self.fields.capacity(), size_of::<MutationSourceField>())?,
            mul(self.rows.capacity(), size_of::<Vec<Value>>())?,
        )?;
        let fields = self.fields.iter().try_fold(slots, |bytes, field| {
            let names = add(field.qualifier.capacity(), field.column.capacity())?;
            let heap = add(names, data_type_clone_bytes(&field.data_type)?)?;
            add(bytes, heap)
        })?;
        self.rows.iter().try_fold(fields, |bytes, row| {
            check_timeout(controls)?;
            let bytes = add(bytes, mul(row.capacity(), size_of::<Value>())?)?;
            Ok(row
                .iter()
                .try_fold(bytes, |bytes, value| add(bytes, value_clone_bytes(value)?))?)
        })
    }
}

pub(in crate::executor::execution) struct ExecutionScope<'a> {
    pub(in crate::executor::execution) cassie: &'a Cassie,
    pub(in crate::executor::execution) session: Option<&'a CassieSession>,
    pub(in crate::executor::execution) params: &'a [Value],
    pub(in crate::executor::execution) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(in crate::executor::execution) controls: &'a QueryExecutionControls,
    /// What the statement has found of the rows that reference its targets.
    pub(in crate::executor::execution) children: &'a super::dml_referential_actions::ChildRows,
}

impl<'a> ExecutionScope<'a> {
    pub(super) fn referential(&self) -> super::dml_referential_actions::ReferentialScope<'a> {
        super::dml_referential_actions::ReferentialScope {
            cassie: self.cassie,
            session: self.session,
            controls: self.controls,
            children: self.children,
        }
    }
}

/// Reads every target row visible to the statement.
pub(super) fn target_rows(
    scope: &ExecutionScope<'_>,
    table: &str,
) -> Result<Vec<BatchRow>, QueryError> {
    let statement_controls = crate::executor::execution::entrypoints::statement_read_controls(
        scope.cassie,
        scope.session,
        scope.controls,
    )?;
    let controls = statement_controls.for_uncapped_input();
    let (_read_scope, _overlay_scope) =
        crate::executor::execution::entrypoints::enter_statement_read(&controls);
    let mut batches = scan::scan(scope.cassie, scope.session, table, &controls)?;
    settle_batches(&controls, &mut batches)?;
    Ok(batch::flatten_batches(batches))
}

pub(super) fn current_target_rows(
    scope: &ExecutionScope<'_>,
    table: &str,
    ids: &BTreeSet<String>,
) -> Result<Vec<BatchRow>, QueryError> {
    super::dml_keyed_rows::current_target_rows(
        &super::dml_keyed_rows::DmlRowRequest {
            cassie: scope.cassie,
            session: scope.session,
            table,
            filter: None,
            params: scope.params,
        },
        ids,
        &scope.controls.for_uncapped_input(),
    )
}

/// Runs the bound source query once.
pub(super) fn source_rows(
    scope: &ExecutionScope<'_>,
    source: &MutationSource,
) -> Result<SourceRows, QueryError> {
    let select = source.query.as_deref().ok_or_else(|| {
        QueryError::General("mutation source was not bound before execution".to_string())
    })?;
    let statement_controls = crate::executor::execution::entrypoints::statement_read_controls(
        scope.cassie,
        scope.session,
        scope.controls,
    )?;
    let controls = statement_controls.for_uncapped_input();
    let (_read_scope, _overlay_scope) =
        crate::executor::execution::entrypoints::enter_statement_read(&controls);
    let mut logical = select_plan(select);
    crate::planner::logical::rewrite_reserved_id_references(&mut logical, &scope.cassie.catalog);
    let mut cte_context = CteContext::new();
    let rows = execute_plan(
        scope.cassie,
        scope.session,
        &logical,
        &mut cte_context,
        scope.user_functions,
        scope.params,
        &controls,
    )?;
    let rows = rows
        .into_iter()
        .map(|row| {
            let _operator_parent = row.operator_memory();
            source_values(row, source.fields.len())
        })
        .collect::<Result<_, _>>()?;
    let rows = SourceRows {
        fields: source.fields.clone(),
        rows,
    };
    rows.use_derived_statistics(source, &controls)?;
    Ok(rows)
}

/// The values of a source row, which the statement reads by the place of the
/// column that binding found there. A row of another width is refused, because
/// each name would mean the value of another column.
fn source_values(row: BatchRow, width: usize) -> Result<Vec<Value>, QueryError> {
    let values = row.into_values();
    if values.len() == width {
        return Ok(values);
    }
    Err(QueryError::General(format!(
        "the source of the write returned {} columns, but {width} were bound",
        values.len()
    )))
}

pub(super) fn select_plan(select: &SelectStatement) -> LogicalPlan {
    LogicalPlan {
        command: None,
        source: select.source.clone(),
        collection: match &select.source {
            QuerySource::Values { .. } => "values".into(),
            QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
                cassie_planner::logical::source_name(source)
            }
            QuerySource::Collection(name) => name.to_string(),
            QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => name.clone(),
            QuerySource::Subquery { alias, .. } => alias.clone(),
            QuerySource::SingleRow => "single_row".to_string(),
            QuerySource::Join { .. } => "join".to_string(),
        },
        ctes: select.ctes.clone(),
        distinct: select.distinct,
        distinct_on: select.distinct_on.clone(),
        projection: select.projection.clone(),
        filter: select.filter.clone(),
        group_by: select.group_by.clone(),
        grouping_subtotal: select.grouping_subtotal,
        having: select.having.clone(),
        order: select.order.clone(),
        limit: select.limit.clone(),
        offset: select.offset.clone(),
        set: select.set.clone(),
    }
}

fn field_key(field: &FieldMeta) -> String {
    crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key()
}

/// The name of a source column that needs quotes, without them. A reference
/// that starts with the schema of its table is looked up by that name.
fn stored_name(field: &MutationSourceField) -> Option<ColumnName> {
    if !field.column.starts_with('"') {
        return None;
    }
    let column = crate::sql::ColumnIdentifierPath::parse(&field.column).ok()?;
    Some(format!("{}.{}", field.qualifier, column.final_name()).into())
}

/// Builds one joined row: the target's columns under `qualifier.column` (and
/// bare names), the source's qualified columns, then `extras`.
pub(super) fn combined_row(
    target: &JoinedTarget<'_>,
    target_row: Option<&BatchRow>,
    source: &SourceRows,
    source_row: Option<&[Value]>,
    extras: Vec<(ColumnName, Value)>,
) -> BatchRow {
    let mut entries =
        Vec::with_capacity(target.schema.fields.len() + source.fields.len() + extras.len() + 1);
    let mut aliases = Vec::new();
    let row_id = target_row.and_then(|row| row.get(ROW_IDENTITY_COLUMN));
    if let Some(row_id) = row_id {
        entries.push((ROW_IDENTITY_COLUMN.into(), row_id.clone()));
    }
    for field in &target.schema.fields {
        let key = field_key(field);
        let value = target_row
            .and_then(|row| row.get(&field.name))
            .cloned()
            .unwrap_or(Value::Null);
        // An unmatched source row has no target row, so its bare column names
        // can only mean source columns (PostgreSQL's MERGE INSERT scope).
        if target_row.is_some() {
            aliases.push((ColumnName::from(&key), entries.len()));
            aliases.push((field.name.as_str().into(), entries.len()));
        }
        entries.push((format!("{}.{key}", target.qualifier).into(), value));
    }
    for (index, field) in source.fields.iter().enumerate() {
        let value = source_row
            .and_then(|row| row.get(index))
            .cloned()
            .unwrap_or(Value::Null);
        if !field.hidden {
            aliases.push((field.column.as_str().into(), entries.len()));
        }
        aliases.extend(stored_name(field).map(|name| (name, entries.len())));
        entries.push((field.qualified_name().into(), value));
    }
    // A target that declares no `id` calls its row identity `id` as well,
    // unless a source column has that name. The identity is the first entry.
    if let (Some(_), Some(names)) = (row_id, &target.identity_names) {
        aliases.extend(names.iter().map(|name| (name.clone(), 0)));
    }
    let types = target
        .types
        .iter()
        .find(|types| extras.is_empty() && types.len() == entries.len())
        .map(Arc::clone);
    entries.extend(extras);
    BatchRow::with_aliases(entries, aliases).with_optional_data_types(types)
}

/// The `OLD`/`NEW` row-image entries for `RETURNING`, with the types of their columns.
pub(super) fn row_image_entries(
    schema: &CollectionSchema,
    aliases: Option<&ReturningAliases>,
    old: Option<&serde_json::Value>,
    new: Option<&serde_json::Value>,
) -> Vec<(ColumnName, Value)> {
    let Some(aliases) = aliases else {
        return Vec::new();
    };
    let mut entries = Vec::with_capacity(schema.fields.len() * 2);
    for (qualifier, payload) in [(&aliases.old, old), (&aliases.new, new)] {
        for field in &schema.fields {
            let value = payload
                .and_then(|payload| payload.get(&field.name))
                .map_or(Value::Null, |value| {
                    super::stored_field_value(value, &field.data_type)
                });
            entries.push((format!("{qualifier}.{}", field_key(field)).into(), value));
        }
    }
    entries
}

/// A target row rebuilt from a stored payload, as `target_rows` reads it.
pub(super) fn payload_row(
    row_id: &str,
    schema: &CollectionSchema,
    payload: &serde_json::Value,
) -> BatchRow {
    super::inserted_row_to_batch_row(row_id, schema, payload)
}

/// For each source row, the indexes of the target rows `condition` matches.
pub(super) fn match_rows(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    targets: &[BatchRow],
    source: &SourceRows,
    condition: Option<&Expr>,
) -> Result<Vec<Vec<usize>>, QueryError> {
    let condition = join_condition(scope, target, source, condition)?;
    matching_pairs(scope, target, targets, source, condition.as_ref())
}

/// As [`match_rows`], for a condition that [`join_condition`] already returned.
pub(super) fn matching_pairs(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    targets: &[BatchRow],
    source: &SourceRows,
    condition: Option<&Expr>,
) -> Result<Vec<Vec<usize>>, QueryError> {
    let candidates =
        condition.and_then(|condition| hashed_candidates(target, targets, source, condition));
    let shared = PairCondition::of(scope, condition);
    let mut matches = Vec::with_capacity(source.rows.len());
    let mut evaluated = 0usize;
    for (source_index, source_row) in source.rows.iter().enumerate() {
        let mut hits = Vec::new();
        let indexes: Box<dyn Iterator<Item = usize>> = match &candidates {
            Some(candidates) => Box::new(candidates[source_index].iter().copied()),
            None => Box::new(0..targets.len()),
        };
        for target_index in indexes {
            evaluated += 1;
            if evaluated.is_multiple_of(CHECK_INTERVAL) {
                check_timeout(scope.controls)?;
            }
            if pair_matches(
                scope,
                target,
                source,
                (&targets[target_index], source_row),
                &shared,
            )? {
                hits.push(target_index);
            }
        }
        matches.push(hits);
    }
    check_timeout(scope.controls)?;
    Ok(matches)
}

pub(super) fn join_condition(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    source: &SourceRows,
    condition: Option<&Expr>,
) -> Result<Option<Expr>, QueryError> {
    let outer_qualifiers = source
        .fields
        .iter()
        .map(|field| field.qualifier.to_ascii_lowercase())
        .chain(std::iter::once(target.qualifier.to_ascii_lowercase()))
        .chain(std::iter::once(String::new()))
        .collect();
    condition
        .map(|condition| {
            super::dml_subqueries::resolve_statement_subqueries_with_outer(
                scope,
                condition,
                &outer_qualifiers,
            )
        })
        .transpose()
}

/// A condition with what evaluating it shares between the joined rows.
pub(super) struct PairCondition<'a> {
    condition: Option<&'a Expr>,
    /// The conjuncts that rule a row out before a subquery is run for it. They
    /// are evaluated again with the whole condition, so none is volatile.
    plain: Vec<&'a Expr>,
    subqueries: Subqueries<'a>,
}

impl<'a> PairCondition<'a> {
    pub(super) fn of(scope: &ExecutionScope<'_>, condition: Option<&'a Expr>) -> Self {
        let mut plain = Vec::new();
        if let Some(condition) = condition.filter(|condition| {
            super::dml_table_routines::runs_subqueries(condition, scope.user_functions)
        }) {
            crate::planner::lateral_filter::conjuncts(condition, &mut plain);
            plain.retain(|term| {
                !crate::executor::execution::exists_correlated::contains_exists_or_routine_subquery(
                    term,
                    scope.user_functions,
                ) && !expression_evaluates_volatile(term, &scope.cassie.catalog)
            });
        }
        Self {
            condition,
            plain,
            subqueries: Subqueries::of_write(condition),
        }
    }

    fn rejects_without_subquery(&self, scope: &ExecutionScope<'_>, row: &BatchRow) -> bool {
        self.plain.iter().any(|term| {
            let value = filter::evaluate_expr_value(
                row,
                term,
                scope.params,
                None,
                scope.user_functions,
                scope.session,
                None,
            );
            matches!(value, Ok(Value::Bool(false) | Value::Null))
        })
    }
}

pub(super) fn pair_matches(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    source: &SourceRows,
    (target_row, source_row): (&BatchRow, &[Value]),
    shared: &PairCondition<'_>,
) -> Result<bool, QueryError> {
    let Some(condition) = shared.condition else {
        return Ok(true);
    };
    let row = combined_row(
        target,
        Some(target_row),
        source,
        Some(source_row),
        Vec::new(),
    );
    if super::dml_table_routines::runs_subqueries(condition, scope.user_functions) {
        if shared.rejects_without_subquery(scope, &row) {
            return Ok(false);
        }
        let subqueries = &shared.subqueries;
        return match super::dml_subqueries::evaluate_joined(scope, subqueries, &row, condition)? {
            Value::Bool(value) => Ok(value),
            Value::Null => Ok(false),
            _ => Err(QueryError::General(
                "argument of WHERE must be type boolean".into(),
            )),
        };
    }
    filter::eval_scalar(
        &row,
        condition,
        scope.params,
        None,
        scope.user_functions,
        None,
        scope.session,
    )?
    .is_true()
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum HashKey {
    /// SQL NULL, which equals nothing: a key holding it never matches.
    Null,
    Integer(i64),
    Text(String),
    Boolean(bool),
}

impl HashKey {
    /// The key for `value`, or `None` when its type is not hashed.
    fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Null => Some(Self::Null),
            Value::Int64(value) => Some(Self::Integer(*value)),
            Value::String(value) => Some(Self::Text(value.clone())),
            Value::Bool(value) => Some(Self::Boolean(*value)),
            _ => None,
        }
    }

    const fn kind(&self) -> Option<u8> {
        match self {
            Self::Null => None,
            Self::Integer(_) => Some(0),
            Self::Text(_) => Some(1),
            Self::Boolean(_) => Some(2),
        }
    }
}

fn has_null(key: &[HashKey]) -> bool {
    key.contains(&HashKey::Null)
}

/// Candidate target indexes per source row from the equality conjuncts of
/// `condition`, or `None` when the condition offers no plain scalar key.
fn hashed_candidates(
    target: &JoinedTarget<'_>,
    targets: &[BatchRow],
    source: &SourceRows,
    condition: &Expr,
) -> Option<Vec<Vec<usize>>> {
    let mut pairs = Vec::new();
    collect_key_pairs(target, source, condition, &mut pairs);
    if pairs.is_empty() {
        return None;
    }
    let target_keys = targets
        .iter()
        .map(|row| {
            pairs
                .iter()
                .map(|(field, _)| HashKey::from_value(row.get(field).unwrap_or(&Value::Null)))
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
    let source_keys = source
        .rows
        .iter()
        .map(|row| {
            pairs
                .iter()
                .map(|(_, index)| HashKey::from_value(row.get(*index).unwrap_or(&Value::Null)))
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
    if !consistent_kinds(&target_keys, &source_keys, pairs.len()) {
        return None;
    }
    let mut table = StdHashMap::<Vec<HashKey>, Vec<usize>>::new();
    for (index, key) in target_keys.into_iter().enumerate() {
        if !has_null(&key) {
            table.entry(key).or_default().push(index);
        }
    }
    Some(
        source_keys
            .into_iter()
            .map(|key| {
                if has_null(&key) {
                    Vec::new()
                } else {
                    table.get(&key).cloned().unwrap_or_default()
                }
            })
            .collect(),
    )
}

/// Each key position must carry one scalar kind on both sides, so hashing
/// agrees with the evaluator's equality.
fn consistent_kinds(
    target_keys: &[Vec<HashKey>],
    source_keys: &[Vec<HashKey>],
    width: usize,
) -> bool {
    (0..width).all(|position| {
        let mut seen = None;
        target_keys
            .iter()
            .chain(source_keys)
            .filter_map(|key| key[position].kind())
            .all(|kind| *seen.get_or_insert(kind) == kind)
    })
}

/// Collects `(target field, source index)` pairs from top-level `AND`ed
/// `target.column = source.column` conjuncts.
fn collect_key_pairs(
    target: &JoinedTarget<'_>,
    source: &SourceRows,
    condition: &Expr,
    pairs: &mut Vec<(String, usize)>,
) {
    match condition {
        Expr::Binary {
            left,
            op: crate::sql::ast::BinaryOp::And,
            right,
        } => {
            collect_key_pairs(target, source, left, pairs);
            collect_key_pairs(target, source, right, pairs);
        }
        Expr::Binary {
            left,
            op: crate::sql::ast::BinaryOp::Eq,
            right,
        } => {
            let (Expr::Column(left), Expr::Column(right)) = (left.as_ref(), right.as_ref()) else {
                return;
            };
            let sides = (
                target_field(target, source, left),
                source_index(target, source, right),
            );
            let swapped = (
                target_field(target, source, right),
                source_index(target, source, left),
            );
            if let (Some(field), Some(index)) = sides {
                pairs.push((field, index));
            } else if let (Some(field), Some(index)) = swapped {
                pairs.push((field, index));
            }
        }
        _ => {}
    }
}

/// A column reference as the key of its relation, if it names one, and of its
/// column. The key of a quoted relation keeps its case.
fn reference(name: &str) -> Option<(Option<String>, String)> {
    let column = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
    let field = column.field_lookup_key();
    if !column.is_qualified() {
        return Some((None, field));
    }
    let qualifier = column.namespace_qualifier()?;
    let qualifier = crate::sql::ColumnIdentifierPath::stored_field_key(&qualifier);
    Some((Some(qualifier), field))
}

/// The relation among the target and the sources that `written` means: the one
/// spelled alike, else the only one that differs in case, as the key of a
/// quoted table name does.
fn meant_relation<'a>(target: &'a str, source: &'a SourceRows, written: &str) -> Option<&'a str> {
    let sources = source.fields.iter().map(|field| field.qualifier.as_str());
    let relations = std::iter::once(target).chain(sources);
    if let Some(exact) = relations.clone().find(|name| *name == written) {
        return Some(exact);
    }
    let folded = |name: &str| name.trim_matches('"').to_ascii_lowercase();
    let mut alike = relations.filter(|name| folded(name) == folded(written));
    let first = alike.next()?;
    alike.all(|name| name == first).then_some(first)
}

fn target_field(target: &JoinedTarget<'_>, source: &SourceRows, name: &str) -> Option<String> {
    let (qualifier, column) = reference(name)?;
    match qualifier {
        Some(qualifier)
            if meant_relation(target.qualifier, source, &qualifier) != Some(target.qualifier) =>
        {
            return None
        }
        None if source
            .fields
            .iter()
            .any(|field| !field.hidden && field.column == column) =>
        {
            return None
        }
        _ => {}
    }
    target
        .schema
        .fields
        .iter()
        .find(|field| field_key(field) == column)
        .map(|field| field.name.clone())
}

fn source_index(target: &JoinedTarget<'_>, source: &SourceRows, name: &str) -> Option<usize> {
    let (qualifier, column) = reference(name)?;
    if qualifier.is_none()
        && target
            .schema
            .fields
            .iter()
            .any(|field| field_key(field) == column)
    {
        return None;
    }
    let relation = match qualifier.as_deref() {
        Some(written) => Some(
            meant_relation(target.qualifier, source, written)
                .filter(|relation| *relation != target.qualifier)?,
        ),
        None => None,
    };
    let mut candidates = source.fields.iter().enumerate().filter(|(_, field)| {
        field.column == column
            && relation.map_or(!field.hidden, |relation| field.qualifier == relation)
    });
    let (index, _) = candidates.next()?;
    candidates.next().is_none().then_some(index)
}

/// The schema `RETURNING` columns of a joined mutation resolve against.
#[must_use]
pub(crate) fn joined_returning_schema(
    schema: &CollectionSchema,
    qualifier: &str,
    source_fields: &[MutationSourceField],
    aliases: Option<&ReturningAliases>,
    merge: bool,
) -> CollectionSchema {
    let mut fields = schema.fields.clone();
    for field in &schema.fields {
        fields.push(FieldMeta {
            name: format!("{qualifier}.{}", field_key(field)),
            ..field.clone()
        });
    }
    for field in source_fields {
        fields.push(FieldMeta {
            name: field.qualified_name(),
            data_type: field.data_type.clone(),
            domain: None,
            is_indexed: false,
            boost: None,
        });
    }
    if merge {
        fields.push(FieldMeta {
            name: crate::sql::ast::MERGE_ACTION_COLUMN.to_string(),
            data_type: crate::types::DataType::Text,
            domain: None,
            is_indexed: false,
            boost: None,
        });
    }
    if let Some(aliases) = aliases {
        for alias in [&aliases.old, &aliases.new] {
            for field in &schema.fields {
                fields.push(FieldMeta {
                    name: format!("{alias}.{}", field_key(field)),
                    ..field.clone()
                });
            }
        }
    }
    CollectionSchema {
        collection: schema.collection.clone(),
        fields,
    }
}

#[cfg(test)]
#[path = "dml_joined_width_tests.rs"]
mod width_tests;
