//! Data-modifying `WITH` queries, after PostgreSQL's rules:
//!
//! - every data-modifying CTE runs exactly once, referenced or not, in order;
//! - a volatile query that copies would run more than once runs once, in its
//!   place in that order;
//! - all of them and the outer statement read one snapshot, taken before the
//!   first runs, so the outer statement sees their `RETURNING` rows but not
//!   their effects on the tables;
//! - the first writer with `RETURNING` holds its rows against later writers,
//!   including their referential actions. Each writer can still cascade its
//!   own changes. Final foreign key checks see the whole statement;
//! - the statement is atomic: a failure anywhere discards every change.
//!
//! Each of these is replaced, wherever it is read, by an inline relation of its
//! rows, whose values travel as extra parameters so every value keeps its exact
//! carrier. Each one says the type that its column was declared with.
use std::mem::size_of;

use super::{
    build_select_result, dml_command, execute_plan, Cassie, CassieSession, CommonTableExpression,
    CteContext, CteQuery, Expr, FunctionMeta, HashMap, LogicalCommand, PhysicalPlan, QueryError,
    QuerySource, QueryStatement, SelectItem, Value,
};
use crate::sql::ast::{OrderExpr, ParsedStatement, SelectStatement};
use crate::sql::binder::cte_bodies::{cte_is_modifying, cte_runs_once, is_modifying};
use crate::types::DataType;
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, data_type_clone_bytes, mul, value_clone_bytes};
use cassie_runtime::QueryResult;

mod column_types;
mod inherit;
use inherit::{inherit, replace_listed, Relations};

pub(super) struct StatementInputs<'a> {
    pub(super) cassie: &'a Cassie,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) params: &'a [Value],
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) controls: &'a QueryExecutionControls,
    pub(super) authority: Option<&'a crate::app::FailureAuthority>,
}

/// Runs `plan` when it owns a definition that runs once; otherwise returns
/// `None`.
pub(super) fn run(
    inputs: &StatementInputs<'_>,
    plan: &PhysicalPlan,
) -> Result<Option<QueryResult>, QueryError> {
    let listed = owned_ctes(&plan.logical);
    // A query runs its list itself unless one of the definitions modifies data.
    let modifies = listed.iter().any(cte_is_modifying);
    let runs_list =
        modifies || (plan.logical.command.is_some() && listed.iter().any(cte_runs_once));
    if !runs_list {
        return Ok(None);
    }
    let owns_transaction = inputs
        .session
        .is_some_and(|session| !session.is_transaction_active());
    if let Some(session) = inputs.session.filter(|_| owns_transaction) {
        session.begin_implicit_transaction_for_operation(inputs.authority)?;
        #[cfg(test)]
        CassieSession::observe_owned_transaction_start_for_test();
    }
    let result = if let Some(session) = inputs.session.filter(|_| modifies) {
        let mut working = session.clone();
        working.defer_foreign_keys = true;
        let writers = listed.iter().filter(|cte| cte_is_modifying(cte)).count()
            + usize::from(plan.logical.command.is_some());
        let tracked = if writers > 1 {
            working.track_statement_rows(inputs.controls)
        } else {
            Ok(())
        };
        let scoped = StatementInputs {
            session: Some(&working),
            ..*inputs
        };
        let result = tracked
            .map_err(QueryError::from)
            .and_then(|()| execute(&scoped, plan));
        result.and_then(|result| {
            if !session.defer_foreign_keys {
                inputs
                    .cassie
                    .validate_statement_foreign_keys(session, None)?;
            }
            Ok(result)
        })
    } else {
        execute(inputs, plan)
    };
    let Some(session) = inputs.session.filter(|_| owns_transaction) else {
        return result.map(Some);
    };
    match result {
        Ok(result) => {
            if let Err(error) = inputs.cassie.commit_transaction(session) {
                session.rollback_transaction();
                return Err(error.into());
            }
            Ok(Some(result))
        }
        Err(error) => {
            session.rollback_transaction();
            Err(error)
        }
    }
}

fn owned_ctes(plan: &super::LogicalPlan) -> &[CommonTableExpression] {
    match &plan.command {
        None => &plan.ctes,
        Some(command) => command_ctes(command),
    }
}

fn command_ctes(command: &LogicalCommand) -> &[CommonTableExpression] {
    match command {
        LogicalCommand::Insert(statement) => &statement.ctes,
        LogicalCommand::Update(statement) => &statement.ctes,
        LogicalCommand::Delete(statement) => &statement.ctes,
        LogicalCommand::Merge(statement) => &statement.ctes,
        _ => &[],
    }
}

