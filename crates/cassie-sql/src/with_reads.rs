//! Where a statement reads the names of a `WITH` list, and how a nested query
//! receives the definitions.
//!
//! A name is read where no inner list declares it, and a later name wins over
//! an earlier one that is spelled the same. The copies of definitions that a
//! nested query inherited are not walked: they are not reads of their own.

use std::ops::ControlFlow;

use crate::ast::{
    ArraySubscript, CommonTableExpression, CteQuery, Expr, IdentifierPath, InsertConflictAction,
    InsertSource, InsertStatement, MergeAction, MergeStatement, ParsedStatement, QuerySource,
    QueryStatement, RowSubqueryAssignment, SelectItem, SelectStatement, UpdateStatement,
};

/// The positions in `names` that a query reads, one for each place.
#[must_use]
pub fn query_reads<A>(query: &SelectStatement<A>, names: &[&str]) -> Vec<usize> {
    let mut walker = Walker::new(names);
    walker.select(query);
    walker.found
}

/// [`query_reads`] for the body of one definition. A recursive definition
/// reads its own name and not an earlier one that is spelled the same.
#[must_use]
pub fn definition_reads<A>(definition: &CommonTableExpression<A>, names: &[&str]) -> Vec<usize> {
    let mut walker = Walker::new(names);
    walker.own_name(definition);
    walker.definition(definition);
    walker.found
}

/// The order in which each definition of a `WITH RECURSIVE` list comes after the
/// ones that it reads, which may be later ones. `None` when two of them read
/// each other.
#[must_use]
pub fn read_order<A>(definitions: &[CommonTableExpression<A>]) -> Option<Vec<usize>> {
    let names = definitions
        .iter()
        .map(|definition| definition.name.as_str())
        .collect::<Vec<_>>();
    let mut waiting = definitions
        .iter()
        .enumerate()
        .map(|(position, definition)| {
            let mut reads = definition_reads(definition, &names);
            reads.retain(|read| *read != position);
            (position, reads)
        })
        .collect::<Vec<_>>();
    let mut order = Vec::with_capacity(waiting.len());
    while !waiting.is_empty() {
        let next = waiting
            .iter()
            .position(|(_, reads)| reads.iter().all(|read| order.contains(read)))?;
        order.push(waiting.remove(next).0);
    }
    Some(order)
}

/// [`query_reads`] for the source that a write joins.
#[must_use]
pub fn source_reads<A>(source: &QuerySource<A>, names: &[&str]) -> Vec<usize> {
    let mut walker = Walker::new(names);
    walker.source(source);
    walker.found
}

/// The first name that a definition of a `WITH RECURSIVE` list nested in the
/// statement reads before the list declares it.
#[must_use]
pub fn forward_reference<A>(statement: &QueryStatement<A>) -> Option<String> {
    let mut walker = Walker::new(&[]);
    walker.statement(statement);
    walker.forward
}

/// Puts `definitions` before the query's own, marked as inherited. An inner
/// definition of the same name shadows the outer one.
pub fn inherit_definitions<A: Clone>(
    query: &mut SelectStatement<A>,
    definitions: &[CommonTableExpression<A>],
) {
    let inherited = definitions
        .iter()
        .filter(|cte| !query.ctes.iter().any(|inner| inner.name == cte.name))
        .cloned()
        .map(|mut cte| {
            cte.inherited = true;
            cte
        })
        .collect::<Vec<_>>();
    query.recursive |= inherited
        .iter()
        .any(|cte| matches!(cte.query, CteQuery::Recursive { .. }));
    query.ctes.splice(0..0, inherited);
}

/// Where in a write a nested query stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nesting {
    /// The source query of `INSERT ... SELECT`, which runs once.
    Source,
    /// A cell of `VALUES`, which runs once.
    Cell,
    /// `SET`, `WHERE` or `RETURNING` of an `INSERT`, `UPDATE` or `DELETE`,
    /// which may run once for each row.
    Clause,
    /// `ON CONFLICT`, an array subscript, a window function or a part of
    /// `MERGE`, which may run once for each row.
    Other,
}

/// Visits the outermost queries a write nests in its clauses. The source of
/// `UPDATE ... FROM`, `DELETE ... USING` and `MERGE ... USING` is not one.
pub fn for_each_write_query_mut<A>(
    statement: &mut QueryStatement<A>,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    match statement {
        QueryStatement::Insert(insert) => insert_mut(insert, visit),
        QueryStatement::Update(update) => update_mut(update, visit),
        QueryStatement::Delete(delete) => {
            if let Some(expr) = &mut delete.filter {
                expression_mut(expr, Nesting::Clause, visit);
            }
            items_mut(&mut delete.returning, Nesting::Clause, visit);
        }
        QueryStatement::Merge(merge) => merge_mut(merge, visit),
        _ => {}
    }
}

