//! The full names that a write gives its relations.
//!
//! A clause of a write can name the target or a source table with its schema
//! and database, while the rest of binding knows each relation by its own name
//! or its alias. Such references take that name first. A source table that has
//! the target's name but is another table takes an alias of its own, and the
//! name written alone then means neither.
//!
//! This runs before every other pass of the binder, so all of them read the
//! names that binding knows.

use super::super::nested_qualifiers::{self, Rewrite};
use super::super::own_qualifier::collection_qualifiers;
use super::super::{resolve_relation_path, BindingContext, Catalog, SelectItem};
use super::mutations::target_qualifier;
use super::write_names;
use crate::sql::ast::{
    ArraySubscript, CommonTableExpression, CteQuery, DeleteStatement, IdentifierPath,
    InsertConflictAction, InsertStatement, MergeAction, MergeStatement, QuerySource,
    QueryStatement, UpdateStatement,
};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;

type Scope<'a> = (&'a Catalog, &'a BindingContext);

/// One way to name a table of the write in full.
struct Spelling {
    /// `schema.table` or `database.schema.table`.
    full: String,
    /// The table's own name, which a relation of a subquery can hide.
    local: String,
    /// The name that binding knows the table by.
    short: String,
    target: bool,
}

/// The name that the target shares with a source table of another schema.
struct Shared {
    name: String,
    /// The alias that the source table takes.
    source: String,
    /// A bare column of either table takes precedence over a whole row.
    has_column: bool,
}

#[derive(Default)]
struct Names {
    spellings: Vec<Spelling>,
    shared: Option<Shared>,
    /// The target's name, where its columns are read bare.
    bare: Option<String>,
    /// Whether the clause being read is the source of the write, which does not
    /// see the target.
    in_source: bool,
    /// The relations of the subqueries around a reference.
    inner: Vec<Vec<String>>,
}

impl Names {
    fn hidden(&self, local: &str) -> bool {
        self.inner
            .iter()
            .flatten()
            .any(|name| name.eq_ignore_ascii_case(local))
    }

    fn source(&mut self, source: &mut QuerySource) -> Result<(), CassieError> {
        self.in_source = true;
        let read = nested_qualifiers::source(source, self);
        self.in_source = false;
        read
    }

    /// Adds every full name of the table `resolved`, which binding knows as
    /// `short`.
    fn spell(&mut self, resolved: &str, short: &str, target: bool, scope: Scope<'_>) {
        let local = crate::catalog::local_name(resolved);
        self.spellings.extend(
            full_names(resolved, scope)
                .into_iter()
                .map(|full| Spelling {
                    full,
                    local: local.clone(),
                    short: short.to_string(),
                    target,
                }),
        );
    }
}

impl Rewrite for Names {
    fn enter(&mut self, source: &QuerySource) -> bool {
        let mut names = Vec::new();
        relation_names(source, &mut names);
        self.inner.push(names);
        true
    }

    fn leave(&mut self) {
        self.inner.pop();
    }

    fn rewrite(&mut self, name: &str) -> Result<Option<String>, CassieError> {
        let Some((qualifier, field)) = qualified(name) else {
            if !self.in_source
                && self.inner.is_empty()
                && self.shared.as_ref().is_some_and(|shared| {
                    !shared.has_column
                        && shared.name == ColumnIdentifierPath::reference_field_key(name)
                })
            {
                return Err(ambiguous_relation(name));
            }
            return Ok(None);
        };
        if let Some(shared) = self
            .shared
            .as_ref()
            .filter(|shared| shared.name == qualifier)
        {
            return if self.hidden(qualifier.trim_matches('"')) {
                Ok(None)
            } else if self.in_source {
                Ok(Some(format!("{}.{field}", shared.source)))
            } else {
                Err(ambiguous_relation(&qualifier))
            };
        }
        let top = self.inner.is_empty();
        let bare = self.bare.is_some() && top && field != "*";
        if let Some(spelling) = self
            .spellings
            .iter()
            .find(|spelling| spelling.full == qualifier && !(self.in_source && spelling.target))
        {
            return Ok(if self.hidden(&spelling.local) {
                None
            } else if bare && spelling.target {
                Some(field)
            } else {
                Some(format!("{}.{field}", spelling.short))
            });
        }
        match &self.bare {
            Some(own) if bare && *own == qualifier => Ok(Some(field)),
            // `ON CONFLICT` and `RETURNING` of an `INSERT` read no other table.
            Some(_) if top && is_full(&qualifier) => Err(cassie_runtime::DiagnosticError::new(
                "42P01",
                format!("missing FROM-clause entry for table \"{qualifier}\""),
            )
            .into()),
            _ => Ok(None),
        }
    }
}

