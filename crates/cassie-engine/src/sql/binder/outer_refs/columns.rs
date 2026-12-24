//! The declared columns of the relations a query level reads, before it is
//! bound. A hidden row identity is not one, also where a `*` passed it on.

use super::super::{cte_bodies, resolve_relation_path, select, values, wildcard};
use crate::catalog::Catalog;
use crate::sql::ast::{
    CommonTableExpression, CteQuery, IdentifierPath, QuerySource, SelectItem, SelectStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_row_identity_column;
use crate::types::DataType;
use cassie_binder::BindingContext;

#[derive(Clone)]
pub(super) struct Column {
    name: String,
    /// `None` where only binding knows the type.
    pub(super) data_type: Option<DataType>,
}

impl Column {
    fn new(name: String, data_type: Option<DataType>) -> Self {
        Self { name, data_type }
    }

    /// A name is a stored spelling, or a quoted key from a column list.
    pub(super) fn is_named(&self, name: &str) -> bool {
        let own = if self.name.starts_with('"') {
            ColumnIdentifierPath::reference_field_key(&self.name)
        } else {
            ColumnIdentifierPath::stored_field_key(&self.name)
        };
        own == ColumnIdentifierPath::reference_field_key(name)
    }
}

pub(super) struct Relation {
    /// How a reference names the relation.
    pub(super) qualifier: String,
    pub(super) columns: Vec<Column>,
}

/// The relations that the qualifier of `name` means: those of exactly that
/// name, else those of that name in another case. All of them for a bare name.
fn named<'r>(relations: &'r [Relation], name: &str) -> Vec<&'r Relation> {
    let Some(qualifier) = ColumnIdentifierPath::parse(name)
        .ok()
        .filter(ColumnIdentifierPath::is_qualified)
        .and_then(|path| path.namespace_prefix_keys().pop())
    else {
        return relations.iter().collect();
    };
    let exact = relations
        .iter()
        .filter(|relation| relation.qualifier == qualifier)
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    let folded = qualifier.trim_matches('"');
    relations
        .iter()
        .filter(|relation| {
            relation
                .qualifier
                .trim_matches('"')
                .eq_ignore_ascii_case(folded)
        })
        .collect()
}

/// How a reference names the relation of the alias `alias`.
pub(super) fn alias_name(alias: &str) -> String {
    let declared = ColumnIdentifierPath::parse(alias)
        .map_or_else(|_| alias.to_owned(), |path| path.declared_name());
    crate::catalog::canonical_identifier_component(&declared)
}

#[derive(Clone, Copy)]
pub(super) struct Sources<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) context: &'a BindingContext,
    /// The `WITH` queries in view, outer ones first.
    pub(super) ctes: &'a [CommonTableExpression],
}

