use super::{CassieSession, QueryStatement};
use crate::catalog::RoleObjectPrivilege;
use crate::sql::ast::{
    CteQuery, Expr, IdentifierPath, MutationSource, QuerySource, ReturningAliases, SelectItem,
    SelectStatement,
};
use cassie_runtime::CassieError;

#[path = "access_routine_body.rs"]
mod routine_body;
#[path = "access_table_privilege.rs"]
mod table_privilege_checks;
pub use table_privilege_checks::relation_readable;
pub(crate) use table_privilege_checks::{
    require_table_read, session_is_unprivileged, table_privilege,
};

#[path = "access_graph_table.rs"]
mod graph_table;
#[path = "access_query.rs"]
mod query_privileges;
use query_privileges::{takes_foreign_sequence, WithNames};

impl CassieSession {
    #[doc(hidden)]
    pub fn authorize_statement(&self, statement: &QueryStatement) -> Result<(), CassieError> {
        if self.is_authenticated_read_only()
            && matches!(statement, QueryStatement::Set(setting) if setting.variable.eq_ignore_ascii_case("role"))
        {
            return Err(CassieError::Unsupported(
                "SET ROLE is not supported for authenticated sessions".to_owned(),
            ));
        }
        Ok(())
    }
}

impl super::Cassie {
    #[doc(hidden)]
    pub fn authorize_role_object_access(
        &self,
        session: &CassieSession,
        statement: &QueryStatement,
    ) -> Result<(), CassieError> {
        if !session.is_network_authenticated() {
            return Ok(());
        }
        let role = self.current_network_role(session)?;
        let Some(role) = role else {
            return Err(CassieError::InsufficientPrivilege);
        };
        if role.is_admin {
            return Ok(());
        }
        let context = self.binding_context_for_session(Some(session));
        // Check the statement with the `WITH` names the binder gives its parts.
        let statement = crate::sql::binder::with_queries_given(statement, &self.catalog)?;
        self.authorize_non_admin_statement(session, &context, &statement, &WithNames::default())
    }

    /// A row waiter can cross permission publication while its read guard is
    /// retired. Recheck against the live authority without touching its overlay.
    pub(crate) fn authorize_resumed_row_mutation(
        &self,
        session: &CassieSession,
        authorize: impl FnOnce(&Self, &cassie_binder::BindingContext) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let mut current = self.clone();
        current.catalog = self.publication_catalog.clone();
        current.ensure_session_database_exists(session)?;
        if !session.is_network_authenticated() {
            return Ok(());
        }
        let role = current
            .current_network_role(session)?
            .ok_or(CassieError::InsufficientPrivilege)?;
        let database = session.current_database().unwrap_or(&self.default_database);
        if !session
            .external_database_access(database)
            .unwrap_or_else(|| role.can_access_database(database))
        {
            return Err(CassieError::InsufficientPrivilege);
        }
        if role.is_admin {
            return Ok(());
        }
        let mut context = current.binding_context_for_session(Some(session));
        // The statement is bound: its relations carry their database, which a
        // scoped lookup refuses in the text of a query.
        context.enforce_database_scope = false;
        authorize(&current, &context)
    }

    fn authorize_non_admin_statement(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        statement: &QueryStatement,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        match statement {
            QueryStatement::Explain(explain) => self.authorize_non_admin_statement(
                session,
                context,
                &explain.statement.statement,
                names,
            ),
            QueryStatement::Select(select) => {
                self.authorize_select(session, context, select, names)
            }
            QueryStatement::Insert(insert) => {
                self.authorize_insert_within(session, context, insert, names)
            }
            QueryStatement::Update(update) => {
                self.authorize_update_within(session, context, update, names)
            }
            QueryStatement::Delete(delete) => {
                self.authorize_delete_within(session, context, delete, names)
            }
            QueryStatement::Copy(copy) => {
                self.require_table_privilege(
                    session,
                    context,
                    &copy.table,
                    RoleObjectPrivilege::Insert,
                )?;
                self.reject_implicit_sequence_defaults(
                    context,
                    &copy.table,
                    (&copy.columns, None),
                    |_| false,
                    false,
                    false,
                )
            }
            QueryStatement::Merge(merge) => {
                self.authorize_merge_within(session, context, merge, names)
            }
            QueryStatement::SessionObject(crate::sql::ast::SessionObjectStatement::LockTables(
                tables,
            )) => tables.iter().try_for_each(|table| {
                self.require_table_privilege(session, context, table, RoleObjectPrivilege::Select)
            }),
            QueryStatement::Show(_)
            | QueryStatement::Set(_)
            | QueryStatement::Transaction(_)
            | QueryStatement::SessionObject(_) => Ok(()),
            _ => self.authorize_temporary(session, context, statement, names),
        }
    }

