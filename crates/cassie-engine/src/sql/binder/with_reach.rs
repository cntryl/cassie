//! The scope of `WITH` names in a write, decided once for the privilege check
//! and the binder. Each nested query receives copies of the definitions it
//! reads, and a data-modifying body those it needs. Where a name cannot be read
//! from its `WITH` query the statement is refused: a name in scope never falls
//! back to a table. A definition that copies would run more than once is marked
//! here, and the executor runs it once and gives every copy its rows.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};

use cassie_sql::with_reads::{
    definition_reads, for_each_write_query_mut, forward_reference, inherit_definitions,
    query_reads, source_reads, Nesting,
};

use super::cte_bodies::{cte_is_modifying, mark_run_once};
use super::{Catalog, CommonTableExpression, CteQuery, QueryStatement, SelectStatement};
use crate::sql::ast::MutationSource;
use cassie_runtime::CassieError;

const HIDDEN: &str = "is hidden by another WITH query of the same name and cannot be read \
                      here, which is not supported";
const NESTED: &str = "modifies data and is not at the top level, which is not supported";
const FORWARD: &str = "cannot be read here: WITH RECURSIVE naming a later query is not \
                       supported in a write";

struct Definition {
    cte: CommonTableExpression,
    /// The definitions that it reads. A data-modifying body carries its own,
    /// except those that modify data themselves.
    reads: Vec<usize>,
    /// It calls a volatile function, itself or through what it reads.
    volatile: bool,
    /// The places that run it.
    places: usize,
    /// It is read in a place that may run once for each row.
    per_row: bool,
}

impl Definition {
    /// Whether copies would call its volatile functions more than once.
    fn runs_once(&self) -> bool {
        self.volatile && (self.places > 1 || self.per_row)
    }
}

/// Every definition of a statement, addressed by the order in which it was
/// added. A scope is a list of those addresses, in ascending order, and a later
/// name hides an earlier one.
struct Definitions<'a> {
    catalog: &'a Catalog,
    all: Vec<Definition>,
}

impl<'a> Definitions<'a> {
    fn new(catalog: &'a Catalog) -> Self {
        Self {
            catalog,
            all: Vec::new(),
        }
    }

    fn names(&self, scope: &[usize]) -> Vec<&str> {
        scope
            .iter()
            .map(|&id| self.all[id].cte.name.as_str())
            .collect()
    }

    /// Adds the definitions of `list` to `scope`, preparing each data-modifying
    /// body with those before it.
    fn add(
        &mut self,
        list: &mut [CommonTableExpression],
        scope: &mut Vec<usize>,
        in_body: bool,
    ) -> Result<(), CassieError> {
        reject_repeated_names(list)?;
        for cte in list {
            let modifies = cte_is_modifying(cte);
            if modifies {
                if in_body {
                    return Err(refusal(&cte.name, NESTED));
                }
                if let CteQuery::Simple(body) = &mut cte.query {
                    self.body(&mut body.statement, scope)?;
                }
            }
            let reads = if modifies {
                self.returned_reads(cte, scope)
            } else {
                at(scope, definition_reads(cte, &self.names(scope)))
            };
            let volatile = !modifies
                && (crate::executor::cte_evaluates_volatile(cte, self.catalog)
                    || reads.iter().any(|&id| self.all[id].volatile));
            scope.push(self.all.len());
            self.all.push(Definition {
                cte: cte.clone(),
                reads,
                volatile,
                places: 0,
                per_row: false,
            });
        }
        Ok(())
    }

    /// The data-modifying definitions that the source of the data-modifying `cte`
    /// reads. Its `RETURNING` list may name their columns, so a query that reads
    /// `cte` needs them too.
    fn returned_reads(&self, cte: &CommonTableExpression, scope: &[usize]) -> Vec<usize> {
        let CteQuery::Simple(body) = &cte.query else {
            return Vec::new();
        };
        let Some(source) = mutation_source(&body.statement) else {
            return Vec::new();
        };
        let own = list(&body.statement);
        let read = at(scope, source_reads(&source.source, &self.names(scope)));
        let read = read.into_iter().filter(|&id| {
            let name = &self.all[id].cte.name;
            !own.iter().any(|own| !own.inherited && own.name == *name)
        });
        self.closure(read)
            .into_iter()
            .filter(|&id| cte_is_modifying(&self.all[id].cte))
            .collect()
    }

