//! The rows of the relations that a write reads: in its `RETURNING` list, the
//! name of a relation stands for its row (#2272).

use super::super::resolve_relation_path;
use super::super::whole_row::row_constructor;
use super::mutations::{collection_qualifier, names_cte, relation_key};
use super::source_columns::source_leaves;
use super::{virtual_views, BindingContext, Catalog, Expr};
use crate::sql::ast::{
    CastIdentity, CommonTableExpression, FunctionCall, IdentifierPath, JoinKind,
    MutationSourceField, QuerySource, NAMED_ROW_FUNCTION,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::composite::CompositeRef;
use crate::types::DataType;
use cassie_runtime::CassieError;

/// The relations of the source of a write.
#[derive(Clone, Copy)]
pub(in crate::sql::binder) struct SourceRows<'a> {
    pub(in crate::sql::binder) source: &'a QuerySource,
    /// The `WITH` queries that the source can read.
    pub(in crate::sql::binder) queries: &'a [CommonTableExpression],
    /// Whether the write returns rows of the target without one of the source.
    pub(in crate::sql::binder) may_lack: bool,
}

/// One relation of a source.
struct Leaf<'a> {
    name: String,
    source: &'a QuerySource,
    /// Whether a returned row may have no row of this relation.
    may_lack: bool,
}

impl<'a> SourceRows<'a> {
    /// The row that `written` stands for in a write of `table`: `None` when no
    /// relation of the source has that name, or a column has it.
    ///
    /// # Errors
    ///
    /// Returns SQLSTATE `0A000` for a derived relation that may have no row.
    pub(in crate::sql::binder) fn row(
        &self,
        written: &str,
        table: &IdentifierPath,
        (catalog, context): (&Catalog, &BindingContext),
    ) -> Result<Option<Expr>, CassieError> {
        let name = match ColumnIdentifierPath::parse(written) {
            Ok(path) if !path.is_qualified() => path.field_lookup_key(),
            _ => return Ok(None),
        };
        let mut leaves = Vec::new();
        self.leaves(self.source, self.may_lack, &mut leaves);
        let Some(leaf) = leaves.iter().find(|leaf| leaf.name == name) else {
            return Ok(None);
        };
        let target = resolve_relation_path(table, catalog, context)
            .ok()
            .and_then(|table| catalog.get_schema(&table));
        let mut columns = Vec::new();
        let known = source_leaves(
            (self.source, None),
            self.queries,
            (catalog, context),
            &mut columns,
        );
        let (Some(target), Ok(())) = (target, known) else {
            return Ok(None);
        };
        let of_target = target.fields.iter().map(|field| &field.name);
        let of_source = columns.iter().map(|field| &field.column);
        if of_target
            .chain(of_source)
            .any(|column| relation_key(column) == name)
        {
            return Ok(None);
        }
        self.leaf_row(leaf, (catalog, context)).map(Some)
    }

    fn leaves(&self, source: &'a QuerySource, may_lack: bool, out: &mut Vec<Leaf<'a>>) {
        let name = match source {
            QuerySource::Join {
                left, right, kind, ..
            } => {
                let lacks_left = matches!(kind, JoinKind::Right | JoinKind::Full);
                let lacks_right = matches!(kind, JoinKind::Left | JoinKind::Full);
                self.leaves(left, may_lack || lacks_left, out);
                self.leaves(right, may_lack || lacks_right, out);
                return;
            }
            QuerySource::TableSample { source, .. } => {
                return self.leaves(source, may_lack, out);
            }
            QuerySource::Collection(path) => collection_qualifier(path, self.queries),
            QuerySource::Cte(name)
            | QuerySource::TableFunction { name, .. }
            | QuerySource::Aliased { alias: name, .. }
            | QuerySource::Subquery { alias: name, .. } => name.clone(),
            QuerySource::Values { .. } | QuerySource::SingleRow => return,
        };
        out.push(Leaf {
            name: relation_key(&name),
            source,
            may_lack,
        });
    }

    fn leaf_row(
        &self,
        leaf: &Leaf<'_>,
        scope: (&Catalog, &BindingContext),
    ) -> Result<Expr, CassieError> {
        let fields = self.leaf_fields(leaf.source, scope)?;
        let column = |field: &MutationSourceField| Expr::Column(field.qualified_name());
        let row_type = self
            .table_type(leaf.source, scope)
            .filter(|row_type| row_type.fields.len() == fields.len());
        if let Some(row_type) = row_type {
            let row = Expr::Cast {
                expr: Box::new(row_constructor(fields.iter().map(column).collect())),
                data_type: DataType::Composite(row_type),
                source_type: None,
                identity: CastIdentity::Scalar,
            };
            if !leaf.may_lack {
                return Ok(row);
            }
            // Only a stored row has an identity.
            let found = Expr::IsNull {
                expr: Box::new(Expr::Column(format!("{}._id", leaf.name))),
                negated: true,
            };
            return Ok(Expr::Case {
                operand: None,
                branches: vec![(found, row)],
                else_expr: None,
            });
        }
        // The one column of a function is its value.
        if let (true, [field]) = (is_function(leaf.source), fields.as_slice()) {
            return Ok(column(field));
        }
        if leaf.may_lack {
            return Err(CassieError::Unsupported(format!(
                "the whole row of '{}' is not supported where a write may find no row of it",
                leaf.name
            )));
        }
        let named = |field: &MutationSourceField| {
            let path = ColumnIdentifierPath::parse(&field.column);
            let name = path.map_or_else(|_| field.column.clone(), |path| path.declared_name());
            [Expr::StringLiteral(name), column(field)]
        };
        Ok(Expr::Function(Box::new(FunctionCall {
            name: NAMED_ROW_FUNCTION.into(),
            args: fields.iter().flat_map(named).collect(),
            ..FunctionCall::default()
        })))
    }

    /// The columns of a relation, without the row identity that the `*` of a
    /// derived one passes on.
    fn leaf_fields(
        &self,
        source: &QuerySource,
        (catalog, context): (&Catalog, &BindingContext),
    ) -> Result<Vec<MutationSourceField>, CassieError> {
        let mut fields = Vec::new();
        source_leaves(
            (source, None),
            self.queries,
            (catalog, context),
            &mut fields,
        )?;
        fields.retain(|field| !field.hidden);
        Ok(fields)
    }

    /// The row type of a stored table.
    fn table_type(
        &self,
        source: &QuerySource,
        (catalog, context): (&Catalog, &BindingContext),
    ) -> Option<CompositeRef> {
        match source {
            QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
                self.table_type(source, (catalog, context))
            }
            QuerySource::Collection(path) if !names_cte(self.queries, path) => {
                let table = resolve_relation_path(path, catalog, context).ok()?;
                let is_derived = virtual_views::schema(&table).is_some()
                    || catalog.get_view(&table).is_some()
                    || catalog.is_materialized_projection(&table);
                if is_derived {
                    return None;
                }
                cassie_catalog::user_types::relation_row_type_unconstrained(catalog, &table)
            }
            _ => None,
        }
    }
}

pub(super) fn is_function(source: &QuerySource) -> bool {
    match source {
        QuerySource::TableFunction { .. } => true,
        QuerySource::Aliased { source, .. } => is_function(source),
        _ => false,
    }
}
