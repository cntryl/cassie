//! Check visible SQL qualifiers before private alias references are generated.
use super::BindingContext;
use super::{
    Expr, HashSet, ParsedStatement, QuerySource, QueryStatement, SelectItem, SelectStatement,
};
use crate::catalog::Catalog;
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::CassieError;

#[derive(Clone, Default)]
struct Names {
    aliases: HashSet<String>,
    folded: HashSet<String>,
    tables: HashSet<String>,
    /// The derived tables, `WITH` queries and functions, each as it is spelled.
    derived: HashSet<String>,
}

impl Names {
    fn table(&mut self, name: &str) {
        self.folded.extend(crate::catalog::qualifier_variants(name));
        self.tables.extend(super::commands::table_names(name));
    }

    /// A case-only mismatch must be diagnosed before a folded row key can
    /// make the qualifier look valid. Keep exact siblings distinct.
    fn wrong_case(&self, column: &ColumnIdentifierPath, folded: &str) -> Option<String> {
        let qualifier = super::commands::qualifier(column)?;
        if self.tables.contains(&qualifier) || self.derived.contains(&qualifier) {
            return None;
        }
        self.tables
            .iter()
            .any(|name| {
                crate::catalog::qualifier_variants(name)
                    .first()
                    .is_some_and(|candidate| candidate == folded)
            })
            .then_some(qualifier)
    }
}

pub(super) fn validate(
    statement: &ParsedStatement,
    catalog: &Catalog,
    context: &BindingContext,
    controls: Option<&cassie_runtime::controls::QueryExecutionControls>,
) -> Result<(), CassieError> {
    let result = Walk {
        catalog,
        context,
        controls,
        depth: 0,
    }
    .statement_names(statement, &Names::default(), false);
    let mutation = matches!(
        statement.statement,
        QueryStatement::Insert(_)
            | QueryStatement::Update(_)
            | QueryStatement::Delete(_)
            | QueryStatement::Merge(_)
    );
    result.map_err(|error| match error {
        CassieError::DeferredCorrelatedResolution { qualifier, .. } if mutation => {
            cassie_runtime::DiagnosticError::new(
                "42P01",
                format!("missing FROM-clause entry for table \"{qualifier}\""),
            )
            .into()
        }
        CassieError::DeferredCorrelatedResolution { qualifier, .. } => {
            CassieError::Planner(format!("unknown relation qualifier '{qualifier}'"))
        }
        error => error,
    })
}

/// The names that the parts of a FROM clause can use, and whether an unknown
/// one among them is an error already.
#[derive(Clone, Copy)]
struct Scopes<'a> {
    /// Also those of the same FROM clause, for ON and LATERAL.
    visible: (&'a Names, bool),
    /// Only those of the enclosing queries.
    enclosing: (&'a Names, bool),
}

#[derive(Clone, Copy)]
struct Walk<'a> {
    catalog: &'a Catalog,
    context: &'a BindingContext,
    controls: Option<&'a cassie_runtime::controls::QueryExecutionControls>,
    depth: usize,
}

