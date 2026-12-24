//! Gives data-modifying `WITH` bodies, `ON CONFLICT` and `MERGE` the queries
//! of the statement's `WITH` list that they read, and refuses the statement
//! where one cannot be given. A name in scope never falls back to a table.

use std::collections::BTreeSet;

use cassie_sql::with_reads::{
    definition_reads, for_each_write_query_mut, inherit_definitions, query_reads,
    shadowed_outer_read, statement_reads, WithRead,
};

use super::cte_bodies::cte_is_modifying;
use super::{Catalog, CommonTableExpression, CteQuery, QueryStatement};
use cassie_runtime::CassieError;

struct Definitions {
    list: Vec<CommonTableExpression>,
    /// The earlier queries each definition or body reads.
    reads: Vec<Vec<usize>>,
    /// Whether a query can be copied to a reader: it neither modifies data
    /// nor reads a query that does.
    copyable: Vec<bool>,
}

impl Definitions {
    fn new(list: Vec<CommonTableExpression>) -> Self {
        let reads = list
            .iter()
            .enumerate()
            .map(|(position, cte)| {
                definition_reads(cte, &list)
                    .into_iter()
                    .map(|read| read.index)
                    .filter(|index| *index < position)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let mut copyable = Vec::with_capacity(list.len());
        for (cte, reads) in list.iter().zip(&reads) {
            let shares = !cte_is_modifying(cte) && reads.iter().all(|index| copyable[*index]);
            copyable.push(shares);
        }
        Self {
            list,
            reads,
            copyable,
        }
    }

    /// The copyable queries behind `reads`, those they read included, in the
    /// order of the list.
    fn needed(&self, reads: impl IntoIterator<Item = usize>) -> Vec<CommonTableExpression> {
        self.closure(reads)
            .into_iter()
            .map(|index| self.list[index].clone())
            .collect()
    }

    fn closure(&self, reads: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let mut pending = reads.into_iter().collect::<Vec<_>>();
        let mut found = BTreeSet::new();
        while let Some(index) = pending.pop() {
            if self.copyable[index] && found.insert(index) {
                pending.extend(&self.reads[index]);
            }
        }
        found
    }

    fn refuse(&self, index: usize, reason: &str) -> CassieError {
        CassieError::Unsupported(format!("WITH query \"{}\" {reason}", self.list[index].name))
    }

    /// A volatile query that several places read must run once, which a copy
    /// does not do.
    fn check_volatile(
        &self,
        main: &[WithRead],
        copied: BTreeSet<usize>,
        catalog: &Catalog,
    ) -> Result<(), CassieError> {
        let mut readers = vec![0_usize; self.list.len()];
        for index in main
            .iter()
            .map(|read| read.index)
            .chain(self.reads.iter().flatten().copied())
        {
            readers[index] += 1;
        }
        let mut volatile: Vec<bool> = Vec::with_capacity(self.list.len());
        for (cte, reads) in self.list.iter().zip(&self.reads) {
            let calls =
                !cte_is_modifying(cte) && crate::executor::cte_evaluates_volatile(cte, catalog);
            volatile.push(calls || reads.iter().any(|index| volatile[*index]));
        }
        match copied
            .into_iter()
            .find(|index| volatile[*index] && readers[*index] > 1)
        {
            Some(index) => Err(self.refuse(
                index,
                "calls a volatile function and is read in more than one place, \
                 which is not supported here",
            )),
            None => Ok(()),
        }
    }
}

const UNREADABLE: &str = "cannot be read here: reading a data-modifying WITH query \
                          from this place is not supported";

const UNREADABLE_BY_REDEFINITION: &str = "cannot be read here: an inner WITH list that also \
                                          defines the name is not supported in a write";

/// Rewrites the outermost statement before it is bound.
///
/// # Errors
///
/// Returns `0A000` when a `WITH` name is in scope where it cannot be read.
pub(super) fn prepare(
    statement: &mut QueryStatement,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    let list = match statement {
        QueryStatement::Explain(explain) => {
            return prepare(&mut explain.statement.statement, catalog);
        }
        QueryStatement::Insert(insert) => insert.ctes.clone(),
        QueryStatement::Update(update) => update.ctes.clone(),
        QueryStatement::Delete(delete) => delete.ctes.clone(),
        QueryStatement::Merge(merge) => merge.ctes.clone(),
        // A query passes its definitions on by itself; only its
        // data-modifying bodies do not receive them.
        QueryStatement::Select(select) if select.ctes.iter().any(cte_is_modifying) => {
            select.ctes.clone()
        }
        _ => return Ok(()),
    };
    if list.is_empty() {
        return Ok(());
    }
    let definitions = Definitions::new(list);
    let main = statement_reads(statement, &definitions.list);
    let unreadable = main
        .iter()
        .find(|read| !definitions.copyable[read.index] && !read.backed);
    if let Some(read) = unreadable {
        return Err(definitions.refuse(read.index, UNREADABLE));
    }
    let mut copied = definitions.closure(
        main.iter()
            .filter(|read| !read.backed)
            .map(|read| read.index),
    );
    for (cte, reads) in definitions.list.iter().zip(&definitions.reads) {
        if !cte_is_modifying(cte) {
            continue;
        }
        if let Some(index) = reads.iter().find(|index| !definitions.copyable[**index]) {
            return Err(definitions.refuse(*index, UNREADABLE));
        }
        if let CteQuery::Simple(body) = &cte.query {
            check_own_list(&body.statement, catalog)?;
        }
        copied.extend(definitions.closure(reads.iter().copied()));
    }
    definitions.check_volatile(&main, copied, catalog)?;

    give(statement, &definitions, definitions.list.len())?;
    if let Some(list) = list_mut(statement) {
        for (position, cte) in list.iter_mut().enumerate() {
            if !cte_is_modifying(cte) {
                continue;
            }
            if let CteQuery::Simple(body) = &mut cte.query {
                give_body(&mut body.statement, &definitions, position)?;
            }
        }
    }
    Ok(())
}

/// Checks the `WITH` list of a data-modifying body. A data-modifying query in
/// it would not run. A query of it is not run once per statement either, so a
/// volatile one may have only one reader.
fn check_own_list(body: &QueryStatement, catalog: &Catalog) -> Result<(), CassieError> {
    let own = match body {
        QueryStatement::Insert(insert) => &insert.ctes,
        QueryStatement::Update(update) => &update.ctes,
        QueryStatement::Delete(delete) => &delete.ctes,
        QueryStatement::Merge(merge) => &merge.ctes,
        _ => return Ok(()),
    };
    if own.is_empty() {
        return Ok(());
    }
    if own.iter().any(cte_is_modifying) {
        return Err(CassieError::Unsupported(
            "WITH clause containing a data-modifying statement must be at the top level".into(),
        ));
    }
    let definitions = Definitions::new(own.clone());
    let reads = statement_reads(body, &definitions.list);
    let copied = definitions.closure(reads.iter().map(|read| read.index));
    definitions.check_volatile(&reads, copied, catalog)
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

/// Refuses a list that reads one of `definitions` and also defines its name,
/// which a copy beside the list cannot give.
fn check_shadowed(
    own: &[CommonTableExpression],
    recursive: bool,
    definitions: &[CommonTableExpression],
    reads: &[usize],
) -> Result<(), CassieError> {
    match shadowed_outer_read(own, recursive, definitions, reads) {
        Some(name) => Err(CassieError::Unsupported(format!(
            "WITH query \"{name}\" {UNREADABLE_BY_REDEFINITION}"
        ))),
        None => Ok(()),
    }
}

/// Gives each query nested in a write the definitions before `limit` that it
/// reads.
fn give(
    statement: &mut QueryStatement,
    definitions: &Definitions,
    limit: usize,
) -> Result<(), CassieError> {
    let mut checked = Ok(());
    for_each_write_query_mut(statement, &mut |query| {
        let reads = query_reads(query, &definitions.list)
            .into_iter()
            .map(|read| read.index)
            .filter(|index| *index < limit)
            .collect::<Vec<_>>();
        if checked.is_ok() {
            let visible = &definitions.list[..limit];
            checked = check_shadowed(&query.ctes, query.recursive, visible, &reads);
        }
        inherit_definitions(query, &definitions.needed(reads));
    });
    checked
}

/// A body sees the definitions before it: its nested queries receive them, and
/// its own list those its source reads.
fn give_body(
    body: &mut QueryStatement,
    definitions: &Definitions,
    position: usize,
) -> Result<(), CassieError> {
    let reads = statement_reads(body, &definitions.list);
    give(body, definitions, position)?;
    let Some(own) = list_mut(body) else {
        return Ok(());
    };
    let has_own = !own.is_empty();
    let reads = reads
        .into_iter()
        .filter(|read| read.in_source || has_own)
        .map(|read| read.index)
        .filter(|index| *index < position)
        .collect::<Vec<_>>();
    check_shadowed(own, false, &definitions.list[..position], &reads)?;
    let inherited = definitions
        .needed(reads)
        .into_iter()
        .filter(|cte| !own.iter().any(|inner| inner.name == cte.name))
        .collect::<Vec<_>>();
    own.splice(0..0, inherited);
    Ok(())
}