impl Sources<'_> {
    /// Adds the relations of a `FROM` item. A `USING` key is a column of the
    /// left side only.
    pub(super) fn relations(&self, source: &QuerySource, found: &mut Vec<Relation>) {
        match source {
            QuerySource::Join {
                left, right, using, ..
            } => {
                self.relations(left, found);
                let start = found.len();
                self.relations(right, found);
                for relation in &mut found[start..] {
                    relation
                        .columns
                        .retain(|column| !using.iter().any(|key| column.is_named(key)));
                }
            }
            QuerySource::TableSample { source, .. } => self.relations(source, found),
            QuerySource::SingleRow => {}
            source => found.push(self.relation(source)),
        }
    }

    fn columns(&self, source: &QuerySource) -> Vec<Column> {
        let mut found = Vec::new();
        self.relations(source, &mut found);
        found
            .into_iter()
            .flat_map(|relation| relation.columns)
            .collect()
    }

    fn relation(&self, source: &QuerySource) -> Relation {
        let (qualifier, columns) = match source {
            QuerySource::Collection(path) => {
                return crate::sql::cte_identity::reference_name(path)
                    .and_then(|name| self.with_query(name))
                    .unwrap_or_else(|| Relation {
                        qualifier: table_qualifier(path),
                        columns: self.table(path),
                    });
            }
            QuerySource::Cte(name) => {
                return self.with_query(name).unwrap_or_else(|| Relation {
                    qualifier: crate::sql::cte_identity::qualifier(name),
                    columns: Vec::new(),
                });
            }
            QuerySource::Aliased {
                source,
                alias,
                column_aliases,
            } => {
                let mut columns = self.columns(source);
                rename(&mut columns, column_aliases);
                (alias_name(alias), columns)
            }
            QuerySource::Subquery { alias, select, .. } => (alias_name(alias), self.output(select)),
            QuerySource::TableFunction { name, .. } => {
                let columns =
                    select::table_function_columns(source)
                        .into_iter()
                        .map(|(name, data_type)| {
                            Column::new(
                                name,
                                Some(data_type).filter(|kind| *kind != DataType::Null),
                            )
                        });
                (name.clone(), columns.collect())
            }
            QuerySource::Values { rows } => {
                let columns = values::names(rows).map(|name| Column::new(name, None));
                (String::new(), columns.collect())
            }
            QuerySource::TableSample { .. } | QuerySource::Join { .. } | QuerySource::SingleRow => {
                (String::new(), self.columns(source))
            }
        };
        Relation { qualifier, columns }
    }

    fn with_query(&self, name: &str) -> Option<Relation> {
        let position = self.ctes.iter().rposition(|cte| cte.name == name)?;
        let cte = &self.ctes[position];
        let earlier = Sources {
            ctes: &self.ctes[..position],
            ..*self
        };
        let body = match &cte.query {
            CteQuery::Simple(statement) => statement,
            CteQuery::Recursive { base, .. } => base,
        };
        let mut columns =
            cte_bodies::select_view(body).map_or_else(Vec::new, |view| earlier.output(&view));
        if !cte.aliases.iter().any(|alias| alias == "*") {
            rename(&mut columns, &cte.aliases);
        }
        let search = cte.search.iter().map(|search| &search.sequence_column);
        let cycle = cte
            .cycle
            .iter()
            .flat_map(|cycle| [&cycle.mark_column, &cycle.path_column]);
        columns.extend(
            search
                .chain(cycle)
                .map(|name| Column::new(name.clone(), None)),
        );
        Some(Relation {
            qualifier: crate::sql::cte_identity::qualifier(name),
            columns,
        })
    }

    fn table(&self, path: &IdentifierPath) -> Vec<Column> {
        // Binding reports a relation that cannot be read.
        let Ok(name) = resolve_relation_path(path, self.catalog, self.context) else {
            return Vec::new();
        };
        let Ok(fields) = wildcard::relation_fields(self.catalog, &name) else {
            return Vec::new();
        };
        fields
            .into_iter()
            .filter(|field| !is_row_identity_column(&field.name))
            .map(|field| Column::new(field.name, Some(field.data_type)))
            .collect()
    }

    /// The columns that `select` returns.
    fn output(&self, select: &SelectStatement) -> Vec<Column> {
        let ctes = [self.ctes, select.ctes.as_slice()].concat();
        let mut relations = Vec::new();
        Sources {
            ctes: &ctes,
            ..*self
        }
        .relations(&select.source, &mut relations);
        let mut columns = Vec::new();
        for item in &select.projection {
            match item {
                SelectItem::Wildcard => columns.extend(
                    relations
                        .iter()
                        .flat_map(|relation| relation.columns.iter().cloned()),
                ),
                SelectItem::Column { name, alias: None }
                    if ColumnIdentifierPath::is_qualified_wildcard(name) =>
                {
                    columns.extend(
                        named(&relations, name)
                            .into_iter()
                            .flat_map(|relation| relation.columns.iter().cloned()),
                    );
                }
                SelectItem::Column { name, .. } => {
                    columns.push(Column::new(label(item), type_of(name, &relations)));
                }
                SelectItem::Function { .. }
                | SelectItem::Expr { .. }
                | SelectItem::WindowFunction { .. } => {
                    columns.push(Column::new(label(item), None));
                }
            }
        }
        columns
    }
}

/// The output name of a `SELECT` list item.
pub(super) fn label(item: &SelectItem) -> String {
    select::projected_column_names(std::slice::from_ref(item))
        .pop()
        .unwrap_or_default()
}

/// Gives the first columns the names of a column list.
fn rename(columns: &mut Vec<Column>, names: &[String]) {
    for (index, name) in names.iter().enumerate() {
        match columns.get_mut(index) {
            Some(column) => column.name.clone_from(name),
            None => columns.push(Column::new(name.clone(), None)),
        }
    }
}

/// How a reference names a table that has no alias.
pub(super) fn table_qualifier(path: &IdentifierPath) -> String {
    path.local_component()
        .map_or_else(String::new, |component| {
            if component.is_delimited() {
                crate::catalog::canonical_identifier_component(component.value())
            } else {
                crate::catalog::canonical_identifier_component(
                    &component.value().to_ascii_lowercase(),
                )
            }
        })
}

/// The type of the column that `name` reads from `relations`.
fn type_of(name: &str, relations: &[Relation]) -> Option<DataType> {
    named(relations, name)
        .into_iter()
        .flat_map(|relation| &relation.columns)
        .find(|column| column.is_named(name))
        .and_then(|column| column.data_type.clone())
}
