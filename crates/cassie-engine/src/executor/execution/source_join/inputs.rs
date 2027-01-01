//! Reading only the rows of joined tables that the result can need.
//!
//! The conditions of a query and the keys on the other side of a join often
//! leave few rows of a table. Its indexes name them, so that the join gets no
//! others. The join and the filter of the query still check every row, which
//! means that a table can always be read whole instead.

use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use cassie_storage::adapter::{NamedRows, RowTraversal};

use super::keys::EqualColumns;
use super::{filter, BatchRow, Expr, JoinKind, LogicalPlan, QueryError, QuerySource, Value};
use crate::app::{Cassie, CassieSession};
use crate::catalog::CatalogQueryIndexes;
use crate::executor::execution::index_read::named_rows::{
    indexes_for, is_readable_by_id, named_by_indexes, RowSelection,
};
use crate::executor::execution::index_read::ordered_rows::is_repeatable;
use crate::executor::execution::source::source_narrowing::is_plain_comparison;
use crate::executor::execution::source::SourceExecutionEnv;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::ast::BinaryOp;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::sql::ColumnIdentifierPath;
use crate::types::semantic::SemanticValue;
use crate::types::{DataType, SqlArray};
use cassie_runtime::controls::QueryExecutionControls;

/// The tables of the joins of a query.
pub(in crate::executor::execution) struct JoinInputs<'p> {
    tables: Vec<JoinedTable<'p>>,
    /// Whether a bare name can belong to something else than one of `tables`.
    has_other_names: bool,
}

struct JoinedTable<'p> {
    source: &'p QuerySource,
    name: &'p str,
    qualifiers: Vec<String>,
    /// Whether a join can put `NULL`s in the place of its rows.
    is_nullable: bool,
    /// Whether the filter of the query drops rows with `NULL`s in that place.
    is_required: bool,
    /// What holds for each row that the result can need.
    filter: Option<Expr>,
    /// The part of `filter` to check before the join, with the names of the query.
    checked_early: Option<Expr>,
    /// The rows that indexes name for `filter`.
    named: OnceCell<Option<Arc<NamedRows>>>,
}

/// A column of a table and the only values of it that can find a match.
#[derive(Clone, Copy)]
pub(in crate::executor::execution) struct MatchingKeys<'a> {
    table: usize,
    column: &'a str,
    values: &'a [Value],
    and: Option<&'a MatchingKeys<'a>>,
}

/// Keys that one side of a join has for a column of the other side.
pub(super) struct KeysForSide {
    table: usize,
    column: String,
    values: Vec<Value>,
}

impl KeysForSide {
    pub(super) fn and<'a>(&'a self, and: Option<&'a MatchingKeys<'a>>) -> MatchingKeys<'a> {
        MatchingKeys {
            table: self.table,
            column: &self.column,
            values: &self.values,
            and,
        }
    }
}

/// A condition and the tables whose rows cannot be needed when they fail it.
struct Term<'p> {
    condition: &'p Expr,
    tables: std::ops::Range<usize>,
    /// Whether it is from the filter of the query and not from a join.
    is_of_query: bool,
}

/// What the joins of a query say about names and rows.
#[derive(Default)]
struct Joins<'p> {
    tables: Vec<JoinedTable<'p>>,
    terms: Vec<Term<'p>>,
    /// Whether a bare name can belong to something else than one of `tables`.
    has_other_names: bool,
}

