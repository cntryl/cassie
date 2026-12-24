//! Authorization of `GRAPH_TABLE` sources (#1256).

use super::{require_table_read, CassieSession};
use crate::sql::ast::GraphTable;
use cassie_runtime::CassieError;

impl crate::app::Cassie {
    /// A graph grants nothing: reading it needs `SELECT` on every table the pattern can
    /// read, exactly as querying those tables directly would.
    ///
    /// A bound pattern names its graph and tables itself; the graph may have changed since,
    /// so the tables it maps now count too. An unknown graph or label is left to binding,
    /// or to the execution of a bound pattern, to report.
    pub(super) fn authorize_graph_table(
        &self,
        session: &CassieSession,
        context: &cassie_binder::BindingContext,
        table: &GraphTable,
    ) -> Result<(), CassieError> {
        let (graph, mut tables) = match &table.binding {
            Some(binding) => (
                self.catalog.get_property_graph(&binding.graph),
                binding.tables.clone(),
            ),
            None => (
                crate::sql::binder::resolve_graph(&self.catalog, context, &table.graph).ok(),
                Vec::new(),
            ),
        };
        if let Some(Ok(mapped)) =
            graph.map(|graph| crate::sql::binder::graph_table_tables_read(&graph, table))
        {
            tables.extend(mapped);
        }
        for mapped in &tables {
            require_table_read(&self.catalog, session, context, mapped)?;
        }
        for expression in table.expressions() {
            self.authorize_expression(session, context, expression)?;
        }
        Ok(())
    }
}
