//! Scope-aware CTE dependency analysis and join optimization over SQL syntax.

pub mod logical;
pub mod optimizer;
pub mod physical;

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;
use cassie_sql::ast::{
    CommonTableExpression, CteQuery, Expr, OrderExpr, ParsedStatement, QuerySource, QueryStatement,
    SelectItem, SelectSet, SelectStatement,
};
use std::ops::ControlFlow;

pub struct SelectParts<'a, A> {
    pub ctes: &'a [CommonTableExpression<A>],
    pub source: &'a QuerySource<A>,
    pub projection: &'a [SelectItem<A>],
    pub filter: Option<&'a Expr<A>>,
    pub group_by: &'a [Expr<A>],
    pub having: Option<&'a Expr<A>>,
    pub order: &'a [OrderExpr<A>],
    pub distinct_on: &'a [Expr<A>],
    pub limit: Option<&'a Expr<A>>,
    pub offset: Option<&'a Expr<A>>,
    pub set: Option<&'a SelectSet<A>>,
}

impl<'a, A> SelectParts<'a, A> {
    #[must_use]
    pub fn of(select: &'a SelectStatement<A>) -> Self {
        Self {
            ctes: &select.ctes,
            source: &select.source,
            projection: &select.projection,
            filter: select.filter.as_ref(),
            group_by: &select.group_by,
            having: select.having.as_ref(),
            order: &select.order,
            distinct_on: &select.distinct_on,
            limit: select.limit.as_ref(),
            offset: select.offset.as_ref(),
            set: select.set.as_deref(),
        }
    }
}

const MAX_DEPTH: usize = 128;

pub struct LiveCtes {
    states: Vec<u8>,
    _memory: QueryMemoryReservation,
}
impl LiveCtes {
    #[must_use]
    pub fn contains(&self, index: usize) -> bool {
        self.states[index] != 0
    }
}
struct Scope<'a, A> {
    ctes: &'a [CommonTableExpression<A>],
    visible: usize,
    live: LiveCtes,
}
struct Walk<'a, A> {
    scopes: Vec<Scope<'a, A>>,
    scope_memory: QueryMemoryReservation,
    controls: &'a QueryExecutionControls,
    collections: Option<(Vec<&'a str>, QueryMemoryReservation)>,
}