impl<'p> Joins<'p> {
    fn add(&mut self, source: &'p QuerySource, is_nullable: bool) {
        match source {
            QuerySource::Join {
                left,
                right,
                kind,
                on,
                using,
            } => {
                let first = self.tables.len();
                let nulls_left = matches!(kind, JoinKind::Right | JoinKind::Full);
                self.add(left, is_nullable || nulls_left);
                let middle = self.tables.len();
                let nulls_right = matches!(kind, JoinKind::Left | JoinKind::Full);
                self.add(right, is_nullable || nulls_right);
                let last = self.tables.len();
                self.has_other_names |= !using.is_empty();
                let tables = match kind {
                    JoinKind::Inner => first..last,
                    // A row of the kept side stays without a match.
                    JoinKind::Left => middle..last,
                    JoinKind::Right => first..middle,
                    JoinKind::Full | JoinKind::Cross => return,
                };
                let mut conditions = Vec::new();
                conjuncts(on, &mut conditions);
                self.terms
                    .extend(conditions.into_iter().map(|condition| Term {
                        condition,
                        tables: tables.clone(),
                        is_of_query: false,
                    }));
            }
            QuerySource::Collection(name) => self.tables.push(JoinedTable::new(
                source,
                name,
                crate::catalog::qualifier_variants(name),
                is_nullable,
            )),
            QuerySource::Aliased {
                source: aliased,
                alias,
                column_aliases,
            } => match aliased.as_ref() {
                QuerySource::Collection(name) if column_aliases.is_empty() => {
                    self.tables.push(JoinedTable::new(
                        source,
                        name,
                        vec![cassie_binder::aliases::qualifier(alias)],
                        is_nullable,
                    ));
                }
                _ => self.has_other_names = true,
            },
            _ => self.has_other_names = true,
        }
    }
}

impl<'p> JoinedTable<'p> {
    fn new(
        source: &'p QuerySource,
        name: &'p str,
        qualifiers: Vec<String>,
        is_nullable: bool,
    ) -> Self {
        Self {
            source,
            name,
            qualifiers,
            is_nullable,
            is_required: false,
            filter: None,
            checked_early: None,
            named: OnceCell::new(),
        }
    }
}

impl<'p> JoinInputs<'p> {
    /// `None` when `plan` joins no tables.
    pub(in crate::executor::execution) fn of(
        env: &SourceExecutionEnv<'_>,
        plan: &'p LogicalPlan,
    ) -> Option<Self> {
        if !matches!(plan.source, QuerySource::Join { .. }) {
            return None;
        }
        let mut joins = Joins::default();
        joins.add(&plan.source, false);
        let is_readable = |table: &JoinedTable<'_>| is_readable_by_id(env.cassie, table.name);
        if !joins.tables.iter().any(is_readable) {
            return None;
        }
        if let Some(filter) = &plan.filter {
            let mut conditions = Vec::new();
            conjuncts(filter, &mut conditions);
            let tables = 0..joins.tables.len();
            joins
                .terms
                .extend(conditions.into_iter().map(|condition| Term {
                    condition,
                    tables: tables.clone(),
                    is_of_query: true,
                }));
        }
        for term in std::mem::take(&mut joins.terms) {
            let Some((table, condition)) = joins.condition_on_one_table(env, term.condition) else {
                continue;
            };
            if !term.tables.contains(&table) {
                continue;
            }
            let table = &mut joins.tables[table];
            if table.is_nullable {
                if !fails_for_nulls(env, &condition) {
                    continue;
                }
                table.is_required |= term.is_of_query;
            }
            if is_plain_comparison(term.condition) {
                let condition = term.condition.clone();
                table.checked_early = Some(match table.checked_early.take() {
                    Some(filter) => and(filter, condition),
                    None => condition,
                });
            }
            table.filter = Some(match table.filter.take() {
                Some(filter) => and(filter, condition),
                None => condition,
            });
        }
        Some(Self {
            tables: joins.tables,
            has_other_names: joins.has_other_names,
        })
    }

    /// Whether indexes name the rows of a table of `source`, so that it need
    /// not be read whole.
    pub(super) fn name_rows_of(
        &self,
        env: &SourceExecutionEnv<'_>,
        source: &QuerySource,
        keys: Option<&MatchingKeys<'_>>,
    ) -> Result<bool, QueryError> {
        if let QuerySource::Join { left, right, .. } = source {
            return Ok(self.name_rows_of(env, left, keys)? || self.name_rows_of(env, right, keys)?);
        }
        let Some(table) = self.position(source) else {
            return Ok(false);
        };
        Ok(matching(keys, table).next().is_some() || self.named(env, table)?.is_some())
    }

    /// What to check on the rows of `source`, a table, before they are joined.
    /// It keeps joins without a condition of their own small.
    pub(super) fn checked_early(&self, source: &QuerySource) -> Option<&Expr> {
        self.tables[self.position(source)?].checked_early.as_ref()
    }

