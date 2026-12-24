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
use super::mutations::{collection_qualifier, names_cte, relation_key};
use crate::sql::ast::{
    ArraySubscript, CommonTableExpression, CteQuery, DeleteStatement, IdentifierPath, MergeAction,
    MergeMatch, MergeStatement, MutationSourceField, ParsedStatement, QuerySource, QueryStatement,
    ReturningAliases, RowSubqueryAssignment, SelectStatement, UpdateStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::is_identity_reference;
use crate::types::DataType;
use cassie_runtime::CassieError;

/// One relation of a write.
pub(super) struct Relation {
    /// The qualifiers that name it.
    names: Vec<String>,
    /// Its columns, as they are stored.
    columns: Vec<String>,
    /// For a stored table, whether it declares `id` itself.
    declares_id: Option<bool>,
}

impl Relation {
    fn declares(&self, column: &ColumnIdentifierPath) -> bool {
        self.columns
            .iter()
            .any(|name| column.matches_field_name(name.trim_matches('"')))
    }

    /// Whether `column` is the hidden row identity of a stored table.
    fn identifies(&self, column: &ColumnIdentifierPath) -> bool {
        self.declares_id
            .is_some_and(|declares| is_identity_reference(&column.field_lookup_key(), declares))
    }
}

/// A statement whose names are read.
#[derive(Clone, Copy)]
pub(super) enum Write<'a> {
    Update(&'a UpdateStatement),
    Delete(&'a DeleteStatement),
    Merge(&'a MergeStatement),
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

/// One column reference of a write.
struct Reference<'a> {
    name: &'a str,
    reach: Reach,
    /// The `FROM` items of the subqueries around it.
    inner: &'a [String],
    /// Whether it is written in a subquery.
    nested: bool,
}

type Visit<'v> = dyn FnMut(&Reference<'_>) -> Result<(), CassieError> + 'v;

struct Walker<'w, 'v> {
    reach: Reach,
    inner: Vec<String>,
    depth: usize,
    visit: &'w mut Visit<'v>,
}

impl Walker<'_, '_> {
    fn write(&mut self, write: Write<'_>) -> Result<(), CassieError> {
        match write {
            Write::Update(statement) => {
                self.assignments(&statement.assignments, &statement.row_subqueries)?;
                for target in &statement.array_targets {
                    for subscript in &target.subscripts {
                        self.subscript(subscript)?;
                    }
                }
                self.optional(statement.filter.as_ref())?;
                self.returning(&statement.returning)
            }
            Write::Delete(statement) => {
                self.optional(statement.filter.as_ref())?;
                self.returning(&statement.returning)
            }
            Write::Merge(statement) => self.merge(statement),
        }
    }

    fn merge(&mut self, statement: &MergeStatement) -> Result<(), CassieError> {
        self.expr(&statement.on)?;
        for clause in &statement.clauses {
            self.reach = match clause.kind {
                MergeMatch::Matched => Reach::Joined,
                MergeMatch::NotMatchedBySource => Reach::Target,
                MergeMatch::NotMatchedByTarget => Reach::Source,
            };
            self.optional(clause.condition.as_ref())?;
            match &clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => self.assignments(assignments, row_subqueries)?,
                MergeAction::Insert { values, .. } => {
                    for value in values.iter().flatten() {
                        self.expr(value)?;
                    }
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        self.returning(&statement.returning)
    }

    fn assignments(
        &mut self,
        assignments: &[(String, Expr)],
        row_subqueries: &[RowSubqueryAssignment],
    ) -> Result<(), CassieError> {
        for (_, value) in assignments {
            self.expr(value)?;
        }
        for assignment in row_subqueries {
            self.query(&assignment.query)?;
        }
        Ok(())
    }

    fn returning(&mut self, returning: &[SelectItem]) -> Result<(), CassieError> {
        self.reach = Reach::Returning;
        for item in returning {
            self.item(item)?;
        }
        Ok(())
    }

    fn name(&mut self, name: &str) -> Result<(), CassieError> {
        (self.visit)(&Reference {
            name,
            reach: self.reach,
            inner: &self.inner,
            nested: self.depth > 0,
        })
    }

    fn expr(&mut self, expr: &Expr) -> Result<(), CassieError> {
        if let Expr::Column(name) = expr {
            return self.name(name);
        }
        if let Some(statement) = expr.subquery_statement() {
            self.query(statement)?;
        }
        expr.try_visit_children(|child| self.expr(child))
    }

    fn optional(&mut self, expr: Option<&Expr>) -> Result<(), CassieError> {
        expr.map_or(Ok(()), |expr| self.expr(expr))
    }

    fn subscript(&mut self, subscript: &ArraySubscript) -> Result<(), CassieError> {
        match subscript {
            ArraySubscript::Index(index) => self.expr(index),
            ArraySubscript::Slice { lower, upper } => {
                self.optional(lower.as_ref())?;
                self.optional(upper.as_ref())
            }
        }
    }

    fn item(&mut self, item: &SelectItem) -> Result<(), CassieError> {
        match item {
            SelectItem::Wildcard => Ok(()),
            SelectItem::Column { name, .. } => self.name(name),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions() {
                    self.expr(expr)?;
                }
                Ok(())
            }
            SelectItem::Expr { expr, .. } => self.expr(expr),
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter()
                    .chain(function.filter.as_deref())
                    .chain(&function.partition_by)
                    .chain(function.order_by.iter().map(|order| &order.expr))
                {
                    self.expr(expr)?;
                }
                Ok(())
            }
        }
    }

    fn query(&mut self, statement: &ParsedStatement) -> Result<(), CassieError> {
        match &statement.statement {
            QueryStatement::Select(select) => self.nested(select),
            _ => Ok(()),
        }
    }

    fn nested(&mut self, select: &SelectStatement) -> Result<(), CassieError> {
        self.depth += 1;
        let walked = self.select(select);
        self.depth -= 1;
        walked
    }

    fn select(&mut self, select: &SelectStatement) -> Result<(), CassieError> {
        for cte in &select.ctes {
            match &cte.query {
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
        let walked = self.clauses(select);
        self.inner.truncate(around);
        walked?;
        select
            .set
            .as_ref()
            .map_or(Ok(()), |set| self.select(&set.right))
    }

    fn clauses(&mut self, select: &SelectStatement) -> Result<(), CassieError> {
        self.source(&select.source)?;
        for item in &select.projection {
            self.item(item)?;
        }
        for expr in select
            .distinct_on
            .iter()
            .chain(&select.filter)
            .chain(&select.group_by)
            .chain(&select.having)
            .chain(select.order.iter().map(|order| &order.expr))
            .chain(&select.limit)
            .chain(&select.offset)
        {
            self.expr(expr)?;
        }
        Ok(())
    }

    fn source(&mut self, source: &QuerySource) -> Result<(), CassieError> {
        match source {
            QuerySource::Values { rows } => {
                for expr in rows.iter().flatten() {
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
                self.optional(repeatable.as_ref())?;
                self.source(source)
            }
            QuerySource::Aliased { source, .. } => self.source(source),
            QuerySource::TableFunction { function, .. } => {
                for expr in function.expressions() {
                    self.expr(expr)?;
                }
                Ok(())
            }
            QuerySource::Subquery { select, .. } => self.nested(select),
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

fn walk(write: Write<'_>, visit: &mut Visit<'_>) -> Result<(), CassieError> {
    Walker {
        reach: Reach::Joined,
        inner: Vec::new(),
        depth: 0,
        visit,
    }
    .write(write)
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
fn table_names(table: &str) -> Vec<String> {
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
fn relation_names(source: &QuerySource, names: &mut Vec<String>) {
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
fn qualifier(column: &ColumnIdentifierPath) -> Option<String> {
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
        names,
        columns: schema
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect(),
        declares_id: Some(schema.declares_id()),
    }
}

/// The qualified references a write makes to a row identity.
pub(super) fn identity_references(write: Write<'_>) -> Result<Vec<(String, String)>, CassieError> {
    let mut found = Vec::new();
    walk(write, &mut |reference| {
        let Ok(column) = ColumnIdentifierPath::parse(reference.name) else {
            return Ok(());
        };
        let field = column.field_lookup_key();
        if let Some(qualifier) = qualifier(&column) {
            if is_identity_reference(&field, false) && !reference.inner.contains(&qualifier) {
                found.push((qualifier, field));
            }
        }
        Ok(())
    })?;
    Ok(found)
}

/// The items of a write's source: the qualifiers that mean each, the first
/// being that of its columns, and for a stored table whether it declares `id`.
fn source_relations(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    (catalog, context): (&Catalog, &BindingContext),
    relations: &mut Vec<Relation>,
) {
    let scope = (catalog, context);
    let (names, declares_id) = match source {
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
            let declares = table.map(|(_, schema)| schema.declares_id());
            (vec![relation_key(alias)], declares)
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
            (names, table.map(|(_, schema)| schema.declares_id()))
        }
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            let exact = crate::catalog::canonical_identifier_component(name);
            (vec![relation_key(name), exact], None)
        }
        QuerySource::Subquery { alias, .. } => (vec![relation_key(alias)], None),
        QuerySource::Values { .. } | QuerySource::SingleRow => return,
    };
    relations.push(Relation {
        names,
        columns: Vec::new(),
        declares_id,
    });
}

/// The stored spelling of a column name that may be quoted as SQL writes it.
fn stored_spelling(name: &str) -> String {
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
        let Some(relation) = relations.iter().find(|relation| {
            relation.names.contains(qualifier)
                && relation
                    .declares_id
                    .is_some_and(|declares| is_identity_reference(column, declares))
        }) else {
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
        reach
            .sees_target()
            .then_some(&self.target)
            .into_iter()
            .chain(self.sources.iter().filter(move |_| reach.sees_sources()))
            .chain(images.into_iter().flatten())
    }

    /// Whether a relation the clause does not see has this qualifier.
    fn unseen(&self, reach: Reach, qualifier: &str) -> bool {
        let named = |relation: &Relation| relation.names.iter().any(|name| name == qualifier);
        (!reach.sees_target() && named(&self.target))
            || (!reach.sees_sources() && self.sources.iter().any(named))
    }

    fn admit(&self, reference: &Reference<'_>) -> Result<(), CassieError> {
        let name = reference.name;
        if name == "*"
            || name.ends_with(".*")
            || name.starts_with("__cassie")
            || crate::sql::projection_slot::ProjectionSlot::parse(name).is_some()
        {
            return Ok(());
        }
        let Ok(column) = ColumnIdentifierPath::parse(name) else {
            return Ok(());
        };
        let unknown = || CassieError::UndefinedColumn(name.to_string());
        let Some(qualifier) = qualifier(&column) else {
            // A subquery reads its own relations first; running it refuses a
            // name that no relation has.
            let found = reference.nested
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
            return named
                .any(|relation| relation.declares(&column) || relation.identifies(&column))
                .then_some(())
                .ok_or_else(unknown);
        }
        let problem = if self.unseen(reference.reach, &qualifier) {
            "invalid reference to"
        } else if reference.nested {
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
}

/// Refuses a name that its clause cannot read: a column that the named
/// relation does not have with `42703`, and a relation that the clause does not
/// see with `42P01`.
pub(super) fn check(
    write: Write<'_>,
    target: Relation,
    sources: &[Relation],
    aliases: Option<&ReturningAliases>,
) -> Result<(), CassieError> {
    let default_aliases = ReturningAliases::default();
    let aliases = aliases.unwrap_or(&default_aliases);
    let images = [&aliases.old, &aliases.new]
        .map(|alias| Relation {
            names: vec![crate::catalog::canonical_identifier_component(
                alias.trim_matches('"'),
            )],
            columns: target.columns.clone(),
            declares_id: target.declares_id,
        })
        .into();
    let relations = Relations {
        target,
        sources,
        images,
    };
    walk(write, &mut |reference| relations.admit(reference))
}

/// [`check`] for a write that reads only its target. A relation that is not a
/// stored table is left to the binding that follows.
pub(super) fn check_target_only(
    write: Write<'_>,
    (catalog, context): (&Catalog, &BindingContext),
) -> Result<(), CassieError> {
    let (table, alias, aliases) = match write {
        Write::Update(statement) => (
            &statement.table,
            &statement.alias,
            &statement.returning_aliases,
        ),
        Write::Delete(statement) => (
            &statement.table,
            &statement.alias,
            &statement.returning_aliases,
        ),
        Write::Merge(statement) => (
            &statement.table,
            &statement.alias,
            &statement.returning_aliases,
        ),
    };
    let Some((resolved, schema)) = stored_table(table, &[], catalog, context) else {
        return Ok(());
    };
    let target = target(&resolved, alias.as_deref(), &schema);
    check(write, target, &[], aliases.as_ref())
}