fn ambiguous_relation(name: &str) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42P09",
        format!(
            "table reference \"{}\" is ambiguous",
            name.trim_matches('"')
        ),
    )
    .into()
}

/// Whether a statement has a reference that could take another name.
struct Detect {
    /// Only a name in full counts.
    full_only: bool,
    found: bool,
}

impl Rewrite for Detect {
    fn enter(&mut self, _source: &QuerySource) -> bool {
        true
    }

    fn rewrite(&mut self, name: &str) -> Result<Option<String>, CassieError> {
        let full_only = self.full_only;
        self.found |= qualified(name).is_some_and(|(qualifier, _)| {
            is_full(&qualifier) || (!full_only && qualifier != "excluded")
        });
        Ok(None)
    }
}

/// The qualifier and the column of a qualified reference.
fn qualified(name: &str) -> Option<(String, String)> {
    let column = ColumnIdentifierPath::parse(name).ok()?;
    let qualifier = write_names::qualifier(&column)?;
    Some((qualifier, column.field_lookup_key()))
}

fn is_full(qualifier: &str) -> bool {
    crate::catalog::split_identifier_path(qualifier).is_ok_and(|parts| parts.len() > 1)
}

/// The names of `resolved` with its schema, and with its database too.
fn full_names(resolved: &str, (catalog, context): Scope<'_>) -> Vec<String> {
    let canonical = crate::catalog::canonical_identifier_component;
    let mut names = write_names::table_names(resolved);
    names.retain(|name| is_full(name));
    if names.is_empty() {
        // A table stored under its bare name is in a schema of the search path.
        let Ok(path) = IdentifierPath::parse(resolved) else {
            return names;
        };
        let own = canonical(&crate::catalog::local_name(resolved));
        names = collection_qualifiers(&path, catalog, context)
            .iter()
            .filter_map(|name| {
                let mut parts = crate::catalog::split_identifier_path(name).ok()?;
                if parts.len() < 2 {
                    return None;
                }
                parts.pop();
                let mut spelled = parts.iter().map(|part| canonical(part)).collect::<Vec<_>>();
                spelled.push(own.clone());
                Some(spelled.join("."))
            })
            .collect();
    }
    let database = canonical(&context.database);
    let with_database = names
        .iter()
        .filter(|name| {
            crate::catalog::split_identifier_path(name).is_ok_and(|parts| parts.len() == 2)
        })
        .map(|name| format!("{database}.{name}"))
        .collect::<Vec<_>>();
    names.extend(with_database);
    names
}

/// The names of the relations of a `FROM`: the alias, or else the table's own.
fn relation_names(source: &QuerySource, names: &mut Vec<String>) {
    match source {
        QuerySource::Collection(name) => names.push(crate::catalog::local_name(name)),
        QuerySource::Cte(name)
        | QuerySource::TableFunction { name, .. }
        | QuerySource::Aliased { alias: name, .. }
        | QuerySource::Subquery { alias: name, .. } => {
            names.push(name.trim_matches('"').to_string());
        }
        QuerySource::TableSample { source, .. } => relation_names(source, names),
        QuerySource::Join { left, right, .. } => {
            relation_names(left, names);
            relation_names(right, names);
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => {}
    }
}

/// The table that a relation of the source reads without an alias.
fn table_of(source: &QuerySource) -> Option<&IdentifierPath> {
    match source {
        QuerySource::Collection(name) => Some(name),
        QuerySource::TableSample { source, .. } => table_of(source),
        _ => None,
    }
}

/// The relations of the source that read a table without an alias.
fn unaliased<'a>(source: &'a mut QuerySource, found: &mut Vec<&'a mut QuerySource>) {
    if table_of(source).is_some() {
        found.push(source);
    } else if let QuerySource::Join { left, right, .. } = source {
        unaliased(left, found);
        unaliased(right, found);
    }
}