    /// The kind of join that gives the rows of a join of `kind` that the filter
    /// of the query can keep.
    pub(super) fn kind_of_kept_rows(
        &self,
        (left, right): (&QuerySource, &QuerySource),
        kind: JoinKind,
    ) -> JoinKind {
        let is_required = |side: &QuerySource| {
            (0..self.tables.len())
                .any(|table| self.tables[table].is_required && self.is_part_of(table, side))
        };
        match kind {
            JoinKind::Left if is_required(right) => JoinKind::Inner,
            JoinKind::Right if is_required(left) => JoinKind::Inner,
            JoinKind::Full => match (is_required(left), is_required(right)) {
                (true, true) => JoinKind::Inner,
                (true, false) => JoinKind::Left,
                (false, true) => JoinKind::Right,
                (false, false) => JoinKind::Full,
            },
            kind => kind,
        }
    }

    /// Whether to read the right side of a join first and to look up its keys
    /// in the left side.
    pub(super) fn starts_with_right(
        &self,
        env: &SourceExecutionEnv<'_>,
        (left, right): (&QuerySource, &QuerySource),
        kind: JoinKind,
    ) -> Result<bool, QueryError> {
        if !matches!(kind, JoinKind::Inner | JoinKind::Right) {
            return Ok(false);
        }
        let sizes = (self.size(env, left)?, self.size(env, right)?);
        Ok(matches!(sizes, (Some(left), Some(right)) if right < left))
    }

    /// About how many rows of `source` there are to read, if it is a table or
    /// joins tables. A table of unknown size may be large.
    fn size(
        &self,
        env: &SourceExecutionEnv<'_>,
        source: &QuerySource,
    ) -> Result<Option<usize>, QueryError> {
        if let QuerySource::Join {
            left, right, kind, ..
        } = source
        {
            return match self.kind_of_kept_rows((left, right), *kind) {
                JoinKind::Inner => Ok(self
                    .size(env, left)?
                    .into_iter()
                    .chain(self.size(env, right)?)
                    .min()),
                JoinKind::Left => self.size(env, left),
                JoinKind::Right => self.size(env, right),
                JoinKind::Full | JoinKind::Cross => Ok(None),
            };
        }
        let Some(table) = self.position(source) else {
            return Ok(None);
        };
        Ok(match self.named(env, table)? {
            Some(named) => Some(named.ids().len()),
            None => Some(self.table_rows(env, table).unwrap_or(usize::MAX)),
        })
    }

    fn table_rows(&self, env: &SourceExecutionEnv<'_>, table: usize) -> Option<usize> {
        let rows = env
            .cassie
            .approximate_row_count(env.session, self.tables[table].name)?;
        usize::try_from(rows).ok()
    }

    fn position(&self, source: &QuerySource) -> Option<usize> {
        self.tables
            .iter()
            .position(|table| std::ptr::eq(table.source, source))
    }

    fn named(
        &self,
        env: &SourceExecutionEnv<'_>,
        table: usize,
    ) -> Result<Option<&Arc<NamedRows>>, QueryError> {
        let joined = &self.tables[table];
        if let Some(named) = joined.named.get() {
            return Ok(named.as_ref());
        }
        let named = match &joined.filter {
            Some(filter) => named_by_indexes(
                env.cassie,
                env.session,
                joined.name,
                (filter, env.params),
                env.controls,
            )?,
            None => None,
        };
        Ok(joined.named.get_or_init(|| named).as_ref())
    }

    /// The rows of `source` to read when only those with `keys` find a match.
    pub(super) fn rows_of(
        &self,
        env: &SourceExecutionEnv<'_>,
        source: &QuerySource,
        keys: Option<&MatchingKeys<'_>>,
        otherwise: RowTraversal<'static>,
    ) -> Result<RowSelection, QueryError> {
        let every_row = RowSelection::every(otherwise);
        let Some(table) = self.position(source) else {
            return Ok(every_row);
        };
        let named = self.named(env, table)?.cloned();
        let few = named.as_ref().is_some_and(|named| named.ids().len() <= FEW);
        let by_key = if few {
            None
        } else {
            self.named_by_keys(env, table, keys)?
        };
        Ok(match by_key.or(named) {
            Some(named) => RowSelection::named(named, otherwise),
            None => every_row,
        })
    }

