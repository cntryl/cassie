//! Admitted projection of the REST admin catalog.

use std::fmt::{self, Write as _};
use std::mem::size_of;

use crate::app::{Cassie, CassieError, CassieSession};
use crate::catalog::metadata::RestCatalogSource;
use crate::catalog::{FunctionArgMeta, IndexKind, PropertyGraphMeta, RelationId};
use crate::executor::retained_memory::{add, mul};
use crate::runtime::{QueryExecutionControls, QueryMemoryReservation};
use crate::types::DataType;

use super::{QuerySchemaColumn, QuerySchemaItem, QuerySchemaResponse, QuerySchemaSection};

const SECTIONS: [(&str, &str); 6] = [
    ("tables", "Tables"),
    ("views", "Views"),
    ("indexes", "Indexes"),
    ("udfs", "UDFs"),
    ("procedures", "Procedures"),
    ("property_graphs", "Property graphs"),
];

pub(crate) struct AdmittedCatalog {
    pub(crate) value: QuerySchemaResponse,
    pub(crate) memory: QueryMemoryReservation,
}

pub(crate) fn project(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    controls: &QueryExecutionControls,
) -> Result<AdmittedCatalog, CassieError> {
    let mut output = Projection {
        controls,
        memory: controls.reserve_query_memory(0)?,
    };
    let mut sections = output.vector(SECTIONS.len())?;
    for (id, label) in SECTIONS {
        sections.push(QuerySchemaSection {
            id: output.copy(id)?,
            label: output.copy(label)?,
            items: Vec::new(),
        });
    }
    cassie.visit_rest_catalog(session, controls, |source| {
        let (section, item) = output.item(source)?;
        crate::app::copy_decode::grow_text_vec(
            &mut sections[section].items,
            &mut output.memory,
            controls,
        )?;
        sections[section].items.push(item);
        Ok(())
    })?;
    for section in &mut sections {
        controls.check_interruption()?;
        section.items.sort_unstable_by(|left, right| {
            left.label
                .bytes()
                .map(|byte| byte.to_ascii_lowercase())
                .cmp(right.label.bytes().map(|byte| byte.to_ascii_lowercase()))
                .then_with(|| left.id.cmp(&right.id))
        });
    }
    controls.check_interruption()?;
    Ok(AdmittedCatalog {
        value: QuerySchemaResponse { sections },
        memory: output.memory,
    })
}

struct Projection<'a> {
    controls: &'a QueryExecutionControls,
    memory: QueryMemoryReservation,
}

