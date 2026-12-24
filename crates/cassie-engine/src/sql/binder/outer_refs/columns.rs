//! The declared columns of the relations a query level reads, before it is
//! bound. A hidden row identity is not one, also where a `*` passed it on.

use super::super::{cte_bodies, resolve_relation_path, select, values, wildcard};
use crate::catalog::Catalog;
use crate::sql::ast::{
    CommonTableExpression, CteQuery, IdentifierPath, QuerySource, SelectItem, SelectStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::{is_row_identity_column, LEGACY_ID_COLUMN, ROW_IDENTITY_COLUMN};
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

    /// Whether the name is `name` in some case, quoted or not.
    pub(super) fn is_spelled_like(&self, name: &str) -> bool {
        self.name.trim_matches('"').eq_ignore_ascii_case(name)
    }

    /// The name as a reference writes it.
    fn key(&self) -> String {
        if self.name.starts_with('"') {
            self.name.clone()
        } else {
            crate::catalog::canonical_identifier_component(&self.name)
        }
    }
}

pub(super) struct Relation {
    /// How a reference names the relation.
    pub(super) qualifier: String,
    pub(super) columns: Vec<Column>,
    /// Its rows carry a row identity, which a bare `id` could read.
    pub(super) hidden: bool,
    /// Its columns are made by a function or a `VALUES` list.
    pub(super) produced: bool,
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

    /// The columns of a `FROM` item, and whether its rows carry a row identity.
    fn columns(&self, source: &QuerySource) -> (Vec<Column>, bool) {
        let mut found = Vec::new();
        self.relations(source, &mut found);
        let hidden = found.iter().any(|relation| relation.hidden);
        let columns = found.into_iter().flat_map(|relation| relation.columns);
        (columns.collect(), hidden)
    }