    fn named_by_keys(
        &self,
        env: &SourceExecutionEnv<'_>,
        table: usize,
        keys: Option<&MatchingKeys<'_>>,
    ) -> Result<Option<Arc<NamedRows>>, QueryError> {
        let joined = &self.tables[table];
        let mut filter = joined.filter.clone();
        let mut params = std::borrow::Cow::Borrowed(env.params);
        let mut memory = env.controls.reserve_query_memory(0)?;
        for keys in matching(keys, table) {
            if keys.values.is_empty() {
                return Ok(Some(Arc::new(NamedRows::new(Vec::new(), Vec::new()))));
            }
            for value in keys.values {
                memory.try_grow(
                    2 * size_of::<Value>()
                        + cassie_runtime::memory::retained::value_clone_bytes(value)?,
                )?;
            }
            let Ok(values) = SqlArray::from_elements(keys.values.to_vec()) else {
                return Ok(None);
            };
            let has_key = Expr::Binary {
                left: Box::new(Expr::Column(keys.column.to_owned())),
                op: BinaryOp::Quantified {
                    comparison: Box::new(BinaryOp::Eq),
                    all: false,
                },
                right: Box::new(Expr::Param(params.len())),
            };
            params.to_mut().push(Value::Array(values));
            filter = Some(match filter {
                Some(filter) => and(filter, has_key),
                None => has_key,
            });
        }
        let Some(filter) = filter.filter(|_| params.len() > env.params.len()) else {
            return Ok(None);
        };
        named_by_indexes(
            env.cassie,
            env.session,
            joined.name,
            (&filter, &params),
            env.controls,
        )
    }

    /// The values that `rows` of one side have in the columns that `equal`
    /// compares with a table of the other side, when an index of that table can
    /// look them up.
    pub(super) fn keys_of(
        &self,
        env: &SourceExecutionEnv<'_>,
        rows: &[BatchRow],
        equal: &EqualColumns,
        (from_left, other): (bool, &QuerySource),
    ) -> Result<Vec<KeysForSide>, QueryError> {
        let mut found = Vec::new();
        for key in &equal.keys {
            let (own, other_column) = if from_left {
                (&key.left, &key.right)
            } else {
                (&key.right, &key.left)
            };
            if key.nulls_equal || key.domain != NumericComparisonDomain::Exact {
                continue;
            }
            let Some((table, column)) = self.column(env, other_column) else {
                continue;
            };
            if !self.is_part_of(table, other) || !self.is_worth_looking_up(env, table, &column) {
                continue;
            }
            let most = match self.table_rows(env, table) {
                Some(rows) => rows / ROWS_PER_KEY,
                None => FEW,
            };
            let values = distinct_values(env, rows, own, most)?
                .filter(|values| self.have_index_keys(env, (own, values), (table, &column)));
            if let Some(values) = values {
                found.push(KeysForSide {
                    table,
                    column,
                    values,
                });
            }
        }
        Ok(found)
    }

    fn is_part_of(&self, table: usize, source: &QuerySource) -> bool {
        match source {
            QuerySource::Join { left, right, .. } => {
                self.is_part_of(table, left) || self.is_part_of(table, right)
            }
            _ => std::ptr::eq(self.tables[table].source, source),
        }
    }

    fn is_worth_looking_up(
        &self,
        env: &SourceExecutionEnv<'_>,
        table: usize,
        column: &str,
    ) -> bool {
        let name = self.tables[table].name;
        is_readable_by_id(env.cassie, name)
            && env
                .cassie
                .catalog
                .list_query_indexes(name)
                .iter()
                .any(|index| {
                    index
                        .normalized_fields()
                        .iter()
                        .any(|field| ColumnIdentifierPath::stored_field_key(field) == column)
                })
    }

