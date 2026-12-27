//! The names each clause of a data-changing statement can read.
//!
//! A joined row also holds every column under its bare name, so a qualified name
//! that its relation does not have would read a column of another relation, and
//! an unknown name would read NULL. Both are refused here, in every clause and
//! in the subqueries of each.

use super::super::{
    resolve_relation_path, virtual_views, BindingContext, Catalog, CollectionSchema, Expr,
    SelectItem,
};
use super::ambiguity;
use super::mutations::{collection_qualifier, names_cte, relation_key, JoinedScope};
use crate::sql::ast::{
    ArraySubscript, CommonTableExpression, CteQuery, DeleteStatement, IdentifierPath, MergeAction,
    MergeMatch, MergeStatement, MutationSourceField, ParsedStatement, QuerySource, QueryStatement,
    ReturningAliases, RowSubqueryAssignment, SelectStatement, UpdateStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::{is_identity_reference, is_row_identity_column};
use crate::types::DataType;
use cassie_runtime::CassieError;
use std::collections::HashSet;

/// One relation of a write.
pub(super) struct Relation {
    /// A single-column function supplies its value under its relation name.
    function: bool,
    /// The qualifiers that name it.
    names: Vec<String>,
    /// Its columns, as they are stored.
    columns: Vec<String>,
    /// Stored relations can expose `_id`. Only a target without a declared
    /// `id` also admits the legacy alias.
    identity: Option<Identity>,
}

#[derive(Clone, Copy)]
enum Identity {
    Explicit,
    WithLegacyAlias,
}

impl Relation {
    fn declares(&self, column: &ColumnIdentifierPath) -> bool {
        self.columns
            .iter()
            .any(|name| column.matches_field_name(name))
    }

    /// Whether two of its columns have the name `column`, as those of a derived
    /// table can.
    fn repeats(&self, column: &ColumnIdentifierPath) -> bool {
        self.columns
            .iter()
            .filter(|name| column.matches_field_name(name))
            .nth(1)
            .is_some()
    }

    /// Whether some name stands for two of its columns.
    fn has_repeats(&self) -> bool {
        let mut names = self.columns.iter();
        let mut seen = HashSet::new();
        !names.all(|name| seen.insert(name))
    }

    /// Whether `column` is the hidden row identity of a stored table.
    fn identifies(&self, column: &ColumnIdentifierPath) -> bool {
        let name = column.field_lookup_key();
        match self.identity {
            Some(Identity::Explicit) => is_row_identity_column(&name),
            Some(Identity::WithLegacyAlias) => is_identity_reference(&name, false),
            None => false,
        }
    }
}

/// A statement whose names are read.
pub(super) enum Write<'a> {
    Update(&'a mut UpdateStatement),
    Delete(&'a mut DeleteStatement),
    Merge(&'a mut MergeStatement),
}

/// The rows a clause reads.
#[derive(Clone, Copy)]
enum Reach {
    /// A target row and a source row.
    Joined,
    /// `WHEN NOT MATCHED BY SOURCE`.
    Target,
    /// `WHEN NOT MATCHED [BY TARGET]`.
    Source,
    /// `RETURNING`, which also names the row images.
    Returning,
}

impl Reach {
    const fn sees_target(self) -> bool {
        !matches!(self, Self::Source)
    }

    const fn sees_sources(self) -> bool {
        !matches!(self, Self::Target)
    }
}

/// The `FROM` list of a subquery, with the `WITH` queries that it sees.
struct Level<'a> {
    source: QuerySource,
    relations: ambiguity::Relations<'a>,
}

/// One column reference of a write.
struct Reference<'a> {
    name: &'a mut String,
    reach: Reach,
    /// The `FROM` items of the subqueries around it.
    inner: &'a [String],
    /// Whether it is written in a subquery.
    nested: bool,
    /// The subqueries around it, as far as the walk keeps them.
    levels: &'a [Level<'a>],
}

