//! Where a statement reads the names of a `WITH` list, and how a nested query
//! receives the definitions.

use std::fmt::Debug;
use std::ops::ControlFlow;

use crate::ast::{
    ArraySubscript, CommonTableExpression, CteQuery, Expr, IdentifierPath, InsertConflictAction,
    InsertSource, InsertStatement, MergeAction, MergeStatement, MutationSource, ParsedStatement,
    QuerySource, QueryStatement, RowSubqueryAssignment, SelectItem, SelectStatement,
    UpdateStatement,
};

/// One place that reads a name of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WithRead {
    /// Position of the query in the list.
    pub index: usize,
    /// A copy of the definition is in scope there, so the name resolves to it.
    pub backed: bool,
    /// The read is in the `FROM` or `USING` source of the walked write.
    pub in_source: bool,
}

/// The reads of `list` in a statement. Copies of the list's definitions are
/// not walked, and an inner `WITH` query of the same name shadows the list.
#[must_use]
pub fn statement_reads<A: Debug>(
    statement: &QueryStatement<A>,
    list: &[CommonTableExpression<A>],
) -> Vec<WithRead> {
    let mut walker = Walker::new(list);
    walker.statement(statement);
    walker.found
}

/// [`statement_reads`] for one query.
#[must_use]
pub fn query_reads<A: Debug>(
    query: &SelectStatement<A>,
    list: &[CommonTableExpression<A>],
) -> Vec<WithRead> {
    let mut walker = Walker::new(list);
    walker.select(query);
    walker.found
}

/// The reads of `list` in the body of one definition.
#[must_use]
pub fn definition_reads<A: Debug>(
    definition: &CommonTableExpression<A>,
    list: &[CommonTableExpression<A>],
) -> Vec<WithRead> {
    let mut walker = Walker::new(list);
    walker.definition(definition);
    walker.found
}

/// The name a query would read wrongly once it gets copies of `definitions`
/// beside its own list `own`, where `reads` are the definitions it reads. An
/// own definition of the same name shadows a copy, so it cannot be read by an
/// own definition that comes before the one of that name, nor by a copied
/// definition. PostgreSQL reads the outer query in both places.
#[must_use]
pub fn shadowed_outer_read<A: Debug>(
    own: &[CommonTableExpression<A>],
    recursive: bool,
    definitions: &[CommonTableExpression<A>],
    reads: &[usize],
) -> Option<String> {
    let outer = Walker::new(definitions);
    let redefines = |from: usize, index: usize| {
        own[from..]
            .iter()
            .any(|cte| cte.name == definitions[index].name && !outer.is_copy(cte))
    };
    let reads_of = |cte: &CommonTableExpression<A>| {
        definition_reads(cte, definitions)
            .into_iter()
            .filter(|read| !read.backed)
            .map(|read| read.index)
            .collect::<Vec<_>>()
    };
    let mut pending = reads.to_vec();
    for (position, cte) in own.iter().enumerate() {
        for index in reads_of(cte) {
            // Every name of a recursive list is in scope throughout it.
            if !recursive && redefines(position, index) {
                return Some(definitions[index].name.clone());
            }
            pending.push(index);
        }
    }
    let mut copied = vec![false; definitions.len()];
    while let Some(index) = pending.pop() {
        if copied[index] || redefines(0, index) {
            continue;
        }
        copied[index] = true;
        for earlier in reads_of(&definitions[index]) {
            if earlier >= index {
                continue;
            }
            if redefines(0, earlier) {
                return Some(definitions[earlier].name.clone());
            }
            pending.push(earlier);
        }
    }
    None
}

/// Puts `definitions` before the query's own. An inner definition of the same
/// name shadows the outer one.
pub fn inherit_definitions<A: Clone>(
    query: &mut SelectStatement<A>,
    definitions: &[CommonTableExpression<A>],
) {
    let inherited = definitions
        .iter()
        .filter(|cte| !query.ctes.iter().any(|inner| inner.name == cte.name))
        .cloned()
        .collect::<Vec<_>>();
    query.recursive |= inherited
        .iter()
        .any(|cte| matches!(cte.query, CteQuery::Recursive { .. }));
    query.ctes.splice(0..0, inherited);
}

