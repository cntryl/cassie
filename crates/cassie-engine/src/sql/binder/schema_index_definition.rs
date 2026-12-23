//! What an index computes from a row, bound to the types of its table as a
//! query is.

use cassie_runtime::{CassieError, DiagnosticError};
use cassie_sql::index_sql_spelling::{columns_in_sql, expression_in_sql};

use super::{
    declared_expression_columns, validate_index_expression, BindingContext, Catalog,
    CollectionSchema, DataType, Expr, HashSet, IndexMeta,
};
use crate::sql::ast::{BinaryOp, CastIdentity, QuerySource, UnaryNumericOp};
use crate::sql::binder::boolean_contexts;
use crate::sql::binder::coalesce_results::ResultTypes;
use crate::sql::binder::session_constants::fix_session_constants;
use crate::sql::binder::session_dependence::depends_on_session;
use crate::types::extended::temporal::default_session;
use crate::types::{FieldSchema, IntegerOperation};

/// The key expressions and the condition of an index. Bound ones hold the exact
/// column names that storage uses.
pub(crate) struct IndexDefinition {
    pub(crate) expressions: Vec<Expr>,
    pub(crate) predicate: Option<Expr>,
}

impl IndexDefinition {
    /// The definition that is stored with `index`, to be bound again.
    pub(crate) fn stored(index: &IndexMeta) -> Result<Self, CassieError> {
        let parse = |stored: &String| {
            serde_json::from_str::<Expr>(&expression_in_sql(stored)).map_err(|error| {
                CassieError::Parse(format!("invalid definition of '{}': {error}", index.name))
            })
        };
        Ok(Self {
            expressions: index
                .expressions
                .iter()
                .map(parse)
                .collect::<Result<_, _>>()?,
            predicate: index.predicate.as_ref().map(parse).transpose()?,
        })
    }

    /// Makes this bound definition that of `index`.
    pub(crate) fn store_in(&self, index: &mut IndexMeta) -> Result<(), CassieError> {
        (index.expressions, index.predicate) = self.texts()?;
        index.definition_semantics_version = index.current_definition_version();
        Ok(())
    }

    fn texts(&self) -> Result<(Vec<String>, Option<String>), CassieError> {
        let text = |expression: &Expr| {
            serde_json::to_string(expression).map_err(|error| CassieError::Parse(error.to_string()))
        };
        Ok((
            self.expressions
                .iter()
                .map(text)
                .collect::<Result<_, _>>()?,
            self.predicate.as_ref().map(text).transpose()?,
        ))
    }

    /// This definition with the types of `schema`, and with the value that each
    /// constant has in the session of `context`.
    ///
    /// # Errors
    ///
    /// Returns `42P17` when another session would compute another value, and an
    /// error for an unknown column or an operand of the wrong type.
    pub(crate) fn bind(
        &self,
        schema: &CollectionSchema,
        catalog: &Catalog,
        context: &BindingContext,
    ) -> Result<Self, CassieError> {
        if self.expressions.is_empty() && self.predicate.is_none() {
            return Ok(Self {
                expressions: Vec::new(),
                predicate: None,
            });
        }
        let fields = schema.fields.iter().map(|field| FieldSchema {
            name: field.name.clone(),
            data_type: field.data_type.clone(),
            nullable: true,
        });
        let table = BoundTable {
            schema,
            known_columns: schema
                .fields
                .iter()
                .map(|field| field.name.clone())
                .collect(),
            types: ResultTypes::for_source(&QuerySource::SingleRow, &[], catalog, context)?
                .with_extra_fields(fields.collect())
                .with_resolved_coalesce_domains(true),
            catalog,
            context,
        };
        Ok(Self {
            expressions: self
                .expressions
                .iter()
                .map(|expression| table.bind(expression, false))
                .collect::<Result<_, _>>()?,
            predicate: self
                .predicate
                .as_ref()
                .map(|predicate| table.bind(predicate, true))
                .transpose()?,
        })
    }

    /// Checks that the index stays the same when `field` of `schema` gets the
    /// type `data_type`.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Self::bind`] for the new type, or `0A000` when the
    /// expressions would have to select other operators.
    pub(crate) fn check_new_type(
        index: &IndexMeta,
        (field, data_type): (&str, &DataType),
        schema: &CollectionSchema,
        catalog: &Catalog,
        context: &BindingContext,
    ) -> Result<(), CassieError> {
        let definition = Self::stored(index)?.unresolved();
        let column = crate::sql::ColumnIdentifierPath::stored_field_key(field);
        let reads_field = |expression: &Expr| {
            expression.any_descendant_or_self(
                &mut |expression| matches!(expression, Expr::Column(name) if *name == column),
            )
        };
        let mut expressions = definition.expressions.iter().chain(&definition.predicate);
        if !expressions.any(reads_field) {
            return Ok(());
        }
        let mut altered = schema.clone();
        for stored in &mut altered.fields {
            if stored.name == field {
                stored.data_type.clone_from(data_type);
            }
        }
        let after = definition.bind(&altered, catalog, context)?;
        if after.texts()? == definition.bind(schema, catalog, context)?.texts()? {
            return Ok(());
        }
        let index = crate::catalog::local_name(&index.name);
        Err(DiagnosticError::new(
            "0A000",
            format!(
                "cannot alter the type of column \"{field}\" that index \"{index}\" computes with"
            ),
        )
        .with_hint(format!(
            "Drop index \"{index}\", alter the column, and create the index again."
        ))
        .into())
    }

