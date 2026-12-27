//! The table and column that a result column comes from, as `RowDescription`
//! names them. A column that is computed has none.

use super::Cassie;
use crate::planner::logical::{LogicalCommand, LogicalPlan};
use crate::sql::ast::{CommonTableExpression, CteQuery, QuerySource, QueryStatement, SelectItem};
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::{CassieError, ColumnMeta, ColumnOrigin};

/// Nested sources deeper than this have no origins.
const MAX_DEPTH: usize = 32;

#[derive(Clone)]
struct ScopeColumn {
    relation: String,
    name: String,
    origin: Option<ColumnOrigin>,
}

/// The columns that a FROM clause offers.
#[derive(Default)]
struct Scope {
    columns: Vec<ScopeColumn>,
    /// Whether a source offers columns that are not listed here.
    partial: bool,
}

impl Scope {
    fn renamed(mut self, relation: &str, names: &[String]) -> Self {
        for (index, column) in self.columns.iter_mut().enumerate() {
            relation.clone_into(&mut column.relation);
            if let Some(name) = names.get(index) {
                name.clone_into(&mut column.name);
            }
        }
        self
    }

    /// The one column that `reference` can name.
    fn find(&self, reference: &str) -> Option<ColumnOrigin> {
        let path = ColumnIdentifierPath::parse(reference).ok()?;
        let relation = path.namespace_qualifier();
        if path.components().len() > 2 || (relation.is_none() && self.partial) {
            return None;
        }
        let mut found = self.columns.iter().filter(|column| {
            relation
                .as_ref()
                .is_none_or(|relation| names_relation(relation, &column.relation))
                && ColumnIdentifierPath::matches_stored_field(path.final_name(), &column.name)
        });
        let column = found.next()?;
        found.next().is_none().then_some(column.origin).flatten()
    }

    /// The columns of a select list with their names, or `None` when the list
    /// holds a wildcard over sources that are not known.
    fn project(&self, projection: &[SelectItem]) -> Option<Vec<ScopeColumn>> {
        let mut output = Vec::with_capacity(projection.len());
        for item in projection {
            let origin = match item {
                SelectItem::Wildcard if self.partial => return None,
                SelectItem::Wildcard => {
                    output.extend(self.columns.iter().cloned());
                    continue;
                }
                SelectItem::Column { name, .. }
                    if ColumnIdentifierPath::is_qualified_wildcard(name) =>
                {
                    let relation = ColumnIdentifierPath::parse_sql(name)
                        .ok()?
                        .namespace_qualifier()?;
                    let before = output.len();
                    output.extend(
                        self.columns
                            .iter()
                            .filter(|column| names_relation(&relation, &column.relation))
                            .cloned(),
                    );
                    if output.len() == before {
                        return None;
                    }
                    continue;
                }
                SelectItem::Column { name, .. } => self.find(name),
                _ => None,
            };
            output.push(ScopeColumn {
                relation: String::new(),
                name: item.output_name(),
                origin,
            });
        }
        Some(output)
    }
}

/// Whether `qualifier` stands for `relation`; the binder encodes the names of
/// aliases in the references that it resolves.
fn names_relation(qualifier: &str, relation: &str) -> bool {
    qualifier == relation || qualifier == cassie_binder::aliases::qualifier(relation)
}

impl Cassie {
    /// Gives each of `columns` that `logical` reads from a table its origin.
    pub(super) fn assign_column_origins(
        &self,
        logical: &LogicalPlan,
        columns: &mut [ColumnMeta],
    ) -> Result<(), CassieError> {
        let (scope, projection) = match logical.command.as_ref() {
            Some(LogicalCommand::Insert(statement)) => (
                self.relation_scope(statement.table.as_str())?,
                &statement.returning,
            ),
            Some(LogicalCommand::Update(statement)) if statement.from.is_none() => (
                self.target_scope(statement.table.as_str(), statement.alias.as_deref())?,
                &statement.returning,
            ),
            Some(LogicalCommand::Delete(statement)) if statement.using.is_none() => (
                self.target_scope(statement.table.as_str(), statement.alias.as_deref())?,
                &statement.returning,
            ),
            None if logical.set.is_none() => (
                self.source_scope(&logical.source, &logical.ctes, 0)?,
                &logical.projection,
            ),
            _ => return Ok(()),
        };
        let Some(origins) = scope.project(projection) else {
            return Ok(());
        };
        if origins.len() != columns.len() {
            return Ok(());
        }
        for (column, source) in columns.iter_mut().zip(origins) {
            // A wildcard over a join with USING lists its columns in another order.
            if ColumnIdentifierPath::matches_stored_field(&source.name, &column.name)
                || source.name == column.name
            {
                column.origin = source.origin;
            }
        }
        Ok(())
    }

