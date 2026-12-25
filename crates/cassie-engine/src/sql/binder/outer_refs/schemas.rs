//! Tables of one name in different schemas. The rows of a write are read by the
//! name of a table alone, so where it reads two such tables each gets a private
//! name, and every reference is written with that of the table it means.

use super::super::resolve_relation_path;
use super::super::stored_definitions::refuse_other_reading;
use super::columns::{alias_name, table_qualifier};
use super::twins::Renames;
use super::{Level, Walk};
use crate::catalog::{canonical_identifier_component, split_identifier_path};
use crate::sql::ast::{IdentifierComponent, IdentifierPath, QuerySource, SelectItem};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_identity_reference;
use cassie_runtime::CassieError;

/// A `FROM` item as a reference names it.
struct Item<'s> {
    /// Its alias, or else the name of its table or `WITH` query, as it was
    /// before the item got a private name.
    name: String,
    /// Its table, where no alias hides the name of it.
    table: Option<&'s IdentifierPath>,
    private: Option<String>,
}

impl<'s> Item<'s> {
    fn new(name: String, table: Option<&'s IdentifierPath>) -> Self {
        Self {
            name,
            table,
            private: None,
        }
    }
}

/// What a qualified reference means.
pub(super) enum Meaning {
    /// The column of this name, which has a private qualifier, and the level of
    /// its relation.
    Private(usize, String),
    /// What it says. Holds the full name of the table where its schema tells,
    /// and the level that reads the table.
    Written(Option<(usize, String)>),
    /// Nothing that its schema or a shared name decides.
    Open,
}

/// The table that `source` reads without an alias, sampled or not.
fn table_of(source: &QuerySource) -> Option<&IdentifierPath> {
    match source {
        QuerySource::Collection(path) => Some(path),
        QuerySource::TableSample { source, .. } => table_of(source),
        _ => None,
    }
}

/// The parts of the qualifier of `path`, the name of the table last.
fn qualifier_parts(path: &ColumnIdentifierPath) -> Option<Vec<String>> {
    let written = path.namespace_key();
    let qualifier = written
        .strip_suffix(&path.field_lookup_key())?
        .strip_suffix('.')?;
    split_identifier_path(qualifier).ok()
}

fn collect_items<'s>(source: &'s QuerySource, renames: &Renames, found: &mut Vec<Item<'s>>) {
    match source {
        QuerySource::Collection(path) => {
            found.push(Item::new(table_qualifier(path), Some(path)));
        }
        QuerySource::TableSample { source, .. } => collect_items(source, renames, found),
        QuerySource::Join { left, right, .. } => {
            collect_items(left, renames, found);
            collect_items(right, renames, found);
        }
        QuerySource::Aliased { source, alias, .. } => {
            let alias = alias_name(alias);
            found.push(match renames.replaced(&alias) {
                Some((name, is_table)) => Item {
                    name: name.to_owned(),
                    table: table_of(source).filter(|_| is_table),
                    private: Some(alias),
                },
                None => Item::new(alias, None),
            });
        }
        QuerySource::Subquery { alias, .. } => found.push(Item::new(alias_name(alias), None)),
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            found.push(Item::new(canonical_identifier_component(name), None));
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

/// Whether two of `sources` answer to one name.
pub(super) fn share_a_name(sources: &[QuerySource], renames: &Renames) -> bool {
    let mut found = Vec::new();
    for source in sources {
        collect_items(source, renames, &mut found);
    }
    found
        .iter()
        .enumerate()
        .any(|(index, item)| found[..index].iter().any(|other| other.name == item.name))
}

fn repeated_name(name: &str) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42712",
        format!(
            "table name \"{}\" specified more than once",
            name.trim_matches('"')
        ),
    )
    .into()
}

