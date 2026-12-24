//! The search settings of a write statement. Each column that it searches takes
//! the settings and statistics of its own table, as in a query.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use super::super::plan_inspection::SearchFields;
use super::super::source_shape::unaliased;
use super::super::{Cassie, CassieSession, CteContext, FunctionMeta, SourceExecutionEnv};
use super::relations::{relation_context, search_table};
use super::QueryError;
use crate::executor::execution::dml::RowMutation;
use crate::executor::execution::entrypoints::{enter_statement_read, statement_read_controls};
use crate::executor::filter::{ColumnSettings, SearchContext, SearchScope};
use crate::sql::ast::{
    CommonTableExpression, Expr, IdentifierPath, InsertConflictAction, MergeAction, MergeStatement,
    MutationSource, QuerySource, SelectItem,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::Value;
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;

/// A write whose expressions may search columns.
#[derive(Clone, Copy)]
pub(in crate::executor::execution) struct WriteSearch<'a> {
    mutation: RowMutation<'a>,
    params: &'a [Value],
    functions: &'a HashMap<String, FunctionMeta>,
}

impl<'a> WriteSearch<'a> {
    pub(in crate::executor::execution) const fn new(
        mutation: RowMutation<'a>,
        params: &'a [Value],
        functions: &'a HashMap<String, FunctionMeta>,
    ) -> Self {
        Self {
            mutation,
            params,
            functions,
        }
    }

    /// Gives each searched column the settings of its table until the returned
    /// scope is dropped. There is no scope for a statement that searches
    /// nothing.
    pub(in crate::executor::execution) fn enter(
        self,
        cassie: &Cassie,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<SearchScope>, QueryError> {
        let fields = searched_fields(self.mutation, self.params);
        if !fields.uses_search() {
            return Ok(None);
        }
        let read = fields
            .needs_statistics()
            .then(|| statement_read_controls(cassie, session, controls))
            .transpose()?
            .map(|controls| controls.for_uncapped_input());
        let _scope = read.as_ref().map(enter_statement_read);
        let env = SourceExecutionEnv {
            cassie,
            session,
            binding_context: None,
            user_functions: self.functions,
            params: self.params,
            parameter_type_oids: &[],
            controls: read.as_ref().unwrap_or(controls),
            columns: None,
        };
        let settings = column_settings(&env, self.mutation, &fields)?;
        Ok(Some(SearchScope::enter(settings)))
    }
}

/// What the expressions of the statement itself search. A subquery finds its
/// own settings when it runs.
fn searched_fields(mutation: RowMutation<'_>, params: &[Value]) -> SearchFields {
    let (expressions, returning): (Vec<&Expr>, &[SelectItem]) = match mutation {
        RowMutation::Insert(statement) => {
            let update: Vec<&Expr> =
                match statement.on_conflict.as_ref().map(|clause| &clause.action) {
                    Some(InsertConflictAction::DoUpdate {
                        assignments,
                        filter,
                    }) => assignments
                        .iter()
                        .map(|(_, value)| value)
                        .chain(filter)
                        .collect(),
                    Some(InsertConflictAction::DoNothing) | None => Vec::new(),
                };
            (update, &statement.returning)
        }
        RowMutation::Update(statement) => (
            statement
                .assignments
                .iter()
                .map(|(_, value)| value)
                .chain(&statement.filter)
                .collect(),
            &statement.returning,
        ),
        RowMutation::Delete(statement) => (statement.filter.iter().collect(), &statement.returning),
        RowMutation::Merge(statement) => (merge_expressions(statement), &statement.returning),
    };
    let mut fields = SearchFields::default();
    for expression in expressions {
        fields.expression(expression, params);
    }
    fields.items(returning, params);
    fields
}

fn merge_expressions(statement: &MergeStatement) -> Vec<&Expr> {
    let mut expressions = vec![&statement.on];
    for clause in &statement.clauses {
        expressions.extend(&clause.condition);
        match &clause.action {
            MergeAction::Update { assignments, .. } => {
                expressions.extend(assignments.iter().map(|(_, value)| value));
            }
            MergeAction::Insert { values, .. } => expressions.extend(values.iter().flatten()),
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    expressions
}

/// The relations joined to the target, by the name the statement gives each.
/// Binding may rename them, but keeps their order.
struct Joined<'a> {
    relations: Vec<(&'a str, &'a QuerySource)>,
    ctes: &'a [CommonTableExpression],
}

impl<'a> Joined<'a> {
    fn of(source: Option<&'a MutationSource>) -> Self {
        let Some((source, query)) =
            source.and_then(|source| Some((source, source.query.as_deref()?)))
        else {
            return Self {
                relations: Vec::new(),
                ctes: &[],
            };
        };
        let mut names = Vec::new();
        for field in &source.fields {
            if !names.contains(&field.qualifier.as_str()) {
                names.push(field.qualifier.as_str());
            }
        }
        let mut leaves = Vec::new();
        collect_leaves(&query.source, &mut leaves);
        Self {
            relations: names.into_iter().zip(leaves).collect(),
            ctes: &query.ctes,
        }
    }
}

fn collect_leaves<'a>(source: &'a QuerySource, leaves: &mut Vec<&'a QuerySource>) {
    match source {
        QuerySource::Join { left, right, .. } => {
            collect_leaves(left, leaves);
            collect_leaves(right, leaves);
        }
        _ => leaves.push(source),
    }
}

/// The position in `joined` of the relation that `reference` names. `None` is
/// the target, which also has the unqualified names of its own columns and
/// `excluded`, `old` and `new`.
fn joined_position(
    reference: &str,
    source: &MutationSource,
    joined: &Joined<'_>,
    target: Option<&CollectionSchema>,
) -> Option<usize> {
    let path = ColumnIdentifierPath::parse(reference).ok()?;
    let target_column = target.is_some_and(|schema| {
        schema
            .fields
            .iter()
            .any(|field| ColumnIdentifierPath::reference_matches_stored(reference, &field.name))
    });
    if !path.is_qualified() && target_column {
        return None;
    }
    let qualifiers = path.namespace_prefix_keys();
    let column = ColumnIdentifierPath::reference_field_key(reference);
    let field = source.fields.iter().find(|field| {
        ColumnIdentifierPath::stored_field_key(&field.column) == column
            && (!path.is_qualified()
                || qualifiers
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case(&field.qualifier)))
    })?;
    joined
        .relations
        .iter()
        .position(|(qualifier, _)| *qualifier == field.qualifier)
}