impl Projection<'_> {
    fn item(
        &mut self,
        source: RestCatalogSource<'_>,
    ) -> Result<(usize, QuerySchemaItem), CassieError> {
        self.controls.check_interruption()?;
        match source {
            RestCatalogSource::Table(name, fields, constraints) => {
                let mut columns = self.vector(fields.len())?;
                for field in fields {
                    let primary_key = constraints
                        .iter()
                        .any(|constraint| constraint.field == field.name && constraint.primary_key);
                    columns.push(self.column(name, &field.name, &field.data_type, primary_key)?);
                }
                let metadata = self.column_count(columns.len())?;
                Ok((0, self.relation_item("table", name, columns, metadata)?))
            }
            RestCatalogSource::View(view) => {
                let mut columns = self.vector(view.schema.fields.len())?;
                for field in &view.schema.fields {
                    columns.push(self.column(&view.name, &field.name, &field.data_type, false)?);
                }
                let metadata = self.column_count(columns.len())?;
                Ok((
                    1,
                    self.relation_item("view", &view.name, columns, metadata)?,
                ))
            }
            RestCatalogSource::Index(index) => {
                let fields = if index.fields.is_empty() && !index.field.is_empty() {
                    std::slice::from_ref(&index.field)
                } else if index.fields.is_empty() {
                    &index.expressions
                } else {
                    &index.fields
                };
                let metadata = self.format(format_args!(
                    "{} on {}({})",
                    index_kind_label(index.kind),
                    index.collection,
                    Joined(fields),
                ))?;
                let relation = self.relation(&index.collection)?;
                Ok((
                    2,
                    QuerySchemaItem {
                        id: self
                            .format(format_args!("index:{}:{}", index.collection, index.name))?,
                        kind: self.copy("index")?,
                        label: self.copy(&index.name)?,
                        database: relation.database,
                        schema: relation.schema,
                        name: self.copy(&index.name)?,
                        columns: Vec::new(),
                        metadata: Some(metadata),
                    },
                ))
            }
            RestCatalogSource::Function(function) => {
                let metadata =
                    self.routine_metadata(&function.args, Some(&function.return_type))?;
                Ok((
                    3,
                    self.relation_item("udf", &function.name, Vec::new(), metadata)?,
                ))
            }
            RestCatalogSource::Procedure(procedure) => {
                let metadata = self.routine_metadata(&procedure.args, None)?;
                Ok((
                    4,
                    self.relation_item("procedure", &procedure.name, Vec::new(), metadata)?,
                ))
            }
            RestCatalogSource::PropertyGraph(graph) => Ok((5, self.graph(graph)?)),
        }
    }

    fn graph(&mut self, graph: &PropertyGraphMeta) -> Result<QuerySchemaItem, CassieError> {
        let mut columns = self.vector(add(graph.vertices.len(), graph.edges.len())?)?;
        let vertices = graph
            .vertices
            .iter()
            .map(|vertex| ("vertex", &vertex.alias, &vertex.table));
        let edges = graph
            .edges
            .iter()
            .map(|edge| ("edge", &edge.alias, &edge.table));
        for (kind, alias, table) in vertices.chain(edges) {
            let _scratch = self.memory.try_sibling(relation_parse_bytes(table)?)?;
            let table = parse_relation(table)?;
            columns.push(QuerySchemaColumn {
                id: self.format(format_args!("element:{}:{kind}:{alias}", graph.name))?,
                name: self.copy(alias)?,
                data_type: self
                    .format(format_args!("{kind} on {}.{}", table.schema, table.name))?,
                primary_key: false,
            });
        }
        let metadata = self.format(format_args!(
            "{}, {}",
            TableCount(graph.vertices.len(), "vertex"),
            TableCount(graph.edges.len(), "edge"),
        ))?;
        self.relation_item("property_graph", &graph.name, columns, metadata)
    }

    fn relation_item(
        &mut self,
        kind: &str,
        canonical: &str,
        columns: Vec<QuerySchemaColumn>,
        metadata: String,
    ) -> Result<QuerySchemaItem, CassieError> {
        let relation = self.relation(canonical)?;
        Ok(QuerySchemaItem {
            id: self.format(format_args!("{kind}:{canonical}"))?,
            kind: self.copy(kind)?,
            label: self.copy(canonical)?,
            database: relation.database,
            schema: relation.schema,
            name: relation.name,
            columns,
            metadata: Some(metadata),
        })
    }

    fn relation(&mut self, canonical: &str) -> Result<RelationId, CassieError> {
        let mut memory = self.memory.try_sibling(relation_parse_bytes(canonical)?)?;
        let relation = parse_relation(canonical)?;
        let retained = add(
            relation.database.capacity(),
            add(relation.schema.capacity(), relation.name.capacity())?,
        )?;
        if retained > memory.bytes() {
            return Err(CassieError::ResourceLimit(
                "catalog identifier exceeded admitted capacity".into(),
            ));
        }
        memory.shrink_to(retained);
        self.memory.absorb(memory);
        Ok(relation)
    }

    fn column(
        &mut self,
        canonical: &str,
        name: &str,
        data_type: &DataType,
        primary_key: bool,
    ) -> Result<QuerySchemaColumn, CassieError> {
        let (data_type, memory) = type_label(data_type, &self.memory)?;
        self.memory.absorb(memory);
        Ok(QuerySchemaColumn {
            id: self.format(format_args!("column:{canonical}:{name}"))?,
            name: self.copy(name)?,
            data_type,
            primary_key,
        })
    }

    fn column_count(&mut self, count: usize) -> Result<String, CassieError> {
        if count == 1 {
            self.copy("1 column")
        } else {
            self.format(format_args!("{count} columns"))
        }
    }

    fn routine_metadata(
        &mut self,
        args: &[FunctionArgMeta],
        return_type: Option<&DataType>,
    ) -> Result<String, CassieError> {
        let mut scratch = Projection {
            controls: self.controls,
            memory: self.memory.try_sibling(0)?,
        };
        let mut labels = scratch.vector(args.len())?;
        for arg in args {
            self.controls.check_interruption()?;
            let (data_type, type_memory) = type_label(&arg.data_type, &scratch.memory)?;
            let _type_memory = type_memory;
            let data_type = data_type;
            labels.push(scratch.format(format_args!("{} {data_type}", arg.name))?);
        }
        if let Some(return_type) = return_type {
            let (return_type, type_memory) = type_label(return_type, &scratch.memory)?;
            let _type_memory = type_memory;
            let return_type = return_type;
            self.format(format_args!("({}) -> {return_type}", Joined(&labels)))
        } else {
            self.format(format_args!("({})", Joined(&labels)))
        }
    }

    fn copy(&mut self, value: &str) -> Result<String, CassieError> {
        let (text, memory) = crate::app::copy_decode::copy_text(value, self.controls)?;
        self.memory.absorb(memory);
        Ok(text)
    }

    fn vector<T>(&mut self, len: usize) -> Result<Vec<T>, CassieError> {
        self.memory.try_grow(mul(len, size_of::<T>())?)?;
        let mut values = Vec::new();
        values.try_reserve_exact(len).map_err(allocation_error)?;
        if values.capacity() > len && size_of::<T>() != 0 {
            return Err(CassieError::ResourceLimit(
                "catalog directory exceeded admitted capacity".into(),
            ));
        }
        Ok(values)
    }

    fn format(&mut self, args: fmt::Arguments<'_>) -> Result<String, CassieError> {
        self.controls.check_interruption()?;
        let mut counter = TextLength(0);
        counter.write_fmt(args).map_err(format_error)?;
        self.memory.try_grow(counter.0)?;
        let mut text = String::new();
        text.try_reserve_exact(counter.0)
            .map_err(allocation_error)?;
        if text.capacity() > counter.0 {
            return Err(CassieError::ResourceLimit(
                "catalog text exceeded admitted capacity".into(),
            ));
        }
        text.write_fmt(args).map_err(format_error)?;
        debug_assert_eq!(text.len(), counter.0);
        Ok(text)
    }
}

