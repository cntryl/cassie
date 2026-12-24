//! Authorization of `GRAPH_TABLE` sources (#1256).

use super::{require_table_read, CassieSession, WithNames};
use crate::sql::ast::GraphTable;
use cassie_runtime::CassieError;

impl crate::app::Cassie {
    /// A graph grants nothing: reading it needs `SELECT` on every table the pattern can
    /// read, exactly as querying those tables directly would.
    ///
    /// A bound pattern names its graph and tables itself; the graph may have changed since,
    /// so the tables it maps now count too. The source of a mutation keeps the pattern as
    /// written, whose graph is found as in the text of a query.
    ///
    /// # Errors
    ///
    /// `42501` for a table that `session` may not read, and `42704` for an unknown graph or
    /// label, as binding reports it.
    pub(super) fn authorize_graph_table(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        table: &GraphTable,
    ) -> Result<(), CassieError> {
        let mut tables = Vec::new();
        let graph = if let Some(binding) = &table.binding {
            tables.clone_from(&binding.tables);
            self.catalog.get_property_graph(&binding.graph)
        } else {
            let written = self.binding_context_for_session(Some(session));
            Some(crate::sql::binder::resolve_graph(
                &self.catalog,
                &written,
                &table.graph,
            )?)
        };
        if let Some(graph) = graph {
            tables.extend(crate::sql::binder::graph_table_tables_read(&graph, table)?);
        }
        for mapped in &tables {
            require_table_read(&self.catalog, session, context, mapped)?;
        }
        // A graph pattern takes no subquery, so it reads no `WITH` query.
        let outside = WithNames::default();
        for expression in table.expressions() {
            self.authorize_expression(session, context, expression, &outside)?;
        }
        Ok(())
    }
}