impl Reference<'_> {
    /// Whether a subquery around it has a column of the bare name `column`.
    fn is_inner(&self, column: &ColumnIdentifierPath) -> bool {
        let name = column.lookup_key();
        self.levels
            .iter()
            .any(|level| level.relations.declares(&level.source, &name))
    }
}

type Visit<'v> = dyn FnMut(&mut Reference<'_>) -> Result<(), CassieError> + 'v;

struct Walker<'w, 'v, 'a> {
    reach: Reach,
    inner: Vec<String>,
    depth: usize,
    /// The `WITH` queries in scope, where the walk keeps the subqueries.
    queries: Option<ambiguity::Relations<'a>>,
    levels: Vec<Level<'a>>,
    visit: &'w mut Visit<'v>,
}

impl Walker<'_, '_, '_> {
    fn write(&mut self, write: Write<'_>) -> Result<(), CassieError> {
        match write {
            Write::Update(statement) => {
                self.assignments(&mut statement.assignments, &mut statement.row_subqueries)?;
                for target in &mut statement.array_targets {
                    for subscript in &mut target.subscripts {
                        self.subscript(subscript)?;
                    }
                }
                self.optional(statement.filter.as_mut())?;
                self.returning(&mut statement.returning)
            }
            Write::Delete(statement) => {
                self.optional(statement.filter.as_mut())?;
                self.returning(&mut statement.returning)
            }
            Write::Merge(statement) => self.merge(statement),
        }
    }

    fn merge(&mut self, statement: &mut MergeStatement) -> Result<(), CassieError> {
        self.expr(&mut statement.on)?;
        for clause in &mut statement.clauses {
            self.reach = match clause.kind {
                MergeMatch::Matched => Reach::Joined,
                MergeMatch::NotMatchedBySource => Reach::Target,
                MergeMatch::NotMatchedByTarget => Reach::Source,
            };
            self.optional(clause.condition.as_mut())?;
            match &mut clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => self.assignments(assignments, row_subqueries)?,
                MergeAction::Insert { values, .. } => {
                    for value in values.iter_mut().flatten() {
                        self.expr(value)?;
                    }
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        self.returning(&mut statement.returning)
    }

    fn assignments(
        &mut self,
        assignments: &mut [(String, Expr)],
        row_subqueries: &mut [RowSubqueryAssignment],
    ) -> Result<(), CassieError> {
        for (_, value) in assignments {
            self.expr(value)?;
        }
        for assignment in row_subqueries {
            self.query(&mut assignment.query)?;
        }
        Ok(())
    }

    fn returning(&mut self, returning: &mut [SelectItem]) -> Result<(), CassieError> {
        self.reach = Reach::Returning;
        for item in returning {
            self.item(item)?;
        }
        Ok(())
    }

    fn name(&mut self, name: &mut String) -> Result<(), CassieError> {
        (self.visit)(&mut Reference {
            name,
            reach: self.reach,
            inner: &self.inner,
            nested: self.depth > 0,
            levels: &self.levels,
        })
    }

    fn expr(&mut self, expr: &mut Expr) -> Result<(), CassieError> {
        if let Expr::Column(name) = expr {
            return self.name(name);
        }
        if let Some(statement) = expr.subquery_statement_mut() {
            self.query(statement)?;
        }
        expr.try_visit_children_mut(|child| self.expr(child))
    }

    fn optional(&mut self, expr: Option<&mut Expr>) -> Result<(), CassieError> {
        expr.map_or(Ok(()), |expr| self.expr(expr))
    }

    fn subscript(&mut self, subscript: &mut ArraySubscript) -> Result<(), CassieError> {
        match subscript {
            ArraySubscript::Index(index) => self.expr(index),
            ArraySubscript::Slice { lower, upper } => {
                self.optional(lower.as_mut())?;
                self.optional(upper.as_mut())
            }
        }
    }

    fn item(&mut self, item: &mut SelectItem) -> Result<(), CassieError> {
        match item {
            SelectItem::Wildcard => Ok(()),
            SelectItem::Column { name, .. } => self.name(name),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    self.expr(expr)?;
                }
                Ok(())
            }
            SelectItem::Expr { expr, .. } => self.expr(expr),
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    self.expr(expr)?;
                }
                Ok(())
            }
        }
    }

    fn query(&mut self, statement: &mut ParsedStatement) -> Result<(), CassieError> {
        match &mut statement.statement {
            QueryStatement::Select(select) => self.nested(select),
            _ => Ok(()),
        }
    }

    fn nested(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        self.depth += 1;
        let walked = self.select(select);
        self.depth -= 1;
        walked
    }

    fn select(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        let queries = self.queries.as_ref();
        let queries = queries.map(|queries| queries.within(&select.ctes));
        let around = std::mem::replace(&mut self.queries, queries);
        let walked = self.parts(select);
        self.queries = around;
        walked
    }

    fn parts(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        for cte in &mut select.ctes {
            match &mut cte.query {
                CteQuery::Simple(query) => self.query(query)?,
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.query(base)?;
                    self.query(recursive)?;
                }
            }
        }
        let around = self.inner.len();
        relation_names(&select.source, &mut self.inner);
        let level = self.levels.len();
        self.levels
            .extend(self.queries.clone().map(|relations| Level {
                source: select.source.clone(),
                relations,
            }));
        let walked = self.clauses(select);
        self.levels.truncate(level);
        self.inner.truncate(around);
        walked?;
        select
            .set
            .as_mut()
            .map_or(Ok(()), |set| self.select(&mut set.right))
    }

    fn clauses(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        self.source(&mut select.source)?;
        for item in &mut select.projection {
            self.item(item)?;
        }
        for expr in select
            .distinct_on
            .iter_mut()
            .chain(&mut select.filter)
            .chain(&mut select.group_by)
            .chain(&mut select.having)
            .chain(select.order.iter_mut().map(|order| &mut order.expr))
            .chain(&mut select.limit)
            .chain(&mut select.offset)
        {
            self.expr(expr)?;
        }
        Ok(())
    }

    fn source(&mut self, source: &mut QuerySource) -> Result<(), CassieError> {
        match source {
            QuerySource::Values { rows } => {
                for expr in rows.iter_mut().flatten() {
                    self.expr(expr)?;
                }
                Ok(())
            }
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.expr(rate)?;
                self.optional(repeatable.as_mut())?;
                self.source(source)
            }
            QuerySource::Aliased { source, .. } => self.source(source),
            QuerySource::TableFunction { function, .. } => {
                for expr in function.expressions_mut() {
                    self.expr(expr)?;
                }
                Ok(())
            }
            QuerySource::Subquery {
                select, lateral, ..
            } => {
                // Only a lateral one sees the `FROM` list that it is part of.
                let list = if *lateral { None } else { self.levels.pop() };
                let walked = self.nested(select);
                self.levels.extend(list);
                walked
            }
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.source(left)?;
                self.source(right)?;
                self.expr(on)
            }
            QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => Ok(()),
        }
    }
}

