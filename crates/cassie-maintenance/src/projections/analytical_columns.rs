//! Column coverage checks for analytical projection candidates.

use std::collections::BTreeSet;

use cassie_core::types::Schema;
use cassie_sql::ast::Expr;
use cassie_sql::column_identifier::ColumnIdentifierPath;

/// Reports whether every needed column key is stored in `schema`.
#[must_use]
pub fn covers_columns(schema: &Schema, needed: &BTreeSet<String>) -> bool {
    let fields = schema
        .fields
        .iter()
        .map(|field| ColumnIdentifierPath::stored_field_key(&field.name))
        .collect::<BTreeSet<_>>();
    needed.is_subset(&fields)
}

/// Adds the reference keys of every column the expression reads.
pub fn collect_expr_columns<A>(expr: &Expr<A>, columns: &mut BTreeSet<String>) {
    if let Expr::Column(name) = expr {
        columns.insert(ColumnIdentifierPath::reference_field_key(name));
    }
    expr.for_each_child(|child| collect_expr_columns(child, columns));
}