/// Compute the reached CTEs and retain the reservation for the returned mask.
///
/// # Errors
/// Reports interruption, excessive nesting, or failed memory admission.
pub fn used<'a, A>(
    select: &SelectParts<'a, A>,
    controls: &'a QueryExecutionControls,
) -> Result<LiveCtes, CassieError> {
    controls.check_interruption()?;
    if select.ctes.is_empty() {
        return Ok(LiveCtes {
            states: Vec::new(),
            _memory: controls.reserve_query_memory(0)?,
        });
    }
    // Bound the scope stack before allocating it; every live mask has its own lease.
    let scope_memory = controls.reserve_query_memory(size_of::<Scope<'_, A>>() * MAX_DEPTH)?;
    Walk {
        scopes: Vec::with_capacity(MAX_DEPTH),
        scope_memory,
        controls,
        collections: None,
    }
    .select(select, 0)
}

impl<'a, A> Walk<'a, A> {
    fn check(&self, depth: usize) -> Result<(), CassieError> {
        self.controls.check_interruption()?;
        if depth >= MAX_DEPTH {
            return Err(CassieError::ResourceLimit(
                "CTE dependency nesting exceeds 128 levels".into(),
            ));
        }
        Ok(())
    }
    fn select(
        &mut self,
        select: &SelectParts<'a, A>,
        depth: usize,
    ) -> Result<LiveCtes, CassieError> {
        self.check(depth)?;
        let memory = self.controls.reserve_query_memory(select.ctes.len())?;
        cassie_runtime::memory::owned::grow_vec(&mut self.scopes, 1, &mut self.scope_memory)?;
        self.scopes.push(Scope {
            ctes: select.ctes,
            visible: select.ctes.len(),
            live: LiveCtes {
                states: vec![0; select.ctes.len()],
                _memory: memory,
            },
        });
        self.source(select.source, depth + 1)?;
        for item in select.projection {
            match item {
                SelectItem::Expr { expr, .. } => self.expr(expr, depth + 1)?,
                SelectItem::Function { function, .. } => {
                    for expr in function.expressions() {
                        self.expr(expr, depth + 1)?;
                    }
                }
                SelectItem::WindowFunction { function, .. } => {
                    for expr in function
                        .args
                        .iter()
                        .chain(function.filter.as_deref())
                        .chain(&function.partition_by)
                        .chain(function.order_by.iter().map(|o| &o.expr))
                    {
                        self.expr(expr, depth + 1)?;
                    }
                }
                SelectItem::Wildcard | SelectItem::Column { .. } => {}
            }
        }
        for expr in select
            .filter
            .into_iter()
            .chain(select.group_by)
            .chain(select.having)
            .chain(select.order.iter().map(|o| &o.expr))
            .chain(select.distinct_on)
            .chain(select.limit)
            .chain(select.offset)
        {
            self.expr(expr, depth + 1)?;
        }
        if let Some(set) = select.set {
            self.select(&SelectParts::of(&set.right), depth + 1)?;
        }
        let scope = self.scopes.len() - 1;
        // Data-changing CTEs must never be discarded because their result is unused.
        for (i, cte) in select.ctes.iter().enumerate() {
            if !matches!(&cte.query, CteQuery::Simple(p) if matches!(p.statement, QueryStatement::Select(_)))
                && !matches!(cte.query, CteQuery::Recursive { .. })
            {
                self.scopes[scope].live.states[i] = 1;
            }
        }
        while let Some(index) = self.scopes[scope]
            .live
            .states
            .iter()
            .position(|state| *state == 1)
        {
            self.check(depth)?;
            self.scopes[scope].live.states[index] = 2;
            let cte = &select.ctes[index];
            self.scopes[scope].visible =
                index + usize::from(matches!(cte.query, CteQuery::Recursive { .. }));
            match &cte.query {
                CteQuery::Simple(statement) => self.statement(statement, depth + 1)?,
                CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.statement(base, depth + 1)?;
                    self.statement(recursive, depth + 1)?;
                }
            }
        }
        Ok(self.scopes.pop().expect("scope pushed above").live)
    }
    fn statement(
        &mut self,
        statement: &'a ParsedStatement<A>,
        depth: usize,
    ) -> Result<(), CassieError> {
        self.check(depth)?;
        if let QueryStatement::Select(select) = &statement.statement {
            self.select(&SelectParts::of(select), depth + 1)?;
        }
        Ok(())
    }
    fn relation(&mut self, name: &str) -> bool {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(index) = scope.ctes[..scope.visible]
                .iter()
                .position(|cte| cte.name == *name)
            {
                if scope.live.states[index] == 0 {
                    scope.live.states[index] = 1;
                }
                return true;
            }
        }
        false
    }
    fn source(&mut self, source: &'a QuerySource<A>, depth: usize) -> Result<(), CassieError> {
        self.check(depth)?;
        match source {
            QuerySource::Cte(name) => {
                self.relation(name);
            }
            QuerySource::Collection(path) => {
                let mut names = path.values();
                let is_cte = names
                    .next()
                    .is_some_and(|name| names.next().is_none() && self.relation(name));
                if !is_cte {
                    if let Some((collections, memory)) = &mut self.collections {
                        cassie_runtime::memory::owned::grow_vec(collections, 1, memory)?;
                        collections.push(path.as_str());
                    }
                }
            }
            QuerySource::Aliased { source, .. } => self.source(source, depth + 1)?,
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.source(source, depth + 1)?;
                self.expr(rate, depth + 1)?;
                if let Some(seed) = repeatable {
                    self.expr(seed, depth + 1)?;
                }
            }
            QuerySource::Subquery { select, .. } => {
                self.select(&SelectParts::of(select), depth + 1)?;
            }
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.source(left, depth + 1)?;
                self.source(right, depth + 1)?;
                self.expr(on, depth + 1)?;
            }
            QuerySource::Values { rows } => {
                for expr in rows.iter().flatten() {
                    self.expr(expr, depth + 1)?;
                }
            }
            QuerySource::TableFunction { function, .. } => {
                for expr in function.expressions() {
                    self.expr(expr, depth + 1)?;
                }
            }
            QuerySource::SingleRow => {}
        }
        Ok(())
    }
    fn expr(&mut self, expr: &'a Expr<A>, depth: usize) -> Result<(), CassieError> {
        // A FROM-only statistics walk has no CTE dependencies to discover
        // in expressions without a visible definition. Keep ordinary filters
        // out of the CTE depth limit, as in used() for an empty WITH list.
        if self.collections.is_some() && self.scopes.iter().all(|scope| scope.ctes.is_empty()) {
            return self.controls.check_interruption();
        }
        self.check(depth)?;
        if let Expr::Exists(statement) = expr {
            return self.statement(statement, depth + 1);
        }
        if let Expr::Subquery(subquery) = expr {
            self.statement(&subquery.query, depth + 1)?;
        }
        match expr.try_for_each_child(|child| match self.expr(child, depth + 1) {
            Ok(()) => ControlFlow::Continue(()),
            Err(e) => ControlFlow::Break(e),
        }) {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests;
