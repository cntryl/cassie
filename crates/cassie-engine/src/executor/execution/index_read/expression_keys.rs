//! Whether the keys of an indexed expression compare as SQL compares its
//! values.

use std::collections::HashMap;

use super::{
    expression_index_constraints, BoundForm, Cassie, ConcreteConstraint, DataType, Expr,
    FieldBoundEncoding, IndexMeta, LogicalPlan, QueryExecutionControls, Value,
};
use crate::sql::binder::{contains_session_constant, fix_session_constants};
use crate::types::extended::index_key;
use crate::types::stored_text::stored_text_in_every_session;
use crate::types::{FieldSchema, Schema};

/// Whether a constant that the filter compares with a key of `index` may not be
/// the key of the value it stands for. The filter then has to compare values.
pub(super) fn scalar_index_reads_unsafe_expression_bounds(
    cassie: &Cassie,
    collection: &str,
    index: &IndexMeta,
    plan: &LogicalPlan,
    params: &[Value],
) -> bool {
    if index.expressions.is_empty() {
        return false;
    }
    let encoding = FieldBoundEncoding {
        cassie,
        collection,
        form: BoundForm::Original,
    };
    let Some(constraints) = expression_index_constraints(plan.filter.as_ref(), params, encoding)
    else {
        return false;
    };
    let expressions = index.expressions_in_sql();
    let mut compared = expressions
        .iter()
        .filter_map(|expression| Some((expression, constraints.expressions.get(expression)?)))
        .peekable();
    if compared.peek().is_none() {
        return false;
    }
    let schema = table_schema(cassie, collection);
    !compared.all(|(expression, constraint)| {
        serde_json::from_str::<Expr>(expression)
            .ok()
            .and_then(|expression| expression_type(&expression, schema.as_ref()?))
            .is_some_and(|data_type| {
                constants(constraint).all(|constant| is_key_of(&data_type, constant))
            })
    })
}

/// Whether an index on `expression` has its rows in SQL order.
pub(super) fn key_order_is_sort_order(
    cassie: &Cassie,
    collection: &str,
    expression: &Expr,
) -> bool {
    let data_type =
        table_schema(cassie, collection).and_then(|schema| expression_type(expression, &schema));
    cassie_ddl::lifecycle::index_key_order::index_key_order_is_sort_order(data_type.as_ref())
}

/// `filter` as the definition of an index would hold it, with the value that
/// each constant has in the session of the statement. `None` when that is
/// `filter` itself.
pub(super) fn with_session_constants(
    cassie: &Cassie,
    collection: &str,
    filter: &Expr,
    controls: &QueryExecutionControls,
) -> Option<Expr> {
    if !contains_session_constant(filter) {
        return None;
    }
    let schema = table_schema(cassie, collection)?;
    let session = crate::executor::filter::temporal::session_of(Some(controls));
    fix_session_constants(filter, &session, &|expression| {
        expression_type(expression, &schema)
    })
}

fn table_schema(cassie: &Cassie, collection: &str) -> Option<Schema> {
    let schema = cassie.catalog.get_schema(collection)?;
    let fields = schema.fields.into_iter().map(|field| FieldSchema {
        name: field.name,
        data_type: field.data_type,
        nullable: true,
    });
    Some(Schema {
        fields: fields.collect(),
    })
}

fn expression_type(expression: &Expr, schema: &Schema) -> Option<DataType> {
    crate::sql::binder::infer_expr_type(expression, schema, &HashMap::new(), &[])
}

fn constants(constraint: &ConcreteConstraint) -> impl Iterator<Item = &serde_json::Value> {
    let bounds = constraint.lower.iter().chain(&constraint.upper);
    constraint
        .equality
        .iter()
        .chain(bounds.map(|bound| &bound.value))
}

/// Whether `constant` is the key of the value that SQL compares, as it is.
/// Numbers are not, because their keys depend on more than their type.
fn is_key_of(data_type: &DataType, constant: &serde_json::Value) -> bool {
    match data_type.flattened() {
        DataType::Text | DataType::Varchar { .. } | DataType::Name => constant.is_string(),
        DataType::Boolean => constant.is_boolean(),
        kind if index_key::is_keyed_by_date(kind) || *kind == DataType::Time => {
            constant.as_str().is_some_and(|text| {
                stored_text_in_every_session(text, kind).as_deref() == Some(text)
            }) && index_key::date_index_carrier(constant).is_none()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_key_of;
    use crate::types::DataType;

    #[test]
    fn should_use_only_constants_that_are_keys_of_their_type() {
        // Arrange
        let cases = [
            (DataType::Text, serde_json::json!("a"), true),
            (DataType::Boolean, serde_json::json!(true), true),
            (DataType::Date, serde_json::json!("2024-01-01"), true),
            (DataType::Date, serde_json::json!("2024-1-1"), false),
            (DataType::Date, serde_json::json!("0044-03-15 BC"), false),
            (DataType::Timestamp, serde_json::json!("2024-01-01"), false),
            (DataType::BigInt, serde_json::json!(1), false),
            (
                DataType::Char { length: Some(3) },
                serde_json::json!("a"),
                false,
            ),
        ];

        for (data_type, constant, expected) in cases {
            // Act
            let is_key = is_key_of(&data_type, &constant);

            // Assert
            assert_eq!(is_key, expected, "{constant} as {data_type:?}");
        }
    }
}
