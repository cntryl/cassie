//! What an index computes from a row, bound to the types of its table as a
//! query is.

use cassie_binder::conditional::has_float_domain;
use cassie_runtime::{CassieError, DiagnosticError};
use cassie_sql::definition_guard::case_operand;
use cassie_sql::index_sql_spelling::{columns_in_sql, expression_in_sql};

#[path = "schema_check_rules.rs"]
mod check_rules;

use super::{
    declared_expression_columns, validate_index_expression, BindingContext, Catalog,
    CollectionSchema, DataType, Expr, HashSet, IndexMeta,
};
use crate::sql::ast::{BinaryOp, CastIdentity, QuerySource, UnaryNumericOp};
use crate::sql::binder::boolean_contexts;
use crate::sql::binder::coalesce_results::ResultTypes;
use crate::sql::binder::session_constants::fix_session_constants;
use crate::sql::binder::session_dependence::depends_on_session;
use crate::sql::binder::{conditional_bindings, source_bindings, typed_constants};
use crate::types::extended::temporal::default_session;
use crate::types::{FieldSchema, IntegerOperation};

/// The key expressions and the condition of an index. Bound ones hold the exact
/// column names that storage uses.
pub(crate) struct IndexDefinition {
    pub(crate) expressions: Vec<Expr>,
    pub(crate) predicate: Option<Expr>,
}