/// The full names of the tables of a write. With `rename`, a source table that
/// has the target's name but is another table takes an alias. `with` holds the
/// names of the `WITH` queries that the source can read.
fn names_of(
    (table, alias): (&IdentifierPath, Option<&str>),
    source: Option<&mut QuerySource>,
    with: &[String],
    rename: bool,
    scope: Scope<'_>,
) -> Names {
    let (catalog, context) = scope;
    let mut names = Names::default();
    let Ok(target) = resolve_relation_path(table, catalog, context) else {
        return names;
    };
    let own = alias.map_or_else(
        || crate::catalog::local_name(&target),
        |alias| alias.trim_matches('"').to_string(),
    );
    let mut used = vec![own.clone()];
    let mut found = Vec::new();
    if let Some(source) = source {
        relation_names(source, &mut used);
        let mut leaves = Vec::new();
        unaliased(source, &mut leaves);
        for leaf in leaves {
            let Some(name) = table_of(leaf)
                .filter(|name| {
                    !crate::sql::cte_identity::reference_name(name)
                        .is_some_and(|local| with.iter().any(|query| query == local))
                })
                .cloned()
            else {
                continue;
            };
            let Ok(resolved) = resolve_relation_path(&name, catalog, context) else {
                continue;
            };
            let local = crate::catalog::local_name(&resolved);
            let canonical = crate::catalog::canonical_identifier_component(&local);
            if rename && alias.is_none() && local == own && resolved != target {
                let hidden = format!("cassie_joined_source_{}", found.len());
                let read = std::mem::replace(leaf, QuerySource::SingleRow);
                *leaf = QuerySource::Aliased {
                    source: Box::new(read),
                    alias: hidden.clone(),
                    column_aliases: Vec::new(),
                };
                if let Some(place) = used.iter().rposition(|name| *name == local) {
                    used[place].clone_from(&hidden);
                }
                names.shared = Some(Shared {
                    has_column: [&target, &resolved].iter().any(|table| {
                        catalog.get_schema(table).is_some_and(|schema| {
                            schema.fields.iter().any(|field| field.name == local)
                        })
                    }),
                    name: canonical,
                    source: hidden.clone(),
                });
                found.push((resolved, hidden.clone(), hidden));
            } else {
                found.push((resolved, local, canonical));
            }
        }
    }
    let alone = |name: &str| {
        used.iter()
            .filter(|used| used.eq_ignore_ascii_case(name))
            .count()
            == 1
    };
    if alias.is_none() && alone(&own) {
        names.spell(&target, &target_qualifier(&target, None), true, scope);
    }
    for (resolved, name, short) in &found {
        // Two relations of one name cannot both be known by it.
        if alone(name) {
            names.spell(resolved, short, false, scope);
        }
    }
    names
}

/// Whether a relation of `source` has the name of the target.
fn may_share(table: &IdentifierPath, source: &QuerySource) -> bool {
    let own = crate::catalog::local_name(table);
    let mut names = Vec::new();
    relation_names(source, &mut names);
    names.iter().any(|name| name.eq_ignore_ascii_case(&own))
}

fn exprs<'a>(
    exprs: impl IntoIterator<Item = &'a mut crate::sql::ast::Expr>,
    names: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    for expr in exprs {
        nested_qualifiers::expr(expr, names)?;
    }
    Ok(())
}

fn items(items: &mut [SelectItem], names: &mut dyn Rewrite) -> Result<(), CassieError> {
    for item in items.iter_mut() {
        if let SelectItem::Column { name, .. } = item {
            if let Some(renamed) = names.rewrite(name)? {
                *name = renamed;
            }
        }
    }
    exprs(nested_qualifiers::item_exprs(items), names)
}

fn update_clauses(
    statement: &mut UpdateStatement,
    names: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    exprs(
        statement.assignments.iter_mut().map(|(_, value)| value),
        names,
    )?;
    for target in &mut statement.array_targets {
        for subscript in &mut target.subscripts {
            match subscript {
                ArraySubscript::Index(index) => exprs([index], names)?,
                ArraySubscript::Slice { lower, upper } => {
                    exprs(lower.iter_mut().chain(upper.iter_mut()), names)?;
                }
            }
        }
    }
    for assignment in &mut statement.row_subqueries {
        nested_qualifiers::statement(&mut assignment.query, names)?;
    }
    exprs(statement.filter.as_mut(), names)?;
    items(&mut statement.returning, names)
}