fn relation_parse_bytes(raw: &str) -> Result<usize, CassieError> {
    // Includes normalized components, the parser's temporary directory and
    // its in-progress component while an owned relation is being assembled.
    add(mul(raw.len(), 64)?, 256)
}

fn parse_relation(name: &str) -> Result<RelationId, CassieError> {
    RelationId::parse_canonical(name)
        .ok_or_else(|| CassieError::InvalidQuery("catalog object name is not canonical".to_owned()))
}

fn type_label(
    data_type: &DataType,
    owner: &QueryMemoryReservation,
) -> Result<(String, QueryMemoryReservation), CassieError> {
    fn label_bound(data_type: &DataType) -> Result<usize, CassieError> {
        match data_type {
            DataType::Array(inner) => add(label_bound(inner)?, 2),
            DataType::Composite(descriptor) => Ok(descriptor.name.len()),
            DataType::Domain(descriptor) => Ok(descriptor.name.len()),
            DataType::Enum(descriptor) => Ok(descriptor.name.len()),
            _ => Ok(96),
        }
    }
    // Array type names format the child name while its existing text is alive.
    let mut memory = owner.try_sibling(add(mul(label_bound(data_type)?, 4)?, 32)?)?;
    let text = data_type.type_name();
    if text.capacity() > memory.bytes() {
        return Err(CassieError::ResourceLimit(
            "catalog type name exceeded admitted capacity".into(),
        ));
    }
    memory.shrink_to(text.capacity());
    Ok((text, memory))
}

fn allocation_error(error: std::collections::TryReserveError) -> CassieError {
    CassieError::ResourceLimit(format!("unable to allocate REST catalog: {error}"))
}

fn format_error(_: fmt::Error) -> CassieError {
    CassieError::ResourceLimit("REST catalog text size overflow".into())
}

struct TextLength(usize);

impl fmt::Write for TextLength {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0 = self.0.checked_add(text.len()).ok_or(fmt::Error)?;
        Ok(())
    }
}

struct Joined<'a>(&'a [String]);

impl fmt::Display for Joined<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, item) in self.0.iter().enumerate() {
            if index != 0 {
                formatter.write_str(", ")?;
            }
            formatter.write_str(item)?;
        }
        Ok(())
    }
}

struct TableCount(usize, &'static str);

impl fmt::Display for TableCount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(count, noun) = self;
        let suffix = if *count == 1 { "" } else { "s" };
        write!(formatter, "{count} {noun} table{suffix}")
    }
}

fn index_kind_label(kind: IndexKind) -> &'static str {
    match kind {
        IndexKind::Scalar => "scalar",
        IndexKind::FullText => "fulltext",
        IndexKind::Vector => "vector",
        IndexKind::Hybrid => "hybrid",
        IndexKind::Column => "column",
        IndexKind::TimeSeries => "time_series",
    }
}