impl Walk<'_> {
    fn check(&self) -> Result<(), CassieError> {
        if self.depth > 128 {
            return Err(CassieError::ResourceLimit(
                "alias namespace admission exceeds 128 levels".into(),
            ));
        }
        if let Some(controls) = self.controls {
            if controls.is_canceled() {
                return Err(CassieError::QueryCanceled);
            }
            if controls.is_timed_out() {
                return Err(CassieError::DeadlineExceeded);
            }
        }
        Ok(())
    }
    /// Re-parses a stored body with the catalog's type and domain names in scope
    /// and its references as binding will find them.
    fn reparse(&self, query: &str) -> Result<ParsedStatement, CassieError> {
        let mut parsed = crate::sql::parse_statement_in_catalog(self.catalog, self.context, query)
            .map_err(|error| crate::app::sql_error(&error))?;
        super::outer_refs::qualify(&mut parsed.statement, self.catalog, self.context)?;
        Ok(parsed)
    }

    fn child(&self) -> Self {
        Self {
            depth: self.depth + 1,
            ..*self
        }
    }

    fn statement_names(
        &self,
        statement: &ParsedStatement,
        outer: &Names,
        active: bool,
    ) -> Result<(), CassieError> {
        self.check()?;
        match &statement.statement {
            QueryStatement::Select(select) => self.query(select, outer, active),
            QueryStatement::Explain(explain) => {
                self.child()
                    .statement_names(&explain.statement, outer, active)
            }
            QueryStatement::Insert(insert) => self.insert_names(insert, outer, active),
            QueryStatement::Update(update) => {
                let mut names = outer.clone();
                mutation_names(&mut names, &update.table, update.alias.as_deref());
                if update.alias.is_none() {
                    names.folded.extend(self.schema_spellings(&update.table));
                }
                if let Some(source) = &update.from {
                    self.source_names(&source.source, &mut names)?;
                }
                let outer = &names;
                for (_, expr) in &update.assignments {
                    self.expression(expr, outer, true)?;
                }
                if let Some(expr) = &update.filter {
                    self.expression(expr, outer, true)?;
                }
                self.returning_items(
                    &update.returning,
                    update.returning_aliases.as_ref(),
                    (&update.table, update.alias.as_deref()),
                    (update.from.as_ref().map(|from| &from.source), outer, true),
                )
            }
            QueryStatement::Delete(delete) => {
                let mut names = outer.clone();
                mutation_names(&mut names, &delete.table, delete.alias.as_deref());
                if delete.alias.is_none() {
                    names.folded.extend(self.schema_spellings(&delete.table));
                }
                if let Some(source) = &delete.using {
                    self.source_names(&source.source, &mut names)?;
                }
                let outer = &names;
                if let Some(expr) = &delete.filter {
                    self.expression(expr, outer, true)?;
                }
                self.returning_items(
                    &delete.returning,
                    delete.returning_aliases.as_ref(),
                    (&delete.table, delete.alias.as_deref()),
                    (
                        delete.using.as_ref().map(|using| &using.source),
                        outer,
                        true,
                    ),
                )
            }
            QueryStatement::Merge(merge) => self.merge_names(merge, outer),
            QueryStatement::CreateView(view) => {
                let parsed = self.reparse(&view.query)?;
                self.child()
                    .statement_names(&parsed, &Names::default(), false)
            }

            QueryStatement::CreateMaterializedProjection(projection) => {
                let parsed = self.reparse(&projection.query)?;
                self.child()
                    .statement_names(&parsed, &Names::default(), false)
            }
            QueryStatement::CreateMaterializedView(view) => {
                let parsed = self.reparse(&view.query)?;
                self.child()
                    .statement_names(&parsed, &Names::default(), false)
            }
            _ => Ok(()),
        }
    }

    fn insert_names(
        &self,
        insert: &crate::sql::ast::InsertStatement,
        outer: &Names,
        active: bool,
    ) -> Result<(), CassieError> {
        let mut names = outer.clone();
        mutation_names(&mut names, &insert.table, insert.alias.as_deref());
        let outer = &names;
        match &insert.source {
            super::InsertSource::Select(select) => self.query(select, outer, active)?,
            super::InsertSource::Values(rows) => {
                for expr in rows.iter().flatten() {
                    self.expression(expr, outer, active)?;
                }
            }
        }
        if let Some(conflict) = &insert.on_conflict {
            if let crate::sql::ast::InsertConflictAction::DoUpdate {
                assignments,
                filter,
                ..
            } = &conflict.action
            {
                let mut conflict_names = outer.clone();
                conflict_names.folded.insert("excluded".to_string());
                let outer = &conflict_names;
                for (_, expr) in assignments {
                    self.expression(expr, outer, active)?;
                }
                if let Some(expr) = filter {
                    self.expression(expr, outer, active)?;
                }
            }
        }
        self.returning_items(
            &insert.returning,
            insert.returning_aliases.as_ref(),
            (&insert.table, insert.alias.as_deref()),
            (None, outer, active),
        )
    }

    /// The names in `RETURNING`, which also sees the rows before and after the write.
    fn returning_items(
        &self,
        returning: &[SelectItem],
        images: Option<&crate::sql::ast::ReturningAliases>,
        target: (&crate::sql::ast::IdentifierPath, Option<&str>),
        (source, outer, active): (Option<&QuerySource>, &Names, bool),
    ) -> Result<(), CassieError> {
        let mut images = images.cloned();
        super::commands::row_images::infer(returning, &mut images, target, source)?;
        let mut names = outer.clone();
        row_image_names(&mut names, images.as_ref());
        self.items(returning, &names, active)
    }

    /// The names of the table of a write with its schema, as in
    /// `public.t.c`, which its clauses can use where no alias hides it.
    fn schema_spellings(&self, table: &crate::sql::ast::IdentifierPath) -> Vec<String> {
        super::resolve_relation_path(table, self.catalog, self.context).map_or_else(
            |_| Vec::new(),
            |name| crate::catalog::qualifier_variants(&name),
        )
    }

    fn merge_names(
        &self,
        merge: &crate::sql::ast::MergeStatement,
        outer: &Names,
    ) -> Result<(), CassieError> {
        let mut names = outer.clone();
        names.table(&merge.table);
        names.aliases.extend(merge.alias.iter().cloned());
        if merge.alias.is_none() {
            names.folded.extend(self.schema_spellings(&merge.table));
        }
        self.source_names(&merge.source.source, &mut names)?;
        self.expression(&merge.on, &names, true)?;
        for clause in &merge.clauses {
            if let Some(condition) = &clause.condition {
                self.expression(condition, &names, true)?;
            }
            match &clause.action {
                crate::sql::ast::MergeAction::Update {
                    assignments,
                    row_subqueries,
                } => {
                    for (_, expression) in assignments {
                        self.expression(expression, &names, true)?;
                    }
                    for assignment in row_subqueries {
                        self.child()
                            .statement_names(&assignment.query, &names, true)?;
                    }
                }
                crate::sql::ast::MergeAction::Insert {
                    values: Some(values),
                    ..
                } => {
                    for value in values {
                        self.expression(value, &names, true)?;
                    }
                }
                crate::sql::ast::MergeAction::Delete
                | crate::sql::ast::MergeAction::DoNothing
                | crate::sql::ast::MergeAction::Insert { values: None, .. } => {}
            }
        }
        let mut images = merge.returning_aliases.clone();
        super::commands::row_images::infer(
            &merge.returning,
            &mut images,
            (&merge.table, merge.alias.as_deref()),
            Some(&merge.source.source),
        )?;
        row_image_names(&mut names, images.as_ref());
        self.items(&merge.returning, &names, true)
    }

    fn source_names(&self, source: &QuerySource, names: &mut Names) -> Result<bool, CassieError> {
        self.check()?;
        Ok(match source {
            QuerySource::Aliased { alias, .. } => {
                if let Ok(path) = ColumnIdentifierPath::parse(alias) {
                    names.aliases.insert(path.declared_name());
                }
                true
            }
            QuerySource::TableSample { source, .. } => self.child().source_names(source, names)?,
            QuerySource::Join { left, right, .. } => {
                let left = self.child().source_names(left, names)?;
                self.child().source_names(right, names)? || left
            }
            QuerySource::Collection(name) => {
                names.table(name);
                false
            }
            QuerySource::Cte(name) => {
                names
                    .folded
                    .insert(crate::sql::cte_identity::folded_qualifier(name));
                names
                    .derived
                    .insert(crate::sql::cte_identity::qualifier(name));
                false
            }
            QuerySource::TableFunction { name, .. } | QuerySource::Subquery { alias: name, .. } => {
                names
                    .folded
                    .extend(crate::catalog::qualifier_variants(name));
                if let Ok(path) = ColumnIdentifierPath::parse(name) {
                    names
                        .derived
                        .insert(crate::catalog::canonical_identifier_component(
                            &path.declared_name(),
                        ));
                }
                false
            }
            QuerySource::Values { .. } | QuerySource::SingleRow => false,
        })
    }

    fn query(
        &self,
        select: &SelectStatement,
        outer: &Names,
        inherited: bool,
    ) -> Result<(), CassieError> {
        self.check()?;
        let mut visible = outer.clone();
        let active = self.source_names(&select.source, &mut visible)? || inherited;
        let scopes = Scopes {
            visible: (&visible, active),
            enclosing: (outer, inherited),
        };
        self.source(&select.source, scopes)?;
        self.items(&select.projection, &visible, active)?;
        for expr in select
            .filter
            .iter()
            .chain(&select.having)
            .chain(&select.group_by)
            .chain(&select.distinct_on)
        {
            self.expression(expr, &visible, active)?;
        }
        // Bounds retain their separately admitted 128-cast envelope.
        let bound_walk = Self { depth: 0, ..*self };
        for expr in select.limit.iter().chain(&select.offset) {
            bound_walk.expression(expr, &visible, active)?;
        }
        for order in &select.order {
            self.expression(&order.expr, &visible, active)?;
        }
        for cte in &select.ctes {
            match &cte.query {
                super::CteQuery::Simple(statement) => {
                    self.child().statement_names(statement, outer, inherited)?;
                }
                super::CteQuery::Recursive {
                    base, recursive, ..
                } => {
                    self.child().statement_names(base, outer, inherited)?;
                    self.child().statement_names(recursive, outer, inherited)?;
                }
            }
        }
        if let Some(set) = &select.set {
            self.child().query(&set.right, outer, inherited)?;
        }
        Ok(())
    }

    fn source(&self, source: &QuerySource, scopes: Scopes<'_>) -> Result<(), CassieError> {
        self.check()?;
        let (visible, active) = scopes.visible;
        match source {
            QuerySource::Aliased { source: inner, .. } => self.child().source(inner, scopes),
            QuerySource::Join {
                left, right, on, ..
            } => {
                self.child().source(left, scopes)?;
                self.child().source(right, scopes)?;
                self.expression(on, visible, active)
            }
            QuerySource::Subquery {
                select, lateral, ..
            } => {
                let (names, active) = if *lateral {
                    scopes.visible
                } else {
                    scopes.enclosing
                };
                self.child().query(select, names, active)
            }
            QuerySource::TableFunction { function, .. } => {
                for expr in function.expressions() {
                    self.expression(expr, visible, active)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn items(
        &self,
        items: &[SelectItem],
        visible: &Names,
        active: bool,
    ) -> Result<(), CassieError> {
        self.check()?;
        for item in items {
            match item {
                SelectItem::Column { name, .. } => self.column(name, visible, active)?,
                SelectItem::Expr { expr, .. } => self.expression(expr, visible, active)?,
                SelectItem::Function { function, .. } => {
                    for expr in function.expressions() {
                        self.expression(expr, visible, active)?;
                    }
                }
                SelectItem::WindowFunction { function, .. } => {
                    for expr in function
                        .args
                        .iter()
                        .chain(function.filter.as_deref())
                        .chain(&function.partition_by)
                    {
                        self.expression(expr, visible, active)?;
                    }
                    for order in &function.order_by {
                        self.expression(&order.expr, visible, active)?;
                    }
                }
                SelectItem::Wildcard => {}
            }
        }
        Ok(())
    }

    fn expression(&self, expr: &Expr, visible: &Names, active: bool) -> Result<(), CassieError> {
        self.check()?;
        match expr {
            Expr::Column(name) => self.column(name, visible, active),
            Expr::Exists(statement) => self.child().statement_names(statement, visible, active),
            Expr::Subquery(subquery) => {
                for operand in subquery.operands() {
                    self.child().expression(operand, visible, active)?;
                }
                self.child()
                    .statement_names(&subquery.query, visible, active)
            }
            _ => {
                let mut result = Ok(());
                expr.for_each_child(|child| {
                    if result.is_ok() {
                        result = self.child().expression(child, visible, active);
                    }
                });
                result
            }
        }
    }

    fn column(&self, name: &str, visible: &Names, active: bool) -> Result<(), CassieError> {
        self.check()?;
        if !active && visible.tables.is_empty() {
            return Ok(());
        }
        let path = ColumnIdentifierPath::parse(name).map_err(CassieError::Planner)?;
        if !path.is_qualified() {
            return Ok(());
        }
        let key = path.lookup_key();
        let folded = key
            .strip_suffix(&format!(".{}", path.field_lookup_key()))
            .expect("qualified path");
        let qualifier = path.namespace_qualifier();
        if qualifier
            .as_ref()
            .is_some_and(|name| visible.aliases.contains(name))
        {
            return Ok(());
        }
        if let Some(written) = visible.wrong_case(&path, folded) {
            return Err(cassie_runtime::DiagnosticError::new(
                "42P01",
                format!("missing FROM-clause entry for table \"{written}\""),
            )
            .into());
        }
        if !active || visible.folded.contains(folded) {
            Ok(())
        } else {
            let qualifier = qualifier.as_deref().unwrap_or(folded);
            if visible
                .aliases
                .iter()
                .any(|visible| visible.eq_ignore_ascii_case(qualifier))
            {
                return Err(CassieError::UndefinedColumn(name.to_string()));
            }
            Err(CassieError::DeferredCorrelatedResolution {
                name: name.to_string(),
                qualifier: qualifier.to_string(),
            })
        }
    }
}

fn mutation_names(names: &mut Names, table: &crate::sql::ast::IdentifierPath, alias: Option<&str>) {
    names.table(table);
    // The parser has already decoded the target alias as a single identifier.
    names.aliases.extend(alias.map(str::to_owned));
}

fn row_image_names(names: &mut Names, aliases: Option<&crate::sql::ast::ReturningAliases>) {
    let Some(aliases) = aliases else {
        return;
    };
    names.aliases.insert(aliases.old.clone());
    names.aliases.insert(aliases.new.clone());
}

#[cfg(test)]
mod cte_identity_tests {
    #[test]
    fn should_keep_a_resolved_cte_in_one_qualification_component() {
        // Arrange
        let catalog = super::Catalog::new();
        let context = super::BindingContext::default();
        let walk = super::Walk {
            catalog: &catalog,
            context: &context,
            controls: None,
            depth: 0,
        };
        let source = super::QuerySource::Cte("part.one".into());
        let mut names = super::Names::default();

        // Act
        walk.source_names(&source, &mut names)
            .expect("source namespace");

        // Assert
        assert!(names.folded.contains("\"part.one\""));
        assert!(!names.folded.contains("one"));
    }
}