fn delete_clauses(
    statement: &mut DeleteStatement,
    names: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    exprs(statement.filter.as_mut(), names)?;
    items(&mut statement.returning, names)
}

fn merge_clauses(
    statement: &mut MergeStatement,
    names: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    exprs([&mut statement.on], names)?;
    for clause in &mut statement.clauses {
        exprs(clause.condition.as_mut(), names)?;
        match &mut clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                exprs(assignments.iter_mut().map(|(_, value)| value), names)?;
                for assignment in row_subqueries {
                    nested_qualifiers::statement(&mut assignment.query, names)?;
                }
            }
            MergeAction::Insert { values, .. } => {
                exprs(values.iter_mut().flatten(), names)?;
            }
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    items(&mut statement.returning, names)
}

fn insert_clauses(
    statement: &mut InsertStatement,
    names: &mut dyn Rewrite,
) -> Result<(), CassieError> {
    if let Some(conflict) = statement.on_conflict.as_mut() {
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut conflict.action
        {
            exprs(assignments.iter_mut().map(|(_, value)| value), names)?;
            exprs(filter.as_mut(), names)?;
        }
        for assignment in &mut conflict.update_row_subqueries {
            nested_qualifiers::statement(&mut assignment.query, names)?;
        }
        exprs(conflict.target_predicate.as_mut(), names)?;
    }
    items(&mut statement.returning, names)
}

/// Gives every write of `statement` the names that binding knows its relations
/// by, also a write in a `WITH` query.
pub(in crate::sql::binder) fn prepare(
    statement: &mut QueryStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    prepare_within(statement, &mut Vec::new(), (catalog, context), &[])
}

/// `with` holds the names of the `WITH` queries around `statement`.
fn prepare_within(
    statement: &mut QueryStatement,
    with: &mut Vec<String>,
    scope: Scope<'_>,
    outer: &[&[CommonTableExpression]],
) -> Result<(), CassieError> {
    match statement {
        QueryStatement::Select(select) => queries(&mut select.ctes, with, scope, outer),
        QueryStatement::Explain(explain) => {
            prepare_within(&mut explain.statement.statement, with, scope, outer)
        }
        QueryStatement::Insert(statement) => {
            queries(&mut statement.ctes, with, scope, outer)?;
            check_conflict_ambiguity(statement, scope, outer)?;
            insert(statement, scope)
        }
        QueryStatement::Update(statement) => {
            queries(&mut statement.ctes, with, scope, outer)?;
            update(statement, with, scope)
        }
        QueryStatement::Delete(statement) => {
            queries(&mut statement.ctes, with, scope, outer)?;
            delete(statement, with, scope)
        }
        QueryStatement::Merge(statement) => {
            queries(&mut statement.ctes, with, scope, outer)?;
            merge(statement, with, scope)
        }
        _ => Ok(()),
    }
}

/// Prepares the writes of a `WITH` list and adds its names to `with`.
fn queries(
    ctes: &mut [CommonTableExpression],
    with: &mut Vec<String>,
    scope: Scope<'_>,
    outer: &[&[CommonTableExpression]],
) -> Result<(), CassieError> {
    for index in 0..ctes.len() {
        let (earlier, remaining) = ctes.split_at_mut(index);
        let cte = &mut remaining[0];
        let mut visible = outer.to_vec();
        visible.push(earlier);
        match &mut cte.query {
            CteQuery::Simple(query) => prepare_within(&mut query.statement, with, scope, &visible)?,
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                prepare_within(&mut base.statement, with, scope, &visible)?;
                prepare_within(&mut recursive.statement, with, scope, &visible)?;
            }
        }
        with.push(cte.name.clone());
    }
    Ok(())
}

fn update(
    statement: &mut UpdateStatement,
    with: &[String],
    scope: Scope<'_>,
) -> Result<(), CassieError> {
    let mut detected = Detect {
        full_only: true,
        found: statement
            .from
            .as_ref()
            .is_some_and(|from| may_share(&statement.table, &from.source)),
    };
    update_clauses(statement, &mut detected)?;
    if let Some(from) = statement.from.as_mut() {
        nested_qualifiers::source(&mut from.source, &mut detected)?;
    }
    if !detected.found {
        return Ok(());
    }
    let mut names = names_of(
        (&statement.table, statement.alias.as_deref()),
        statement.from.as_mut().map(|from| &mut from.source),
        with,
        true,
        scope,
    );
    if let Some(from) = statement.from.as_mut() {
        names.source(&mut from.source)?;
    }
    update_clauses(statement, &mut names)
}