/// A definition with no `RETURNING` produces no rows for a later reader.
/// Its writes do not take precedence over those of a returning definition.
fn returns_rows(command: &LogicalCommand) -> bool {
    let returning = match command {
        LogicalCommand::Insert(statement) => &statement.returning,
        LogicalCommand::Update(statement) => &statement.returning,
        LogicalCommand::Delete(statement) => &statement.returning,
        LogicalCommand::Merge(statement) => &statement.returning,
        _ => return false,
    };
    !returning.is_empty()
}

fn execute(inputs: &StatementInputs<'_>, plan: &PhysicalPlan) -> Result<QueryResult, QueryError> {
    let snapshot = super::entrypoints::statement_read_controls(
        inputs.cassie,
        inputs.session,
        inputs.controls,
    )?;
    let relation_memory = AccountedVec::<QueryMemoryReservation>::try_new(&snapshot)?;
    let mut params = AccountedVec::try_new(&snapshot)?;
    for value in inputs.params {
        snapshot.check_interruption()?;
        params.try_push_clone(value, value_clone_bytes(value)?)?;
    }
    let mut run = Run {
        inputs,
        snapshot: &snapshot,
        params,
        relation_memory,
        writes: 0,
    };
    let relations = run.definitions(owned_ctes(&plan.logical), &[])?;
    let Run {
        params,
        mut relation_memory,
        writes,
        ..
    } = run;
    match &plan.logical.command {
        None => {
            let (_read, _overlay) = super::entrypoints::enter_statement_read(&snapshot);
            let mut logical = plan.logical.clone();
            replace(
                &mut logical.ctes,
                &relations,
                &snapshot,
                &mut relation_memory,
            )?;
            let mut context = CteContext::new();
            let rows = execute_plan(
                inputs.cassie,
                inputs.session,
                &logical,
                &mut context,
                inputs.user_functions,
                params.as_slice(),
                &snapshot,
            )?;
            build_select_result(
                inputs.cassie,
                inputs.session,
                plan,
                super::owned_rows::OwnedRows::untracked(rows),
                inputs.user_functions,
                &snapshot,
            )
        }
        Some(command) => {
            let mut command = command.clone();
            let rows = Relations {
                own: &relations,
                enclosing: &relations,
            };
            inherit(&mut command, rows, &snapshot, &mut relation_memory)?;
            // Nothing changes rows after the statement itself.
            let session = inputs
                .session
                .map(|session| session.for_statement_query(writes, false));
            dml_command::execute_command_for_operation(
                inputs.cassie,
                session.as_ref(),
                &command,
                params.as_slice(),
                inputs.user_functions,
                (&snapshot, inputs.authority),
            )
        }
    }
}

/// What running the definitions of a statement adds to.
struct Run<'a, 'inputs> {
    inputs: &'a StatementInputs<'inputs>,
    snapshot: &'a QueryExecutionControls,
    params: AccountedVec<Value>,
    relation_memory: AccountedVec<QueryMemoryReservation>,
    /// How many data-changing definitions have run.
    writes: usize,
}

impl Run<'_, '_> {
    /// Runs the definitions of `listed` that run once, in order, and returns
    /// their rows. `enclosing` has the rows of the list around this one.
    fn definitions(
        &mut self,
        listed: &[CommonTableExpression],
        enclosing: &[CommonTableExpression],
    ) -> Result<Vec<CommonTableExpression>, QueryError> {
        let mut own = Vec::new();
        for (index, cte) in listed.iter().enumerate() {
            if cte.inherited || !cte_runs_once(cte) {
                continue;
            }
            super::check_timeout(self.snapshot)?;
            let returned = match &cte.query {
                CteQuery::Simple(body) if is_modifying(body) => self.body(body, &own)?,
                _ => {
                    let rows = Relations {
                        own: &own,
                        enclosing,
                    };
                    self.query(&listed[..=index], rows)?
                }
            };
            let types = column_types::declared(self.inputs.cassie, self.inputs.session, &returned)?;
            own.push(relation(
                cte,
                &returned,
                &types,
                &mut self.params,
                self.snapshot,
                &mut self.relation_memory,
            )?);
        }
        Ok(own)
    }