/// Visits the outermost queries a write nests in its clauses. The source of
/// `UPDATE ... FROM`, `DELETE ... USING` and `MERGE ... USING` is not one.
pub fn for_each_write_query_mut<A>(
    statement: &mut QueryStatement<A>,
    visit: &mut dyn FnMut(&mut SelectStatement<A>),
) {
    match statement {
        QueryStatement::Insert(insert) => insert_mut(insert, visit),
        QueryStatement::Update(update) => update_mut(update, visit),
        QueryStatement::Delete(delete) => {
            if let Some(expr) = &mut delete.filter {
                expression_mut(expr, visit);
            }
            items_mut(&mut delete.returning, visit);
        }
        QueryStatement::Merge(merge) => merge_mut(merge, visit),
        _ => {}
    }
}

fn insert_mut<A>(insert: &mut InsertStatement<A>, visit: &mut dyn FnMut(&mut SelectStatement<A>)) {
    match &mut insert.source {
        InsertSource::Select(select) => visit(select),
        InsertSource::Values(rows) => {
            for expr in rows.iter_mut().flatten() {
                expression_mut(expr, visit);
            }
        }
    }
    if let Some(conflict) = &mut insert.on_conflict {
        if let InsertConflictAction::DoUpdate {
            assignments,
            filter,
        } = &mut conflict.action
        {
            for (_, expr) in assignments {
                expression_mut(expr, visit);
            }
            if let Some(expr) = filter {
                expression_mut(expr, visit);
            }
        }
        row_queries_mut(&mut conflict.update_row_subqueries, visit);
    }
    items_mut(&mut insert.returning, visit);
}

fn update_mut<A>(update: &mut UpdateStatement<A>, visit: &mut dyn FnMut(&mut SelectStatement<A>)) {
    for (_, expr) in &mut update.assignments {
        expression_mut(expr, visit);
    }
    for target in &mut update.array_targets {
        for subscript in &mut target.subscripts {
            match subscript {
                ArraySubscript::Index(expr) => expression_mut(expr, visit),
                ArraySubscript::Slice { lower, upper } => {
                    for expr in lower.iter_mut().chain(upper) {
                        expression_mut(expr, visit);
                    }
                }
            }
        }
    }
    if let Some(expr) = &mut update.filter {
        expression_mut(expr, visit);
    }
    row_queries_mut(&mut update.row_subqueries, visit);
    items_mut(&mut update.returning, visit);
}

fn merge_mut<A>(merge: &mut MergeStatement<A>, visit: &mut dyn FnMut(&mut SelectStatement<A>)) {
    expression_mut(&mut merge.on, visit);
    for clause in &mut merge.clauses {
        if let Some(expr) = &mut clause.condition {
            expression_mut(expr, visit);
        }
        match &mut clause.action {
            MergeAction::Update {
                assignments,
                row_subqueries,
            } => {
                for (_, expr) in assignments {
                    expression_mut(expr, visit);
                }
                row_queries_mut(row_subqueries, visit);
            }
            MergeAction::Insert { values, .. } => {
                for expr in values.iter_mut().flatten() {
                    expression_mut(expr, visit);
                }
            }
            MergeAction::Delete | MergeAction::DoNothing => {}
        }
    }
    items_mut(&mut merge.returning, visit);
}

fn row_queries_mut<A>(
    assignments: &mut [RowSubqueryAssignment<A>],
    visit: &mut dyn FnMut(&mut SelectStatement<A>),
) {
    for assignment in assignments {
        parsed_mut(&mut assignment.query, visit);
    }
}

fn items_mut<A>(items: &mut [SelectItem<A>], visit: &mut dyn FnMut(&mut SelectStatement<A>)) {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => expression_mut(expr, visit),
            SelectItem::Function { function, .. } => {
                for expr in function.expressions_mut() {
                    expression_mut(expr, visit);
                }
            }
            SelectItem::Wildcard
            | SelectItem::Column { .. }
            | SelectItem::WindowFunction { .. } => {}
        }
    }
}

fn expression_mut<A>(expr: &mut Expr<A>, visit: &mut dyn FnMut(&mut SelectStatement<A>)) {
    if let Some(query) = expr.subquery_statement_mut() {
        parsed_mut(query, visit);
    }
    let _ = expr.try_visit_children_mut(|child| {
        expression_mut(child, visit);
        Ok::<_, ()>(())
    });
}

fn parsed_mut<A>(query: &mut ParsedStatement<A>, visit: &mut dyn FnMut(&mut SelectStatement<A>)) {
    if let QueryStatement::Select(select) = &mut query.statement {
        visit(select);
    }
}