/// The settings of each searched column: those of the target, or of the joined
/// relation that has it.
fn column_settings(
    env: &SourceExecutionEnv<'_>,
    mutation: RowMutation<'_>,
    fields: &SearchFields,
) -> Result<ColumnSettings, QueryError> {
    let (table, source) = match mutation {
        RowMutation::Insert(statement) => (&statement.table, None),
        RowMutation::Update(statement) => (&statement.table, statement.from.as_ref()),
        RowMutation::Delete(statement) => (&statement.table, statement.using.as_ref()),
        RowMutation::Merge(statement) => (&statement.table, Some(&statement.source)),
    };
    let schema = env.cassie.catalog.get_schema(table);
    let joined = Joined::of(source);
    let mut searched = BTreeMap::<Option<usize>, Vec<&String>>::new();
    for reference in &fields.references {
        let position =
            source.and_then(|source| joined_position(reference, source, &joined, schema.as_ref()));
        searched.entry(position).or_default().push(reference);
    }
    let statistics = fields.needs_statistics();
    let mut cte_context = CteContext::new();
    let mut settings = ColumnSettings::new();
    for (position, references) in searched {
        let relation = match position {
            None => Some((QuerySource::Collection(table.clone()), table.to_string())),
            Some(position) => statistics_source(env, &joined, position)?,
        };
        let context = match relation {
            Some((rows, table)) => relation_context(
                env,
                (&rows, &table),
                &mut cte_context,
                &references,
                statistics,
            )?,
            // A relation without a table searches with the default settings.
            None => SearchContext::default(),
        };
        let context = Rc::new(context);
        settings.extend(
            references
                .into_iter()
                .map(|reference| (reference.clone(), Rc::clone(&context))),
        );
    }
    Ok(settings)
}

/// The table of a joined relation, and what its statistics are read from: the
/// relation itself, or the table when only the statement can read it.
fn statistics_source(
    env: &SourceExecutionEnv<'_>,
    joined: &Joined<'_>,
    position: usize,
) -> Result<Option<(QuerySource, String)>, QueryError> {
    let leaf = joined.relations[position].1;
    let Some(table) = search_table(env, leaf, joined.ctes)? else {
        return Ok(None);
    };
    let rows = if matches!(unaliased(leaf), QuerySource::Collection(_)) {
        leaf.clone()
    } else {
        QuerySource::Collection(IdentifierPath::parse(&table).map_err(QueryError::General)?)
    };
    Ok(Some((rows, table)))
}