    /// Runs a data-modifying definition, which may have definitions of its own
    /// that run once. `enclosing` has the rows of the earlier ones of its list.
    fn body(
        &mut self,
        statement: &ParsedStatement,
        enclosing: &[CommonTableExpression],
    ) -> Result<QueryResult, QueryError> {
        let plan = crate::planner::logical::plan(&crate::sql::binder::BoundStatement {
            statement: statement.clone(),
            indexes: Vec::new(),
        })
        .map_err(QueryError::from)?;
        let Some(mut command) = plan.command else {
            return Err(QueryError::General(
                "data-modifying WITH query did not plan a command".into(),
            ));
        };
        let own = self.definitions(command_ctes(&command), enclosing)?;
        let rows = Relations {
            own: &own,
            enclosing,
        };
        inherit(&mut command, rows, self.snapshot, &mut self.relation_memory)?;
        let controls = self.snapshot.for_uncapped_input().for_native_results();
        let session = self
            .inputs
            .session
            .map(|session| session.for_statement_query(self.writes, returns_rows(&command)));
        self.writes += 1;
        dml_command::execute_command_for_operation(
            self.inputs.cassie,
            session.as_ref(),
            &command,
            self.params.as_slice(),
            self.inputs.user_functions,
            (&controls, self.inputs.authority),
        )
    }

    /// Runs the last definition of `listed` as a query. The others are those
    /// before it in its list, and `rows` has what has run of them.
    fn query(
        &mut self,
        listed: &[CommonTableExpression],
        rows: Relations<'_>,
    ) -> Result<QueryResult, QueryError> {
        let Some(definition) = listed.last() else {
            return Err(QueryError::General("WITH query is not listed".into()));
        };
        let mut ctes = listed.to_vec();
        replace_listed(
            &mut ctes[..listed.len() - 1],
            rows,
            self.snapshot,
            &mut self.relation_memory,
        )?;
        let select = SelectStatement {
            source: QuerySource::Cte(definition.name.clone()),
            recursive: ctes
                .iter()
                .any(|cte| matches!(cte.query, CteQuery::Recursive { .. })),
            ctes,
            distinct: false,
            distinct_on: Vec::new(),
            projection: vec![SelectItem::Wildcard],
            filter: None,
            group_by: Vec::new(),
            grouping_subtotal: false,
            having: None,
            order: Vec::new(),
            limit: None,
            offset: None,
            set: None,
        };
        let logical = crate::planner::logical::plan(&crate::sql::binder::BoundStatement {
            statement: ParsedStatement {
                raw_sql: String::new(),
                statement: QueryStatement::Select(Box::new(select)),
            },
            indexes: Vec::new(),
        })
        .map_err(QueryError::from)?;
        let plan: PhysicalPlan = cassie_planner::physical::build(logical);
        let controls = self.snapshot.for_uncapped_input().for_native_results();
        let (_read, _overlay) = super::entrypoints::enter_statement_read(&controls);
        let mut context = CteContext::new();
        let rows = execute_plan(
            self.inputs.cassie,
            self.inputs.session,
            &plan.logical,
            &mut context,
            self.inputs.user_functions,
            self.params.as_slice(),
            &controls,
        )?;
        build_select_result(
            self.inputs.cassie,
            self.inputs.session,
            &plan,
            super::owned_rows::OwnedRows::untracked(rows),
            self.inputs.user_functions,
            &controls,
        )
    }
}

