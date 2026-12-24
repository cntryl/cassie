//! The scope of `WITH` names in a write, decided once for the privilege check
//! and the binder. Each nested query receives copies of the definitions it
//! reads, and a data-modifying body those it needs. Where a name cannot be read
//! from its `WITH` query the statement is refused: a name in scope never falls
//! back to a table.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};

use cassie_sql::with_reads::{
    definition_reads, for_each_write_query_mut, forward_reference, inherit_definitions,
    query_reads, source_reads, Nesting,
};

use super::cte_bodies::cte_is_modifying;
use super::{Catalog, CommonTableExpression, CteQuery, QueryStatement, SelectStatement};
use crate::sql::ast::MutationSource;
use cassie_runtime::CassieError;

const HIDDEN: &str = "is hidden by another WITH query of the same name and cannot be read \
                      here, which is not supported";
const UNREADABLE: &str = "cannot be read here: reading a data-modifying WITH query from this \
                          place is not supported";
const PER_ROW: &str = "calls a volatile function and is read where it could run once for each \
                       row, which is not supported";
const TWICE: &str = "calls a volatile function and is read in more than one place, which is \
                     not supported here";
const NESTED: &str = "modifies data and is not at the top level, which is not supported";
const FORWARD: &str = "cannot be read here: WITH RECURSIVE naming a later query is not \
                       supported in a write";

/// Where copies of definitions go.
#[derive(Clone, Copy)]
struct Place {
    /// It runs at most once in the statement.
    once: bool,
    /// The executor replaces a data-modifying definition there with its rows.
    replaces: bool,
}

struct Definition {
    cte: CommonTableExpression,
    /// The definitions that it reads. A data-modifying body carries its own.
    reads: Vec<usize>,
    /// It neither modifies data nor reads a query that does, so a copy returns
    /// the same rows.
    copyable: bool,
    /// It calls a volatile function, itself or through what it reads.
    volatile: bool,
    /// The places that run it.
    places: usize,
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
                Vec::new()
            } else {
                at(scope, definition_reads(cte, &self.names(scope)))
            };
            let copyable = !modifies && reads.iter().all(|&id| self.all[id].copyable);
            let volatile = !modifies
                && (crate::executor::cte_evaluates_volatile(cte, self.catalog)
                    || reads.iter().any(|&id| self.all[id].volatile));
            scope.push(self.all.len());
            self.all.push(Definition {
                cte: cte.clone(),
                reads,
                copyable,
                volatile,
                places: 0,
            });
        }
        Ok(())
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
    fn check(
        &self,
        needed: &[usize],
        own: &[CommonTableExpression],
        place: Place,
    ) -> Result<(), CassieError> {
        let mut names = own
            .iter()
            .map(|cte| cte.name.as_str())
            .collect::<HashSet<_>>();
        for &id in needed {
            let definition = &self.all[id];
            let name = definition.cte.name.as_str();
            if !names.insert(name) {
                return Err(refusal(name, HIDDEN));
            }
            if !place.replaces && !definition.copyable {
                return Err(refusal(name, UNREADABLE));
            }
            if !place.once && definition.volatile {
                return Err(refusal(name, PER_ROW));
            }
        }
        Ok(())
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
    fn give(
        &mut self,
        statement: &mut QueryStatement,
        scope: &[usize],
        in_body: bool,
    ) -> Result<(), CassieError> {
        let mut given = Ok(());
        for_each_write_query_mut(statement, &mut |nesting, query| {
            if given.is_ok() {
                let place = Place {
                    once: matches!(nesting, Nesting::Source | Nesting::Cell),
                    replaces: !in_body && nesting != Nesting::Other,
                };
                given = self.copy_into(query, scope, place);
            }
        });
        given
    }

    fn copy_into(
        &mut self,
        query: &mut SelectStatement,
        scope: &[usize],
        place: Place,
    ) -> Result<(), CassieError> {
        // The parser copied the whole list; give what is read instead.
        query.ctes.retain(|cte| !cte.inherited);
        let read = at(scope, query_reads(query, &self.names(scope)));
        let needed = self.closure(read).into_iter().collect::<Vec<_>>();
        self.check(&needed, &query.ctes, place)?;
        inherit_definitions(query, &self.copies(&needed));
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
        self.give(statement, &scope, true)?;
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
        let place = Place {
            once: true,
            replaces: false,
        };
        self.check(&needed, &own, place)?;
        let mut list = self.copies(&needed);
        for cte in &mut list {
            cte.inherited = true;
        }
        list.append(&mut own);
        self.count(run);
        if let Some(slot) = list_mut(statement) {
            *slot = list;
        }
        Ok(())
    }

    fn write(&mut self, statement: &mut QueryStatement) -> Result<(), CassieError> {
        let Some(list) = list_mut(statement) else {
            return Ok(());
        };
        let mut list = std::mem::take(list);
        let mut scope = Vec::new();
        self.add(&mut list, &mut scope, false)?;
        self.give(statement, &scope, false)?;
        // The source is bound over the whole list, and runs once.
        let place = Place {
            once: true,
            replaces: !matches!(statement, QueryStatement::Merge(_)),
        };
        if let Some(source) = mutation_source(statement) {
            let read = at(&scope, source_reads(&source.source, &self.names(&scope)));
            let run = self.closure(read).into_iter().collect::<Vec<_>>();
            self.check(&run, &[], place)?;
            self.count(run);
        }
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
        select.ctes = list;
        Ok(())
    }

    /// A volatile definition must run once, which copies do not do.
    fn check_places(&self) -> Result<(), CassieError> {
        match self
            .all
            .iter()
            .find(|definition| definition.volatile && definition.places > 1)
        {
            Some(definition) => Err(refusal(&definition.cte.name, TWICE)),
            None => Ok(()),
        }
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
        QueryStatement::Select(select) => definitions.query(select)?,
        _ => definitions.write(statement)?,
    }
    definitions.check_places()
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