    pub(crate) fn authorize_insert(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        insert: &crate::sql::ast::InsertStatement,
    ) -> Result<(), CassieError> {
        let outer = WithNames::default();
        self.authorize_insert_within(session, context, insert, &outer)
    }

    /// [`Self::authorize_insert`] for a data-modifying `WITH` body, which sees
    /// the names before its own.
    fn authorize_insert_within(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        insert: &crate::sql::ast::InsertStatement,
        outer: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        let names = self.authorize_write_ctes(session, context, &insert.ctes, outer)?;
        let target = insert.table.to_string();
        let target_read = self.target_row_read_context(
            context,
            &insert.table,
            insert.alias.as_deref(),
            insert.returning_aliases.as_ref(),
            &["excluded"],
        )?;
        let mut target_select_required = false;
        self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Insert)?;
        let default_values = matches!(
            &insert.source,
            crate::sql::ast::InsertSource::Values(rows) if rows.iter().any(Vec::is_empty)
        );
        self.reject_implicit_sequence_defaults(
            context,
            &target,
            (
                &insert.columns,
                listless_width(insert, &self.catalog, context),
            ),
            |index| match &insert.source {
                crate::sql::ast::InsertSource::Values(rows) => rows
                    .iter()
                    .any(|row| row.get(index).is_some_and(Expr::is_default_assignment)),
                crate::sql::ast::InsertSource::Select(_) => false,
            },
            default_values,
            insert.overriding == Some(crate::sql::ast::InsertOverriding::User),
        )?;
        if let crate::sql::ast::InsertSource::Select(select) = &insert.source {
            self.authorize_select(session, context, select, &names)?;
        }
        if let Some(conflict) = &insert.on_conflict {
            if let Some(predicate) = &conflict.target_predicate {
                self.authorize_expression(session, context, predicate, &names)?;
            }
            for expression in &conflict.target_expressions {
                self.authorize_expression(session, context, expression, &names)?;
            }
            if matches!(
                &conflict.action,
                crate::sql::ast::InsertConflictAction::DoUpdate { .. }
            ) {
                self.require_table_privilege(
                    session,
                    context,
                    &target,
                    RoleObjectPrivilege::Update,
                )?;
            }
            target_select_required |= !conflict.target_fields.is_empty()
                || conflict.constraint.is_some()
                || conflict
                    .target_expressions
                    .iter()
                    .any(|expression| target_read.expression_reads_target(expression, false))
                || conflict
                    .target_predicate
                    .as_ref()
                    .is_some_and(|expression| {
                        target_read.expression_reads_target(expression, false)
                    })
                || conflict.update_row_subqueries.iter().any(|row_subquery| {
                    target_read.parsed_statement_reads_target(&row_subquery.query)
                });
            if let crate::sql::ast::InsertConflictAction::DoUpdate {
                assignments,
                filter,
            } = &conflict.action
            {
                for (field, expression) in assignments {
                    self.reject_sequence_default_assignment(context, &target, field, expression)?;
                    self.authorize_expression(session, context, expression, &names)?;
                    target_select_required |=
                        target_read.expression_reads_target(expression, false);
                }
                if let Some(filter) = filter {
                    self.authorize_expression(session, context, filter, &names)?;
                    target_select_required |= target_read.expression_reads_target(filter, false);
                }
            }
            for row_subquery in &conflict.update_row_subqueries {
                self.authorize_non_admin_statement(
                    session,
                    context,
                    &row_subquery.query.statement,
                    &names,
                )?;
            }
        }
        for expression in insert_expressions(insert) {
            self.authorize_expression(session, context, expression, &names)?;
        }
        target_select_required |= target_read.select_items_read_target(&insert.returning, false);
        if target_select_required {
            self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Select)?;
        }
        self.authorize_returning(session, context, &insert.returning, &names)
    }

    pub(crate) fn authorize_update(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        update: &crate::sql::ast::UpdateStatement,
    ) -> Result<(), CassieError> {
        let outer = WithNames::default();
        self.authorize_update_within(session, context, update, &outer)
    }

    /// [`Self::authorize_update`] for a data-modifying `WITH` body, which sees
    /// the names before its own.
    fn authorize_update_within(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        update: &crate::sql::ast::UpdateStatement,
        outer: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        let listed = self.authorize_ctes(session, context, &update.ctes, outer)?;
        // Only the source sees the list; a nested query holds its own copies.
        let names = WithNames::default();
        let target = update.table.to_string();
        let target_read = self.target_row_read_context(
            context,
            &update.table,
            update.alias.as_deref(),
            update.returning_aliases.as_ref(),
            &[],
        )?;
        self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Update)?;
        for (field, expression) in &update.assignments {
            self.reject_sequence_default_assignment(context, &target, field, expression)?;
        }
        let expressions = update_expressions(update);
        let target_select_required = !update.array_targets.is_empty()
            || expressions.iter().any(|expression| {
                target_read.expression_reads_target(expression, update.from.is_some())
            })
            || update
                .from
                .as_ref()
                .is_some_and(|source| target_read.mutation_source_reads_target(source))
            || target_read.select_items_read_target(&update.returning, update.from.is_some())
            || update
                .row_subqueries
                .iter()
                .any(|row_subquery| target_read.parsed_statement_reads_target(&row_subquery.query));
        if target_select_required {
            self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Select)?;
        }
        if let Some(source) = &update.from {
            self.authorize_mutation_source(session, context, source, &listed)?;
        }
        for expression in expressions {
            self.authorize_expression(session, context, expression, &names)?;
        }
        self.authorize_returning(session, context, &update.returning, &names)?;
        for row_subquery in &update.row_subqueries {
            self.authorize_non_admin_statement(
                session,
                context,
                &row_subquery.query.statement,
                &names,
            )?;
        }
        Ok(())
    }

    fn reject_implicit_sequence_defaults(
        &self,
        context: &cassie_binder::BindingContext,
        relation: &str,
        (columns, width): (&[String], Option<usize>),
        has_default_cell: impl Fn(usize) -> bool,
        default_values: bool,
        overriding_user: bool,
    ) -> Result<(), CassieError> {
        let resolved = crate::sql::binder::resolve_relation_name(relation, &self.catalog, context)?;
        let schema = self
            .catalog
            .get_schema(&resolved)
            .ok_or(CassieError::InsufficientPrivilege)?;
        // Without a column list the columns after the last value take their
        // default, where the values can be counted.
        let target_columns = if columns.is_empty() {
            schema
                .fields
                .iter()
                .take(width.unwrap_or(usize::MAX))
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>()
        } else {
            columns.iter().map(String::as_str).collect::<Vec<_>>()
        };

        for constraint in self.catalog.get_constraints(&resolved) {
            if !takes_foreign_sequence(&constraint, context) {
                continue;
            }
            if overriding_user && constraint.identity.is_some() {
                return Err(CassieError::InsufficientPrivilege);
            }
            if default_values {
                return Err(CassieError::InsufficientPrivilege);
            }
            let Some(index) = target_columns
                .iter()
                .position(|column| names_column(&schema.fields, column, &constraint.field))
            else {
                return Err(CassieError::InsufficientPrivilege);
            };
            if has_default_cell(index) {
                return Err(CassieError::InsufficientPrivilege);
            }
        }
        Ok(())
    }

    fn reject_sequence_default_assignment(
        &self,
        context: &cassie_binder::BindingContext,
        relation: &str,
        field: &str,
        expression: &Expr,
    ) -> Result<(), CassieError> {
        if !expression.is_default_assignment() {
            return Ok(());
        }
        let resolved = crate::sql::binder::resolve_relation_name(relation, &self.catalog, context)?;
        let fields = self
            .catalog
            .get_schema(&resolved)
            .map_or_else(Default::default, |schema| schema.fields);
        if self
            .catalog
            .get_constraints(&resolved)
            .iter()
            .any(|constraint| {
                names_column(&fields, field, &constraint.field)
                    && takes_foreign_sequence(constraint, context)
            })
        {
            return Err(CassieError::InsufficientPrivilege);
        }
        Ok(())
    }

    pub(crate) fn authorize_delete(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        delete: &crate::sql::ast::DeleteStatement,
    ) -> Result<(), CassieError> {
        let outer = WithNames::default();
        self.authorize_delete_within(session, context, delete, &outer)
    }

    /// [`Self::authorize_delete`] for a data-modifying `WITH` body, which sees
    /// the names before its own.
    fn authorize_delete_within(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        delete: &crate::sql::ast::DeleteStatement,
        outer: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        let listed = self.authorize_ctes(session, context, &delete.ctes, outer)?;
        // Only the source sees the list; a nested query holds its own copies.
        let names = WithNames::default();
        let target = delete.table.to_string();
        let target_read = self.target_row_read_context(
            context,
            &delete.table,
            delete.alias.as_deref(),
            delete.returning_aliases.as_ref(),
            &[],
        )?;
        self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Delete)?;
        let expressions = delete_expressions(delete);
        let target_select_required = expressions.iter().any(|expression| {
            target_read.expression_reads_target(expression, delete.using.is_some())
        }) || delete
            .using
            .as_ref()
            .is_some_and(|source| target_read.mutation_source_reads_target(source))
            || target_read.select_items_read_target(&delete.returning, delete.using.is_some());
        if target_select_required {
            self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Select)?;
        }
        if let Some(source) = &delete.using {
            self.authorize_mutation_source(session, context, source, &listed)?;
        }
        for expression in expressions {
            self.authorize_expression(session, context, expression, &names)?;
        }
        self.authorize_returning(session, context, &delete.returning, &names)
    }

    pub(crate) fn authorize_merge(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        merge: &crate::sql::ast::MergeStatement,
    ) -> Result<(), CassieError> {
        let outer = WithNames::default();
        self.authorize_merge_within(session, context, merge, &outer)
    }

    /// [`Self::authorize_merge`] for a data-modifying `WITH` body, which sees
    /// the names before its own.
    fn authorize_merge_within(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        merge: &crate::sql::ast::MergeStatement,
        outer: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        let listed = self.authorize_ctes(session, context, &merge.ctes, outer)?;
        // Only the source sees the list; a nested query holds its own copies.
        let names = WithNames::default();
        let target = merge.table.to_string();
        let target_read = self.target_row_read_context(
            context,
            &merge.table,
            merge.alias.as_deref(),
            merge.returning_aliases.as_ref(),
            &[],
        )?;
        self.authorize_mutation_source(session, context, &merge.source, &listed)?;
        self.authorize_expression(session, context, &merge.on, &names)?;
        let mut target_select_required = target_read.expression_reads_target(&merge.on, true)
            || target_read.mutation_source_reads_target(&merge.source)
            || target_read.select_items_read_target(&merge.returning, true);
        let mut needs_insert = false;
        let mut needs_update = false;
        let mut needs_delete = false;
        for clause in &merge.clauses {
            if let Some(condition) = &clause.condition {
                target_select_required |= target_read.expression_reads_target(condition, true);
            }
            match &clause.action {
                crate::sql::ast::MergeAction::Insert { .. } => needs_insert = true,
                crate::sql::ast::MergeAction::Update { .. } => needs_update = true,
                crate::sql::ast::MergeAction::Delete => needs_delete = true,
                crate::sql::ast::MergeAction::DoNothing => target_select_required = true,
            }
            match &clause.action {
                crate::sql::ast::MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    target_select_required |= assignments.iter().any(|(_, expression)| {
                        target_read.expression_reads_target(expression, true)
                    }) || row_subqueries.iter().any(|row_subquery| {
                        target_read.parsed_statement_reads_target(&row_subquery.query)
                    });
                }
                crate::sql::ast::MergeAction::Insert { values, .. } => {
                    target_select_required |= values
                        .iter()
                        .flatten()
                        .any(|expression| target_read.expression_reads_target(expression, true));
                }
                crate::sql::ast::MergeAction::Delete | crate::sql::ast::MergeAction::DoNothing => {}
            }
        }
        if target_select_required {
            self.require_table_privilege(session, context, &target, RoleObjectPrivilege::Select)?;
        }
        for (needed, privilege) in [
            (needs_insert, RoleObjectPrivilege::Insert),
            (needs_update, RoleObjectPrivilege::Update),
            (needs_delete, RoleObjectPrivilege::Delete),
        ] {
            if needed {
                self.require_table_privilege(session, context, &target, privilege)?;
            }
        }
        for clause in &merge.clauses {
            self.authorize_merge_clause(session, context, &target, clause, &names)?;
        }
        self.authorize_returning(session, context, &merge.returning, &names)
    }

    fn authorize_merge_clause(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        target: &str,
        clause: &crate::sql::ast::MergeClause,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        if let Some(condition) = &clause.condition {
            self.authorize_expression(session, context, condition, names)?;
        }
        match &clause.action {
            crate::sql::ast::MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                for (field, expression) in assignments {
                    self.reject_sequence_default_assignment(context, target, field, expression)?;
                    self.authorize_expression(session, context, expression, names)?;
                }
                for row_subquery in row_subqueries {
                    self.authorize_non_admin_statement(
                        session,
                        context,
                        &row_subquery.query.statement,
                        names,
                    )?;
                }
            }
            crate::sql::ast::MergeAction::Insert {
                columns,
                values,
                overriding,
            } => {
                self.reject_implicit_sequence_defaults(
                    context,
                    target,
                    (columns, values.as_ref().map(Vec::len)),
                    |index| {
                        values.as_ref().is_some_and(|row| {
                            row.get(index).is_some_and(Expr::is_default_assignment)
                        })
                    },
                    values.as_ref().is_none_or(Vec::is_empty),
                    *overriding == Some(crate::sql::ast::InsertOverriding::User),
                )?;
                for expression in values.iter().flatten() {
                    self.authorize_expression(session, context, expression, names)?;
                }
            }
            crate::sql::ast::MergeAction::Delete | crate::sql::ast::MergeAction::DoNothing => {}
        }
        Ok(())
    }

    fn target_row_read_context(
        &self,
        context: &cassie_binder::BindingContext,
        relation: &IdentifierPath,
        alias: Option<&str>,
        returning_aliases: Option<&ReturningAliases>,
        additional_aliases: &[&str],
    ) -> Result<TargetRowReadContext, CassieError> {
        let resolved =
            crate::sql::binder::resolve_relation_name(relation.as_ref(), &self.catalog, context)?;
        let relation_path = IdentifierPath::parse(&resolved).map_err(CassieError::Parse)?;
        let relation_qualifiers = if alias.is_some() {
            Vec::new()
        } else {
            (0..relation_path.components().len())
                .map(|start| {
                    IdentifierPath::from_components(relation_path.components()[start..].to_vec())
                        .into_string()
                })
                .collect()
        };
        let mut aliases = alias.map_or_else(Vec::new, |alias| vec![alias.to_owned()]);
        if let Some(returning_aliases) = returning_aliases {
            aliases.push(returning_aliases.old.clone());
            aliases.push(returning_aliases.new.clone());
        }
        aliases.extend(additional_aliases.iter().map(|alias| (*alias).to_owned()));
        let columns = self
            .catalog
            .get_schema(&resolved)
            .map_or_else(Vec::new, |schema| {
                schema.fields.into_iter().map(|field| field.name).collect()
            });
        Ok(TargetRowReadContext {
            aliases,
            relation_qualifiers,
            columns,
        })
    }

    fn require_table_privilege(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        relation: &str,
        privilege: RoleObjectPrivilege,
    ) -> Result<(), CassieError> {
        table_privilege(
            &self.catalog,
            &self.default_database,
            session,
            context,
            relation,
            privilege,
        )
    }
}

