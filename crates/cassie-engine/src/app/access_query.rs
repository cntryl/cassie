//! The privileges a query needs: those of every table it reads, and none for
//! the name of a `WITH` query that is in scope.

use super::CassieSession;
use crate::catalog::RoleObjectPrivilege;
use crate::sql::ast::{
    CommonTableExpression, CteQuery, Expr, IdentifierPath, MutationSource, QuerySource, SelectItem,
    SelectStatement, TableFunctionForm,
};
#[path = "access_temporary.rs"]
mod temporary;
pub(super) use temporary::takes_foreign_sequence;

use crate::sql::binder::cte_bodies::cte_is_modifying;
use cassie_runtime::CassieError;

/// The `WITH` names in scope where a query is checked. A name that is not here
/// is checked as a table.
#[derive(Clone, Default)]
pub(super) struct WithNames<'a>(Vec<&'a str>);

impl<'a> WithNames<'a> {
    fn adding(&self, name: &'a str) -> Self {
        let mut names = self.clone();
        names.0.push(name);
        names
    }

    /// Whether `relation` reads a `WITH` query, matched as the binder does: a
    /// qualified name always reads a table.
    fn reads_query(&self, relation: &IdentifierPath) -> bool {
        crate::sql::cte_identity::reference_name(relation)
            .is_some_and(|name| self.0.contains(&name))
    }
}

impl crate::app::Cassie {
    pub(super) fn authorize_select(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        select: &SelectStatement,
        outer: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        let names = self.authorize_ctes(session, context, &select.ctes, outer)?;
        self.authorize_query_source(session, context, &select.source, &names)?;
        for item in &select.projection {
            self.authorize_select_item(session, context, item, &names)?;
        }
        for expression in select
            .filter
            .iter()
            .chain(select.distinct_on.iter())
            .chain(select.group_by.iter())
            .chain(select.having.iter())
            .chain(select.order.iter().map(|order| &order.expr))
            .chain(select.limit.iter())
            .chain(select.offset.iter())
        {
            self.authorize_expression(session, context, expression, &names)?;
        }
        if let Some(set) = &select.set {
            self.authorize_select(session, context, &set.right, &names)?;
        }
        Ok(())
    }

    pub(super) fn authorize_returning(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        items: &[SelectItem],
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        for item in items {
            self.authorize_select_item(session, context, item, names)?;
        }
        Ok(())
    }

    fn authorize_select_item(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        item: &SelectItem,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        match item {
            SelectItem::Function { function, .. } => {
                self.authorize_function_call(session, &function.name)?;
                for expression in function.expressions() {
                    self.authorize_expression(session, context, expression, names)?;
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                self.authorize_function_call(session, &function.name)?;
                for expression in function
                    .args
                    .iter()
                    .chain(function.filter.as_deref())
                    .chain(function.partition_by.iter())
                    .chain(function.order_by.iter().map(|order| &order.expr))
                {
                    self.authorize_expression(session, context, expression, names)?;
                }
            }
            SelectItem::Expr { expr, .. } => {
                self.authorize_expression(session, context, expr, names)?;
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
        Ok(())
    }

    /// Checks each body of a `WITH` list with the names it can read, and
    /// returns those in scope after the list. A body reads the names before its
    /// own, and only the recursive term reads its own.
    pub(super) fn authorize_ctes<'a>(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        ctes: &'a [CommonTableExpression],
        outer: &WithNames<'a>,
    ) -> Result<WithNames<'a>, CassieError> {
        let mut names = outer.clone();
        for cte in ctes {
            match &cte.query {
                CteQuery::Simple(query) => {
                    // A data-modifying body holds the definitions it reads.
                    let seen = if cte_is_modifying(cte) {
                        WithNames::default()
                    } else {
                        names.clone()
                    };
                    self.authorize_non_admin_statement(session, context, &query.statement, &seen)?;
                }
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.authorize_non_admin_statement(session, context, &base.statement, &names)?;
                    self.authorize_non_admin_statement(
                        session,
                        context,
                        &recursive.statement,
                        &names.adding(&cte.name),
                    )?;
                }
            }
            names = names.adding(&cte.name);
        }
        Ok(names)
    }

    /// [`Self::authorize_ctes`] for a write with no joined source. Returns the
    /// names its clauses see: none, since a nested query holds copies of the
    /// queries it reads.
    pub(super) fn authorize_write_ctes<'a>(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        ctes: &'a [CommonTableExpression],
        outer: &WithNames<'a>,
    ) -> Result<WithNames<'a>, CassieError> {
        self.authorize_ctes(session, context, ctes, outer)?;
        Ok(WithNames::default())
    }

    fn authorize_query_source(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        source: &QuerySource,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        match source {
            QuerySource::Collection(name) if names.reads_query(name) => Ok(()),
            QuerySource::Collection(name) => self.require_table_privilege(
                session,
                context,
                name.as_ref(),
                RoleObjectPrivilege::Select,
            ),
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.authorize_query_source(session, context, left, names)?;
                self.authorize_query_source(session, context, right, names)?;
                self.authorize_expression(session, context, on, names)
            }
            QuerySource::Aliased { source, .. } => {
                self.authorize_query_source(session, context, source, names)
            }
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.authorize_query_source(session, context, source, names)?;
                self.authorize_expression(session, context, rate, names)?;
                if let Some(repeatable) = repeatable {
                    self.authorize_expression(session, context, repeatable, names)?;
                }
                Ok(())
            }
            QuerySource::Subquery { select, .. } => {
                self.authorize_select(session, context, select, names)
            }
            QuerySource::TableFunction { function, form, .. } => {
                self.authorize_function_call(session, &function.name)?;
                if let Some(TableFunctionForm::GraphTable(table)) = form.as_deref() {
                    return self.authorize_graph_table(session, context, table);
                }
                for expression in function.expressions() {
                    self.authorize_expression(session, context, expression, names)?;
                }
                Ok(())
            }
            QuerySource::Values { rows } => {
                for expression in rows.iter().flatten() {
                    self.authorize_expression(session, context, expression, names)?;
                }
                Ok(())
            }
            QuerySource::Cte(_) | QuerySource::SingleRow => Ok(()),
        }
    }

    pub(super) fn authorize_mutation_source(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        source: &MutationSource,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        // A bound statement keeps only its data-modifying `WITH` queries; the
        // others are on the query that binding put over the source.
        let names = match &source.query {
            Some(query) => self.authorize_ctes(session, context, &query.ctes, names)?,
            None => names.clone(),
        };
        self.authorize_query_source(session, context, &source.source, &names)
    }

    pub(super) fn authorize_expression(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        expression: &Expr,
        names: &WithNames<'_>,
    ) -> Result<(), CassieError> {
        if let Expr::Function(function) = expression {
            self.authorize_function_call(session, &function.name)?;
        }
        if let Some(statement) = expression.subquery_statement() {
            self.authorize_non_admin_statement(session, context, &statement.statement, names)?;
        }
        let mut result = Ok(());
        expression.for_each_child(|child| {
            if result.is_ok() {
                result = self.authorize_expression(session, context, child, names);
            }
        });
        result
    }
}