fn insert_mut<A>(
    insert: &mut InsertStatement<A>,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    match &mut insert.source {
        InsertSource::Select(select) => visit(Nesting::Source, select),
        InsertSource::Values(rows) => {
            for expr in rows.iter_mut().flatten() {
                expression_mut(expr, Nesting::Cell, visit);
            }
        }
    }
    for target in &mut insert.array_targets {
        for subscript in &mut target.subscripts {
            match subscript {
                ArraySubscript::Index(expr) => expression_mut(expr, Nesting::Other, visit),
                ArraySubscript::Slice { lower, upper } => {
                    for expr in lower.iter_mut().chain(upper) {
                        expression_mut(expr, Nesting::Other, visit);
                    }
                }
            }
        }
    }
    if let Some(conflict) = &mut insert.on_conflict {
        for expr in conflict
            .target_expressions
            .iter_mut()
            .chain(&mut conflict.target_predicate)
        {
            expression_mut(expr, Nesting::Other, visit);
        }
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut conflict.action
        {
            for (_, expr) in assignments {
                expression_mut(expr, Nesting::Other, visit);
            }
            if let Some(expr) = filter {
                expression_mut(expr, Nesting::Other, visit);
            }
        }
        row_queries_mut(&mut conflict.update_row_subqueries, Nesting::Other, visit);
    }
    items_mut(&mut insert.returning, Nesting::Clause, visit);
}

fn update_mut<A>(
    update: &mut UpdateStatement<A>,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    for (_, expr) in &mut update.assignments {
        expression_mut(expr, Nesting::Clause, visit);
    }
    for target in &mut update.array_targets {
        for subscript in &mut target.subscripts {
            match subscript {
                ArraySubscript::Index(expr) => expression_mut(expr, Nesting::Other, visit),
                ArraySubscript::Slice { lower, upper } => {
                    for expr in lower.iter_mut().chain(upper) {
                        expression_mut(expr, Nesting::Other, visit);
                    }
                }
            }
        }
    }
    if let Some(expr) = &mut update.filter {
        expression_mut(expr, Nesting::Clause, visit);
    }
    row_queries_mut(&mut update.row_subqueries, Nesting::Clause, visit);
    items_mut(&mut update.returning, Nesting::Clause, visit);
}

fn merge_mut<A>(
    merge: &mut MergeStatement<A>,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    expression_mut(&mut merge.on, Nesting::Other, visit);
    for clause in &mut merge.clauses {
        if let Some(expr) = &mut clause.condition {
            expression_mut(expr, Nesting::Other, visit);
        }
        match &mut clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                for (_, expr) in assignments {
                    expression_mut(expr, Nesting::Other, visit);
                }
                row_queries_mut(row_subqueries, Nesting::Other, visit);
            }
            MergeAction::Insert { values, .. } => {
                for expr in values.iter_mut().flatten() {
                    expression_mut(expr, Nesting::Other, visit);
                }
            }
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    items_mut(&mut merge.returning, Nesting::Other, visit);
}

fn row_queries_mut<A>(
    assignments: &mut [RowSubqueryAssignment<A>],
    nesting: Nesting,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    for assignment in assignments {
        parsed_mut(&mut assignment.query, nesting, visit);
    }
}

fn items_mut<A>(
    items: &mut [SelectItem<A>],
    nesting: Nesting,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => expression_mut(expr, nesting, visit),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    expression_mut(expr, nesting, visit);
                }
            }
            SelectItem::WindowFunction { function, .. } => {
                for expr in function
                    .args
                    .iter_mut()
                    .chain(function.filter.as_deref_mut())
                    .chain(&mut function.partition_by)
                    .chain(function.order_by.iter_mut().map(|order| &mut order.expr))
                {
                    expression_mut(expr, Nesting::Other, visit);
                }
            }
            SelectItem::Wildcard | SelectItem::Column { .. } => {}
        }
    }
}

fn expression_mut<A>(
    expr: &mut Expr<A>,
    nesting: Nesting,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    if let Some(query) = expr.subquery_statement_mut() {
        parsed_mut(query, nesting, visit);
    }
    let _ = expr.try_visit_children_mut(|child| {
        expression_mut(child, nesting, visit);
        Ok::<_, ()>(())
    });
}

fn parsed_mut<A>(
    query: &mut ParsedStatement<A>,
    nesting: Nesting,
    visit: &mut dyn FnMut(Nesting, &mut SelectStatement<A>),
) {
    if let QueryStatement::Select(select) = &mut query.statement {
        visit(nesting, select);
    }
}