struct TargetRowReadContext {
    aliases: Vec<String>,
    relation_qualifiers: Vec<String>,
    columns: Vec<String>,
}

impl TargetRowReadContext {
    fn expression_reads_target(&self, expression: &Expr, has_source: bool) -> bool {
        if let Some(statement) = expression.subquery_statement() {
            return self.parsed_statement_reads_target(statement);
        }
        if let Expr::Column(name) = expression {
            return self.column_reference_reads_target(name, has_source);
        }
        let mut reads_target = false;
        expression.for_each_child(|child| {
            if !reads_target && self.expression_reads_target(child, has_source) {
                reads_target = true;
            }
        });
        reads_target
    }

    fn parsed_statement_reads_target(&self, statement: &crate::sql::ast::ParsedStatement) -> bool {
        match &statement.statement {
            crate::sql::ast::QueryStatement::Select(select) => {
                self.select_statement_reads_target(select)
            }
            crate::sql::ast::QueryStatement::Explain(explain) => {
                self.parsed_statement_reads_target(&explain.statement)
            }
            _ => true,
        }
    }

    fn select_statement_reads_target(&self, statement: &SelectStatement) -> bool {
        let has_source = !matches!(&statement.source, QuerySource::SingleRow);
        self.subquery_select_items_read_target(&statement.projection, has_source)
            || statement
                .distinct_on
                .iter()
                .any(|expression| self.expression_reads_target(expression, false))
            || statement
                .filter
                .as_ref()
                .is_some_and(|expression| self.expression_reads_target(expression, false))
            || statement
                .group_by
                .iter()
                .any(|expression| self.expression_reads_target(expression, false))
            || statement
                .having
                .as_ref()
                .is_some_and(|expression| self.expression_reads_target(expression, false))
            || statement
                .order
                .iter()
                .any(|order| self.expression_reads_target(&order.expr, false))
            || statement
                .limit
                .as_ref()
                .is_some_and(|expression| self.expression_reads_target(expression, false))
            || statement
                .offset
                .as_ref()
                .is_some_and(|expression| self.expression_reads_target(expression, false))
            || self.query_source_reads_target(&statement.source)
            || statement.ctes.iter().any(|cte| match &cte.query {
                CteQuery::Simple(query) => self.parsed_statement_reads_target(query),
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.parsed_statement_reads_target(base)
                        || self.parsed_statement_reads_target(recursive)
                }
            })
            || statement
                .set
                .as_ref()
                .is_some_and(|set| self.select_statement_reads_target(&set.right))
    }

    fn subquery_select_items_read_target(&self, items: &[SelectItem], has_source: bool) -> bool {
        items.iter().any(|item| match item {
            SelectItem::Wildcard => !has_source,
            SelectItem::Column { name, .. } => self.column_reference_reads_target(name, false),
            SelectItem::Expr { expr, .. } => self.expression_reads_target(expr, false),
            SelectItem::Function { function, .. } => function
                .expressions()
                .any(|expression| self.expression_reads_target(expression, false)),
            SelectItem::WindowFunction { function, .. } => function
                .args
                .iter()
                .chain(function.filter.as_deref())
                .chain(function.partition_by.iter())
                .chain(function.order_by.iter().map(|order| &order.expr))
                .any(|expression| self.expression_reads_target(expression, false)),
        })
    }

    fn select_items_read_target(&self, items: &[SelectItem], has_source: bool) -> bool {
        items.iter().any(|item| match item {
            SelectItem::Wildcard => true,
            SelectItem::Column { name, .. } => self.column_reference_reads_target(name, has_source),
            SelectItem::Expr { expr, .. } => self.expression_reads_target(expr, has_source),
            SelectItem::Function { function, .. } => function
                .expressions()
                .any(|expression| self.expression_reads_target(expression, has_source)),
            SelectItem::WindowFunction { function, .. } => function
                .args
                .iter()
                .chain(function.filter.as_deref())
                .chain(function.partition_by.iter())
                .chain(function.order_by.iter().map(|order| &order.expr))
                .any(|expression| self.expression_reads_target(expression, has_source)),
        })
    }

    /// Only the source as written counts: the query that binding adds names the
    /// columns of a single source without a qualifier, like those of the target.
    fn mutation_source_reads_target(&self, source: &MutationSource) -> bool {
        self.query_source_reads_target(&source.source)
    }

    fn query_source_reads_target(&self, source: &QuerySource) -> bool {
        match source {
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.query_source_reads_target(left)
                    || self.query_source_reads_target(right)
                    || self.expression_reads_target(on, true)
            }
            QuerySource::Aliased { source, .. } => self.query_source_reads_target(source),
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.query_source_reads_target(source)
                    || self.expression_reads_target(rate, true)
                    || repeatable
                        .as_ref()
                        .is_some_and(|expression| self.expression_reads_target(expression, true))
            }
            QuerySource::Subquery { select, .. } => self.select_statement_reads_target(select),
            QuerySource::TableFunction { function, .. } => function
                .expressions()
                .any(|expression| self.expression_reads_target(expression, true)),
            QuerySource::Values { rows } => rows
                .iter()
                .flatten()
                .any(|expression| self.expression_reads_target(expression, true)),
            QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => false,
        }
    }

    fn column_reference_reads_target(&self, name: &str, has_source: bool) -> bool {
        if name == "*" {
            return true;
        }
        let Ok(path) = crate::sql::ColumnIdentifierPath::parse_sql(name) else {
            return false;
        };
        if !path.is_qualified() {
            let written = path.field_lookup_key();
            return !has_source
                || self.columns.iter().any(|column| {
                    crate::sql::ColumnIdentifierPath::matches_stored_field(&written, column)
                })
                // The name of the target stands for its whole row.
                || self.names_relation(std::slice::from_ref(&written));
        }
        self.names_relation(&path.namespace_prefix_keys())
    }

    /// Whether one of `written` may name the target.
    fn names_relation(&self, written: &[String]) -> bool {
        self.aliases
            .iter()
            .chain(&self.relation_qualifiers)
            .any(|relation| written.iter().any(|name| may_name(name, relation)))
    }
}

