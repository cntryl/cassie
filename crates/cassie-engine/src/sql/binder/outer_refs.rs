//! What a name in a subquery reads from an enclosing query, decided before
//! binding so that nothing later has to decide again.
//!
//! An unqualified `id` is the nearest declared column of that name, looked up
//! from the innermost query outwards, before it is any table's hidden row
//! identity; it is written with its relation. A qualifier means the relation of
//! exactly that name, so a relation that an inner one could be taken for gets a
//! private name, and so do the tables of a write that have one name in several
//! schemas. The subqueries of a function body are read the same way, and there
//! an argument `id` comes after every column. A procedure
//! body is walked for the names that mean its arguments, and nothing else of it
//! is rewritten.

#[path = "outer_refs/aggregates.rs"]
mod aggregates;
#[path = "outer_refs/arguments.rs"]
mod arguments;
#[path = "outer_refs/columns.rs"]
mod columns;
#[path = "outer_refs/derived.rs"]
mod derived;
#[path = "outer_refs/schemas.rs"]
mod schemas;
#[path = "outer_refs/twins.rs"]
mod twins;
#[path = "outer_refs/untyped_nulls.rs"]
pub(super) mod untyped_nulls;

pub(crate) use arguments::bind_arguments;

use super::stored_definitions::refuse_other_reading;
use crate::catalog::Catalog;
use crate::sql::ast::{
    ArraySubscript, CastIdentity, CommonTableExpression, CteQuery, DeleteStatement, Expr,
    IdentifierPath, InsertConflictAction, InsertSource, InsertStatement, MergeAction, MergeMatch,
    MergeStatement, ParsedStatement, QuerySource, QueryStatement, SelectItem, SelectStatement,
    UpdateStatement,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::LEGACY_ID_COLUMN;
use crate::types::DataType;
use aggregates::{Clause, Reading};
use cassie_binder::BindingContext;
use cassie_runtime::CassieError;
use columns::{joins_by_key, label, Relation, Sources};
use derived::names_label;
use twins::Renames;

/// The name under which a subquery of a function body reads its argument `id`.
/// No rewrite takes it for a row identity.
pub(crate) const ARGUMENT_ID: &str = "__cassie_argument_id";

/// The clause of a `FROM` item that sees the ones before it.
const FROM_CLAUSE: &str = "FROM clause of their own query level";

/// Writes each such reference of `statement` with the relation it means.
pub(super) fn qualify(
    statement: &mut QueryStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    Walk::new(catalog, context, false).statement(statement)
}

/// [`qualify`] for the subqueries of `body`, an expression of a function body.
/// With `argument`, the function has an argument `id`.
pub(crate) fn qualify_function_body(
    body: &mut Expr,
    catalog: &Catalog,
    context: &BindingContext,
    argument: bool,
) -> Result<(), CassieError> {
    let mut walk = Walk {
        argument,
        ..Walk::new(catalog, context, false)
    };
    let level = walk.level(Vec::new());
    walk.expr(body, &level)
}

/// A copy of `statement` for parameter typing, in which each such reference,
/// and each other one to a column of an enclosing query, is also cast to its
/// column's type. `None` when there is none.
pub(crate) fn typed_outer_refs(
    statement: &ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<ParsedStatement> {
    let mut typed = statement.clone();
    let mut walk = Walk::new(catalog, context, true);
    // Binding reports the errors.
    walk.statement(&mut typed.statement).ok()?;
    walk.changed.then_some(typed)
}

/// The `FROM` items a query level resolves names against.
#[derive(Clone)]
struct Level {
    sources: Vec<QuerySource>,
    /// How many `WITH` queries the level sees.
    ctes: usize,
    /// `ON CONFLICT DO UPDATE`, where the target's `id` is also the one of
    /// `excluded`.
    shared: bool,
    /// What the clause being walked does with an aggregate of this level.
    clause: Clause,
    /// A `SELECT` that reads one row without conditions.
    single: bool,
    /// Two of its items have one name.
    repeated: bool,
}

impl Level {
    fn in_clause(&self, clause: Clause) -> Self {
        Self {
            clause,
            ..self.clone()
        }
    }

    /// This level in a clause that takes no aggregate of it.
    fn without(&self, clause: &'static str) -> Self {
        self.in_clause(Clause::Without(clause))
    }
}

/// A declared column, or the argument `id` of a function.
struct Reference {
    /// Empty for the argument.
    qualifier: String,
    column: String,
    data_type: Option<DataType>,
    argument: bool,
}

impl Reference {
    fn name(&self) -> String {
        if self.argument {
            ARGUMENT_ID.to_owned()
        } else {
            format!("{}.{}", self.qualifier, self.column)
        }
    }
}

/// A column reference, cast to `data_type` where parameter typing needs it.
fn column(name: String, data_type: Option<DataType>) -> Expr {
    let column = Expr::Column(name);
    match data_type {
        Some(data_type) => Expr::Cast {
            expr: Box::new(column),
            data_type,
            source_type: None,
            identity: CastIdentity::Scalar,
        },
        None => column,
    }
}

struct Walk<'a> {
    catalog: &'a Catalog,
    context: &'a BindingContext,
    typed: bool,
    /// Whether this is the body of a function with an argument `id`.
    argument: bool,
    /// The arguments of the procedure whose body is walked.
    arguments: Option<arguments::Arguments>,
    /// The enclosing query levels, outermost first.
    enclosing: Vec<Level>,
    /// The `WITH` queries in view, outer ones first.
    ctes: Vec<CommonTableExpression>,
    /// The names that the relations walked so far answer to.
    seen: Vec<String>,
    renames: Renames,
    /// The full names of the tables that a reference names with their schema.
    schemas_read: Vec<String>,
    /// The aggregates whose arguments are being walked.
    readings: Vec<Reading>,
    changed: bool,
}

impl<'a> Walk<'a> {
    fn new(catalog: &'a Catalog, context: &'a BindingContext, typed: bool) -> Self {
        Self {
            catalog,
            context,
            typed,
            argument: false,
            arguments: None,
            enclosing: Vec::new(),
            ctes: Vec::new(),
            seen: Vec::new(),
            renames: Renames::default(),
            schemas_read: Vec::new(),
            readings: Vec::new(),
            changed: false,
        }
    }

    fn statement(&mut self, statement: &mut QueryStatement) -> Result<(), CassieError> {
        match statement {
            QueryStatement::Explain(explain) => self.statement(&mut explain.statement.statement),
            QueryStatement::Select(select) => self.select(select),
            QueryStatement::Insert(insert) => self.insert(insert),
            QueryStatement::Update(update) => self.update(update),
            QueryStatement::Delete(delete) => self.delete(delete),
            QueryStatement::Merge(merge) => self.merge(merge),
            QueryStatement::CreateTable(create) => match &mut create.as_query {
                Some(clause) => self.statement(&mut clause.query.statement),
                None => Ok(()),
            },
            QueryStatement::CallProcedure(call) if self.arguments.is_some() => {
                let level = self.level(Vec::new()).without("CALL");
                call.args
                    .iter_mut()
                    .try_for_each(|expr| self.expr(expr, &level))
            }
            _ => Ok(()),
        }
    }

    /// Walks a `WITH` list and puts its queries in view.
    fn with_list(&mut self, list: &mut [CommonTableExpression]) -> Result<(), CassieError> {
        for cte in list {
            let mut definition = cte.clone();
            match &mut cte.query {
                CteQuery::Simple(body) => {
                    self.statement(&mut body.statement)?;
                    if let QueryStatement::Select(select) = &mut body.statement {
                        self.type_passed_on(select, &[]);
                        if self.list_starred_columns(select)? {
                            definition = cte.clone();
                        }
                    }
                    self.ctes.push(definition);
                }
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.statement(&mut base.statement)?;
                    if let QueryStatement::Select(select) = &mut base.statement {
                        self.type_passed_on(select, &[]);
                    }
                    self.ctes.push(definition);
                    self.statement(&mut recursive.statement)?;
                }
            }
        }
        Ok(())
    }

    fn level(&self, sources: Vec<QuerySource>) -> Level {
        Level {
            repeated: schemas::share_a_name(&sources, &self.renames),
            sources,
            ctes: self.ctes.len(),
            shared: false,
            clause: Clause::With(Vec::new()),
            single: false,
        }
    }

    fn preceding_level(&self, preceding: &[QuerySource]) -> Level {
        self.level(preceding.to_vec()).without(FROM_CLAUSE)
    }

    /// Walks the clauses of a level, and once more where a relation of it had
    /// to get a private name for the subqueries in them.
    fn scoped<T>(
        &mut self,
        statement: &mut T,
        walk: fn(&mut Self, &mut T) -> Result<(), CassieError>,
        rename: fn(&mut T, usize, &[String], &mut Renames) -> bool,
    ) -> Result<(), CassieError> {
        let (nested, mark) = (self.seen.len(), self.renames.mark());
        walk(self, statement)?;
        let depth = self.enclosing.len();
        if self.arguments.is_none()
            && rename(statement, depth, &self.seen[nested..], &mut self.renames)
        {
            self.changed = true;
            walk(self, statement)?;
        }
        self.renames.restore(mark);
        Ok(())
    }

    fn select(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        let visible = self.ctes.len();
        self.with_list(&mut select.ctes)?;
        twins::names(&select.source, &mut self.seen);
        self.scoped(select, Self::query, |select, depth, nested, renames| {
            twins::rename_source(&mut select.source, depth, nested, renames)
        })?;
        self.ctes.truncate(visible);
        Ok(())
    }

    /// Walks the clauses of a `SELECT` whose `WITH` list is in view.
    fn query(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        self.source(&mut select.source, &mut Vec::new())?;
        let local = Level {
            single: aggregates::reads_one_row(select),
            ..self.level(vec![select.source.clone()])
        };
        let listed = local.in_clause(Clause::With(aggregates::grouping_keys(select)));
        // A bare `id` sort or group key names the output column of that label,
        // unless that column is the bare `id` itself.
        let relabelled = select.projection.iter().any(relabels_id);
        // A name that two tables or a query further out have can still be that of
        // an output column.
        let elsewhere = local.repeated || self.enclosing.len() > 1;
        let shared = select.projection.iter().filter(|_| elsewhere);
        let shared: Vec<_> = shared.map(label).collect();
        let labels = self.argument_labels(&select.projection);
        let names_output = |expr: &Expr| {
            matches!(expr, Expr::Column(name)
                if (relabelled && is_bare_id(name))
                    || names_label(name, &shared)
                    || arguments::names_label(&labels, name))
        };
        for item in &mut select.projection {
            self.item(item, &listed)?;
        }
        if let Some(filter) = &mut select.filter {
            self.expr(filter, &local.without("WHERE"))?;
        }
        if let Some(having) = &mut select.having {
            self.expr(having, &listed)?;
        }
        let grouped = local.without("GROUP BY");
        for expr in &mut select.group_by {
            if !names_output(expr) {
                self.expr(expr, &grouped)?;
            }
        }
        let sorted = select.order.iter_mut().map(|order| &mut order.expr);
        for expr in select.distinct_on.iter_mut().chain(sorted) {
            if !names_output(expr) {
                self.expr(expr, &listed)?;
            }
        }
        if self.arguments.is_some() {
            let bare = self.level(Vec::new()).without("LIMIT");
            for expr in select.limit.iter_mut().chain(&mut select.offset) {
                self.expr(expr, &bare)?;
            }
        }
        if let Some(set) = &mut select.set {
            self.select(&mut set.right)?;
        }
        self.write_schemas(&mut select.source);
        Ok(())
    }

    /// Walks the subqueries of a `FROM` item. `preceding` holds the items that
    /// a lateral one also sees.
    fn source(
        &mut self,
        source: &mut QuerySource,
        preceding: &mut Vec<QuerySource>,
    ) -> Result<(), CassieError> {
        match source {
            QuerySource::Collection(_) | QuerySource::Cte(_) | QuerySource::SingleRow => Ok(()),
            QuerySource::Aliased { source, .. } => self.source(source, preceding),
            QuerySource::Values { rows } => {
                let level = self.preceding_level(preceding);
                rows.iter_mut()
                    .flatten()
                    .try_for_each(|expr| self.expr(expr, &level))
            }
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.source(source, preceding)?;
                let level = self.preceding_level(preceding);
                std::iter::once(rate)
                    .chain(repeatable)
                    .try_for_each(|expr| self.expr(expr, &level))
            }
            QuerySource::TableFunction { function, .. } => {
                // The set functions of a select list may read its aggregates.
                let level = if crate::sql::ast::SELECT_SET_FUNCTIONS == function.name {
                    self.level(preceding.clone())
                } else {
                    self.preceding_level(preceding)
                };
                function
                    .expressions_mut()
                    .try_for_each(|expr| self.expr(expr, &level))
            }
            QuerySource::Subquery {
                select, lateral, ..
            } => {
                if *lateral {
                    let level = self.preceding_level(preceding);
                    self.enclosing.push(level);
                    let walked = self.select(select);
                    self.type_passed_on(select, &[]);
                    self.enclosing.pop();
                    walked?;
                } else {
                    self.select(select)?;
                    self.type_passed_on(select, &[]);
                }
                self.list_starred_columns(select).map(drop)
            }
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.source(left, preceding)?;
                preceding.push(left.as_ref().clone());
                let walked = self.source(right, preceding);
                preceding.pop();
                walked?;
                let level = self.level(vec![left.as_ref().clone(), right.as_ref().clone()]);
                self.expr(on, &level.without("JOIN conditions"))
            }
        }
    }

    fn item(&mut self, item: &mut SelectItem, local: &Level) -> Result<(), CassieError> {
        if self.arguments.is_some() && matches!(item, SelectItem::Column { .. }) {
            self.argument_item(item, local);
            return Ok(());
        }
        match item {
            SelectItem::Wildcard => Ok(()),
            SelectItem::Column { name, alias } => {
                let found = self.resolve(name, local)?.map(|found| found.name());
                let current = found.as_deref().unwrap_or(name);
                let renamed = self.renamed(current, local)?.map(|(_, name)| name);
                let written = renamed.or(found);
                self.note(written.as_deref().unwrap_or(name), local);
                if let Some(written) = written {
                    if alias.is_none() && !ColumnIdentifierPath::is_qualified_wildcard(name) {
                        *alias = ColumnIdentifierPath::parse(name)
                            .ok()
                            .map(|path| path.implicit_output_label());
                    }
                    *name = written;
                }
                Ok(())
            }
            SelectItem::Expr { expr, alias } => {
                let unnamed = !self.enclosing.is_empty() && alias.is_none();
                let label = unnamed.then(|| expr.implicit_output_name());
                self.expr(expr, local)?;
                // An aggregate computed alone is a subquery, which names nothing.
                if let Some(label) = label.filter(|label| *label != expr.implicit_output_name()) {
                    *alias = Some(label);
                }
                Ok(())
            }
            SelectItem::Function { function, alias } => {
                if self.call(function, local)? {
                    let label = alias.take().unwrap_or_else(|| function.name.clone());
                    let expr = aggregates::alone(function)?;
                    self.changed = true;
                    *item = SelectItem::Expr {
                        expr,
                        alias: Some(label),
                    };
                }
                Ok(())
            }
            SelectItem::WindowFunction { function, .. } => function
                .args
                .iter_mut()
                .chain(function.filter.as_deref_mut())
                .chain(&mut function.partition_by)
                .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                .try_for_each(|expr| self.expr(expr, local)),
        }
    }

    fn expr(&mut self, expr: &mut Expr, local: &Level) -> Result<(), CassieError> {
        if let Expr::Column(name) = expr {
            if self.arguments.is_some() {
                if let Some(parameter) = self.named_argument(name, local) {
                    *expr = parameter;
                    self.changed = true;
                }
                return Ok(());
            }
            if let Some(found) = self.resolve(name, local)? {
                *expr = column(found.name(), found.data_type.filter(|_| self.typed));
            } else if let Some(data_type) = self
                .schema_qualified_type(name, local)
                .or_else(|| self.outer_type(name, local))
            {
                *expr = column(std::mem::take(name), Some(data_type));
                self.changed = true;
            }
            self.rename_reference(expr, local)?;
            let written = match &*expr {
                Expr::Cast { expr, .. } => expr.as_ref(),
                expr => expr,
            };
            if let Expr::Column(name) = written {
                self.note(name, local);
            }
            return Ok(());
        }
        if let Expr::Function(function) = expr {
            if self.call(function, local)? {
                *expr = aggregates::alone(function)?;
                self.changed = true;
            }
            return Ok(());
        }
        if let Some(statement) = expr.subquery_statement_mut() {
            self.nested(&mut statement.statement, local)?;
        }
        expr.try_visit_children_mut(|child| self.expr(child, local))
    }

    fn nested(&mut self, statement: &mut QueryStatement, local: &Level) -> Result<(), CassieError> {
        self.enclosing.push(local.clone());
        let walked = self.statement(statement);
        self.enclosing.pop();
        walked
    }

    /// The declared column that `name` reads in a subquery when it is a bare
    /// `id` that would otherwise mean a row identity.
    fn resolve(&mut self, name: &str, local: &Level) -> Result<Option<Reference>, CassieError> {
        if self.enclosing.is_empty() {
            return Ok(None);
        }
        if !is_bare_id(name) {
            return self.renamed_column(name, local);
        }
        let declared = self.declared(local);
        if !declared.is_empty() {
            return self.beside_identity(declared, local);
        }
        let nearest = self
            .enclosing
            .iter()
            .enumerate()
            .rev()
            .map(|(depth, level)| (depth, self.declared(level)))
            .find(|(_, found)| !found.is_empty());
        let Some((depth, mut found)) = nearest else {
            return self.argument_reference(local);
        };
        if found.len() > 1 || self.enclosing[depth].shared {
            return Err(CassieError::AmbiguousColumn(name.to_owned()));
        }
        let reference = found.remove(0);
        let between = self.enclosing[depth + 1..]
            .iter()
            .chain(std::iter::once(local))
            .flat_map(|level| self.relations(level))
            .collect::<Vec<_>>();
        if between
            .iter()
            .any(|relation| relation.qualifier == reference.qualifier)
        {
            return Err(CassieError::Unsupported(format!(
                "column \"{LEGACY_ID_COLUMN}\" of \"{}\" cannot be read where another relation has that name; give that relation another alias",
                reference.qualifier
            )));
        }
        self.read_past(&between)?;
        Ok(Some(reference))
    }

    /// The type of the column that `name` reads from an enclosing query, for
    /// parameter typing only, so that a parameter beside it takes that type.
    /// `None` where this level supplies `name`, or only binding knows.
    fn outer_type(&self, name: &str, local: &Level) -> Option<DataType> {
        if !self.typed || self.enclosing.is_empty() {
            return None;
        }
        let level = self.enclosing.get(self.level_of(name, local)?)?;
        columns::type_of(name, &self.relations(level))
    }

    /// The type of the column that `name`, written with its schema, reads, for
    /// parameter typing: `public.t.c` reads `t` of a `FROM t` that the search
    /// path finds there.
    fn schema_qualified_type(&self, name: &str, local: &Level) -> Option<DataType> {
        if !self.typed {
            return None;
        }
        let path = ColumnIdentifierPath::parse(name).ok()?;
        if path.namespace_prefix_keys().len() < 2 {
            return None;
        }
        let lookup = path.lookup_key();
        let qualifier = lookup
            .strip_suffix(&path.field_lookup_key())?
            .strip_suffix('.')?;
        let (level, table) = std::iter::once(local)
            .chain(self.enclosing.iter().rev())
            .find_map(|level| {
                let mut sources = level.sources.iter();
                sources
                    .find_map(|source| self.table_named(source, qualifier))
                    .map(|table| (level, table))
            })?;
        let mut relations = Vec::new();
        self.sources(level.ctes).relations(table, &mut relations);
        columns::type_of(name, &relations)
    }

    /// The table of `source` without an alias that `qualifier` names.
    fn table_named<'s>(&self, source: &'s QuerySource, qualifier: &str) -> Option<&'s QuerySource> {
        match source {
            QuerySource::Collection(path) => {
                let name = super::resolve_relation_path(path, self.catalog, self.context).ok()?;
                crate::catalog::qualifier_variants(&name)
                    .iter()
                    .any(|candidate| candidate == qualifier)
                    .then_some(source)
            }
            QuerySource::TableSample { source, .. } => self.table_named(source, qualifier),
            QuerySource::Join { left, right, .. } => self
                .table_named(left, qualifier)
                .or_else(|| self.table_named(right, qualifier)),
            _ => None,
        }
    }

    /// The argument `id` of the function whose body is walked, which a bare
    /// `id` reads where no level declares a column of that name.
    fn argument_reference(&mut self, local: &Level) -> Result<Option<Reference>, CassieError> {
        if !self.argument {
            return Ok(None);
        }
        let passed = self
            .enclosing
            .iter()
            .chain(std::iter::once(local))
            .flat_map(|level| self.relations(level))
            .collect::<Vec<_>>();
        self.read_past(&passed)?;
        Ok(Some(Reference {
            qualifier: String::new(),
            column: String::new(),
            data_type: None,
            argument: true,
        }))
    }

    /// Notes that a reference is read past `relations`. An older version read
    /// the row identity of one of them, or took a column of another case for
    /// `id`.
    fn read_past(&mut self, relations: &[Relation]) -> Result<(), CassieError> {
        let read_before = relations.iter().any(|relation| {
            relation.hidden
                || relation
                    .columns
                    .iter()
                    .any(|column| column.is_spelled_like(LEGACY_ID_COLUMN))
        });
        if read_before {
            refuse_other_reading(self.context)?;
        }
        self.changed = true;
        Ok(())
    }

    /// The one `id` that `local` declares, written with its relation where a
    /// function or `VALUES` list makes it beside a relation with a row
    /// identity, which binding would read instead.
    fn beside_identity(
        &mut self,
        declared: Vec<Reference>,
        local: &Level,
    ) -> Result<Option<Reference>, CassieError> {
        let relations = self.relations(local);
        let produced = declared.len() == 1
            && relations
                .iter()
                .any(|relation| relation.produced && relation.qualifier == declared[0].qualifier);
        if !produced
            || declared[0].qualifier.is_empty()
            || !relations.iter().any(|relation| relation.hidden)
            || local.sources.iter().any(joins_by_key)
        {
            return Ok(None);
        }
        refuse_other_reading(self.context)?;
        self.changed = true;
        Ok(declared.into_iter().next())
    }

    /// Spells out the `*` of a derived table or `WITH` query that lists `id`.
    fn list_starred_columns(&mut self, select: &mut SelectStatement) -> Result<bool, CassieError> {
        if self.arguments.is_some() || !self.sources(self.ctes.len()).list_starred_columns(select) {
            return Ok(false);
        }
        refuse_other_reading(self.context)?;
        self.changed = true;
        Ok(true)
    }

    fn sources(&self, ctes: usize) -> Sources<'_> {
        Sources {
            catalog: self.catalog,
            context: self.context,
            ctes: &self.ctes[..ctes],
        }
    }

    fn relations(&self, level: &Level) -> Vec<Relation> {
        let sources = self.sources(level.ctes);
        let mut found = Vec::new();
        for source in &level.sources {
            sources.relations(source, &mut found);
        }
        found
    }

    /// The declared `id` columns of a level.
    fn declared(&self, level: &Level) -> Vec<Reference> {
        let mut found = Vec::new();
        for relation in self.relations(level) {
            let ids = relation
                .columns
                .into_iter()
                .filter(|column| column.is_named(LEGACY_ID_COLUMN));
            found.extend(ids.map(|column| Reference {
                qualifier: relation.qualifier.clone(),
                column: LEGACY_ID_COLUMN.to_owned(),
                data_type: column.data_type,
                argument: false,
            }));
        }
        found
    }

    fn update(&mut self, update: &mut UpdateStatement) -> Result<(), CassieError> {
        let visible = self.ctes.len();
        self.with_list(&mut update.ctes)?;
        twins::names(
            &target(&update.table, update.alias.as_deref()),
            &mut self.seen,
        );
        if let Some(from) = &update.from {
            twins::names(&from.source, &mut self.seen);
        }
        self.scoped(
            update,
            Self::update_clauses,
            |update, depth, nested, renames| {
                let first =
                    twins::rename_target(&update.table, &mut update.alias, depth, nested, renames);
                update.from.as_mut().is_some_and(|from| {
                    twins::rename_source(&mut from.source, depth, nested, renames)
                }) || first
            },
        )?;
        self.ctes.truncate(visible);
        Ok(())
    }

    fn update_clauses(&mut self, update: &mut UpdateStatement) -> Result<(), CassieError> {
        if let Some(from) = &mut update.from {
            let written = target(&update.table, update.alias.as_deref());
            let private = self.separate(Some(written), &mut from.source)?;
            update.alias = private.or(update.alias.take());
        }
        let mut sources = vec![target(&update.table, update.alias.as_deref())];
        if let Some(from) = &mut update.from {
            self.source(&mut from.source, &mut Vec::new())?;
            sources.push(from.source.clone());
        }
        let level = self.level(sources);
        let assigned = level.without("UPDATE");
        for (_, expr) in &mut update.assignments {
            self.expr(expr, &assigned)?;
        }
        for subscript in update
            .array_targets
            .iter_mut()
            .flat_map(|target| &mut target.subscripts)
        {
            match subscript {
                ArraySubscript::Index(index) => self.expr(index, &assigned)?,
                ArraySubscript::Slice { lower, upper } => {
                    for bound in lower.iter_mut().chain(upper) {
                        self.expr(bound, &assigned)?;
                    }
                }
            }
        }
        for row in &mut update.row_subqueries {
            self.nested(&mut row.query.statement, &assigned)?;
        }
        if let Some(filter) = &mut update.filter {
            self.expr(filter, &level.without("WHERE"))?;
        }
        self.returning(&mut update.returning, &level)?;
        if let Some(from) = &mut update.from {
            self.write_schemas(&mut from.source);
        }
        if update.alias.is_none() {
            self.write_schema(&mut update.table);
        }
        Ok(())
    }

    fn delete(&mut self, delete: &mut DeleteStatement) -> Result<(), CassieError> {
        let visible = self.ctes.len();
        self.with_list(&mut delete.ctes)?;
        twins::names(
            &target(&delete.table, delete.alias.as_deref()),
            &mut self.seen,
        );
        if let Some(using) = &delete.using {
            twins::names(&using.source, &mut self.seen);
        }
        self.scoped(
            delete,
            Self::delete_clauses,
            |delete, depth, nested, renames| {
                let first =
                    twins::rename_target(&delete.table, &mut delete.alias, depth, nested, renames);
                delete.using.as_mut().is_some_and(|using| {
                    twins::rename_source(&mut using.source, depth, nested, renames)
                }) || first
            },
        )?;
        self.ctes.truncate(visible);
        Ok(())
    }

    fn delete_clauses(&mut self, delete: &mut DeleteStatement) -> Result<(), CassieError> {
        if let Some(using) = &mut delete.using {
            let written = target(&delete.table, delete.alias.as_deref());
            let private = self.separate(Some(written), &mut using.source)?;
            delete.alias = private.or(delete.alias.take());
        }
        let mut sources = vec![target(&delete.table, delete.alias.as_deref())];
        if let Some(using) = &mut delete.using {
            self.source(&mut using.source, &mut Vec::new())?;
            sources.push(using.source.clone());
        }
        let level = self.level(sources);
        if let Some(filter) = &mut delete.filter {
            self.expr(filter, &level.without("WHERE"))?;
        }
        self.returning(&mut delete.returning, &level)?;
        if let Some(using) = &mut delete.using {
            self.write_schemas(&mut using.source);
        }
        if delete.alias.is_none() {
            self.write_schema(&mut delete.table);
        }
        Ok(())
    }

    fn insert(&mut self, insert: &mut InsertStatement) -> Result<(), CassieError> {
        let visible = self.ctes.len();
        self.with_list(&mut insert.ctes)?;
        match &mut insert.source {
            InsertSource::Values(rows) => {
                let level = self.level(Vec::new()).without("VALUES");
                for expr in rows.iter_mut().flatten() {
                    self.expr(expr, &level)?;
                }
            }
            InsertSource::Select(select) => self.select(select)?,
        }
        let target = target(&insert.table, insert.alias.as_deref());
        if let Some(conflict) = &mut insert.on_conflict {
            let level = Level {
                shared: true,
                ..self.level(vec![target.clone()]).without("UPDATE")
            };
            if let InsertConflictAction::DoUpdate {
                assignments,
                filter,
            } = &mut conflict.action
            {
                let exprs = assignments.iter_mut().map(|(_, expr)| expr);
                for expr in exprs.chain(filter) {
                    self.expr(expr, &level)?;
                }
            }
            for row in &mut conflict.update_row_subqueries {
                self.nested(&mut row.query.statement, &level)?;
            }
        }
        let level = self.level(vec![target]).without("RETURNING");
        for item in &mut insert.returning {
            self.item(item, &level)?;
        }
        self.ctes.truncate(visible);
        Ok(())
    }

    fn merge(&mut self, merge: &mut MergeStatement) -> Result<(), CassieError> {
        let visible = self.ctes.len();
        self.with_list(&mut merge.ctes)?;
        twins::names(
            &target(&merge.table, merge.alias.as_deref()),
            &mut self.seen,
        );
        twins::names(&merge.source.source, &mut self.seen);
        self.scoped(
            merge,
            Self::merge_clauses,
            |merge, depth, nested, renames| {
                let first =
                    twins::rename_target(&merge.table, &mut merge.alias, depth, nested, renames);
                twins::rename_source(&mut merge.source.source, depth, nested, renames) || first
            },
        )?;
        self.ctes.truncate(visible);
        Ok(())
    }

    fn merge_clauses(&mut self, merge: &mut MergeStatement) -> Result<(), CassieError> {
        let target = target(&merge.table, merge.alias.as_deref());
        self.refuse_target_name(&target, &merge.source.source)?;
        self.separate(None, &mut merge.source.source)?;
        self.source(&mut merge.source.source, &mut Vec::new())?;
        let source = merge.source.source.clone();
        let both = self.level(vec![target.clone(), source.clone()]);
        let source_only = self.level(vec![source]);
        let target_only = self.level(vec![target]);
        self.expr(&mut merge.on, &both.without("JOIN conditions"))?;
        for clause in &mut merge.clauses {
            let level = match clause.kind {
                MergeMatch::Matched => &both,
                MergeMatch::NotMatchedByTarget => &source_only,
                MergeMatch::NotMatchedBySource => &target_only,
            };
            if let Some(condition) = &mut clause.condition {
                self.expr(condition, &level.without("MERGE WHEN conditions"))?;
            }
            let assigned = level.without("UPDATE");
            match &mut clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    for (_, expr) in assignments {
                        self.expr(expr, &assigned)?;
                    }
                    for row in row_subqueries {
                        self.nested(&mut row.query.statement, &assigned)?;
                    }
                }
                MergeAction::Insert { values, .. } => {
                    let inserted = level.without("VALUES");
                    for expr in values.iter_mut().flatten() {
                        self.expr(expr, &inserted)?;
                    }
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        self.returning(&mut merge.returning, &both)?;
        self.write_schemas(&mut merge.source.source);
        if merge.alias.is_none() {
            self.write_schema(&mut merge.table);
        }
        Ok(())
    }
}

/// The target of a write as a `FROM` item.
fn target(table: &IdentifierPath, alias: Option<&str>) -> QuerySource {
    let table = QuerySource::Collection(table.clone());
    match alias {
        Some(alias) => QuerySource::Aliased {
            source: Box::new(table),
            alias: crate::catalog::canonical_identifier_component(alias),
            column_aliases: Vec::new(),
        },
        None => table,
    }
}

fn is_bare_id(name: &str) -> bool {
    name.trim_matches('"')
        .eq_ignore_ascii_case(LEGACY_ID_COLUMN)
        && ColumnIdentifierPath::parse(name)
            .is_ok_and(|path| !path.is_qualified() && path.field_lookup_key() == LEGACY_ID_COLUMN)
}

/// Whether `item` is an output column `id` that is not the bare `id` itself.
fn relabels_id(item: &SelectItem) -> bool {
    match item {
        SelectItem::Wildcard => false,
        SelectItem::Column { name, alias: None } if is_bare_id(name) => false,
        item => label(item).trim_matches('"') == LEGACY_ID_COLUMN,
    }
}