    /// Whether an index on `column` of `table` finds the rows that have one of
    /// `values`, which are of the column `own` of the other side.
    fn have_index_keys(
        &self,
        env: &SourceExecutionEnv<'_>,
        (own, values): (&str, &[Value]),
        (table, column): (usize, &str),
    ) -> bool {
        let type_of = |(table, column): (usize, &str)| {
            env.cassie
                .catalog
                .field_type(self.tables[table].name, column)
        };
        let Some(data_type) = type_of((table, column)) else {
            return false;
        };
        match data_type {
            DataType::SmallInt | DataType::Int | DataType::BigInt => {
                values.iter().all(|value| matches!(value, Value::Int64(_)))
            }
            DataType::Text | DataType::Varchar { .. } => {
                values.iter().all(|value| matches!(value, Value::String(_)))
            }
            _ => self
                .column(env, own)
                .and_then(|(table, column)| type_of((table, &column)))
                .is_some_and(|own_type| own_type == data_type),
        }
    }

    fn column(&self, env: &SourceExecutionEnv<'_>, name: &str) -> Option<(usize, String)> {
        column_of(env, &self.tables, self.has_other_names, name)
    }
}

/// The indexes that can name rows of the tables that `plan` joins, for the
/// conditions on each of them or for the keys of the rows they are joined with.
pub(in crate::executor::execution) fn indexes_that_can_name_joined_rows(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    plan: &LogicalPlan,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<BTreeSet<String>, QueryError> {
    let env = SourceExecutionEnv {
        cassie,
        session,
        binding_context: None,
        user_functions: &HashMap::new(),
        params,
        parameter_type_oids: &[],
        controls,
        columns: None,
    };
    let mut indexes = BTreeSet::new();
    for table in JoinInputs::of(&env, plan)
        .iter()
        .flat_map(|inputs| &inputs.tables)
    {
        if let Some(filter) = &table.filter {
            if is_readable_by_id(cassie, table.name) {
                let filter = (filter, params);
                let of_table = indexes_for(cassie, session, table.name, filter, None, controls)?;
                indexes.extend(of_table);
            }
        }
    }
    indexes.extend(indexes_on_join_keys(&env, plan));
    Ok(indexes)
}

/// The indexes that start with a column by which a join can look up the rows
/// of a table.
fn indexes_on_join_keys(env: &SourceExecutionEnv<'_>, plan: &LogicalPlan) -> Vec<String> {
    let mut joins = Joins::default();
    joins.add(&plan.source, false);
    let mut indexes = Vec::new();
    for term in &joins.terms {
        let Expr::Binary { left, op, right } = term.condition else {
            continue;
        };
        let (Expr::Column(left), BinaryOp::Eq, Expr::Column(right)) = (&**left, op, &**right)
        else {
            continue;
        };
        let column = |name| column_of(env, &joins.tables, joins.has_other_names, name);
        let (Some(left), Some(right)) = (column(left), column(right)) else {
            continue;
        };
        for ((table, column), other) in [(&left, &right), (&right, &left)] {
            let name = joins.tables[*table].name;
            let type_of = |(table, column): &(usize, String)| {
                let name = joins.tables[*table].name;
                env.cassie.catalog.field_type(name, column)
            };
            let is_looked_up = *table != other.0
                && term.tables.contains(table)
                && is_readable_by_id(env.cassie, name)
                && type_of(&(*table, column.clone())) == type_of(other);
            if !is_looked_up {
                continue;
            }
            let of_table = env.cassie.catalog.list_query_indexes(name);
            indexes.extend(of_table.iter().filter_map(|index| {
                let first = index.normalized_fields().into_iter().next()?;
                let starts_with_key = ColumnIdentifierPath::stored_field_key(&first) == *column
                    && index.predicate.is_none()
                    && index.expressions.is_empty();
                starts_with_key.then(|| index.name.clone())
            }));
        }
    }
    indexes
}

/// A join reads a table by its keys when it has at least this many rows for
/// each of them.
const ROWS_PER_KEY: usize = 4;

/// So few rows are read without looking for fewer of them.
const FEW: usize = 64;

fn matching<'a>(
    keys: Option<&'a MatchingKeys<'a>>,
    table: usize,
) -> impl Iterator<Item = &'a MatchingKeys<'a>> {
    std::iter::successors(keys, |keys| keys.and).filter(move |keys| keys.table == table)
}

