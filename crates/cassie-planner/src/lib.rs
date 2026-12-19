//! Scope-aware CTE dependency analysis and join optimization over SQL syntax.

pub mod logical;
pub mod optimizer;
pub mod physical;
mod runtime_controls;

use cassie_sql::ast::{
    CommonTableExpression, CteQuery, Expr, OrderExpr, ParsedStatement, QuerySource, QueryStatement,
    SelectItem, SelectSet, SelectStatement,
};
use std::ops::ControlFlow;

/// Resources borrowed from the statement during dependency analysis.
pub trait Controls {
    type Error;
    type Reservation;
    /// # Errors
    /// Reports cancellation or deadline expiry.
    fn check_interruption(&self) -> Result<(), Self::Error>;
    /// # Errors
    /// Reports failure to admit the scope stack or a dependency mask.
    fn reserve_query_memory(&self, bytes: usize) -> Result<Self::Reservation, Self::Error>;
    fn depth_error() -> Self::Error;
}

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

pub struct LiveCtes<R> {
    states: Vec<u8>,
    _memory: R,
}
impl<R> LiveCtes<R> {
    #[must_use]
    pub fn contains(&self, index: usize) -> bool {
        self.states[index] != 0
    }
}
struct Scope<'a, A, R> {
    ctes: &'a [CommonTableExpression<A>],
    visible: usize,
    live: LiveCtes<R>,
}
struct Walk<'a, A, C: Controls> {
    scopes: Vec<Scope<'a, A, C::Reservation>>,
    controls: &'a C,
}

/// Compute the reached CTEs and retain the reservation for the returned mask.
///
/// # Errors
/// Reports interruption, excessive nesting, or failed memory admission.
pub fn used<'a, A, C: Controls>(
    select: &SelectParts<'a, A>,
    controls: &'a C,
) -> Result<LiveCtes<C::Reservation>, C::Error> {
    controls.check_interruption()?;
    if select.ctes.is_empty() {
        return Ok(LiveCtes {
            states: Vec::new(),
            _memory: controls.reserve_query_memory(0)?,
        });
    }
    // Bound the scope stack before allocating it; every live mask has its own lease.
    let _stack_memory =
        controls.reserve_query_memory(size_of::<Scope<'_, A, C::Reservation>>() * MAX_DEPTH)?;
    Walk {
        scopes: Vec::with_capacity(MAX_DEPTH),
        controls,
    }
    .select(select, 0)
}

impl<'a, A, C: Controls> Walk<'a, A, C> {
    fn check(&self, depth: usize) -> Result<(), C::Error> {
        self.controls.check_interruption()?;
        if depth >= MAX_DEPTH {
            return Err(C::depth_error());
        }
        Ok(())
    }
    fn select(
        &mut self,
        select: &SelectParts<'a, A>,
        depth: usize,
    ) -> Result<LiveCtes<C::Reservation>, C::Error> {
        self.check(depth)?;
        let memory = self.controls.reserve_query_memory(select.ctes.len())?;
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
    ) -> Result<(), C::Error> {
        self.check(depth)?;
        if let QueryStatement::Select(select) = &statement.statement {
            self.select(&SelectParts::of(select), depth + 1)?;
        }
        Ok(())
    }
    fn relation(&mut self, name: &str) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(index) = scope.ctes[..scope.visible]
                .iter()
                .position(|cte| cte.name == *name)
            {
                if scope.live.states[index] == 0 {
                    scope.live.states[index] = 1;
                }
                return;
            }
        }
    }
    fn source(&mut self, source: &'a QuerySource<A>, depth: usize) -> Result<(), C::Error> {
        self.check(depth)?;
        match source {
            QuerySource::Cte(name) => self.relation(name),
            QuerySource::Collection(path) => {
                let mut names = path.values();
                if let Some(name) = names.next() {
                    if names.next().is_none() {
                        self.relation(name);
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
    fn expr(&mut self, expr: &'a Expr<A>, depth: usize) -> Result<(), C::Error> {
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