/// Visits each reference of `write`. With `queries`, the `WITH` queries of the
/// write, a reference also tells what the subqueries around it declare.
fn walk(
    write: Write<'_>,
    queries: Option<ambiguity::Relations<'_>>,
    visit: &mut Visit<'_>,
) -> Result<(), CassieError> {
    Walker {
        reach: Reach::Joined,
        inner: Vec::new(),
        depth: 0,
        queries,
        levels: Vec::new(),
        visit,
    }
    .write(write)
}

/// Whether `RETURNING`, with its subqueries, has a name that `wanted` accepts.
pub(super) fn returning_has(returning: &[SelectItem], wanted: impl Fn(&str) -> bool) -> bool {
    let mut found = false;
    let mut visit = |reference: &mut Reference<'_>| {
        found |= wanted(reference.name);
        Ok(())
    };
    let mut walker = Walker {
        reach: Reach::Returning,
        inner: Vec::new(),
        depth: 0,
        queries: None,
        levels: Vec::new(),
        visit: &mut visit,
    };
    // The walk can change names, so it gets a copy.
    walker.returning(&mut returning.to_vec()).is_ok() && found
}

/// The key that qualifies the columns of the relation `name`.
fn key(name: &str) -> String {
    if name.starts_with('"') {
        ColumnIdentifierPath::reference_field_key(name)
    } else {
        crate::catalog::canonical_identifier_component(name)
    }
}