/// Whether `written` may name `relation`. Quotes and case are ignored: a write
/// accepts more spellings of its target than PostgreSQL does, and each of them
/// reads the target row.
fn may_name(written: &str, relation: &str) -> bool {
    fn letters(name: &str) -> impl Iterator<Item = char> + '_ {
        name.chars()
            .filter(|character| *character != '"')
            .map(|character| character.to_ascii_lowercase())
    }
    letters(written).eq(letters(relation))
}

/// How many values a row of `insert` has, where that is known before it runs.
fn listless_width(
    insert: &crate::sql::ast::InsertStatement,
    catalog: &crate::catalog::Catalog,
    context: &cassie_binder::BindingContext,
) -> Option<usize> {
    match &insert.source {
        crate::sql::ast::InsertSource::Values(rows) => rows.first().map(Vec::len),
        crate::sql::ast::InsertSource::Select(select) => {
            if !crate::sql::binder::has_star(&select.projection) {
                return Some(select.projection.len());
            }
            // The privilege check runs before wildcard expansion. Count only
            // the visible projected fields, including qualified stars and CTEs.
            // If the shape cannot be resolved, no sequence column is proven supplied.
            Some(
                crate::sql::binder::infer_select_schema_with_context(select, catalog, context)
                    .map_or(0, |schema| schema.fields.len()),
            )
        }
    }
}

