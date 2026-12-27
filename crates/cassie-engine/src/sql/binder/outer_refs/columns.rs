//! The declared columns of the relations a query level reads, before it is
//! bound. A hidden row identity is not one, also where a `*` passed it on.

use super::super::{cte_bodies, resolve_relation_path, select, values, wildcard};
use crate::catalog::Catalog;
use crate::sql::ast::{
    CommonTableExpression, CteQuery, Expr, IdentifierPath, QuerySource, SelectItem,
    SelectStatement, SubqueryKind,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::{LEGACY_ID_COLUMN, ROW_IDENTITY_COLUMN};
use crate::types::DataType;
use cassie_binder::BindingContext;

#[derive(Clone)]
pub(super) struct Column {
    name: String,
    /// `None` where only binding knows the type.
    pub(super) data_type: Option<DataType>,
    /// Whether it is only a `NULL` that nothing gives a type.
    pub(super) untyped: bool,
}

impl Column {
    pub(super) fn new(name: String, data_type: Option<DataType>) -> Self {
        Self {
            name,
            data_type,
            untyped: false,
        }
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
    pub(super) fn key(&self) -> String {
        if self.name.starts_with('"') {
            self.name.clone()
        } else {
            crate::catalog::canonical_identifier_component(&self.name)
        }
    }
}

#[derive(Clone)]
pub(super) struct Relation {
    /// How a reference names the relation.
    pub(super) qualifier: String,
    pub(super) columns: Vec<Column>,
    /// Its rows carry a row identity, which a bare `id` could read.
    pub(super) hidden: bool,
    /// Its columns are made by a function or a `VALUES` list.
    pub(super) produced: bool,
    /// Its rows do not hold its columns under the names that a query reads.
    pub(super) renamed: bool,
}

/// A column that a `*` stands for.
struct Listed {
    /// The relation that has the column; the left one for a `USING` key.
    qualifier: String,
    column: Column,
    /// Whether it is the key of a `USING` join.
    key: bool,
}

impl Listed {
    /// The item that selects the column out of `all`. A plain key has the type
    /// that both sides share, but it is ambiguous beside a column of its name.
    fn item(&self, all: &[Self]) -> SelectItem {
        let key = self.column.key();
        let same = all.iter().filter(|other| other.column.is_named(&key));
        let name = if self.key && same.count() == 1 {
            key
        } else {
            format!("{}.{key}", self.qualifier)
        };
        SelectItem::Column { name, alias: None }
    }
}

/// The relations that the qualifier of `name` means: those of exactly that
/// name, else those of that name in another case. All of them for a bare name.
pub(super) fn named<'r>(relations: &'r [Relation], name: &str) -> Vec<&'r Relation> {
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
                let (left, right) = found.split_at_mut(start);
                let left = left.iter().flat_map(|relation| &relation.columns);
                let left = left.map(|column| column.name.clone()).collect::<Vec<_>>();
                for relation in right {
                    relation.columns.retain(|column| {
                        !(using.names().any(|key| column.is_named(key))
                            || using.natural && left.contains(&column.name))
                    });
                }
            }
            QuerySource::TableSample { source, .. } => self.relations(source, found),
            QuerySource::SingleRow => {}
            source => found.push(self.relation(source)),
        }
    }

    /// Adds the relations of a `FROM` item with all their columns.
    pub(super) fn sides(&self, source: &QuerySource, found: &mut Vec<Relation>) {
        match source {
            QuerySource::Join { left, right, .. } => {
                self.sides(left, found);
                self.sides(right, found);
            }
            QuerySource::TableSample { source, .. } => self.sides(source, found),
            source => self.relations(source, found),
        }
    }

    /// The columns of a `FROM` item, and whether its rows carry a row identity.
    fn columns(&self, source: &QuerySource) -> (Vec<Column>, bool) {
        let mut found = Vec::new();
        self.relations(source, &mut found);
        let hidden = found.iter().any(|relation| relation.hidden);
        let listed = self.listed(source).into_iter();
        (listed.map(|listed| listed.column).collect(), hidden)
    }

    /// The columns of a `FROM` item in the order of `*`: the keys of a `USING`
    /// join, then the other columns of its left and of its right side.
    fn listed(&self, source: &QuerySource) -> Vec<Listed> {
        let QuerySource::Join {
            left, right, using, ..
        } = source
        else {
            let mut relations = Vec::new();
            self.relations(source, &mut relations);
            return relations.into_iter().flat_map(listed_columns).collect();
        };
        let left = self.listed(left);
        let right = self.listed(right);
        let common = left
            .iter()
            .filter(|item| {
                let mut right = right.iter();
                using.natural && right.any(|other| other.column.name == item.column.name)
            })
            .map(|item| item.column.name.clone())
            .collect::<Vec<_>>();
        let position = |listed: &Listed| {
            using
                .names()
                .position(|key| listed.column.is_named(key))
                .or_else(|| common.iter().position(|name| *name == listed.column.name))
        };
        let (mut keys, others): (Vec<_>, Vec<_>) = left
            .into_iter()
            .partition(|listed| position(listed).is_some());
        keys.sort_by_key(position);
        for listed in &mut keys {
            listed.key = true;
        }
        keys.into_iter()
            .chain(others)
            .chain(
                right
                    .into_iter()
                    .filter(|listed| position(listed).is_none()),
            )
            .collect()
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
                            renamed: false,
                        }
                    });
            }
            QuerySource::Cte(name) => {
                return self.with_query(name).unwrap_or_else(|| Relation {
                    qualifier: crate::sql::cte_identity::qualifier(name),
                    columns: Vec::new(),
                    hidden: false,
                    produced: false,
                    renamed: false,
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
            QuerySource::Subquery { alias, select, .. } => {
                (alias_name(alias), self.output(select, true))
            }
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
                let columns = values::names(rows).enumerate().map(|(index, name)| Column {
                    untyped: rows
                        .iter()
                        .all(|row| matches!(row.get(index), Some(Expr::Null))),
                    ..Column::new(name, None)
                });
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
            renamed: is_produced(source)
                || matches!(source, QuerySource::Aliased { column_aliases, .. }
                    if !column_aliases.is_empty()),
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
            .map_or_else(|| (Vec::new(), false), |view| earlier.output(&view, true));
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
            renamed: false,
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
        let hidden = self
            .catalog
            .get_schema(&name)
            .is_some_and(|schema| !schema.declares_id());
        let columns = fields
            .into_iter()
            .map(|field| Column::new(field.name, Some(field.data_type)));
        (columns.collect(), hidden)
    }

    /// What `read` finds with the `WITH` queries of `select` in view.
    pub(super) fn within<T>(
        &self,
        select: &SelectStatement,
        read: impl FnOnce(Sources<'_>) -> T,
    ) -> T {
        let ctes = [self.ctes, select.ctes.as_slice()].concat();
        read(Sources {
            ctes: &ctes,
            ..*self
        })
    }

    /// The relations that `select` reads.
    pub(super) fn selected(&self, select: &SelectStatement) -> Vec<Relation> {
        let mut relations = Vec::new();
        self.within(select, |sources| {
            sources.relations(&select.source, &mut relations);
        });
        relations
    }

    /// The relations that a qualified `*` of `select` can name.
    fn starred_sides(&self, select: &SelectStatement) -> Vec<Relation> {
        let mut relations = Vec::new();
        self.within(select, |sources| {
            sources.sides(&select.source, &mut relations);
        });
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
        let relations = self.starred_sides(select);
        let mut spelled = false;
        let mut projection = Vec::with_capacity(select.projection.len());
        for item in std::mem::take(&mut select.projection) {
            // The JOIN USING binder expands this star from the merged key
            // expressions, including a cast of the preserved left value.
            // Spelling it here would use the type of the left input alone.
            if matches!(item, SelectItem::Wildcard) && joins_by_key(&select.source) {
                projection.push(item);
                continue;
            }
            let columns = match starred(&item, &relations) {
                None => {
                    projection.push(item);
                    continue;
                }
                Some(_) if matches!(item, SelectItem::Wildcard) => self.all(select),
                Some(covered) => covered
                    .into_iter()
                    .cloned()
                    .flat_map(listed_columns)
                    .collect(),
            };
            spelled = true;
            projection.extend(columns.iter().map(|column| column.item(&columns)));
        }
        select.projection = projection;
        spelled
    }

    /// The columns that a bare `*` of `select` stands for.
    fn all(&self, select: &SelectStatement) -> Vec<Listed> {
        self.within(select, |sources| sources.listed(&select.source))
    }

    /// The columns that `select` returns, and whether a `*` of it passes a row
    /// identity on. A `NULL` that it lists itself is untyped only if `listed`:
    /// that of an assigned query can take the type of its column.
    pub(super) fn output(&self, select: &SelectStatement, listed: bool) -> (Vec<Column>, bool) {
        let relations = self.selected(select);
        let mut columns = Vec::new();
        let mut hidden = false;
        for item in &select.projection {
            match item {
                SelectItem::Wildcard => {
                    hidden |= relations.iter().any(|relation| relation.hidden);
                    columns.extend(self.all(select).into_iter().map(|listed| listed.column));
                }
                SelectItem::Column { name, alias: None }
                    if ColumnIdentifierPath::is_qualified_wildcard(name) =>
                {
                    let sides = self.starred_sides(select);
                    if let Some(read) = window_star(name, &sides) {
                        hidden |= sides.iter().any(|relation| relation.hidden);
                        columns.extend(read);
                        continue;
                    }
                    let starred = named(&sides, name);
                    hidden |= starred.iter().any(|relation| relation.hidden);
                    columns.extend(
                        starred
                            .into_iter()
                            .flat_map(|relation| relation.columns.iter().cloned()),
                    );
                }
                SelectItem::Column { name, .. } => {
                    let read = column_named(name, &relations);
                    columns.push(Column {
                        name: label(item),
                        data_type: read.and_then(|column| column.data_type.clone()),
                        untyped: read.is_some_and(|column| column.untyped),
                    });
                }
                SelectItem::Expr { expr, .. } => columns.push(Column {
                    untyped: match expr {
                        Expr::Null => listed,
                        expr => self.within(select, |sources| sources.is_untyped(expr, &relations)),
                    },
                    ..Column::new(label(item), None)
                }),
                SelectItem::Function { .. } | SelectItem::WindowFunction { .. } => {
                    columns.push(Column::new(label(item), None));
                }
            }
        }
        if let Some(set) = select
            .set
            .as_ref()
            .filter(|_| columns.iter().any(|column| column.untyped))
        {
            let (right, _) = self.within(select, |sources| sources.output(&set.right, listed));
            for (column, right) in columns.iter_mut().zip(right) {
                column.untyped &= right.untyped;
            }
        }
        (columns, hidden)
    }

    /// Whether `expr` is only a `NULL` that nothing gives a type.
    pub(super) fn is_untyped(&self, expr: &Expr, relations: &[Relation]) -> bool {
        match expr {
            Expr::Null => true,
            Expr::Column(name) => {
                column_named(name, relations).is_some_and(|column| column.untyped)
            }
            Expr::Subquery(subquery) if matches!(subquery.kind, SubqueryKind::Scalar) => {
                cte_bodies::select_view(&subquery.query).is_some_and(|query| {
                    let (columns, _) = self.output(&query, true);
                    columns.first().is_some_and(|column| column.untyped)
                })
            }
            _ => false,
        }
    }
}

/// The columns that the `*` in `name` reads out of the derived table for window
/// functions (`cassie_sql::window_rows`), if it is such a `*`.
fn window_star(name: &str, relations: &[Relation]) -> Option<Vec<Column>> {
    let [relation] = relations else {
        return None;
    };
    let names = relation.columns.iter().map(|column| column.name.as_str());
    let range = cassie_sql::window_rows::star_range(name, names)?;
    Some(relation.columns[range].to_vec())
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

fn listed_columns(relation: Relation) -> impl Iterator<Item = Listed> {
    let Relation {
        qualifier, columns, ..
    } = relation;
    columns.into_iter().map(move |column| Listed {
        qualifier: qualifier.clone(),
        column,
        key: false,
    })
}

/// The relations whose columns a `*` item stands for, where it would pass on a
/// row identity and all of them are known.
fn starred<'r>(item: &SelectItem, relations: &'r [Relation]) -> Option<Vec<&'r Relation>> {
    let covered: Vec<_> = match item {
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
    (known && covered.iter().any(|relation| relation.hidden)).then_some(covered)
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
pub(super) fn type_of(name: &str, relations: &[Relation]) -> Option<DataType> {
    column_named(name, relations).and_then(|column| column.data_type.clone())
}

/// The column that `name` reads from `relations`.
fn column_named<'r>(name: &str, relations: &'r [Relation]) -> Option<&'r Column> {
    named(relations, name)
        .into_iter()
        .flat_map(|relation| &relation.columns)
        .find(|column| column.is_named(name))
}