    /// The definition with operators that binding resolves by their operands.
    fn unresolved(&self) -> Self {
        Self {
            expressions: self.expressions.iter().map(unresolved).collect(),
            predicate: self.predicate.as_ref().map(unresolved),
        }
    }
}

/// The refusal of a new row, or of a changed one, while nothing can tell whether
/// it repeats a key of `index`, which startup could not rebuild.
pub(crate) fn unique_index_without_keys(index: &IndexMeta) -> CassieError {
    let table = crate::catalog::local_name(&index.collection);
    let index = crate::catalog::local_name(&index.name);
    DiagnosticError::new(
        "55000",
        format!(
            "cannot write to table \"{table}\" because its unique index \"{index}\" has to be rebuilt"
        ),
    )
    .with_detail("An earlier version of Cassie stored other keys in the index.")
    .with_hint(format!(
        "Remove duplicate rows and run REINDEX INDEX \"{index}\", or run DROP INDEX \"{index}\"."
    ))
    .into()
}

fn unresolved(expression: &Expr) -> Expr {
    match expression.map_children(unresolved) {
        Expr::Binary {
            left,
            op: BinaryOp::Integer { operation, .. },
            right,
        } => Expr::Binary {
            left,
            op: match operation {
                IntegerOperation::Add => BinaryOp::Add,
                IntegerOperation::Sub => BinaryOp::Sub,
                IntegerOperation::Mul => BinaryOp::Mul,
                IntegerOperation::Div => BinaryOp::Div,
                IntegerOperation::Rem => BinaryOp::Modulo,
                operation => BinaryOp::Bitwise { operation },
            },
            right,
        },
        Expr::IntegerNegate { expr, .. } => Expr::UnaryNumeric {
            expr,
            op: UnaryNumericOp::Minus,
        },
        expression => expression,
    }
}

struct BoundTable<'a> {
    schema: &'a CollectionSchema,
    known_columns: HashSet<String>,
    types: ResultTypes,
    catalog: &'a Catalog,
    context: &'a BindingContext,
}

impl BoundTable<'_> {
    fn bind(&self, expression: &Expr, is_predicate: bool) -> Result<Expr, CassieError> {
        let declared = declared_expression_columns(self.schema, expression);
        validate_index_expression(&declared, &self.known_columns)?;
        // Types are found by the name that a statement uses.
        let mut bound = columns_in_sql(&declared);
        let (types, catalog, context) = (&self.types, self.catalog, self.context);
        if is_predicate {
            let label = "INDEX WHERE";
            boolean_contexts::validate_predicate(&mut bound, types, label, catalog, context)?;
        } else {
            boolean_contexts::validate_value(&mut bound, types, None, catalog, context)?;
        }
        let type_of = |expression: &Expr| types.expression_type(expression);
        if let Some(data_type) = type_of(&bound) {
            give_type(&mut bound, &data_type, &type_of);
        }
        let session = context.temporal.as_deref();
        let session = session.unwrap_or_else(|| default_session());
        fix_session_constants(&bound, session, &type_of)
            .filter(|fixed| !depends_on_session(fixed, &type_of))
            .map(|fixed| declared_expression_columns(self.schema, &fixed))
            .ok_or_else(|| {
                let part = if is_predicate {
                    "predicate"
                } else {
                    "expression"
                };
                DiagnosticError::new(
                    "42P17",
                    format!("functions in index {part} must be marked IMMUTABLE"),
                )
                .with_detail(
                    "The value depends on a setting of the session, such as its time zone.",
                )
                .into()
            })
    }
}

/// Casts every result that `expression` can have to `data_type`, so that equal
/// values have equal keys. `COALESCE(price, 0)` gives a number of either type.
fn give_type(
    expression: &mut Expr,
    data_type: &DataType,
    type_of: &dyn Fn(&Expr) -> Option<DataType>,
) {
    match expression {
        Expr::Case {
            branches,
            else_expr,
            ..
        } => {
            let results = branches.iter_mut().map(|(_, result)| result);
            for result in results.chain(else_expr.as_deref_mut()) {
                give_type(result, data_type, type_of);
            }
        }
        Expr::Function(function) if function.name.eq_ignore_ascii_case("coalesce") => {
            // This one makes a float of an integer when it is evaluated.
            if !cassie_binder::conditional::has_float_domain(function) {
                for argument in &mut function.args {
                    give_type(argument, data_type, type_of);
                }
            }
        }
        Expr::Null => {}
        _ => {
            if type_of(expression).is_some_and(|own| !have_equal_keys(&own, data_type)) {
                *expression = Expr::Cast {
                    expr: Box::new(std::mem::replace(expression, Expr::Null)),
                    data_type: data_type.clone(),
                    source_type: None,
                    identity: CastIdentity::Scalar,
                };
            }
        }
    }
}

/// Whether equal values of two types have the same index key.
fn have_equal_keys(left: &DataType, right: &DataType) -> bool {
    let is_integer =
        |kind: &DataType| matches!(kind, DataType::SmallInt | DataType::Int | DataType::BigInt);
    let is_text = |kind: &DataType| {
        matches!(
            kind,
            DataType::Text | DataType::Varchar { .. } | DataType::Name
        )
    };
    match (left.flattened(), right.flattened()) {
        (DataType::Extended(left), DataType::Extended(right)) => {
            std::mem::discriminant(left) == std::mem::discriminant(right)
        }
        (left, right) => {
            left == right
                || is_integer(left) && is_integer(right)
                || is_text(left) && is_text(right)
        }
    }
}