/// Whether `written`, an exact column name or the SQL reference key of one, names
/// `stored`, a column among `fields`.
fn names_column(fields: &[cassie_catalog::FieldMeta], written: &str, stored: &str) -> bool {
    if fields.iter().any(|field| field.name == written) {
        written == stored
    } else {
        crate::sql::ColumnIdentifierPath::reference_matches_stored(written, stored)
    }
}

fn insert_expressions(statement: &crate::sql::ast::InsertStatement) -> Vec<&Expr> {
    let mut expressions = Vec::new();
    if let crate::sql::ast::InsertSource::Values(rows) = &statement.source {
        expressions.extend(rows.iter().flatten());
    }
    for target in &statement.array_targets {
        for subscript in &target.subscripts {
            match subscript {
                crate::sql::ast::ArraySubscript::Index(index) => expressions.push(index),
                crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                    expressions.extend(lower.iter().chain(upper));
                }
            }
        }
    }
    expressions
}

fn update_expressions(statement: &crate::sql::ast::UpdateStatement) -> Vec<&Expr> {
    statement
        .assignments
        .iter()
        .map(|(_, expression)| expression)
        .chain(statement.filter.iter())
        .collect()
}

fn delete_expressions(statement: &crate::sql::ast::DeleteStatement) -> Vec<&Expr> {
    statement.filter.iter().collect()
}
