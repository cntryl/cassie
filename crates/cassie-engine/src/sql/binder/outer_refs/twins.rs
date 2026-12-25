//! Rows are read by names that do not keep case everywhere, so a relation in a
//! subquery could be taken for one of an enclosing query whose name differs
//! only in case, or needs quotes. Such a relation gets a private name, which
//! the references to it are written with.

use super::super::stored_definitions::refuse_other_reading;
use super::columns::{alias_name, table_qualifier};
use super::schemas::Meaning;
use super::{column, Level, Walk};
use crate::catalog::canonical_identifier_component;
use crate::sql::ast::{Expr, IdentifierPath, QuerySource};
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;
use cassie_runtime::CassieError;

/// The relations that stand under a private name, each in its level and below.
#[derive(Default)]
pub(super) struct Renames {
    entries: Vec<Rename>,
    allocated: usize,
}

struct Rename {
    /// The level that holds the relation.
    depth: usize,
    name: String,
    private: String,
    origin: Origin,
}

/// What got a private name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Alias,
    /// A table or `WITH` query without an alias.
    Table,
    /// A table beside another one of its name.
    Apart,
}

impl Renames {
    pub(super) fn mark(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn restore(&mut self, mark: usize) {
        self.entries.truncate(mark);
    }

    fn add(&mut self, depth: usize, name: String, origin: Origin) -> String {
        let private = format!("__cassie_twin_{}", self.allocated);
        self.allocated += 1;
        self.entries.push(Rename {
            depth,
            name,
            private: private.clone(),
            origin,
        });
        private
    }

    /// A private name for a table beside another one of its name.
    pub(super) fn add_apart(&mut self, depth: usize, name: String) -> String {
        self.add(depth, name, Origin::Apart)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn is_apart(&self, private: &str) -> bool {
        self.entries
            .iter()
            .any(|rename| rename.private == private && rename.origin == Origin::Apart)
    }

    /// The name that `private` stands for, and whether no alias gave it.
    pub(super) fn replaced(&self, private: &str) -> Option<(&str, bool)> {
        self.entries
            .iter()
            .find(|rename| rename.private == private)
            .map(|rename| (rename.name.as_str(), rename.origin != Origin::Alias))
    }

    /// The name a relation had before it got `private`, else `private`.
    fn original<'a>(&'a self, private: &'a str) -> &'a str {
        self.entries
            .iter()
            .find(|rename| rename.private == private)
            .map_or(private, |rename| rename.name.as_str())
    }

    /// The newest entry wins: a derived table is walked at the depth of the
    /// level that reads it. A name that two tables share finds neither.
    fn find(&self, depth: usize, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .rfind(|rename| {
                rename.depth == depth && rename.name == name && rename.origin != Origin::Apart
            })
            .map(|rename| rename.private.as_str())
    }
}

/// Adds the names that a `FROM` item answers to, and those of its tables.
pub(super) fn names(source: &QuerySource, found: &mut Vec<String>) {
    match source {
        QuerySource::Collection(path) => found.push(table_qualifier(path)),
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            found.push(canonical_identifier_component(name));
        }
        QuerySource::Aliased { source, alias, .. } => {
            found.push(alias_name(alias));
            names(source, found);
        }
        QuerySource::Subquery { alias, .. } => found.push(alias_name(alias)),
        QuerySource::Join { left, right, .. } => {
            names(left, found);
            names(right, found);
        }
        QuerySource::TableSample { source, .. } => names(source, found),
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

/// Whether one of the `nested` names could take a reference to `name`: it is
/// that name in another case, or that name, which needs quotes.
fn contested(name: &str, nested: &[String]) -> bool {
    let quoted = name.starts_with('"');
    nested.iter().any(|other| {
        (quoted || other != name)
            && other
                .trim_matches('"')
                .eq_ignore_ascii_case(name.trim_matches('"'))
    })
}

/// Gives each contested relation of `source` a private name.
pub(super) fn rename_source(
    source: &mut QuerySource,
    depth: usize,
    nested: &[String],
    renames: &mut Renames,
) -> bool {
    match source {
        QuerySource::Join { left, right, .. } => {
            let first = rename_source(left, depth, nested, renames);
            rename_source(right, depth, nested, renames) || first
        }
        // The columns of a function can be named after its alias.
        QuerySource::Aliased { source, alias, .. }
            if !matches!(**source, QuerySource::TableFunction { .. }) =>
        {
            rename_alias(alias, depth, nested, renames)
        }
        QuerySource::Subquery { alias, .. } => rename_alias(alias, depth, nested, renames),
        QuerySource::Collection(path) => {
            let name = table_qualifier(path);
            wrap(source, name, depth, nested, renames)
        }
        QuerySource::Cte(cte) => {
            let name = canonical_identifier_component(cte);
            wrap(source, name, depth, nested, renames)
        }
        _ => false,
    }
}

fn rename_alias(
    alias: &mut String,
    depth: usize,
    nested: &[String],
    renames: &mut Renames,
) -> bool {
    let name = alias_name(alias);
    let found = contested(&name, nested);
    if found {
        *alias = renames.add(depth, name, Origin::Alias);
    }
    found
}

fn wrap(
    source: &mut QuerySource,
    name: String,
    depth: usize,
    nested: &[String],
    renames: &mut Renames,
) -> bool {
    let found = contested(&name, nested);
    if found {
        let table = std::mem::replace(source, QuerySource::SingleRow);
        *source = QuerySource::Aliased {
            source: Box::new(table),
            alias: renames.add(depth, name, Origin::Table),
            column_aliases: Vec::new(),
        };
    }
    found
}

/// Gives the target of a write a private alias where it is contested, or where
/// its name needs quotes, which the subqueries of a write cannot read it by.
pub(super) fn rename_target(
    table: &IdentifierPath,
    alias: &mut Option<String>,
    depth: usize,
    nested: &[String],
    renames: &mut Renames,
) -> bool {
    let name = alias
        .as_deref()
        .map_or_else(|| table_qualifier(table), canonical_identifier_component);
    let found = contested(&name, nested) || (name.starts_with('"') && !nested.is_empty());
    if found {
        let origin = if alias.is_some() {
            Origin::Alias
        } else {
            Origin::Table
        };
        *alias = Some(renames.add(depth, name, origin));
    }
    found
}

impl Walk<'_> {
    /// Writes a reference to a renamed relation with its private name, cast to
    /// the column's type where parameter typing needs it.
    pub(super) fn rename_reference(
        &mut self,
        expr: &mut Expr,
        local: &Level,
    ) -> Result<(), CassieError> {
        match expr {
            Expr::Cast { expr, .. } => self.rename_reference(expr, local),
            Expr::Column(name) => {
                let Some((depth, private)) = self.renamed(name, local)? else {
                    return Ok(());
                };
                let data_type = (self.typed && depth < self.enclosing.len())
                    .then(|| self.column_type(&self.enclosing[depth], &private))
                    .flatten();
                *expr = column(private, data_type);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The private name for a reference to a renamed relation, or the name
    /// without its schema of a column of an enclosing query, and the level of
    /// the relation. A qualifier means the relation of exactly its name in the
    /// innermost level that has one.
    pub(super) fn renamed(
        &mut self,
        name: &str,
        local: &Level,
    ) -> Result<Option<(usize, String)>, CassieError> {
        let mut levels = self.enclosing.iter().chain(std::iter::once(local));
        let has_schema = name.bytes().filter(|byte| *byte == b'.').count() > 1;
        if self.renames.is_empty() && !has_schema && !levels.any(|level| level.repeated) {
            return Ok(None);
        }
        match self.meaning(name, local)? {
            Meaning::Private(depth, name) => return Ok(Some((depth, name))),
            Meaning::Written(Some((depth, table))) => {
                self.schemas_read.push(table);
                let written = self.without_schema(name, depth, local);
                self.changed |= written.is_some();
                return Ok(written.map(|written| (depth, written)));
            }
            Meaning::Written(None) => return Ok(None),
            Meaning::Open => {}
        }
        let Ok(path) = ColumnIdentifierPath::parse(name) else {
            return Ok(None);
        };
        let (qualifier, field) = if path.is_qualified() {
            let Some(qualifier) = path.namespace_prefix_keys().pop() else {
                return Ok(None);
            };
            (qualifier, Some(path.field_lookup_key()))
        } else {
            // A relation named alone is its whole row.
            (path.field_lookup_key(), None)
        };
        for depth in (0..=self.enclosing.len()).rev() {
            let level = self.enclosing.get(depth).unwrap_or(local);
            let relations = self.relations(level);
            if field.is_none() {
                let columns = || relations.iter().flat_map(|relation| &relation.columns);
                if columns().any(|column| column.is_named(&qualifier)) {
                    return Ok(None);
                }
                // A relation whose columns are not known could have that one.
                let known = relations
                    .iter()
                    .all(|relation| !relation.columns.is_empty());
                let private = if known {
                    self.row_apart(&qualifier, level)?
                } else {
                    None
                };
                if private.is_some() {
                    return Ok(private.map(|private| (depth, private)));
                }
            }
            if relations
                .iter()
                .any(|relation| relation.qualifier == qualifier)
            {
                return Ok(None);
            }
            if let Some(private) = self.renames.find(depth, &qualifier) {
                if self.taken_below(depth, &qualifier, field.is_none(), local) {
                    refuse_other_reading(self.context)?;
                }
                let written =
                    field.map_or_else(|| private.to_owned(), |field| format!("{private}.{field}"));
                return Ok(Some((depth, written)));
            }
        }
        Ok(None)
    }

    /// `name`, which says its schema, by its table alone where that means the
    /// same column of an enclosing query. Binding a query for one row of that
    /// query knows the columns by the names in the row, which have no schema.
    fn without_schema(&self, name: &str, depth: usize, local: &Level) -> Option<String> {
        let level = self.enclosing.get(depth)?;
        let path = ColumnIdentifierPath::parse(name).ok()?;
        let table = path.namespace_prefix_keys().pop()?;
        let column = path.field_lookup_key();
        let is_same = !level.repeated
            && !self.taken_below(depth, &table, false, local)
            && self.relations(level).iter().any(|relation| {
                relation.qualifier == table
                    && relation.columns.iter().any(|own| own.is_named(&column))
            });
        is_same.then(|| format!("{table}.{column}"))
    }

    /// Whether an older version could have read `name` from a level below
    /// `depth`: it took a name in any case for any relation, or for a column
    /// where the reference is a `whole_row`.
    pub(super) fn taken_below(
        &self,
        depth: usize,
        name: &str,
        whole_row: bool,
        local: &Level,
    ) -> bool {
        let folded = name.trim_matches('"');
        (depth + 1..=self.enclosing.len()).any(|inner| {
            self.relations(self.enclosing.get(inner).unwrap_or(local))
                .iter()
                .any(|relation| {
                    self.renames
                        .original(&relation.qualifier)
                        .trim_matches('"')
                        .eq_ignore_ascii_case(folded)
                        || whole_row
                            && relation
                                .columns
                                .iter()
                                .any(|column| column.is_spelled_like(folded))
                })
        })
    }

    fn column_type(&self, level: &Level, reference: &str) -> Option<DataType> {
        let (qualifier, name) = reference.split_once('.')?;
        self.relations(level)
            .into_iter()
            .filter(|relation| relation.qualifier == qualifier)
            .flat_map(|relation| relation.columns)
            .find(|column| column.is_named(name))
            .and_then(|column| column.data_type)
    }
}