fn delete(
    statement: &mut DeleteStatement,
    with: &[String],
    scope: Scope<'_>,
) -> Result<(), CassieError> {
    let mut detected = Detect {
        full_only: true,
        found: statement
            .using
            .as_ref()
            .is_some_and(|using| may_share(&statement.table, &using.source)),
    };
    delete_clauses(statement, &mut detected)?;
    if let Some(using) = statement.using.as_mut() {
        nested_qualifiers::source(&mut using.source, &mut detected)?;
    }
    if !detected.found {
        return Ok(());
    }
    let mut names = names_of(
        (&statement.table, statement.alias.as_deref()),
        statement.using.as_mut().map(|using| &mut using.source),
        with,
        true,
        scope,
    );
    if let Some(using) = statement.using.as_mut() {
        names.source(&mut using.source)?;
    }
    delete_clauses(statement, &mut names)
}

/// `MERGE` refuses a source of the target's name, as `PostgreSQL` does, so no
/// source table takes another.
fn merge(
    statement: &mut MergeStatement,
    with: &[String],
    scope: Scope<'_>,
) -> Result<(), CassieError> {
    let mut detected = Detect {
        full_only: true,
        found: false,
    };
    merge_clauses(statement, &mut detected)?;
    nested_qualifiers::source(&mut statement.source.source, &mut detected)?;
    if !detected.found {
        return Ok(());
    }
    let mut names = names_of(
        (&statement.table, statement.alias.as_deref()),
        Some(&mut statement.source.source),
        with,
        false,
        scope,
    );
    names.source(&mut statement.source.source)?;
    merge_clauses(statement, &mut names)
}

/// Check the written names before stripping the target qualifier. Every
/// declared column of the target is also present on the excluded row.
fn check_conflict_ambiguity(
    statement: &InsertStatement,
    scope: Scope<'_>,
    outer: &[&[CommonTableExpression]],
) -> Result<(), CassieError> {
    let Some(conflict) = &statement.on_conflict else {
        return Ok(());
    };
    let InsertConflictAction::DoUpdate {
        assignments,
        filter,
    } = &conflict.action
    else {
        return Ok(());
    };
    let Ok(table) = resolve_relation_path(&statement.table, scope.0, scope.1) else {
        return Ok(());
    };
    let Some(schema) = scope.0.get_schema(&table) else {
        return Ok(());
    };
    let ambiguous = schema
        .fields
        .iter()
        .map(|field| ColumnIdentifierPath::stored_field_key(&field.name))
        .collect();
    let mut relations = super::ambiguity::Relations::new(scope.0, scope.1);
    for ctes in outer {
        relations = relations.within(ctes);
    }
    let relations = relations.within(&statement.ctes);
    for expr in assignments.iter().map(|(_, expr)| expr).chain(filter) {
        super::ambiguity::check_expr(expr, &ambiguous, &relations)?;
    }
    Ok(())
}

/// `ON CONFLICT` and `RETURNING` of an `INSERT` read only the target, so its
/// columns are read bare there.
fn insert(statement: &mut InsertStatement, scope: Scope<'_>) -> Result<(), CassieError> {
    // An alias hides the table's name, and `excluded` is the other row.
    if statement.alias.is_some()
        || crate::catalog::local_name(&statement.table).eq_ignore_ascii_case("excluded")
    {
        return Ok(());
    }
    let mut detected = Detect {
        full_only: false,
        found: false,
    };
    insert_clauses(statement, &mut detected)?;
    if !detected.found {
        return Ok(());
    }
    // Binding reports a table that is not found.
    let Ok(table) = resolve_relation_path(&statement.table, scope.0, scope.1) else {
        return Ok(());
    };
    let short = target_qualifier(&table, None);
    let mut names = Names {
        bare: Some(short.clone()),
        ..Names::default()
    };
    names.spell(&table, &short, true, scope);
    insert_clauses(statement, &mut names)
}