struct Walker<'n> {
    names: &'n [&'n str],
    /// The names that inner lists declare where the walk stands.
    declared: Vec<String>,
    found: Vec<usize>,
    forward: Option<String>,
}

impl<'n> Walker<'n> {
    fn new(names: &'n [&'n str]) -> Self {
        Self {
            names,
            declared: Vec::new(),
            found: Vec::new(),
            forward: None,
        }
    }

    fn name(&mut self, name: &str) {
        if self.declared.iter().any(|declared| declared == name) {
            return;
        }
        if let Some(index) = self.names.iter().rposition(|known| *known == name) {
            self.found.push(index);
        }
    }

    fn relation(&mut self, path: &IdentifierPath) {
        // A qualified name is always a table.
        if let [component] = path.components() {
            self.name(component.value());
        }
    }

    fn own_name<A>(&mut self, cte: &CommonTableExpression<A>) {
        if matches!(cte.query, CteQuery::Recursive { .. }) {
            self.declared.push(cte.name.clone());
        }
    }

    fn definition<A>(&mut self, cte: &CommonTableExpression<A>) {
        match &cte.query {
            CteQuery::Simple(query) => self.statement(&query.statement),
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                self.statement(&base.statement);
                self.statement(&recursive.statement);
            }
        }
    }

    /// The `WITH` list of a walked query or write. Its names stay declared
    /// until the query or write ends.
    fn definitions<A>(&mut self, ctes: &[CommonTableExpression<A>]) {
        for cte in ctes.iter().filter(|cte| !cte.inherited) {
            self.own_name(cte);
            self.definition(cte);
            self.declared.push(cte.name.clone());
        }
    }

    fn note_forward_reference<A>(&mut self, ctes: &[CommonTableExpression<A>]) {
        for (position, cte) in ctes.iter().enumerate() {
            if cte.inherited {
                continue;
            }
            let later = ctes[position + 1..]
                .iter()
                .map(|cte| cte.name.as_str())
                .collect::<Vec<_>>();
            if let Some(index) = definition_reads(cte, &later).into_iter().next() {
                self.forward.get_or_insert_with(|| later[index].to_owned());
            }
        }
    }

    fn statement<A>(&mut self, statement: &QueryStatement<A>) {
        let depth = self.declared.len();
        match statement {
            QueryStatement::Select(select) => self.select(select),
            QueryStatement::Insert(insert) => self.insert(insert),
            QueryStatement::Update(update) => self.update(update),
            QueryStatement::Delete(delete) => {
                self.definitions(&delete.ctes);
                if let Some(using) = &delete.using {
                    self.source(&using.source);
                }
                if let Some(expr) = &delete.filter {
                    self.expression(expr);
                }
                self.items(&delete.returning);
            }
            QueryStatement::Merge(merge) => self.merge(merge),
            _ => {}
        }
        self.declared.truncate(depth);
    }

    fn insert<A>(&mut self, insert: &InsertStatement<A>) {
        self.definitions(&insert.ctes);
        match &insert.source {
            InsertSource::Select(select) => self.select(select),
            InsertSource::Values(rows) => {
                for expr in rows.iter().flatten() {
                    self.expression(expr);
                }
            }
        }
        for target in &insert.array_targets {
            for subscript in &target.subscripts {
                match subscript {
                    ArraySubscript::Index(expr) => self.expression(expr),
                    ArraySubscript::Slice { lower, upper } => {
                        for expr in lower.iter().chain(upper) {
                            self.expression(expr);
                        }
                    }
                }
            }
        }
        if let Some(conflict) = &insert.on_conflict {
            for expr in conflict
                .target_expressions
                .iter()
                .chain(&conflict.target_predicate)
            {
                self.expression(expr);
            }
            if let InsertConflictAction::DoUpdate {
                assignments,
                filter,
            } = &conflict.action
            {
                for (_, expr) in assignments {
                    self.expression(expr);
                }
                if let Some(expr) = filter {
                    self.expression(expr);
                }
            }
            self.row_queries(&conflict.update_row_subqueries);
        }
        self.items(&insert.returning);
    }

    fn update<A>(&mut self, update: &UpdateStatement<A>) {
        self.definitions(&update.ctes);
        if let Some(from) = &update.from {
            self.source(&from.source);
        }
        for (_, expr) in &update.assignments {
            self.expression(expr);
        }
        for target in &update.array_targets {
            for subscript in &target.subscripts {
                match subscript {
                    ArraySubscript::Index(expr) => self.expression(expr),
                    ArraySubscript::Slice { lower, upper } => {
                        for expr in lower.iter().chain(upper) {
                            self.expression(expr);
                        }
                    }
                }
            }
        }
        if let Some(expr) = &update.filter {
            self.expression(expr);
        }
        self.row_queries(&update.row_subqueries);
        self.items(&update.returning);
    }

    fn merge<A>(&mut self, merge: &MergeStatement<A>) {
        self.definitions(&merge.ctes);
        self.source(&merge.source.source);
        self.expression(&merge.on);
        for clause in &merge.clauses {
            if let Some(expr) = &clause.condition {
                self.expression(expr);
            }
            match &clause.action {
                MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    for (_, expr) in assignments {
                        self.expression(expr);
                    }
                    self.row_queries(row_subqueries);
                }
                MergeAction::Insert { values, .. } => {
                    for expr in values.iter().flatten() {
                        self.expression(expr);
                    }
                }
                MergeAction::Delete | MergeAction::DoNothing => {}
            }
        }
        self.items(&merge.returning);
    }

    fn row_queries<A>(&mut self, assignments: &[RowSubqueryAssignment<A>]) {
        for assignment in assignments {
            self.statement(&assignment.query.statement);
        }
    }

    fn select<A>(&mut self, select: &SelectStatement<A>) {
        let depth = self.declared.len();
        if select.recursive {
            self.note_forward_reference(&select.ctes);
        }
        self.definitions(&select.ctes);
        self.source(&select.source);
        self.items(&select.projection);
        for expr in select
            .filter
            .iter()
            .chain(&select.distinct_on)
            .chain(&select.group_by)
            .chain(&select.having)
            .chain(&select.limit)
            .chain(&select.offset)
        {
            self.expression(expr);
        }
        for order in &select.order {
            self.expression(&order.expr);
        }
        if let Some(set) = &select.set {
            self.select(&set.right);
        }
        self.declared.truncate(depth);
    }

    fn source<A>(&mut self, source: &QuerySource<A>) {
        match source {
            QuerySource::Collection(path) => self.relation(path),
            QuerySource::Cte(name) => self.name(name),
            QuerySource::Values { rows } => {
                for expr in rows.iter().flatten() {
                    self.expression(expr);
                }
            }
            QuerySource::Aliased { source, .. } => self.source(source),
            QuerySource::TableSample {
                source,
                rate,
                repeatable,
                ..
            } => {
                self.source(source);
                self.expression(rate);
                if let Some(seed) = repeatable {
                    self.expression(seed);
                }
            }
            QuerySource::TableFunction { function, form, .. } => {
                for expr in function
                    .expressions()
                    .chain(form.iter().flat_map(|form| form.graph_expressions()))
                {
                    self.expression(expr);
                }
            }
            QuerySource::Subquery { select, .. } => self.select(select),
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.source(left);
                self.source(right);
                self.expression(on);
            }
            QuerySource::SingleRow => {}
        }
    }

    fn items<A>(&mut self, items: &[SelectItem<A>]) {
        for item in items {
            match item {
                SelectItem::Expr { expr, .. } => self.expression(expr),
                SelectItem::Function { function, .. } => {
                    for expr in function.expressions() {
                        self.expression(expr);
                    }
                }
                SelectItem::WindowFunction { function, .. } => {
                    for expr in function
                        .args
                        .iter()
                        .chain(function.filter.as_deref())
                        .chain(&function.partition_by)
                        .chain(function.order_by.iter().map(|order| &order.expr))
                    {
                        self.expression(expr);
                    }
                }
                SelectItem::Wildcard | SelectItem::Column { .. } => {}
            }
        }
    }

    fn expression<A>(&mut self, expr: &Expr<A>) {
        if let Some(query) = expr.subquery_statement() {
            self.statement(&query.statement);
        }
        let _ = expr.try_for_each_child(|child| {
            self.expression(child);
            ControlFlow::<()>::Continue(())
        });
    }
}

/// Under `WITH RECURSIVE`, a definition of a write may name a later query of
/// the list, or a data-modifying one itself. That is not supported, and a
/// table of the same name must not be read instead; returns the name.
#[must_use]
pub fn unsupported_recursive_read<A>(
    list: &[CommonTableExpression<A>],
    writes: bool,
) -> Option<&str> {
    let modifies = |cte: &CommonTableExpression<A>| {
        matches!(&cte.query, CteQuery::Simple(query) if matches!(
            query.statement,
            QueryStatement::Insert(_)
                | QueryStatement::Update(_)
                | QueryStatement::Delete(_)
                | QueryStatement::Merge(_)
        ))
    };
    if !writes && !list.iter().any(modifies) {
        return None;
    }
    let names = list.iter().map(|cte| cte.name.as_str()).collect::<Vec<_>>();
    list.iter().enumerate().find_map(|(position, cte)| {
        definition_reads(cte, &names)
            .into_iter()
            .find(|index| *index > position || (*index == position && modifies(cte)))
            .map(|index| list[index].name.as_str())
    })
}
