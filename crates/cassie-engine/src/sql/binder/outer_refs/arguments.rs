//! The names of a procedure body that mean one of its arguments. As in
//! PostgreSQL a name reads what a query level in view has under it, a column
//! before all, and means the argument otherwise; `procedure.argument` reaches
//! an argument that a column hides. A named argument is written as its `$n`.

use super::columns::{label, Column, Relation};
use super::{Level, Walk};
use crate::catalog::{canonical_identifier_component, local_name, Catalog, FunctionArgMeta};
use crate::sql::ast::{Expr, QueryStatement, SelectItem};
use crate::sql::ColumnIdentifierPath;
use crate::types::row_identity::{is_row_identity_column, LEGACY_ID_COLUMN};
use cassie_binder::BindingContext;
use cassie_runtime::CassieError;

pub(super) struct Arguments {
    /// The procedure's own name, as a qualifier is written.
    routine: String,
    /// The key of each argument, in declared order.
    names: Vec<String>,
}

/// Writes each name of a procedure body that means one of `arguments` as that
/// parameter. Returns whether it wrote one.
pub(crate) fn bind_arguments(
    statement: &mut QueryStatement,
    catalog: &Catalog,
    context: &BindingContext,
    routine: &str,
    arguments: &[FunctionArgMeta],
) -> Result<bool, CassieError> {
    let names = arguments
        .iter()
        .map(|argument| ColumnIdentifierPath::reference_field_key(&argument.name))
        .collect();
    let mut walk = Walk {
        arguments: Some(Arguments {
            routine: canonical_identifier_component(&local_name(routine)),
            names,
        }),
        ..Walk::new(catalog, context, false)
    };
    walk.statement(statement)?;
    Ok(walk.changed)
}

/// Whether `name` is a bare name of one of `labels`, the output columns of a
/// `SELECT`, which a sort or group key means before an argument.
pub(super) fn names_label(labels: &[Column], name: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
        && labels.iter().any(|label| label.is_named(name))
}

/// Whether `name` reads something of `relation`: a column, its row identity or
/// its whole row. A relation whose columns are not known is taken to have it.
fn supplies(relation: &Relation, name: &str, field: &str, qualifier: Option<&str>) -> bool {
    if let Some(qualifier) = qualifier {
        let own = relation.qualifier.trim_matches('"');
        if !own.eq_ignore_ascii_case(qualifier.trim_matches('"')) {
            return false;
        }
    } else if relation.qualifier == field {
        return true;
    }
    relation.columns.is_empty()
        || relation.columns.iter().any(|column| column.is_named(name))
        || (relation.hidden && (field == LEGACY_ID_COLUMN || is_row_identity_column(field)))
}

impl Walk<'_> {
    /// The output labels of a `SELECT` list, in the body of a procedure.
    pub(super) fn argument_labels(&self, projection: &[SelectItem]) -> Vec<Column> {
        if self.arguments.is_none() {
            return Vec::new();
        }
        projection
            .iter()
            .map(|item| Column::new(label(item), None))
            .collect()
    }

    /// The parameter that `name` means at `local`, where it means an argument.
    pub(super) fn named_argument(&self, name: &str, local: &Level) -> Option<Expr> {
        let arguments = self.arguments.as_ref()?;
        let path = ColumnIdentifierPath::parse(name).ok()?;
        let field = path.field_lookup_key();
        let position = arguments.names.iter().position(|own| *own == field)?;
        let qualifiers = path.namespace_prefix_keys();
        let qualifier = match qualifiers.as_slice() {
            [] => None,
            [qualifier] => Some(qualifier.as_str()),
            _ => return None,
        };
        let supplied = self
            .enclosing
            .iter()
            .chain(std::iter::once(local))
            .flat_map(|level| self.relations(level))
            .any(|relation| supplies(&relation, name, &field, qualifier));
        if supplied || qualifier.is_some_and(|qualifier| qualifier != arguments.routine) {
            return None;
        }
        Some(Expr::Param(position))
    }

    /// A select-list item that means an argument keeps its name as the label.
    pub(super) fn argument_item(&mut self, item: &mut SelectItem, local: &Level) {
        let SelectItem::Column { name, alias } = item else {
            return;
        };
        let Some(parameter) = self.named_argument(name, local) else {
            return;
        };
        let output = alias.take().or_else(|| {
            ColumnIdentifierPath::parse(name)
                .ok()
                .map(|path| path.implicit_output_label())
        });
        *item = SelectItem::Expr {
            expr: parameter,
            alias: output,
        };
        self.changed = true;
    }
}