    /// What is read through `read`.
    fn closure(&self, read: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let mut pending = read.into_iter().collect::<Vec<_>>();
        let mut found = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if found.insert(id) {
                pending.extend(&self.all[id].reads);
            }
        }
        found
    }

    /// Refuses a place that cannot take copies of `needed` beside its `own`
    /// definitions.
    fn check(&self, needed: &[usize], own: &[CommonTableExpression]) -> Result<(), CassieError> {
        let mut names = own
            .iter()
            .map(|cte| cte.name.as_str())
            .collect::<HashSet<_>>();
        match needed
            .iter()
            .map(|&id| self.all[id].cte.name.as_str())
            .find(|name| !names.insert(*name))
        {
            Some(name) => Err(refusal(name, HIDDEN)),
            None => Ok(()),
        }
    }

    /// Marks the definitions of `list`, whose addresses are `ids`, that the
    /// executor runs once.
    fn mark(&self, list: &mut [CommonTableExpression], ids: &[usize]) {
        for (cte, &id) in list.iter_mut().zip(ids) {
            mark_run_once(cte, self.all[id].runs_once());
        }
    }

    fn count(&mut self, run: impl IntoIterator<Item = usize>) {
        for id in run {
            self.all[id].places += 1;
        }
    }

    fn copies(&self, needed: &[usize]) -> Vec<CommonTableExpression> {
        needed.iter().map(|&id| self.all[id].cte.clone()).collect()
    }

    /// Gives each query nested in a write copies of the definitions it reads.
    fn give(&mut self, statement: &mut QueryStatement, scope: &[usize]) -> Result<(), CassieError> {
        let mut given = Ok(());
        for_each_write_query_mut(statement, &mut |nesting, query| {
            if given.is_ok() {
                let once = matches!(nesting, Nesting::Source | Nesting::Cell);
                given = self.copy_into(query, scope, once);
            }
        });
        given
    }

    /// `once` is whether the query runs at most once in the statement.
    fn copy_into(
        &mut self,
        query: &mut SelectStatement,
        scope: &[usize],
        once: bool,
    ) -> Result<(), CassieError> {
        // The parser copied the whole list; give what is read instead.
        query.ctes.retain(|cte| !cte.inherited);
        let read = at(scope, query_reads(query, &self.names(scope)));
        let needed = self.closure(read).into_iter().collect::<Vec<_>>();
        self.check(&needed, &query.ctes)?;
        inherit_definitions(query, &self.copies(&needed));
        for &id in &needed {
            self.all[id].per_row |= !once;
        }
        self.count(needed);
        Ok(())
    }

    /// A body sees the definitions before it and its own. Its nested queries
    /// receive copies of those they read, and its list copies of the enclosing
    /// ones that its source and its own definitions read.
    fn body(
        &mut self,
        statement: &mut QueryStatement,
        enclosing: &[usize],
    ) -> Result<(), CassieError> {
        let Some(own) = list_mut(statement) else {
            return Ok(());
        };
        let mut own = std::mem::take(own);
        own.retain(|cte| !cte.inherited);
        let mut scope = enclosing.to_vec();
        self.add(&mut own, &mut scope, true)?;
        self.give(statement, &scope)?;
        let read = mutation_source(statement).map_or_else(Vec::new, |source| {
            at(&scope, source_reads(&source.source, &self.names(&scope)))
        });
        let run = self.closure(read.iter().copied());
        let defined = &scope[enclosing.len()..];
        let by_own = defined.iter().flat_map(|&id| &self.all[id].reads);
        let needed = self
            .closure(read.into_iter().chain(by_own.copied()))
            .into_iter()
            .filter(|id| enclosing.contains(id))
            .collect::<Vec<_>>();
        self.check(&needed, &own)?;
        self.count(run);
        self.mark_body_list(&mut own, enclosing, defined);
        let mut list = self.copies(&needed);
        for cte in &mut list {
            cte.inherited = true;
        }
        list.append(&mut own);
        if let Some(slot) = list_mut(statement) {
            *slot = list;
        }
        Ok(())
    }

    /// Marks a body's own definitions. One that is read under the name of an
    /// enclosing definition with rows of its own runs once too, so that its
    /// copies are given its rows and not those.
    fn mark_body_list(
        &self,
        own: &mut [CommonTableExpression],
        enclosing: &[usize],
        defined: &[usize],
    ) {
        for (cte, &id) in own.iter_mut().zip(defined) {
            let definition = &self.all[id];
            let hides_rows = definition.places > 0
                && enclosing.iter().any(|&outer| {
                    let outer = &self.all[outer];
                    outer.cte.name == cte.name && (outer.volatile || cte_is_modifying(&outer.cte))
                });
            mark_run_once(cte, definition.runs_once() || hides_rows);
        }
    }

    fn write(&mut self, statement: &mut QueryStatement) -> Result<(), CassieError> {
        let Some(list) = list_mut(statement) else {
            return Ok(());
        };
        let mut list = std::mem::take(list);
        let mut scope = Vec::new();
        self.add(&mut list, &mut scope, false)?;
        self.give(statement, &scope)?;
        // The source is bound over the whole list, and runs once.
        if let Some(source) = mutation_source(statement) {
            let read = at(&scope, source_reads(&source.source, &self.names(&scope)));
            let run = self.closure(read).into_iter().collect::<Vec<_>>();
            self.check(&run, &[])?;
            self.count(run);
        }
        self.mark(&mut list, &scope);
        if let Some(slot) = list_mut(statement) {
            *slot = list;
        }
        Ok(())
    }

    /// A query passes its definitions on by itself; only its data-modifying
    /// bodies need copies.
    fn query(&mut self, select: &mut SelectStatement) -> Result<(), CassieError> {
        let mut list = std::mem::take(&mut select.ctes);
        let mut scope = Vec::new();
        self.add(&mut list, &mut scope, false)?;
        let read = at(&scope, query_reads(select, &self.names(&scope)));
        let run = self.closure(read);
        self.count(run);
        self.mark(&mut list, &scope);
        select.ctes = list;
        Ok(())
    }
}

