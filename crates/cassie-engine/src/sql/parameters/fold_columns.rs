//! Source-local OID lookup without adopting another namespace's leaf type.

use super::expressions::common;
use super::expressions::oid;
use super::{check_controls, Fold, Frame, ParameterAdmissionError, Summary};
use crate::sql::{ast, binder, ColumnIdentifierPath};
use crate::types::DataType;

impl Fold<'_, '_> {
    /// A column operand's input identity. A named enum (or enum array) column
    /// is a qualified comparison candidate like a primitive column, so a
    /// compared parameter takes the enum's OID as PostgreSQL resolves it (#827).
    pub(super) fn column_summary(&self, context: usize, name: &str) -> Summary {
        let Some(column_oid) = self
            .column_oid(context, name)
            .or_else(|| self.whole_row_oid(context, name))
        else {
            return Summary::unqualified();
        };
        let mut summary = Summary::known(column_oid);
        if !summary.qualified {
            summary.qualified = self.is_enum_oid(column_oid)
                || matches!(
                    binder::parameter_data_type_for_oid(column_oid),
                    Some(DataType::Array(_) | DataType::Json | DataType::Jsonb)
                );
        }
        summary
    }

    /// Whether `type_oid` names an enum type or an array of one.
    pub(super) fn is_enum_oid(&self, type_oid: i32) -> bool {
        u32::try_from(type_oid).is_ok_and(|type_oid| {
            self.catalog.get_enum_type_by_oid(type_oid).is_some()
                || self.catalog.get_enum_type_by_array_oid(type_oid).is_some()
        })
    }

    /// A bare name that qualifies columns of this scope is a whole-row
    /// reference, typed `record` (OID 2249).
    fn whole_row_oid(&self, context: usize, name: &str) -> Option<i32> {
        let name = name.strip_suffix(".*").unwrap_or(name);
        if name.contains(['.', '"']) {
            return None;
        }
        source_named(self.contexts.values[context].source, name).then_some(2249)
    }

    /// `oid` (26) for a name-valued catalog column (`pg_attribute.attrelid`,
    /// `pg_index.indexrelid`) that exposes its numeric identity as a `<column>_oid`
    /// sibling, as PostgreSQL types it. The binder compares the sibling.
    fn name_valued_oid(&self, context: usize, name: &str) -> Option<i32> {
        let base = name.rsplit('.').next()?.trim_matches('"');
        if !matches!(base, "attrelid" | "indexrelid") {
            return None;
        }
        self.column_oid(context, &format!("{name}_oid")).map(|_| 26)
    }

    pub(super) fn values_columns(
        &mut self,
        rows: &[Vec<ast::Expr>],
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        let width = rows.first().map_or(0, Vec::len);
        // Transform every row before selecting common column types. In
        // particular, repeated unknown parameters retain their creation OID
        // until column coercion reports a conflicting demand as 42P08.
        for column in 0..width {
            let mut result = Summary::literal();
            let mut typed = true;
            for row in 0..rows.len() {
                check_controls(self.controls)?;
                let summary = self.summaries.values[frame.start + row * width + column];
                if !summary.qualified {
                    typed = false;
                    break;
                }
                let next = if matches!(result.oid, 25 | 1042 | 1043)
                    && matches!(summary.oid, 25 | 1042 | 1043)
                {
                    Some(result.oid)
                } else {
                    common(result, summary)
                };
                let Some(next) = next else {
                    self.occurrences.values_types(result.oid, summary.oid)?;
                    typed = false;
                    break;
                };
                result = Summary::known(next);
            }
            if !typed {
                continue;
            }
            // A column of unknown values only is `text`, as in PostgreSQL.
            if matches!(result.oid, 0 | 705) {
                result = Summary::known(25);
            }
            for row in 0..rows.len() {
                check_controls(self.controls)?;
                let summary = &mut self.summaries.values[frame.start + row * width + column];
                self.occurrences.coerce(summary, result.oid, true)?;
            }
        }
        Ok(())
    }

    pub(super) fn column_oid(&self, context: usize, name: &str) -> Option<i32> {
        if let Some(oid) = self.name_valued_oid(context, name) {
            return Some(oid);
        }
        // Identifier projections and canonical qualifier variants remain transient
        // metadata-input work. Retain no parsed path, schema or namespace directory.
        let column = ColumnIdentifierPath::parse(name).ok()?;
        let fields = self.fields(context);
        let namespace = column.namespace_key();
        let lookup = column.lookup_key();
        if let Some(data_type) = fields.get(&namespace).or_else(|| fields.get(&lookup)) {
            return Some(oid(data_type));
        }
        let field = column.field_lookup_key();
        let borrowed_virtual_oid = || {
            let ast::QuerySource::Collection(name) = self.contexts.values[context].source else {
                return None;
            };
            crate::catalog::virtual_views::borrowed_information_schema_tables(name)?
                .iter()
                .find(|(field_name, _)| *field_name == field)
                .map(|(_, data_type)| oid(data_type))
        };
        if !column.is_qualified() {
            return fields.get(&field).map(oid).or_else(borrowed_virtual_oid);
        }
        let qualifier = lookup.strip_suffix(&field)?.strip_suffix('.')?;
        let namespace = namespace.strip_suffix(&field)?.strip_suffix('.')?;
        let own = match self.contexts.values[context].source {
            ast::QuerySource::Collection(name) => crate::catalog::qualifier_variants(name)
                .iter()
                .any(|candidate| candidate == qualifier),
            ast::QuerySource::TableSample { source, .. } => {
                matches!(source.as_ref(), ast::QuerySource::Collection(name) if crate::catalog::qualifier_variants(name).iter().any(|candidate| candidate == qualifier))
            }
            ast::QuerySource::Cte(name) => owns_cte_namespace(name, namespace),
            ast::QuerySource::Subquery { alias: name, .. } => owns_alias(name, namespace),
            // Aliases expose their exact visible/physical keys above. A join's
            // bare map can belong to another relation, so never borrow its leaf.
            ast::QuerySource::Aliased { .. }
            | ast::QuerySource::Join { .. }
            | ast::QuerySource::TableFunction { .. }
            | ast::QuerySource::Values { .. }
            | ast::QuerySource::SingleRow => false,
        };
        if own {
            fields.get(&field).map(oid).or_else(borrowed_virtual_oid)
        } else {
            None
        }
    }