    fn relation(&self, source: &QuerySource) -> Relation {
        let (qualifier, (columns, hidden)) = match source {
            QuerySource::Collection(path) => {
                return crate::sql::cte_identity::reference_name(path)
                    .and_then(|name| self.with_query(name))
                    .unwrap_or_else(|| {
                        let (columns, hidden) = self.table(path);
                        Relation {
                            qualifier: table_qualifier(path),
                            columns,
                            hidden,
                            produced: false,
                        }
                    });
            }
            QuerySource::Cte(name) => {
                return self.with_query(name).unwrap_or_else(|| Relation {
                    qualifier: crate::sql::cte_identity::qualifier(name),
                    columns: Vec::new(),
                    hidden: false,
                    produced: false,
                });
            }
            QuerySource::Aliased {
                source,
                alias,
                column_aliases,
            } => {
                let (mut columns, hidden) = self.columns(source);
                rename(&mut columns, column_aliases);
                (alias_name(alias), (columns, hidden))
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
                (name.clone(), (columns.collect(), false))
            }
            QuerySource::Values { rows } => {
                let columns = values::names(rows).map(|name| Column::new(name, None));
                (String::new(), (columns.collect(), false))
            }
            QuerySource::TableSample { .. } | QuerySource::Join { .. } | QuerySource::SingleRow => {
                (String::new(), self.columns(source))
            }
        };
        Relation {
            qualifier,
            columns,
            hidden,
            produced: is_produced(source),
        }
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
        let (mut columns, hidden) = cte_bodies::select_view(body)
            .map_or_else(|| (Vec::new(), false), |view| earlier.output(&view));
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
            hidden,
            produced: false,
        })
    }

    fn table(&self, path: &IdentifierPath) -> (Vec<Column>, bool) {
        // Binding reports a relation that cannot be read.
        let Ok(name) = resolve_relation_path(path, self.catalog, self.context) else {
            return (Vec::new(), false);
        };
        let Ok(fields) = wildcard::relation_fields(self.catalog, &name) else {
            return (Vec::new(), false);
        };
        let hidden = fields
            .iter()
            .any(|field| is_row_identity_column(&field.name));
        let columns = fields
            .into_iter()
            .filter(|field| !is_row_identity_column(&field.name))
            .map(|field| Column::new(field.name, Some(field.data_type)));
        (columns.collect(), hidden)
    }

    /// The relations that `select` reads.
    fn selected(&self, select: &SelectStatement) -> Vec<Relation> {
        let ctes = [self.ctes, select.ctes.as_slice()].concat();
        let mut relations = Vec::new();
        Sources {
            ctes: &ctes,
            ..*self
        }
        .relations(&select.source, &mut relations);
        relations
    }

    /// Spells out each `*` of a derived table or `WITH` query that lists its
    /// own column `id` as the declared columns, so that no row identity is
    /// passed on beside that column. Returns whether it did.
    pub(super) fn list_starred_columns(&self, select: &mut SelectStatement) -> bool {
        // Most lists name no `id`, which needs no look at the catalog.
        if !select
            .projection
            .iter()
            .any(|item| label(item) == LEGACY_ID_COLUMN)
        {
            return false;
        }
        let relations = self.selected(select);
        if !select
            .projection
            .iter()
            .any(|item| lists_id(item, &relations))
        {
            return false;
        }
        let mut arm = Some(select);
        let mut spelled = false;
        while let Some(select) = arm {
            spelled |= self.spell_stars(select);
            arm = select.set.as_mut().map(|set| set.right.as_mut());
        }
        spelled
    }

    fn spell_stars(&self, select: &mut SelectStatement) -> bool {
        if joins_by_key(&select.source) {
            return false;
        }
        let relations = self.selected(select);
        let mut spelled = false;
        let mut projection = Vec::with_capacity(select.projection.len());
        for item in std::mem::take(&mut select.projection) {
            match starred(&item, &relations) {
                Some(columns) => {
                    spelled = true;
                    projection.extend(columns);
                }
                None => projection.push(item),
            }
        }
        select.projection = projection;
        spelled
    }

    /// The columns that `select` returns, and whether a `*` of it passes a row
    /// identity on.
    fn output(&self, select: &SelectStatement) -> (Vec<Column>, bool) {
        let relations = self.selected(select);
        let mut columns = Vec::new();
        let mut hidden = false;
        for item in &select.projection {
            match item {
                SelectItem::Wildcard => {
                    hidden |= relations.iter().any(|relation| relation.hidden);
                    columns.extend(
                        relations
                            .iter()
                            .flat_map(|relation| relation.columns.iter().cloned()),
                    );
                }
                SelectItem::Column { name, alias: None }
                    if ColumnIdentifierPath::is_qualified_wildcard(name) =>
                {
                    let starred = named(&relations, name);
                    hidden |= starred.iter().any(|relation| relation.hidden);
                    columns.extend(
                        starred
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
        (columns, hidden)
    }
}

/// The output name of a `SELECT` list item. An alias keeps its case, so that
/// `"ID"` is not `id`.
pub(super) fn label(item: &SelectItem) -> String {
    match item {
        SelectItem::Column {
            alias: Some(alias), ..
        }
        | SelectItem::Function {
            alias: Some(alias), ..
        }
        | SelectItem::Expr {
            alias: Some(alias), ..
        }
        | SelectItem::WindowFunction {
            alias: Some(alias), ..
        } => alias.clone(),
        item => select::projected_column_names(std::slice::from_ref(item))
            .pop()
            .unwrap_or_default(),
    }
}

/// Whether `item` lists a column `id` other than a row identity of `relations`.
fn lists_id(item: &SelectItem, relations: &[Relation]) -> bool {
    if matches!(item, SelectItem::Wildcard) || label(item) != LEGACY_ID_COLUMN {
        return false;
    }
    let SelectItem::Column { name, .. } = item else {
        return true;
    };
    let identity = ColumnIdentifierPath::parse(name).is_ok_and(|path| {
        let field = path.field_lookup_key();
        (field == LEGACY_ID_COLUMN || field == ROW_IDENTITY_COLUMN)
            && path.namespace_prefix_keys().pop().is_none_or(|qualifier| {
                relations
                    .iter()
                    .any(|relation| relation.qualifier == qualifier)
            })
    });
    !identity
        || relations.iter().any(|relation| {
            relation
                .columns
                .iter()
                .any(|column| column.is_named(LEGACY_ID_COLUMN))
        })
}

/// The declared columns that a `*` item stands for, where it would pass on a
/// row identity and all of them are known.
fn starred(item: &SelectItem, relations: &[Relation]) -> Option<Vec<SelectItem>> {
    let covered = match item {
        SelectItem::Wildcard => relations.iter().collect(),
        SelectItem::Column { name, alias: None }
            if ColumnIdentifierPath::is_qualified_wildcard(name) =>
        {
            named(relations, name)
        }
        _ => return None,
    };
    let known = covered
        .iter()
        .all(|relation| !relation.qualifier.is_empty() && !relation.columns.is_empty());
    if !known || !covered.iter().any(|relation| relation.hidden) {
        return None;
    }
    let listed = covered.into_iter().flat_map(|relation| {
        relation
            .columns
            .iter()
            .map(move |column| SelectItem::Column {
                name: format!("{}.{}", relation.qualifier, column.key()),
                alias: None,
            })
    });
    Some(listed.collect())
}

/// Whether the columns of `source` are made by a function or a `VALUES` list.
fn is_produced(source: &QuerySource) -> bool {
    let listed = match source {
        QuerySource::Aliased { source, .. } => source.as_ref(),
        source => source,
    };
    matches!(
        listed,
        QuerySource::TableFunction { .. } | QuerySource::Values { .. }
    )
}

/// Whether a join of `source` merges key columns by name.
pub(super) fn joins_by_key(source: &QuerySource) -> bool {
    match source {
        QuerySource::Join {
            left, right, using, ..
        } => !using.is_empty() || joins_by_key(left) || joins_by_key(right),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            joins_by_key(source)
        }
        _ => false,
    }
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