/// The definitions of `scope` at the positions a walk found.
fn at(scope: &[usize], positions: Vec<usize>) -> Vec<usize> {
    positions
        .into_iter()
        .map(|position| scope[position])
        .collect()
}

fn refusal(name: &str, reason: &str) -> CassieError {
    CassieError::Unsupported(format!("WITH query \"{name}\" {reason}"))
}

fn reject_repeated_names(list: &[CommonTableExpression]) -> Result<(), CassieError> {
    let mut names = HashSet::new();
    match list.iter().find(|cte| !names.insert(cte.name.as_str())) {
        Some(cte) => Err(cassie_runtime::DiagnosticError::new(
            "42712",
            format!("WITH query name \"{}\" specified more than once", cte.name),
        )
        .into()),
        None => Ok(()),
    }
}

fn list(statement: &QueryStatement) -> &[CommonTableExpression] {
    match statement {
        QueryStatement::Insert(insert) => &insert.ctes,
        QueryStatement::Update(update) => &update.ctes,
        QueryStatement::Delete(delete) => &delete.ctes,
        QueryStatement::Merge(merge) => &merge.ctes,
        QueryStatement::Select(select) => &select.ctes,
        _ => &[],
    }
}

fn list_mut(statement: &mut QueryStatement) -> Option<&mut Vec<CommonTableExpression>> {
    match statement {
        QueryStatement::Insert(insert) => Some(&mut insert.ctes),
        QueryStatement::Update(update) => Some(&mut update.ctes),
        QueryStatement::Delete(delete) => Some(&mut delete.ctes),
        QueryStatement::Merge(merge) => Some(&mut merge.ctes),
        QueryStatement::Select(select) => Some(&mut select.ctes),
        _ => None,
    }
}

fn mutation_source(statement: &QueryStatement) -> Option<&MutationSource> {
    match statement {
        QueryStatement::Update(update) => update.from.as_ref(),
        QueryStatement::Delete(delete) => delete.using.as_ref(),
        QueryStatement::Merge(merge) => Some(&merge.source),
        _ => None,
    }
}

fn is_write(statement: &QueryStatement) -> bool {
    matches!(
        statement,
        QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_)
    )
}

/// Whether the statement has a list that some part of it does not see by itself.
fn has_list_to_give(statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::Insert(insert) => !insert.ctes.is_empty(),
        QueryStatement::Update(update) => !update.ctes.is_empty(),
        QueryStatement::Delete(delete) => !delete.ctes.is_empty(),
        QueryStatement::Merge(merge) => !merge.ctes.is_empty(),
        QueryStatement::Select(select) => select.ctes.iter().any(cte_is_modifying),
        _ => false,
    }
}

fn rewrites(statement: &QueryStatement) -> bool {
    match statement {
        QueryStatement::Explain(explain) => rewrites(&explain.statement.statement),
        _ => has_list_to_give(statement),
    }
}

/// Rewrites the outermost statement before it is bound or checked.
///
/// # Errors
///
/// Returns `0A000` where a `WITH` name is in scope and cannot be read from its
/// `WITH` query, and `42712` for a name that one list declares twice.
pub(super) fn prepare(
    statement: &mut QueryStatement,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    if let QueryStatement::Explain(explain) = statement {
        return prepare(&mut explain.statement.statement, catalog);
    }
    let gives = has_list_to_give(statement);
    if gives || is_write(statement) {
        if let Some(name) = forward_reference(statement) {
            return Err(refusal(&name, FORWARD));
        }
    }
    if !gives {
        return Ok(());
    }
    let mut definitions = Definitions::new(catalog);
    match statement {
        QueryStatement::Select(select) => definitions.query(select),
        _ => definitions.write(statement),
    }
}

/// [`prepare`] for a check that runs on the statement as parsed, so that it
/// sees the same names as the binder.
///
/// # Errors
///
/// Returns the errors of [`prepare`].
pub(crate) fn prepared<'s>(
    statement: &'s QueryStatement,
    catalog: &Catalog,
) -> Result<Cow<'s, QueryStatement>, CassieError> {
    if !rewrites(statement) {
        return Ok(Cow::Borrowed(statement));
    }
    let mut statement = statement.clone();
    prepare(&mut statement, catalog)?;
    Ok(Cow::Owned(statement))
}