/// The qualifiers of a stored table that no alias hides: its name, alone and
/// after its schema and database, each part as it is spelled.
pub(in crate::sql::binder) fn table_names(table: &str) -> Vec<String> {
    let parts = crate::catalog::split_identifier_path(table)
        .unwrap_or_else(|_| vec![table.to_string()])
        .iter()
        .map(|part| crate::catalog::canonical_identifier_component(part))
        .collect::<Vec<_>>();
    (0..parts.len())
        .rev()
        .map(|start| parts[start..].join("."))
        .collect()
}

/// The qualifiers that the `FROM` items of a subquery define.
pub(super) fn relation_names(source: &QuerySource, names: &mut Vec<String>) {
    match source {
        QuerySource::Collection(name) => names.extend(table_names(name)),
        QuerySource::Cte(name)
        | QuerySource::TableFunction { name, .. }
        | QuerySource::Aliased { alias: name, .. }
        | QuerySource::Subquery { alias: name, .. } => names.push(key(name)),
        QuerySource::TableSample { source, .. } => relation_names(source, names),
        QuerySource::Join { left, right, .. } => {
            relation_names(left, names);
            relation_names(right, names);
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

/// The qualifier of a reference, spelled as the keys of relations are.
pub(in crate::sql::binder) fn qualifier(column: &ColumnIdentifierPath) -> Option<String> {
    let written = column.namespace_key();
    written
        .strip_suffix(&column.field_lookup_key())
        .and_then(|prefix| prefix.strip_suffix('.'))
        .map(str::to_string)
}

/// The full name of the table or view that `name` means, unless it names a
/// `WITH` query.
fn found_relation(
    name: &IdentifierPath,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<String> {
    if names_cte(ctes, name) {
        return None;
    }
    resolve_relation_path(name, catalog, context).ok()
}

/// A stored table that `name` means, unless it names a `WITH` query.
fn stored_table(
    name: &IdentifierPath,
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<(String, CollectionSchema)> {
    let resolved = found_relation(name, ctes, catalog, context)?;
    if virtual_views::schema(&resolved).is_some()
        || catalog.get_view(&resolved).is_some()
        || catalog.is_materialized_projection(&resolved)
    {
        return None;
    }
    let schema = catalog.get_schema(&resolved)?;
    Some((resolved, schema))
}

/// The target of a write as its clauses name it.
pub(super) fn target(table: &str, alias: Option<&str>, schema: &CollectionSchema) -> Relation {
    let own = key(&crate::catalog::local_name(table));
    let names = match alias.map(key).filter(|alias| *alias != own) {
        Some(alias) => vec![alias],
        None => table_names(table),
    };
    Relation {
        function: false,
        names,
        columns: schema
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect(),
        identity: Some(if schema.declares_id() {
            Identity::Explicit
        } else {
            Identity::WithLegacyAlias
        }),
    }
}

/// A write source exposes only the explicitly named physical identity, never
/// the legacy `id` fallback. A declared `id` arrives with the other columns.
pub(super) fn identity_references(write: Write<'_>) -> Result<Vec<(String, String)>, CassieError> {
    let mut found = Vec::new();
    walk(write, None, &mut |reference| {
        let Ok(column) = ColumnIdentifierPath::parse(reference.name) else {
            return Ok(());
        };
        let field = column.field_lookup_key();
        if let Some(qualifier) = qualifier(&column) {
            if is_row_identity_column(&field) && !reference.inner.contains(&qualifier) {
                found.push((qualifier, field));
            }
        }
        Ok(())
    })?;
    Ok(found)
}

/// The items of a write's source: the qualifiers that mean each, the first
/// being that of its columns, and whether it is a stored table.
fn source_relations(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    (catalog, context): (&Catalog, &BindingContext),
    relations: &mut Vec<Relation>,
) {
    let scope = (catalog, context);
    let (names, identity) = match source {
        QuerySource::Join { left, right, .. } => {
            source_relations(left, ctes, scope, relations);
            source_relations(right, ctes, scope, relations);
            return;
        }
        QuerySource::TableSample { source, .. } => {
            source_relations(source, ctes, scope, relations);
            return;
        }
        QuerySource::Aliased { source, alias, .. } => {
            let mut inner = source.as_ref();
            while let QuerySource::TableSample { source, .. } = inner {
                inner = source.as_ref();
            }
            let table = match inner {
                QuerySource::Collection(name) => stored_table(name, ctes, catalog, context),
                _ => None,
            };
            (vec![relation_key(alias)], table.map(|_| Identity::Explicit))
        }
        QuerySource::Collection(name) => {
            let local = crate::catalog::local_name(name);
            let mut names = vec![
                relation_key(&collection_qualifier(name, ctes)),
                crate::catalog::canonical_identifier_component(&local),
            ];
            if let Some(resolved) = found_relation(name, ctes, catalog, context) {
                names.extend(table_names(&resolved));
            }
            let table = stored_table(name, ctes, catalog, context);
            (names, table.map(|_| Identity::Explicit))
        }
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            let exact = crate::catalog::canonical_identifier_component(name);
            (vec![relation_key(name), exact], None)
        }
        QuerySource::Subquery { alias, .. } => (vec![relation_key(alias)], None),
        QuerySource::Values { .. } | QuerySource::SingleRow => return,
    };
    relations.push(Relation {
        function: super::source_rows::is_function(source),
        names,
        columns: Vec::new(),
        identity,
    });
}

/// The stored spelling of a column name that may be quoted as SQL writes it.
pub(in crate::sql::binder) fn stored_spelling(name: &str) -> String {
    name.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or_else(|| name.to_string(), |rest| rest.replace("\"\"", "\""))
}

/// The relations of a write's `FROM` or `USING` source, from its bound `fields`.
/// Each row identity of a stored table that `wanted` names becomes a hidden
/// source column.
pub(super) fn sources(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    fields: &mut Vec<MutationSourceField>,
    wanted: &[(String, String)],
    scope: (&Catalog, &BindingContext),
) -> Vec<Relation> {
    let mut relations = Vec::new();
    source_relations(source, ctes, scope, &mut relations);
    for relation in &mut relations {
        relation.columns = fields
            .iter()
            .filter(|field| field.qualifier == relation.names[0])
            .map(|field| stored_spelling(&field.column))
            .collect();
    }
    for (qualifier, column) in wanted {
        let Some(relation) = relations
            .iter()
            .find(|relation| relation.names.contains(qualifier) && relation.identity.is_some())
        else {
            continue;
        };
        let qualifier = &relation.names[0];
        if fields
            .iter()
            .any(|field| field.qualifier == *qualifier && field.column == *column)
        {
            continue;
        }
        fields.push(MutationSourceField {
            qualifier: qualifier.clone(),
            column: column.clone(),
            data_type: DataType::Text,
            hidden: true,
        });
    }
    relations
}

/// The relations of a write, for checking its names.
struct Relations<'a> {
    target: Relation,
    sources: &'a [Relation],
    images: Vec<Relation>,
}

impl Relations<'_> {
    fn visible(&self, reach: Reach) -> impl Iterator<Item = &Relation> {
        let images = matches!(reach, Reach::Returning).then_some(&self.images);
        self.joined(reach).chain(images.into_iter().flatten())
    }

    /// The target and the sources, as far as the clause sees them.
    fn joined(&self, reach: Reach) -> impl Iterator<Item = &Relation> {
        reach
            .sees_target()
            .then_some(&self.target)
            .into_iter()
            .chain(self.sources.iter().filter(move |_| reach.sees_sources()))
    }

    /// Whether a relation the clause does not see has this qualifier.
    fn unseen(&self, reach: Reach, qualifier: &str) -> bool {
        let named = |relation: &Relation| relation.names.iter().any(|name| name == qualifier);
        (!reach.sees_target() && named(&self.target))
            || (!reach.sees_sources() && self.sources.iter().any(named))
    }

    /// Refuses a name that its clause cannot read.
    fn admit(&self, reference: &Reference<'_>) -> Result<(), CassieError> {
        let name = reference.name.as_str();
        if name == "*" || crate::sql::projection_slot::ProjectionSlot::parse(name).is_some() {
            return Ok(());
        }
        let Ok(column) = ColumnIdentifierPath::parse(name) else {
            return Ok(());
        };
        let unknown = || CassieError::UndefinedColumn(name.to_string());
        let ambiguous = || CassieError::AmbiguousColumn(name.to_string());
        let Some(qualifier) = qualifier(&column) else {
            let repeated = self
                .visible(reference.reach)
                .any(|relation| relation.repeats(&column));
            // A subquery reads its own relations first.
            if repeated && !reference.is_inner(&column) {
                return Err(ambiguous());
            }
            // Running it refuses a name that no relation has.
            if reference.nested {
                return Ok(());
            }
            // A name that Cassie wrote is known.
            let found = name.starts_with("__cassie")
                || self
                    .visible(reference.reach)
                    .any(|relation| relation.declares(&column))
                || (reference.reach.sees_target() && self.target.identifies(&column));
            return found.then_some(()).ok_or_else(unknown);
        };
        if reference.inner.contains(&qualifier) {
            return Ok(());
        }
        let mut named = self
            .visible(reference.reach)
            .filter(|relation| relation.names.contains(&qualifier))
            .peekable();
        if named.peek().is_some() {
            if ColumnIdentifierPath::is_qualified_wildcard(name) {
                return Ok(());
            }
            let relation = named
                .find(|relation| relation.declares(&column) || relation.identifies(&column))
                .ok_or_else(unknown)?;
            return if relation.repeats(&column) {
                Err(ambiguous())
            } else {
                Ok(())
            };
        }
        let problem = if self.unseen(reference.reach, &qualifier) {
            "invalid reference to"
        } else if reference.nested
            && !self.visible(reference.reach).any(|relation| {
                relation.names.iter().any(|name| {
                    let parts = crate::catalog::split_identifier_path(name);
                    let written = crate::catalog::split_identifier_path(&qualifier);
                    matches!((parts, written), (Ok(parts), Ok(written))
                    if parts.len() == written.len()
                        && parts.iter().zip(&written).all(|(a, b)| a.eq_ignore_ascii_case(b)))
                })
            })
        {
            // A different relation may belong to the subquery. A case-only
            // spelling mismatch with the target cannot bind to that target.
            return Ok(());
        } else {
            "missing"
        };
        Err(cassie_runtime::DiagnosticError::new(
            "42P01",
            format!(
                "{problem} FROM-clause entry for table \"{}\"",
                qualifier.trim_matches('"')
            ),
        )
        .into())
    }

    fn function_value(&self, reference: &Reference<'_>) -> Option<String> {
        if reference.nested {
            return None;
        }
        let column = ColumnIdentifierPath::parse(reference.name).ok()?;
        if column.is_qualified()
            || self
                .visible(reference.reach)
                .any(|relation| relation.declares(&column) || relation.identifies(&column))
        {
            return None;
        }
        let name = column.field_lookup_key();
        self.joined(reference.reach).find_map(|relation| {
            let [field] = relation.columns.as_slice() else {
                return None;
            };
            (relation.function && relation.names.contains(&name))
                .then(|| format!("{}.{field}", relation.names[0]))
        })
    }

    /// The key under which a joined row holds the column that a qualified name
    /// means. The row looks for any other spelling without its case and then by
    /// the column alone, which can be a column of another relation. A name that
    /// a relation of the subquery would capture stays as it is.
    fn row_key(&self, reference: &Reference<'_>) -> Option<String> {
        let column = ColumnIdentifierPath::parse(reference.name).ok()?;
        let qualifier = qualifier(&column)?;
        if reference.inner.contains(&qualifier) {
            return None;
        }
        let relation = self
            .joined(reference.reach)
            .filter(|relation| relation.names.contains(&qualifier))
            .find(|relation| relation.declares(&column) || relation.identifies(&column))?;
        let own = &relation.names[0];
        (!reference.inner.contains(own)).then(|| format!("{own}.{}", column.field_lookup_key()))
    }
}

/// The relations of a write to `target` that reads `sources`.
fn relations<'a>(
    target: Relation,
    sources: &'a [Relation],
    aliases: Option<&ReturningAliases>,
) -> Relations<'a> {
    let default_aliases = ReturningAliases::default();
    let aliases = aliases.unwrap_or(&default_aliases);
    let images = [&aliases.old, &aliases.new]
        .map(|alias| Relation {
            function: false,
            names: vec![crate::catalog::canonical_identifier_component(
                alias.trim_matches('"'),
            )],
            columns: target.columns.clone(),
            identity: target.identity,
        })
        .into();
    Relations {
        target,
        sources,
        images,
    }
}

