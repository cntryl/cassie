//! Borrowed display metadata for the database-scoped REST catalog.

use std::collections::HashMap;
use std::time::Duration;

use parking_lot::{RwLock, RwLockReadGuard};

use crate::app::{relation_readable, Cassie, CassieError, CassieSession};
use crate::catalog::controlled_name::{name_matches_controlled, parse_parts};
use crate::catalog::{
    Catalog, FieldConstraint, FunctionMeta, IndexMeta, ProcedureMeta, PropertyGraphMeta, ViewMeta,
};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use cassie_catalog::state::{CatalogMap, CatalogMapReadGuard};
use cassie_catalog::FieldMeta;

#[doc(hidden)]
pub enum RestCatalogSource<'a> {
    Table(&'a str, &'a [FieldMeta], &'a [FieldConstraint]),
    View(&'a ViewMeta),
    Index(&'a IndexMeta),
    Function(&'a FunctionMeta),
    Procedure(&'a ProcedureMeta),
    PropertyGraph(&'a PropertyGraphMeta),
}

impl Cassie {
    /// Visits display metadata without copying unrelated databases or whole source records.
    /// # Errors
    /// Returns an interruption, catalog, or visitor error.
    #[doc(hidden)]
    pub fn visit_rest_catalog(
        &self,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        visit: impl FnMut(RestCatalogSource<'_>) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let _publication = loop {
            controls.check_interruption()?;
            if let Some(guard) = self
                .catalog_publication
                .try_read_for(Duration::from_millis(2))
            {
                break guard;
            }
        };
        if let Some(session) = session {
            self.ensure_session_database_access(session)?;
        }
        let database = session
            .and_then(CassieSession::current_database)
            .unwrap_or(self.default_database());
        self.catalog
            .visit_rest_catalog(database, session, controls, visit)
    }
}

impl Catalog {
    fn visit_rest_catalog(
        &self,
        database: &str,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        mut visit: impl FnMut(RestCatalogSource<'_>) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        self.visit_rest_catalog_relations(database, session, controls, &mut visit)?;
        for function in read(&self.functions, controls)?.values() {
            if in_database(&function.name, database, controls)? {
                visit(RestCatalogSource::Function(function))?;
            }
        }
        for procedure in read(&self.procedures, controls)?.values() {
            if in_database(&procedure.name, database, controls)? {
                visit(RestCatalogSource::Procedure(procedure))?;
            }
        }
        self.visit_rest_catalog_graphs(database, session, controls, visit)
    }

    fn visit_rest_catalog_relations(
        &self,
        database: &str,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        visit: &mut impl FnMut(RestCatalogSource<'_>) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let table_names = {
            let collections = read_catalog_map(self.state.collections(), controls)?;
            names(
                collections.values().map(|table| table.name.as_str()),
                database,
                controls,
            )?
        };
        for name in &table_names.names {
            controls.check_interruption()?;
            if session.is_none_or(|session| relation_readable(self, database, session, name)) {
                self.visit_rest_table(name, controls, visit)?;
                self.visit_rest_indexes(name, database, controls, visit)?;
            }
        }
        drop(table_names);
        let view_names = {
            let views = read(&self.views, controls)?;
            names(
                views.values().map(|view| view.name.as_str()),
                database,
                controls,
            )?
        };
        for name in &view_names.names {
            controls.check_interruption()?;
            if session.is_none_or(|session| relation_readable(self, database, session, name)) {
                let views = read(&self.views, controls)?;
                if let Some(view) = views.get(name) {
                    visit(RestCatalogSource::View(view))?;
                }
            }
        }
        Ok(())
    }

    fn visit_rest_table(
        &self,
        name: &str,
        controls: &QueryExecutionControls,
        visit: &mut impl FnMut(RestCatalogSource<'_>) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let (schemas, constraints) = loop {
            let schemas = read_catalog_map(self.state.schemas(), controls)?;
            if let Some(constraints) = self.constraints.try_read() {
                break (schemas, constraints);
            }
            // Catalog writers can take these maps in a different order.
            std::thread::yield_now();
        };
        let fields =
            lookup(&schemas, name, controls)?.map_or(&[][..], |schema| schema.fields.as_slice());
        let constraints = lookup(&constraints, name, controls)?.map_or(&[][..], Vec::as_slice);
        visit(RestCatalogSource::Table(name, fields, constraints))
    }

    fn visit_rest_indexes(
        &self,
        name: &str,
        database: &str,
        controls: &QueryExecutionControls,
        visit: &mut impl FnMut(RestCatalogSource<'_>) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let output = {
            let projections = read_catalog_map(self.state.projections(), controls)?;
            lookup(&projections, name, controls)?
                .filter(|projection| {
                    projection.kind == crate::catalog::ProjectionKind::Materialized
                })
                .filter(|projection| {
                    projection
                        .materialized
                        .as_ref()
                        .is_some_and(crate::catalog::is_sql_materialized_view)
                })
                .and_then(crate::catalog::ProjectionMeta::active_output_collection)
                .map(|output| crate::app::copy_decode::copy_text(output, controls))
                .transpose()?
        };
        let collection = output.as_ref().map_or(name, |(name, _)| name.as_str());
        let indexes = read(&self.indexes, controls)?;
        for index in indexes.values() {
            controls.check_interruption()?;
            if in_database(&index.collection, database, controls)?
                && name_matches_controlled(&index.collection, collection, controls)?
            {
                visit(RestCatalogSource::Index(index))?;
            }
        }
        Ok(())
    }

    fn visit_rest_catalog_graphs(
        &self,
        database: &str,
        session: Option<&CassieSession>,
        controls: &QueryExecutionControls,
        mut visit: impl FnMut(RestCatalogSource<'_>) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        let graph_names = {
            let graphs = read(&self.property_graphs, controls)?;
            names(graphs.keys().map(String::as_str), database, controls)?
        };
        for name in &graph_names.names {
            let tables = {
                let graphs = read(&self.property_graphs, controls)?;
                let Some(graph) = graphs.get(name) else {
                    continue;
                };
                let mut tables = CatalogNames::new(controls)?;
                for table in graph
                    .vertices
                    .iter()
                    .map(|vertex| &vertex.table)
                    .chain(graph.edges.iter().map(|edge| &edge.table))
                {
                    tables.push(table, controls)?;
                }
                tables
            };
            if tables.names.iter().all(|table| {
                crate::catalog::virtual_views::rest_catalog_graph_table_readable(
                    self, session, table,
                )
            }) {
                let graphs = read(&self.property_graphs, controls)?;
                if let Some(graph) = graphs.get(name) {
                    visit(RestCatalogSource::PropertyGraph(graph))?;
                }
            }
        }
        Ok(())
    }
}

fn read<'a, T>(
    lock: &'a RwLock<T>,
    controls: &QueryExecutionControls,
) -> Result<RwLockReadGuard<'a, T>, CassieError> {
    loop {
        controls.check_interruption()?;
        if let Some(guard) = lock.try_read_for(Duration::from_millis(2)) {
            return Ok(guard);
        }
    }
}

fn read_catalog_map<'a, T>(
    map: &'a CatalogMap<T>,
    controls: &QueryExecutionControls,
) -> Result<CatalogMapReadGuard<'a, T>, CassieError> {
    loop {
        controls.check_interruption()?;
        if let Some(guard) = map.try_read_for(Duration::from_millis(2)) {
            return Ok(guard);
        }
    }
}

fn lookup<'a, V>(
    map: &'a HashMap<String, V>,
    name: &str,
    controls: &QueryExecutionControls,
) -> Result<Option<&'a V>, CassieError> {
    if let Some(value) = map.get(name) {
        return Ok(Some(value));
    }
    for (stored, value) in map {
        if name_matches_controlled(stored, name, controls)? {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn in_database(
    name: &str,
    database: &str,
    controls: &QueryExecutionControls,
) -> Result<bool, CassieError> {
    controls.check_interruption()?;
    if !name.contains('"') {
        if let Some((owner, tail)) = name.split_once('.') {
            if tail.contains('.') && !owner.trim().eq_ignore_ascii_case(database) {
                return Ok(false);
            }
        }
    }
    let parsed = parse_parts(name, controls)?;
    let Some([owner, _, _]) = parsed.as_ref().map(|parts| parts.values.as_slice()) else {
        return Err(CassieError::InvalidQuery(
            "catalog object name is not canonical".to_owned(),
        ));
    };
    Ok(owner.eq_ignore_ascii_case(database))
}

struct CatalogNames {
    names: Vec<String>,
    memory: QueryMemoryReservation,
}

impl CatalogNames {
    fn new(controls: &QueryExecutionControls) -> Result<Self, CassieError> {
        Ok(Self {
            names: Vec::new(),
            memory: controls.reserve_query_memory(0)?,
        })
    }

    fn push(&mut self, name: &str, controls: &QueryExecutionControls) -> Result<(), CassieError> {
        crate::app::copy_decode::grow_text_vec(&mut self.names, &mut self.memory, controls)?;
        let (name, memory) = crate::app::copy_decode::copy_text(name, controls)?;
        self.memory.absorb(memory);
        self.names.push(name);
        Ok(())
    }
}

fn names<'a>(
    candidates: impl Iterator<Item = &'a str>,
    database: &str,
    controls: &QueryExecutionControls,
) -> Result<CatalogNames, CassieError> {
    let mut selected = CatalogNames::new(controls)?;
    for name in candidates {
        if in_database(name, database, controls)? {
            selected.push(name, controls)?;
        }
    }
    Ok(selected)
}