impl IndexDefinition {
    /// The definition that is stored with `index`, to be bound again. The types
    /// of its columns can have changed since it was bound.
    pub(crate) fn stored(index: &IndexMeta) -> Result<Self, CassieError> {
        let parse = |stored: &String| {
            serde_json::from_str::<Expr>(&expression_in_sql(stored))
                .map(|expression| unresolved(&expression))
                .map_err(|error| {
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
        let text = |expression: &Expr| {
            serde_json::to_string(expression).map_err(|error| CassieError::Parse(error.to_string()))
        };
        index.expressions = self
            .expressions
            .iter()
            .map(text)
            .collect::<Result<_, _>>()?;
        index.predicate = self.predicate.as_ref().map(text).transpose()?;
        index.definition_semantics_version = index.current_definition_version();
        Ok(())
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
        let table = BoundTable::new(schema, catalog, context)?;
        self.map(|expression, role| table.bind(expression, role))
    }

    /// `index` as it computes its keys once the columns of its table, which
    /// have the types of `schema`, have those of `altered`.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Self::bind`] for the new types.
    pub(crate) fn with_types(
        index: &IndexMeta,
        schema: &CollectionSchema,
        altered: &CollectionSchema,
        catalog: &Catalog,
        context: &BindingContext,
    ) -> Result<IndexMeta, CassieError> {
        let mut index = index.clone();
        let definition = Self::stored(&index)?;
        let retyped = altered
            .fields
            .iter()
            .filter(|field| {
                schema
                    .fields
                    .iter()
                    .any(|old| old.name == field.name && old.data_type != field.data_type)
            })
            .map(|field| crate::sql::ColumnIdentifierPath::stored_field_key(&field.name))
            .collect::<Vec<_>>();
        let reads_retyped = |expression: &Expr| {
            expression.any_descendant_or_self(
                &mut |expression| matches!(expression, Expr::Column(name) if retyped.contains(name)),
            )
        };
        let mut expressions = definition.expressions.iter().chain(&definition.predicate);
        if expressions.any(reads_retyped) {
            let table = BoundTable::new(schema, catalog, context)?;
            definition
                .map(|expression, role| {
                    let unbound = table.unbind(expression, role)?;
                    Ok(table.preserve_temporal_operands(&unbound))
                })?
                .bind(altered, catalog, context)?
                .store_in(&mut index)?;
        }
        Ok(index)
    }

    /// This definition with each expression changed by `change`, which also gets
    /// what the expression is for.
    fn map(
        &self,
        change: impl Fn(&Expr, Role) -> Result<Expr, CassieError>,
    ) -> Result<Self, CassieError> {
        Ok(Self {
            expressions: self
                .expressions
                .iter()
                .map(|expression| change(expression, Role::Key))
                .collect::<Result<_, _>>()?,
            predicate: self
                .predicate
                .as_ref()
                .map(|predicate| change(predicate, Role::Predicate))
                .transpose()?,
        })
    }
}

/// What an expression over the columns of a table is stored for.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Key,
    Predicate,
    Check,
}

/// The rule of a CHECK, bound to the columns and the types of `schema`.
///
/// # Errors
///
/// Returns an error for an unknown column, an operand of the wrong type, and a
/// function that a CHECK cannot use.
pub(in crate::sql::binder) fn bind_check(
    expression: &Expr,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Expr, CassieError> {
    BoundTable::new(schema, catalog, context)?.bind(expression, Role::Check)
}

/// The expression of the generated column `field`, bound to the columns of
/// `schema`, which has that column, and converted to its type.
///
/// # Errors
///
/// Returns an error for an unknown column, a value of another kind than the
/// column holds, and a function whose value changes.
pub(in crate::sql::binder) fn bind_generated(
    expression: &Expr,
    field: &cassie_catalog::FieldMeta,
    schema: &CollectionSchema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Expr, CassieError> {
    BoundTable::new(schema, catalog, context)?.bind_generated(expression, field)
}

/// The rule of a CHECK, which was bound to `schema`, for the types of `altered`.
///
/// # Errors
///
/// Returns the error of [`bind_check`] for the new types.
pub(in crate::sql::binder) fn retype_check(
    expression: &Expr,
    (schema, altered): (&CollectionSchema, &CollectionSchema),
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<Expr, CassieError> {
    let table = BoundTable::new(schema, catalog, context)?;
    let expression = unresolved(&columns_in_sql(expression));
    let unbound = table.unbind(&expression, Role::Check)?;
    let unbound = table.preserve_temporal_operands(&unbound);
    BoundTable::new(altered, catalog, context)?.bind(&unbound, Role::Check)
}

/// The refusal of a type that gives a unique index another form of keys.
pub(crate) fn unique_keys_of_another_form(index: &IndexMeta, field: &str) -> CassieError {
    let index = crate::catalog::local_name(&index.name);
    DiagnosticError::new(
        "0A000",
        format!(
            "cannot alter the type of column \"{field}\" that unique index \"{index}\" computes with"
        ),
    )
    .with_hint(format!(
        "Drop index \"{index}\", alter the column, and create the index again."
    ))
    .into()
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

/// `expression` with the operators that binding chooses by their operands.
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
        Expr::Cast {
            expr,
            data_type,
            source_type,
            identity,
        } => match *expr {
            // `@ v` over an integer, which no statement can write like this.
            Expr::Function(mut call) if call.name == "pg_catalog.abs" && call.args.len() == 1 => {
                Expr::UnaryNumeric {
                    expr: Box::new(call.args.remove(0)),
                    op: UnaryNumericOp::Absolute,
                }
            }
            expression => Expr::Cast {
                expr: Box::new(expression),
                data_type,
                source_type,
                identity,
            },
        },
        expression => expression,
    }
}

/// `expression` without one part that binding can have added: the one that
/// comes after `position` others. Clears `position` when there is one.
fn without_addition(expression: &Expr, position: &mut Option<usize>) -> Expr {
    for without in [without_outer_addition, without_operand_additions] {
        if let (Some(before), Some(original)) = (*position, without(expression)) {
            *position = before.checked_sub(1);
            if before == 0 {
                return original;
            }
        }
    }
    expression.map_children(|child| without_addition(child, position))
}

/// `expression` without the additions to several of its operands. A comparison
/// gives all of them one type, so that none of the additions can go alone.
fn without_operand_additions(expression: &Expr) -> Option<Expr> {
    let mut additions = 0;
    let original = expression.map_children(|operand| {
        without_outer_addition(operand).map_or_else(
            || operand.clone(),
            |operand| {
                additions += 1;
                operand
            },
        )
    });
    (additions > 1).then_some(original)
}

/// What `expression` was before binding, if binding added its outer part to
/// follow the types of the operands.
fn without_outer_addition(expression: &Expr) -> Option<Expr> {
    match expression {
        Expr::Cast { expr, .. } => Some(case_operand(expr).unwrap_or(expr).clone()),
        Expr::Function(function)
            if function.name.eq_ignore_ascii_case("coalesce") && has_float_domain(function) =>
        {
            let mut function = function.clone();
            function.args.pop();
            Some(Expr::Function(function))
        }
        Expr::NumberLiteral(value) => Some(Expr::NumericLiteral(crate::types::float_text::format(
            *value,
        ))),
        Expr::Binary { left, op, right } => {
            let op = match op {
                BinaryOp::JsonbCompare { comparison } => comparison.binary(),
                BinaryOp::ByteaConcat => BinaryOp::Concat,
                _ => return None,
            };
            Some(Expr::Binary {
                left: left.clone(),
                op,
                right: right.clone(),
            })
        }
        _ => None,
    }
}

struct BoundTable<'a> {
    schema: &'a CollectionSchema,
    known_columns: HashSet<String>,
    types: ResultTypes,
    catalog: &'a Catalog,
    context: &'a BindingContext,
}

impl<'a> BoundTable<'a> {
    fn new(
        schema: &'a CollectionSchema,
        catalog: &'a Catalog,
        context: &'a BindingContext,
    ) -> Result<Self, CassieError> {
        let fields = schema.fields.iter().map(|field| FieldSchema {
            name: field.name.clone(),
            data_type: field.data_type.clone(),
            nullable: true,
        });
        Ok(Self {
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
        })
    }

    /// `expression`, which was bound to this table, without the casts and the
    /// typed operators that binding adds again. What is left was written in the
    /// statement, or has an effect that no type of a column gives.
    fn unbind(&self, expression: &Expr, role: Role) -> Result<Expr, CassieError> {
        // Both sides are bound twice, as `expression` has been bound before.
        let bind_twice = |expression: &Expr| {
            let bound = self.bind(expression, role)?;
            self.bind(&unresolved(&columns_in_sql(&bound)), role)
        };
        let bound = self.bind(expression, role)?;
        let mut expression = expression.clone();
        let mut kept = 0;
        loop {
            let mut position = Some(kept);
            let shorter = without_addition(&expression, &mut position);
            if position.is_some() {
                return Ok(expression);
            }
            if bind_twice(&shorter).is_ok_and(|again| again.structurally_eq(&bound)) {
                expression = shorter;
            } else {
                kept += 1;
            }
        }
    }

    /// A comparison constant keeps its original SQL type across ALTER TYPE.
    /// Otherwise a stored instant can silently turn into a timestamp without
    /// a zone and change the set of rows covered by the predicate.
    fn preserve_temporal_operands(&self, expression: &Expr) -> Expr {
        let mut expression =
            expression.map_children(|child| self.preserve_temporal_operands(child));
        if let Expr::Binary { left, op, right } = &mut expression {
            if typed_constants::is_comparison(op) {
                let preserve = |value: &mut Expr, other: &Expr| {
                    if matches!(value, Expr::StringLiteral(_)) {
                        if let Some(kind) = self
                            .types
                            .expression_type(other)
                            .filter(crate::types::stored_text::follows_session)
                        {
                            source_bindings::cast_input(value, &kind, &self.types);
                        }
                    }
                };
                preserve(left, right);
                preserve(right, left);
            }
        }
        expression
    }

    fn bind_generated(
        &self,
        expression: &Expr,
        field: &cassie_catalog::FieldMeta,
    ) -> Result<Expr, CassieError> {
        let declared = declared_expression_columns(self.schema, expression);
        check_rules::validate_generated(&declared, &self.known_columns, self.catalog)?;
        let mut bound = columns_in_sql(&declared);
        let (types, target) = (&self.types, &field.data_type);
        boolean_contexts::validate_value(
            &mut bound,
            types,
            Some(target),
            self.catalog,
            self.context,
        )?;
        conditional_bindings::type_coalesce_literals(&mut bound, types);
        let type_of = |expression: &Expr| types.expression_type(expression);
        bound = crate::sql::binder::case_unify::unify_case_results(&bound, &type_of);
        crate::sql::binder::conditional_types::coerce_expression(&mut bound, types);
        let source = type_of(&bound).filter(|_| !matches!(bound, Expr::StringLiteral(_)));
        if let Some(source) = source
            .filter(|source| !crate::sql::binder::assignment_casts::assignable(source, target))
        {
            return Err(DiagnosticError::new(
                "42804",
                format!(
                    "column \"{}\" is of type {} but default expression is of type {}",
                    field.name,
                    target.type_name(),
                    source.type_name()
                ),
            )
            .with_hint("You will need to rewrite or cast the expression.")
            .into());
        }
        crate::sql::binder::text_assignment::assignment(&mut bound, types, target);
        let session = self.context.temporal.as_deref();
        let session = session.unwrap_or_else(|| default_session());
        fix_session_constants(&bound, session, &type_of)
            .filter(|fixed| !depends_on_session(fixed, &type_of))
            .map(|fixed| declared_expression_columns(self.schema, &fixed))
            .ok_or_else(check_rules::not_immutable)
    }

    fn bind(&self, expression: &Expr, role: Role) -> Result<Expr, CassieError> {
        let declared = declared_expression_columns(self.schema, expression);
        if role == Role::Check {
            check_rules::validate(&declared, &self.known_columns, self.catalog)?;
        } else {
            validate_index_expression(&declared, &self.known_columns)?;
        }
        // Types are found by the name that a statement uses.
        let mut bound = columns_in_sql(&declared);
        let (types, catalog, context) = (&self.types, self.catalog, self.context);
        let label = match role {
            Role::Key => None,
            Role::Predicate => Some("INDEX WHERE"),
            Role::Check => Some("CHECK"),
        };
        if let Some(label) = label {
            boolean_contexts::validate_predicate(&mut bound, types, label, catalog, context)?;
        } else {
            boolean_contexts::validate_value(&mut bound, types, None, catalog, context)?;
        }
        conditional_bindings::type_coalesce_literals(&mut bound, types);
        if role == Role::Check {
            bound = crate::sql::binder::case_unify::unify_case_results(&bound, &|expression| {
                types.expression_type(expression)
            });
            crate::sql::binder::conditional_types::coerce_expression(&mut bound, types);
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
                let part = match role {
                    Role::Key => "expression",
                    Role::Predicate => "predicate",
                    Role::Check => return check_rules::depends_on_session(),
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
            if !has_float_domain(function) {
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