impl Joins<'_> {
    /// `condition` with the bare names of the only table that it is about.
    fn condition_on_one_table(
        &self,
        env: &SourceExecutionEnv<'_>,
        condition: &Expr,
    ) -> Option<(usize, Expr)> {
        if condition.contains_subquery() {
            return None;
        }
        let mut condition = condition.clone();
        let mut table = None;
        let is_about_one_table = rename(&mut condition, &mut |name| {
            let (owner, column) = column_of(env, &self.tables, self.has_other_names, name)?;
            (*table.get_or_insert(owner) == owner).then_some(column)
        });
        is_about_one_table.then_some((table?, condition))
    }
}

/// Which of `tables` the column `name` is of, and its bare name.
fn column_of(
    env: &SourceExecutionEnv<'_>,
    tables: &[JoinedTable<'_>],
    has_other_names: bool,
    name: &str,
) -> Option<(usize, String)> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    let column = path.field_lookup_key();
    let has_column =
        |table: &JoinedTable<'_>| env.cassie.catalog.field_type(table.name, &column).is_some();
    let is_owner = |table: &JoinedTable<'_>| match path.namespace_prefix_keys().first() {
        Some(qualifier) => table.qualifiers.contains(qualifier),
        None => has_column(table),
    };
    if !path.is_qualified() && has_other_names {
        return None;
    }
    let mut owners = (0..tables.len()).filter(|table| is_owner(&tables[*table]));
    let owner = owners.next()?;
    (owners.next().is_none() && has_column(&tables[owner])).then_some((owner, column))
}

/// Gives the columns of `expr` other names. False when one has none.
fn rename(expr: &mut Expr, name: &mut impl FnMut(&str) -> Option<String>) -> bool {
    if let Expr::Column(column) = expr {
        let Some(new) = name(column) else {
            return false;
        };
        *column = new;
    }
    expr.try_visit_children_mut(|child| if rename(child, name) { Ok(()) } else { Err(()) })
        .is_ok()
}

fn and(left: Expr, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op: BinaryOp::And,
        right: Box::new(right),
    }
}

/// Whether a row that has only `NULL`s fails `condition`.
fn fails_for_nulls(env: &SourceExecutionEnv<'_>, condition: &Expr) -> bool {
    if !is_repeatable(condition) {
        return false;
    }
    let mut columns = Vec::new();
    let mut condition = condition.clone();
    rename(&mut condition, &mut |name| {
        columns.push((name.into(), Value::Null));
        Some(name.to_owned())
    });
    filter::eval_scalar(
        &BatchRow::new(columns),
        &condition,
        env.params,
        None,
        env.user_functions,
        None,
        env.session,
    )
    .is_ok_and(|value| matches!(value.is_true(), Ok(false)))
}

/// The values of `column` in `rows`, or `None` when there are more than `most`.
fn distinct_values(
    env: &SourceExecutionEnv<'_>,
    rows: &[BatchRow],
    column: &str,
    most: usize,
) -> Result<Option<Vec<Value>>, QueryError> {
    let mut keyed: Vec<(SemanticValue, &Value)> = Vec::new();
    let mut memory = env.controls.reserve_query_memory(0)?;
    for (lane, row) in rows.iter().enumerate() {
        super::check_timeout_at(env.controls, lane)?;
        let Some(value) = row.get(column).filter(|value| !value.is_null()) else {
            continue;
        };
        let key = SemanticValue::from_value(value);
        memory.try_grow(
            key.estimated_bytes()
                + cassie_runtime::memory::retained::value_clone_bytes(value)?
                + 3 * size_of::<(SemanticValue, Value)>(),
        )?;
        keyed.push((key, value));
        if keyed.len() > FEW + 2 * most {
            remove_repeated(&mut keyed);
            if keyed.len() > most {
                return Ok(None);
            }
        }
    }
    remove_repeated(&mut keyed);
    let is_few = keyed.len() <= most;
    Ok(is_few.then(|| keyed.into_iter().map(|(_, value)| value.clone()).collect()))
}

fn remove_repeated(keyed: &mut Vec<(SemanticValue, &Value)>) {
    keyed.sort_by(|(left, _), (right, _)| left.cmp(right));
    keyed.dedup_by(|(left, _), (right, _)| left == right);
}
