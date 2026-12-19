//! Maps query output expressions to the columns materialized by a rollup.

/// An aggregate expression stored in a rollup and its output column name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggregateColumn<'a> {
    /// Canonical identity of the aggregate expression.
    pub signature: &'a str,
    /// Stored column name for the aggregate result.
    pub alias: &'a str,
}

/// The already-resolved kind of a query ordering expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderExpression<'a> {
    /// The query ordering expression is the rollup bucket expression.
    Bucket,
    /// The query ordering expression has this aggregate signature.
    Aggregate(&'a str),
    /// The query ordering expression is not stored in the rollup.
    Other,
}

/// The kind of a projected item before rewriting to a stored column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionItem<'a> {
    /// A whole aggregate projection, matched to the next stored aggregate.
    Aggregate,
    /// An expression identified by its canonical rollup expression key.
    Bucket(&'a str),
    /// A projection that does not map to a stored rollup column.
    Other,
}

/// Maps query ordering expressions to the rollup's stored output columns.
///
/// An unmatched expression maps to `None` so the caller can retain its original
/// expression. Aggregate signatures are matched exactly and case-sensitively.
#[must_use]
pub fn order_output_columns<'a>(
    bucket_expression: &'a str,
    aggregates: &[AggregateColumn<'a>],
    expressions: &[OrderExpression<'_>],
) -> Vec<Option<&'a str>> {
    expressions
        .iter()
        .map(|expression| match expression {
            OrderExpression::Bucket => Some(bucket_expression),
            OrderExpression::Aggregate(signature) => aggregates
                .iter()
                .find(|aggregate| aggregate.signature == *signature)
                .map(|aggregate| aggregate.alias),
            OrderExpression::Other => None,
        })
        .collect()
}

/// Maps projected items to rollup columns while preserving aggregate order.
///
/// Aggregate items consume stored aliases positionally because matching has
/// already established identical aggregate identities and order. An unmatched
/// expression maps to `None` so the caller can retain its original item.
#[must_use]
pub fn projection_output_columns<'a>(
    bucket_expression: &'a str,
    aggregate_aliases: &[&'a str],
    projections: &[ProjectionItem<'_>],
) -> Vec<Option<&'a str>> {
    let mut aggregates = aggregate_aliases.iter();
    projections
        .iter()
        .map(|projection| match projection {
            ProjectionItem::Aggregate => aggregates.next().copied(),
            ProjectionItem::Bucket(expression) if *expression == bucket_expression => {
                Some(bucket_expression)
            }
            ProjectionItem::Bucket(_) | ProjectionItem::Other => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        order_output_columns, projection_output_columns, AggregateColumn, OrderExpression,
        ProjectionItem,
    };

    #[test]
    fn should_map_only_matching_rollup_order_expressions() {
        // Arrange
        let bucket = "time_bucket('1 day', event_at)";
        let aggregates = [AggregateColumn {
            signature: "sum:amount",
            alias: "total_amount",
        }];
        let expressions = [
            OrderExpression::Bucket,
            OrderExpression::Aggregate("sum:amount"),
            OrderExpression::Aggregate("max:amount"),
            OrderExpression::Other,
        ];

        // Act
        let columns = order_output_columns(bucket, &aggregates, &expressions);

        // Assert
        assert_eq!(
            columns,
            vec![Some(bucket), Some("total_amount"), None, None]
        );
    }

    #[test]
    fn should_consume_stored_aggregate_aliases_in_projection_order() {
        // Arrange
        let bucket = "time_bucket('1 day', event_at)";
        let aggregate_aliases = ["total_amount", "row_count"];
        let projections = [
            ProjectionItem::Aggregate,
            ProjectionItem::Bucket(bucket),
            ProjectionItem::Aggregate,
            ProjectionItem::Bucket("time_bucket('1 hour', event_at)"),
            ProjectionItem::Other,
        ];

        // Act
        let columns = projection_output_columns(bucket, &aggregate_aliases, &projections);

        // Assert
        assert_eq!(
            columns,
            vec![
                Some("total_amount"),
                Some(bucket),
                Some("row_count"),
                None,
                None
            ]
        );
    }
}