    fn target_scope(&self, name: &str, alias: Option<&str>) -> Result<Scope, CassieError> {
        let scope = self.relation_scope(name)?;
        Ok(match alias {
            Some(alias) => scope.renamed(alias, &[]),
            None => scope,
        })
    }

    fn relation_scope(&self, name: &str) -> Result<Scope, CassieError> {
        if self.catalog.get_collection(name).is_none() {
            return Ok(self.view_scope(name));
        }
        let Ok(table) = u32::try_from(cassie_catalog::virtual_views::pg::relation_oid(
            &self.catalog,
            name,
        )) else {
            return Ok(Scope::default());
        };
        let relation = crate::catalog::local_name(name);
        let columns = crate::catalog::virtual_views::numbered_table_columns(
            &self.catalog,
            &self.midge,
            name,
        )?
        .into_iter()
        .map(|(name, number)| ScopeColumn {
            relation: relation.clone(),
            name,
            origin: Some(ColumnOrigin { table, number }),
        })
        .collect();
        Ok(Scope {
            columns,
            partial: false,
        })
    }

    /// A relation that is no table numbers its columns by position.
    fn view_scope(&self, name: &str) -> Scope {
        let unknown = Scope {
            columns: Vec::new(),
            partial: true,
        };
        let (Some(schema), Ok(table)) = (
            self.catalog.get_schema(name),
            u32::try_from(cassie_catalog::virtual_views::pg::relation_oid(
                &self.catalog,
                name,
            )),
        ) else {
            return unknown;
        };
        let relation = crate::catalog::local_name(name);
        let columns = schema
            .fields
            .into_iter()
            .enumerate()
            .map(|(index, field)| ScopeColumn {
                relation: relation.clone(),
                name: field.name,
                origin: i16::try_from(index + 1)
                    .ok()
                    .map(|number| ColumnOrigin { table, number }),
            })
            .collect();
        Scope {
            columns,
            partial: false,
        }
    }

    fn source_scope(
        &self,
        source: &QuerySource,
        ctes: &[CommonTableExpression],
        depth: usize,
    ) -> Result<Scope, CassieError> {
        let unknown = Scope {
            columns: Vec::new(),
            partial: true,
        };
        if depth > MAX_DEPTH {
            return Ok(unknown);
        }
        match source {
            QuerySource::Collection(name) => self.relation_scope(name.as_str()),
            QuerySource::TableSample { source, .. } => self.source_scope(source, ctes, depth + 1),
            QuerySource::Aliased {
                source,
                alias,
                column_aliases,
            } => Ok(self
                .source_scope(source, ctes, depth + 1)?
                .renamed(alias, column_aliases)),
            QuerySource::Join { left, right, .. } => {
                let mut scope = self.source_scope(left, ctes, depth + 1)?;
                let right = self.source_scope(right, ctes, depth + 1)?;
                scope.columns.extend(right.columns);
                scope.partial |= right.partial;
                Ok(scope)
            }
            QuerySource::Subquery { alias, select, .. } => {
                self.query_scope(select, ctes, (alias, &[]), depth + 1)
            }
            QuerySource::Cte(name) => {
                let Some(index) = ctes.iter().rposition(|cte| cte.name == *name) else {
                    return Ok(unknown);
                };
                let CteQuery::Simple(statement) = &ctes[index].query else {
                    return Ok(unknown);
                };
                let QueryStatement::Select(select) = &statement.statement else {
                    return Ok(unknown);
                };
                let named = (name.as_str(), ctes[index].aliases.as_slice());
                self.query_scope(select, &ctes[..index], named, depth + 1)
            }
            _ => Ok(unknown),
        }
    }

    fn query_scope(
        &self,
        select: &crate::sql::ast::SelectStatement,
        outer: &[CommonTableExpression],
        (relation, names): (&str, &[String]),
        depth: usize,
    ) -> Result<Scope, CassieError> {
        let columns = if select.set.is_some() {
            None
        } else {
            let mut ctes = outer.to_vec();
            ctes.extend(select.ctes.iter().cloned());
            self.source_scope(&select.source, &ctes, depth)?
                .project(&select.projection)
        };
        Ok(Scope {
            partial: columns.is_none(),
            columns: columns.unwrap_or_default(),
        }
        .renamed(relation, names))
    }
}