/// Refuses a name that its clause cannot read: a column that the named
/// relation does not have with `42703`, and a relation that the clause does not
/// see with `42P01`. Spells each name that is left as the joined row does.
pub(super) fn resolve(
    write: Write<'_>,
    target: Relation,
    scope: &JoinedScope,
    aliases: Option<&ReturningAliases>,
    (catalog, context): (&Catalog, &BindingContext),
) -> Result<(), CassieError> {
    let relations = relations(target, &scope.sources, aliases);
    let has_repeats = scope.sources.iter().any(Relation::has_repeats);
    let queries =
        has_repeats.then(|| ambiguity::Relations::new(catalog, context).within(&scope.ctes));
    walk(write, queries, &mut |reference| {
        if let Some(value) = relations.function_value(reference) {
            *reference.name = value;
        }
        relations.admit(reference)?;
        if let Some(key) = relations.row_key(reference) {
            *reference.name = key;
        }
        Ok(())
    })
}

/// Refuses a name that a write of only its target cannot read. A relation that is
/// not a stored table is left to the binding that follows.
pub(super) fn check_target_only(
    write: Write<'_>,
    (catalog, context): (&Catalog, &BindingContext),
) -> Result<(), CassieError> {
    let (table, alias, aliases) = match &write {
        Write::Update(statement) => (
            statement.table.clone(),
            statement.alias.clone(),
            statement.returning_aliases.clone(),
        ),
        Write::Delete(statement) => (
            statement.table.clone(),
            statement.alias.clone(),
            statement.returning_aliases.clone(),
        ),
        Write::Merge(statement) => (
            statement.table.clone(),
            statement.alias.clone(),
            statement.returning_aliases.clone(),
        ),
    };
    let Some((resolved, schema)) = stored_table(&table, &[], catalog, context) else {
        return Ok(());
    };
    let target = target(&resolved, alias.as_deref(), &schema);
    let relations = relations(target, &[], aliases.as_ref());
    walk(write, None, &mut |reference| relations.admit(reference))
}

/// Refuses a name in `expression` that does not mean a column of `table`, as
/// `schema` describes it. `table` is named with its database and schema. The
/// hidden identity of a row is no column of the table: `_id`, and `id` where
/// the table does not declare it, are refused too.
pub(in crate::sql::binder) fn check_table_expression(
    expression: &mut Expr,
    table: &str,
    schema: &CollectionSchema,
) -> Result<(), CassieError> {
    let target = Relation {
        identity: None,
        ..target(table, None, schema)
    };
    let relations = relations(target, &[], None);
    let mut admit = |reference: &mut Reference<'_>| relations.admit(reference);
    let mut walker = Walker {
        reach: Reach::Target,
        inner: Vec::new(),
        depth: 0,
        queries: None,
        levels: Vec::new(),
        visit: &mut admit,
    };
    walker.expr(expression)
}