    // Borrow operand type identities without cloning an owned DataType.
    // Column and simple CASE must share the same namespace boundary.
    pub(super) fn known_operand_oid(&self, expr: &ast::Expr, context: usize) -> Option<i32> {
        let mut operand = expr;
        for _ in 0..=128 {
            if let ast::Expr::UnaryNumeric { expr, op } = operand {
                if binder::unary_numeric::is_unknown_operand(expr) {
                    return (*op == ast::UnaryNumericOp::Plus).then_some(701);
                }
                operand = expr;
            } else {
                break;
            }
        }
        match operand {
            ast::Expr::Column(name) => self.column_oid(context, name),
            ast::Expr::IntegerNegate { width, .. } => Some(oid(&width.data_type())),
            ast::Expr::Cast { data_type, .. } => Some(oid(data_type)),
            ast::Expr::Collate { expr, .. } => self.known_operand_oid(expr, context),
            ast::Expr::StringLiteral(_) => Some(25),
            ast::Expr::NumberLiteral(_) => Some(701),
            ast::Expr::IntegerLiteral(value) => Some(oid(&binder::integer_literal_type(*value))),
            ast::Expr::RowCompare(_) | ast::Expr::BoolLiteral(_) => Some(16),
            ast::Expr::Null => Some(oid(&crate::types::DataType::Null)),
            ast::Expr::UnaryNumeric { .. }
            | ast::Expr::NumericLiteral(_)
            | ast::Expr::Param(_)
            | ast::Expr::Binary { .. }
            | ast::Expr::Between { .. }
            | ast::Expr::Like { .. }
            | ast::Expr::InList { .. }
            | ast::Expr::IsNull { .. }
            | ast::Expr::TruthTest { .. }
            | ast::Expr::Not { .. }
            | ast::Expr::Function(_)
            | ast::Expr::Exists(_)
            | ast::Expr::Case { .. } => None,
            ast::Expr::Subquery(subquery) => {
                subquery.result_type().map(|data_type| oid(&data_type))
            }
            ast::Expr::ArraySubscript { array, subscripts } => {
                let base_oid = self.known_operand_oid(array, context)?;
                let mut data_type = binder::parameter_data_type_for_oid(base_oid)?;
                for subscript in subscripts {
                    match subscript {
                        ast::ArraySubscript::Index(_) => {
                            let DataType::Array(element) = data_type else {
                                return None;
                            };
                            data_type = *element;
                        }
                        ast::ArraySubscript::Slice { .. } => {
                            if !matches!(&data_type, DataType::Array(_)) {
                                return None;
                            }
                        }
                    }
                }
                Some(oid(&data_type))
            }
        }
    }
}

// Subquery aliases retain SQL delimiters; CTE names are resolved data.
// Neither namespace exposes its inner relation.
fn owns_alias(alias: &str, requested: &str) -> bool {
    ColumnIdentifierPath::parse(alias)
        .is_ok_and(|path| !path.is_qualified() && path.namespace_key() == requested)
}

fn owns_cte_namespace(name: &str, requested: &str) -> bool {
    ColumnIdentifierPath::from_field_name(name).namespace_key() == requested
}

/// Whether `source` exposes a relation called `name` (a whole-row reference).
fn source_named(source: &ast::QuerySource, name: &str) -> bool {
    match source {
        ast::QuerySource::Collection(path) => crate::catalog::qualifier_variants(path)
            .iter()
            .any(|candidate| candidate == name),
        ast::QuerySource::Aliased { alias, .. }
        | ast::QuerySource::Subquery { alias, .. }
        | ast::QuerySource::Cte(alias) => alias == name,
        ast::QuerySource::TableSample { source, .. } => source_named(source, name),
        ast::QuerySource::Join { left, right, .. } => {
            source_named(left, name) || source_named(right, name)
        }
        ast::QuerySource::TableFunction { .. }
        | ast::QuerySource::Values { .. }
        | ast::QuerySource::SingleRow => false,
    }
}

#[cfg(test)]
mod cte_identity_tests {
    #[test]
    fn should_match_resolved_cte_namespace_data() {
        // Arrange
        let names = [
            ("Base", "\"Base\""),
            ("part.one", "\"part.one\""),
            ("say\"Hi", "\"say\"\"Hi\""),
        ];

        // Act
        let matches = names.map(|(name, requested)| super::owns_cte_namespace(name, requested));

        // Assert
        assert_eq!(matches, [true; 3]);
    }
}