impl Walk<'_> {
    fn items<'s>(&self, level: &'s Level) -> Vec<Item<'s>> {
        let mut found = Vec::new();
        for source in &level.sources {
            collect_items(source, &self.renames, &mut found);
        }
        for item in &mut found {
            item.table = item.table.filter(|path| !self.is_query(path, level.ctes));
        }
        found
    }

    /// Whether `path` names one of the first `ctes` `WITH` queries in view.
    pub(super) fn is_query(&self, path: &IdentifierPath, ctes: usize) -> bool {
        crate::sql::cte_identity::reference_name(path)
            .is_some_and(|name| self.ctes[..ctes].iter().any(|cte| cte.name == name))
    }

    /// The name of a table with its schema. Binding reports a missing table.
    fn full_name(&self, path: &IdentifierPath) -> Option<String> {
        resolve_relation_path(path, self.catalog, self.context).ok()
    }

    /// Whether the table `path` is in `schema`, which can name its database. An
    /// embedded catalog can hold a table without a schema.
    fn is_in_schema(&self, path: &IdentifierPath, schema: &[String]) -> bool {
        self.full_name(path)
            .and_then(|full| split_identifier_path(&full).ok())
            .is_some_and(|mut full| {
                full.pop();
                full.is_empty() || full.ends_with(schema)
            })
    }

    /// What `name` means where its schema tells, or where its table has a
    /// private name. A qualifier with a schema means the table of that schema in
    /// the innermost level that has it.
    pub(super) fn meaning(&self, name: &str, local: &Level) -> Result<Meaning, CassieError> {
        let Ok(path) = ColumnIdentifierPath::parse(name) else {
            return Ok(Meaning::Open);
        };
        let Some(mut schema) = qualifier_parts(&path) else {
            return Ok(Meaning::Open);
        };
        let table = schema
            .pop()
            .map_or_else(String::new, |table| canonical_identifier_component(&table));
        let is_meant = |item: &&Item<'_>| {
            item.name == table
                && (schema.is_empty()
                    || item
                        .table
                        .is_some_and(|path| self.is_in_schema(path, &schema)))
        };
        let mut found = None;
        for depth in (0..=self.enclosing.len()).rev() {
            let level = self.enclosing.get(depth).unwrap_or(local);
            let items = self.items(level);
            if schema.is_empty() {
                self.refuse_shared_name(&table, level, &items)?;
            }
            let Some(item) = items.iter().find(is_meant) else {
                continue;
            };
            let Some(private) = item.private.as_deref().filter(|_| item.table.is_some()) else {
                let table = item.table.and_then(|path| self.full_name(path));
                found = table.map(|table| (depth, table));
                break;
            };
            self.check_column(name, &path, private, level)?;
            let apart = self.renames.is_apart(private);
            if !apart && schema.is_empty() {
                break;
            }
            if !apart && self.taken_below(depth, &table, false, local) {
                refuse_other_reading(self.context)?;
            }
            let column = path.field_lookup_key();
            return Ok(Meaning::Private(depth, format!("{private}.{column}")));
        }
        Ok(if schema.is_empty() {
            Meaning::Open
        } else {
            Meaning::Written(found)
        })
    }

    /// Writes the schema into each table of a `FROM` item that a reference names
    /// with it: later steps find the reference by what `FROM` says.
    pub(super) fn write_schemas(&mut self, source: &mut QuerySource) {
        match source {
            QuerySource::Collection(path) => self.write_schema(path),
            QuerySource::TableSample { source, .. } => self.write_schemas(source),
            QuerySource::Join { left, right, .. } => {
                self.write_schemas(left);
                self.write_schemas(right);
            }
            _ => {}
        }
    }

    /// [`Self::write_schemas`] for one table that has no alias.
    pub(super) fn write_schema(&mut self, path: &mut IdentifierPath) {
        let [table] = path.components() else {
            return;
        };
        if self.schemas_read.is_empty() || self.is_query(path, self.ctes.len()) {
            return;
        }
        let parts = self
            .full_name(path)
            .filter(|full| self.schemas_read.contains(full))
            .and_then(|full| split_identifier_path(&full).ok())
            .unwrap_or_default();
        if let [.., schema, _] = parts.as_slice() {
            let schema = IdentifierComponent::delimited(schema.as_str());
            *path = IdentifierPath::from_components(vec![schema, table.clone()]);
            self.changed = true;
        }
    }

    /// Walks the items of a `RETURNING` list. A written row knows its tables by
    /// name alone, so that is how `schema.table.*` is written.
    pub(super) fn returning(
        &mut self,
        items: &mut [SelectItem],
        level: &Level,
    ) -> Result<(), CassieError> {
        let returned = level.without("RETURNING");
        for item in items {
            self.item(item, &returned)?;
            let SelectItem::Column { name, .. } = item else {
                continue;
            };
            if !ColumnIdentifierPath::is_qualified_wildcard(name) {
                continue;
            }
            if let Meaning::Written(Some((_, table))) = self.meaning(name, &returned)? {
                let table = crate::catalog::local_name(&table);
                *name = format!("{}.*", canonical_identifier_component(&table));
            }
        }
        Ok(())
    }

    /// Refuses a `name` without a schema that several tables of `level` have.
    fn refuse_shared_name(
        &self,
        name: &str,
        level: &Level,
        items: &[Item<'_>],
    ) -> Result<(), CassieError> {
        if !level.repeated {
            return Ok(());
        }
        let mut tables = items
            .iter()
            .filter(|item| item.name == name)
            .filter_map(|item| self.full_name(item.table?));
        let first = tables.next();
        if tables.any(|other| Some(other) != first) {
            return Err(CassieError::AmbiguousRelation(format!(
                "table reference \"{}\" is ambiguous",
                name.trim_matches('"')
            )));
        }
        Ok(())
    }

    /// The private name of the table beside another one of its name whose whole
    /// row `name` means in `level`.
    pub(super) fn row_apart(
        &self,
        name: &str,
        level: &Level,
    ) -> Result<Option<String>, CassieError> {
        let items = self.items(level);
        self.refuse_shared_name(name, level, &items)?;
        Ok(items
            .into_iter()
            .find(|item| item.name == name)
            .and_then(|item| item.private)
            .filter(|private| self.renames.is_apart(private)))
    }

    /// Refuses a column that the table `private` does not have here, where the
    /// name of the table is still known.
    fn check_column(
        &self,
        name: &str,
        path: &ColumnIdentifierPath,
        private: &str,
        level: &Level,
    ) -> Result<(), CassieError> {
        let column = path.field_lookup_key();
        if column == "*" || is_identity_reference(&column, false) {
            return Ok(());
        }
        let mut relations = Vec::new();
        for source in &level.sources {
            self.sources(level.ctes).sides(source, &mut relations);
        }
        let missing = relations.iter().any(|relation| {
            relation.qualifier == private
                && !relation.columns.is_empty()
                && !relation.columns.iter().any(|own| own.is_named(&column))
        });
        if missing {
            return Err(CassieError::UndefinedColumn(name.to_owned()));
        }
        Ok(())
    }

    /// Refuses a source of a `MERGE` with the name of its target, also where
    /// they are tables of different schemas.
    pub(super) fn refuse_target_name(
        &self,
        target: &QuerySource,
        source: &QuerySource,
    ) -> Result<(), CassieError> {
        let (mut targets, mut sources) = (Vec::new(), Vec::new());
        collect_items(target, &self.renames, &mut targets);
        collect_items(source, &self.renames, &mut sources);
        let is_repeated = |item: &&Item<'_>| sources.iter().any(|other| other.name == item.name);
        targets
            .iter()
            .find(is_repeated)
            .map_or(Ok(()), |item| Err(repeated_name(&item.name)))
    }

    /// Gives a private name to each table of a write that has the name of another
    /// one of it. The result is that of its `target`.
    pub(super) fn separate(
        &mut self,
        target: Option<QuerySource>,
        source: &mut QuerySource,
    ) -> Result<Option<String>, CassieError> {
        let has_target = target.is_some();
        let mut sources: Vec<_> = target.into_iter().collect();
        sources.push(source.clone());
        if !share_a_name(&sources, &self.renames) {
            return Ok(None);
        }
        let level = self.level(sources);
        let apart = self.tables_apart(&level)?;
        if apart.is_empty() {
            return Ok(None);
        }
        self.changed = true;
        self.wrap_tables(source, &apart);
        let target = level.sources.first().filter(|_| has_target);
        Ok(target
            .and_then(table_of)
            .filter(|path| {
                self.full_name(path)
                    .is_some_and(|full| apart.contains(&full))
            })
            .map(|path| {
                self.renames
                    .add_apart(self.enclosing.len(), table_qualifier(path))
            }))
    }

    /// The full names of the tables of `level` that have the name of another
    /// one. No schema tells any other two items of one name apart.
    fn tables_apart(&self, level: &Level) -> Result<Vec<String>, CassieError> {
        let items = self.items(level);
        let mut apart = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let Some(full) = item.table.and_then(|table| self.full_name(table)) else {
                continue;
            };
            let mut others = items
                .iter()
                .enumerate()
                .filter(|(at, other)| *at != index && other.name == item.name)
                .map(|(_, other)| other.table.map(|table| self.full_name(table)))
                .peekable();
            if others.peek().is_none() || item.private.is_some() {
                continue;
            }
            // A table that does not exist is left to binding.
            if others.any(|other| other.is_none_or(|other| other.as_ref() == Some(&full))) {
                return Err(repeated_name(&item.name));
            }
            apart.push(full);
        }
        Ok(apart)
    }

    fn wrap_tables(&mut self, source: &mut QuerySource, apart: &[String]) {
        if let QuerySource::Join { left, right, .. } = source {
            self.wrap_tables(left, apart);
            self.wrap_tables(right, apart);
            return;
        }
        let Some(path) = table_of(source).filter(|path| !self.is_query(path, self.ctes.len()))
        else {
            return;
        };
        if self
            .full_name(path)
            .is_some_and(|full| apart.contains(&full))
        {
            let name = table_qualifier(path);
            let table = std::mem::replace(source, QuerySource::SingleRow);
            *source = QuerySource::Aliased {
                source: Box::new(table),
                alias: self.renames.add_apart(self.enclosing.len(), name),
                column_aliases: Vec::new(),
            };
        }
    }
}