struct Walker<'a, A> {
    list: &'a [CommonTableExpression<A>],
    /// Names defined where the walk stands, and whether each is a copy.
    defined: Vec<(String, bool)>,
    in_source: bool,
    found: Vec<WithRead>,
}

impl<'a, A: Debug> Walker<'a, A> {
    fn new(list: &'a [CommonTableExpression<A>]) -> Self {
        Self {
            list,
            defined: Vec::new(),
            in_source: false,
            found: Vec::new(),
        }
    }

    fn is_copy(&self, cte: &CommonTableExpression<A>) -> bool {
        self.list
            .iter()
            .any(|outer| outer.name == cte.name && format!("{outer:?}") == format!("{cte:?}"))
    }

    fn name(&mut self, name: &str) {
        let local = self.defined.iter().rev().find(|(local, _)| local == name);
        if matches!(local, Some((_, false))) {
            return;
        }
        let backed = local.is_some();
        if let Some(index) = self.list.iter().position(|cte| cte.name == name) {
            self.found.push(WithRead {
                index,
                backed,
                in_source: self.in_source,
            });
        }
    }

    fn relation(&mut self, path: &IdentifierPath) {
        // A qualified name is always a table.
        if let [component] = path.components() {
            self.name(component.value());
        }
    }

    fn definition(&mut self, cte: &CommonTableExpression<A>) {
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

    /// The `WITH` list of a walked query or write, and the source it backs.
    fn definitions(&mut self, ctes: &[CommonTableExpression<A>]) {
        for cte in ctes {
            let copy = self.is_copy(cte);
            if !copy {
                if matches!(cte.query, CteQuery::Recursive { .. }) {
                    self.defined.push((cte.name.clone(), false));
                }
                self.definition(cte);
            }
            self.defined.push((cte.name.clone(), copy));
        }
    }

    /// The `WITH` list of a write. Its copies back only the write's source;
    /// every other query of the write needs copies of its own.
    fn write_source(
        &mut self,
        ctes: &[CommonTableExpression<A>],
        source: Option<&MutationSource<A>>,
    ) {
        let depth = self.defined.len();
        self.definitions(ctes);
        if let Some(source) = source {
            self.in_source = true;
            self.source(&source.source);
            self.in_source = false;
        }
        let local = self.defined.split_off(depth);
        self.defined
            .extend(local.into_iter().filter(|(_, copy)| !copy));
    }

    fn statement(&mut self, statement: &QueryStatement<A>) {
        let depth = self.defined.len();
        match statement {
            QueryStatement::Select(select) => self.select(select),
            QueryStatement::Insert(insert) => self.insert(insert),
            QueryStatement::Update(update) => self.update(update),
            QueryStatement::Delete(delete) => {
                self.write_source(&delete.ctes, delete.using.as_ref());
                if let Some(expr) = &delete.filter {
                    self.expression(expr);
                }
                self.items(&delete.returning);
            }
            QueryStatement::Merge(merge) => self.merge(merge),
            _ => {}
        }
        self.defined.truncate(depth);
    }

    fn insert(&mut self, insert: &InsertStatement<A>) {
        self.write_source(&insert.ctes, None);
        match &insert.source {
            InsertSource::Select(select) => self.select(select),
            InsertSource::Values(rows) => {
                for expr in rows.iter().flatten() {
                    self.expression(expr);
                }
            }
        }
        if let Some(conflict) = &insert.on_conflict {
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

    fn update(&mut self, update: &UpdateStatement<A>) {
        self.write_source(&update.ctes, update.from.as_ref());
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

    fn merge(&mut self, merge: &MergeStatement<A>) {
        self.write_source(&merge.ctes, Some(&merge.source));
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

    fn row_queries(&mut self, assignments: &[RowSubqueryAssignment<A>]) {
        for assignment in assignments {
            self.statement(&assignment.query.statement);
        }
    }

    fn select(&mut self, select: &SelectStatement<A>) {
        let depth = self.defined.len();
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
        self.defined.truncate(depth);
    }

    fn source(&mut self, source: &QuerySource<A>) {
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

    fn items(&mut self, items: &[SelectItem<A>]) {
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

    fn expression(&mut self, expr: &Expr<A>) {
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
pub fn unsupported_recursive_read<A: Debug>(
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
    list.iter().enumerate().find_map(|(position, cte)| {
        definition_reads(cte, list)
            .into_iter()
            .find(|read| read.index > position || (read.index == position && modifies(cte)))
            .map(|read| list[read.index].name.as_str())
    })
}