/// `SELECT * FROM (VALUES ($n, ...), ...) AS name(columns)` over the rows, whose
/// columns have `types`.
fn relation(
    cte: &CommonTableExpression,
    returned: &QueryResult,
    types: &[DataType],
    params: &mut AccountedVec<Value>,
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<CommonTableExpression, QueryError> {
    let relation_memory_bytes = relation_storage_bytes(cte, returned, types)?;
    let relation_reservation = controls.reserve_query_memory(relation_memory_bytes)?;
    relation_memory.try_push_with(0, || relation_reservation)?;
    controls.check_interruption()?;
    let columns = returned
        .columns()
        .iter()
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    let mut rows = Vec::with_capacity(returned.rows().len().max(1));
    for row in returned.rows() {
        controls.check_interruption()?;
        let mut expressions = Vec::with_capacity(row.len());
        for (value, data_type) in row.iter().zip(types) {
            controls.check_interruption()?;
            let parameter = Expr::Param(params.len());
            params.try_push_clone(value, value_clone_bytes(value)?)?;
            expressions.push(column_types::carried(parameter, data_type));
        }
        rows.push(expressions);
    }
    let empty = rows.is_empty();
    if empty {
        let typed_null = |data_type| column_types::carried(Expr::Null, data_type);
        rows.push(if types.is_empty() {
            vec![Expr::Null]
        } else {
            types.iter().map(typed_null).collect()
        });
    }
    // A short list renames only the leading outputs. Supply the remaining
    // names explicitly so the generated VALUES column names cannot leak.
    let has_no_names = cte.aliases.iter().all(|alias| alias == "*");
    let aliases = columns
        .iter()
        .enumerate()
        .map(|(index, name)| {
            cte.aliases
                .get(index)
                .filter(|_| !has_no_names)
                .unwrap_or(name)
                .clone()
        })
        .collect();
    let select = SelectStatement {
        source: QuerySource::Aliased {
            source: Box::new(QuerySource::Values { rows }),
            alias: cte.name.clone(),
            column_aliases: columns,
        },
        ctes: Vec::new(),
        recursive: false,
        distinct: false,
        distinct_on: Vec::new(),
        projection: vec![SelectItem::Wildcard],
        filter: empty.then_some(Expr::BoolLiteral(false)),
        group_by: Vec::new(),
        grouping_subtotal: false,
        having: None,
        order: Vec::new(),
        limit: None,
        offset: None,
        set: None,
    };
    Ok(CommonTableExpression {
        name: cte.name.clone(),
        aliases,
        query: CteQuery::Simple(Box::new(ParsedStatement {
            raw_sql: String::new(),
            statement: QueryStatement::Select(Box::new(select)),
        })),
        materialization: crate::sql::ast::CteMaterialization::Materialized,
        search: None,
        cycle: None,
        inherited: false,
    })
}

/// The size of one value of a relation: a parameter inside a cast, without what
/// the type itself allocates.
const VALUE_BYTES: usize = 2 * size_of::<Expr>();

fn relation_storage_bytes(
    cte: &CommonTableExpression,
    returned: &QueryResult,
    types: &[DataType],
) -> Result<usize, QueryError> {
    let columns = returned.columns();
    let rows = returned.rows();
    let row_count = rows.len().max(1);
    let expression_count = if rows.is_empty() {
        columns.len().max(1)
    } else {
        rows.iter()
            .try_fold(0usize, |count, row| add(count, row.len()))?
    };
    let mut bytes = add(
        add(
            size_of::<CommonTableExpression>(),
            size_of::<ParsedStatement>(),
        )?,
        add(size_of::<SelectStatement>(), size_of::<QuerySource>())?,
    )?;
    bytes = add(bytes, mul(row_count, size_of::<Vec<Expr>>())?)?;
    bytes = add(bytes, mul(expression_count, VALUE_BYTES)?)?;
    let type_bytes = types.iter().try_fold(0usize, |total, data_type| {
        add(total, data_type_clone_bytes(data_type)?)
    })?;
    bytes = add(bytes, mul(row_count, type_bytes)?)?;
    bytes = add(bytes, size_of::<SelectItem>())?;
    bytes = add(bytes, mul(columns.len(), 2 * size_of::<String>())?)?;
    let column_name_bytes = columns
        .iter()
        .try_fold(0usize, |total, column| add(total, column.name.capacity()))?;
    bytes = add(bytes, column_name_bytes)?;
    bytes = add(bytes, mul(cte.name.capacity(), 2)?)?;
    let has_no_names = cte.aliases.iter().all(|alias| alias == "*");
    columns
        .iter()
        .enumerate()
        .try_fold(bytes, |total, (index, column)| {
            let alias = cte.aliases.get(index).filter(|_| !has_no_names);
            add(
                total,
                alias.map_or(column.name.capacity(), String::capacity),
            )
        })
        .map_err(QueryError::from)
}

fn relation_clone_memory_bytes(cte: &CommonTableExpression) -> Result<usize, QueryError> {
    let mut bytes = size_of::<CommonTableExpression>();
    bytes = add(bytes, cte.name.capacity())?;
    bytes = add(bytes, mul(cte.aliases.capacity(), size_of::<String>())?)?;
    bytes = add(
        bytes,
        cte.aliases
            .iter()
            .try_fold(0usize, |total, alias| add(total, alias.capacity()))?,
    )?;
    let CteQuery::Simple(statement) = &cte.query else {
        return Err(QueryError::General(
            "unexpected recursive query in modifying CTE relation".into(),
        ));
    };
    bytes = add(bytes, size_of::<ParsedStatement>())?;
    bytes = add(bytes, statement.raw_sql.capacity())?;
    let QueryStatement::Select(select) = &statement.statement else {
        return Err(QueryError::General(
            "unexpected non-SELECT query in modifying CTE relation".into(),
        ));
    };
    bytes = add(bytes, size_of::<SelectStatement>())?;
    bytes = add(
        bytes,
        mul(select.ctes.capacity(), size_of::<CommonTableExpression>())?,
    )?;
    bytes = add(
        bytes,
        mul(select.distinct_on.capacity(), size_of::<Expr>())?,
    )?;
    bytes = add(
        bytes,
        mul(select.projection.capacity(), size_of::<SelectItem>())?,
    )?;
    bytes = add(bytes, mul(select.group_by.capacity(), size_of::<Expr>())?)?;
    bytes = add(bytes, mul(select.order.capacity(), size_of::<OrderExpr>())?)?;
    let QuerySource::Aliased {
        source,
        alias,
        column_aliases,
    } = &select.source
    else {
        return Err(QueryError::General(
            "unexpected source in modifying CTE relation".into(),
        ));
    };
    bytes = add(bytes, alias.capacity())?;
    bytes = add(bytes, mul(column_aliases.capacity(), size_of::<String>())?)?;
    bytes = add(
        bytes,
        column_aliases
            .iter()
            .try_fold(0usize, |total, name| add(total, name.capacity()))?,
    )?;
    let QuerySource::Values { rows } = source.as_ref() else {
        return Err(QueryError::General(
            "unexpected aliased source in modifying CTE relation".into(),
        ));
    };
    bytes = add(bytes, size_of::<QuerySource>())?;
    bytes = add(bytes, mul(rows.capacity(), size_of::<Vec<Expr>>())?)?;
    // Every row has the types of the first one.
    let type_bytes = rows
        .first()
        .into_iter()
        .flatten()
        .try_fold(0usize, |total, expression| match expression {
            Expr::Cast { data_type, .. } => add(total, data_type_clone_bytes(data_type)?),
            _ => Ok(total),
        })?;
    bytes = add(bytes, mul(rows.len(), type_bytes)?)?;
    rows.iter()
        .try_fold(bytes, |total, row| {
            add(total, mul(row.capacity(), VALUE_BYTES)?)
        })
        .map_err(Into::into)
}

fn replace(
    ctes: &mut [CommonTableExpression],
    relations: &[CommonTableExpression],
    controls: &QueryExecutionControls,
    relation_memory: &mut AccountedVec<QueryMemoryReservation>,
) -> Result<(), QueryError> {
    for cte in ctes {
        if let Some(relation) = relations.iter().find(|relation| relation.name == cte.name) {
            let reservation =
                controls.reserve_query_memory(relation_clone_memory_bytes(relation)?)?;
            relation_memory.try_push_with(0, || reservation)?;
            controls.check_interruption()?;
            *cte = relation.clone();
        }
    }
    Ok(())
}

#[cfg(test)]
mod retained_relation_tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::ColumnMeta;
    use std::time::Instant;

    fn controls_with_budget(bytes: usize) -> QueryExecutionControls {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: bytes,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    }

    fn relation_clone_layout_bytes(cte: &CommonTableExpression) -> usize {
        let CteQuery::Simple(statement) = &cte.query else {
            panic!("fixture relation is a simple query");
        };
        let QueryStatement::Select(select) = &statement.statement else {
            panic!("fixture relation is a SELECT");
        };
        let QuerySource::Aliased {
            source,
            alias,
            column_aliases,
        } = &select.source
        else {
            panic!("fixture relation has an aliased source");
        };
        let QuerySource::Values { rows } = source.as_ref() else {
            panic!("fixture relation has a values source");
        };

        size_of::<CommonTableExpression>()
            + cte.name.capacity()
            + cte.aliases.capacity() * size_of::<String>()
            + cte.aliases.iter().map(String::capacity).sum::<usize>()
            + size_of::<ParsedStatement>()
            + statement.raw_sql.capacity()
            + size_of::<SelectStatement>()
            + select.ctes.capacity() * size_of::<CommonTableExpression>()
            + select.distinct_on.capacity() * size_of::<Expr>()
            + select.projection.capacity() * size_of::<SelectItem>()
            + select.group_by.capacity() * size_of::<Expr>()
            + select.order.capacity() * size_of::<OrderExpr>()
            + size_of::<QuerySource>()
            + alias.capacity()
            + column_aliases.capacity() * size_of::<String>()
            + column_aliases.iter().map(String::capacity).sum::<usize>()
            + rows.capacity() * size_of::<Vec<Expr>>()
            + rows
                .iter()
                .map(|row| (row.capacity() + row.len()) * size_of::<Expr>())
                .sum::<usize>()
    }

    #[test]
    fn should_admit_each_inherited_relation_clone_before_constructing_it() {
        // Arrange
        let result_controls = controls_with_budget(64 * 1024);
        let mut builder = QueryResult::try_builder(&result_controls).expect("result builder");
        builder
            .try_push_column(&ColumnMeta::text("payload"))
            .expect("result column");
        builder
            .try_push_row(&[Value::String("x".repeat(4096))])
            .expect("result row");
        let returned = builder.finish().expect("admitted result");
        let cte = CommonTableExpression {
            name: "inserted".to_owned(),
            aliases: Vec::new(),
            query: CteQuery::Simple(Box::new(
                crate::sql::parse_statement("SELECT 1").expect("placeholder CTE"),
            )),
            materialization: crate::sql::ast::CteMaterialization::Materialized,
            search: None,
            cycle: None,
            inherited: false,
        };
        let source_controls = controls_with_budget(64 * 1024);
        let mut params = AccountedVec::try_new(&source_controls).expect("parameter owner");
        let mut relation_memory = AccountedVec::try_new(&source_controls).expect("relation owner");
        let relation = relation(
            &cte,
            &returned,
            &[DataType::Text],
            &mut params,
            &source_controls,
            &mut relation_memory,
        )
        .expect("source relation");
        let clone_bytes = relation_clone_memory_bytes(&relation).expect("clone estimate");
        let controls = controls_with_budget(clone_bytes + size_of::<QueryMemoryReservation>());
        let mut clone_memory = AccountedVec::try_new(&controls).expect("clone lease owner");
        let mut ctes = vec![cte.clone(), cte];

        // Act
        let result = replace(&mut ctes, &[relation], &controls, &mut clone_memory);

        // Assert
        assert!(result.is_err(), "the second relation clone must be denied");
        assert_eq!(ctes[0].aliases, ["payload"]);
        assert!(
            ctes[1].aliases.is_empty(),
            "denial precedes the second clone"
        );
        drop(clone_memory);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }

    #[test]
    fn should_admit_one_cte_relation_clone_at_its_exact_memory_budget() {
        // Arrange
        let result_controls = controls_with_budget(64 * 1024);
        let mut builder = QueryResult::try_builder(&result_controls).expect("result builder");
        builder
            .try_push_column(&ColumnMeta::text("payload"))
            .expect("result column");
        builder
            .try_push_row(&[Value::String("x".repeat(4096))])
            .expect("result row");
        let returned = builder.finish().expect("admitted result");
        let cte = CommonTableExpression {
            name: "inserted".to_owned(),
            aliases: Vec::new(),
            query: CteQuery::Simple(Box::new(
                crate::sql::parse_statement("SELECT 1").expect("placeholder CTE"),
            )),
            materialization: crate::sql::ast::CteMaterialization::Materialized,
            search: None,
            cycle: None,
            inherited: false,
        };
        let prototype_controls = controls_with_budget(64 * 1024);
        let mut prototype_params = AccountedVec::try_new(&prototype_controls).expect("params");
        let mut prototype_memory =
            AccountedVec::try_new(&prototype_controls).expect("relation memory");
        let prototype = relation(
            &cte,
            &returned,
            &[DataType::Text],
            &mut prototype_params,
            &prototype_controls,
            &mut prototype_memory,
        )
        .expect("prototype relation");
        let value = &returned.rows()[0][0];
        let budget = relation_storage_bytes(&cte, &returned, &[DataType::Text])
            .expect("original estimate")
            + relation_clone_layout_bytes(&prototype)
            + size_of::<Value>()
            + value_clone_bytes(value).expect("parameter heap")
            + 2 * size_of::<QueryMemoryReservation>();
        let controls = controls_with_budget(budget);
        let mut params = AccountedVec::try_new(&controls).expect("parameter owner");
        let mut relation_memory = AccountedVec::try_new(&controls).expect("relation owner");
        let mut ctes = vec![cte.clone()];

        // Act
        let relation = relation(
            &cte,
            &returned,
            &[DataType::Text],
            &mut params,
            &controls,
            &mut relation_memory,
        )
        .expect("original relation fits");
        replace(&mut ctes, &[relation], &controls, &mut relation_memory)
            .expect("one actual clone fits");

        // Assert
        assert_eq!(ctes[0].aliases, ["payload"]);
        assert_eq!(controls.current_query_memory_bytes(), budget);
        drop(relation_memory);
        drop(params);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
