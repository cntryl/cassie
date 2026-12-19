//! Maps query output expressions to the columns materialized by a rollup.

/// An aggregate expression stored in a rollup and its output column name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateColumn<'a> {
    /// Canonical identity of the aggregate expression.
    pub signature: String,
    /// Stored column name for the aggregate result.
    pub alias: &'a str,
}

/// The already-resolved kind of a query ordering expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderExpression {
    /// The query ordering expression is the rollup bucket expression.
    Bucket,
    /// The query ordering expression has this aggregate signature.
    Aggregate(String),
    /// The query ordering expression is not stored in the rollup.
    Other,
}

/// The kind of a projected item before rewriting to a stored column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionItem {
    /// A whole aggregate projection, matched to the next stored aggregate.
    Aggregate,
    /// An expression identified by its canonical rollup expression key.
    Bucket(String),
    /// A projection that does not map to a stored rollup column.
    Other,
}

/// Maps one query ordering expression to a stored rollup column. Inspect
/// only as many stored signatures as needed to find the first exact match.
#[must_use]
pub fn order_output_column<'a>(
    bucket_expression: &'a str,
    aggregates: impl IntoIterator<Item = AggregateColumn<'a>>,
    expression: &OrderExpression,
) -> Option<&'a str> {
    match expression {
        OrderExpression::Bucket => Some(bucket_expression),
        OrderExpression::Aggregate(signature) => aggregates
            .into_iter()
            .find(|aggregate| aggregate.signature == *signature)
            .map(|aggregate| aggregate.alias),
        OrderExpression::Other => None,
    }
}

/// Maps a projection to its stored column. Only aggregate items consume
/// aliases, in the same order that matching established.
#[must_use]
pub fn projection_output_column<'a>(
    bucket_expression: &'a str,
    aggregate_aliases: &mut impl Iterator<Item = &'a str>,
    projection: &ProjectionItem,
) -> Option<&'a str> {
    match projection {
        ProjectionItem::Aggregate => aggregate_aliases.next(),
        ProjectionItem::Bucket(expression) if expression == bucket_expression => {
            Some(bucket_expression)
        }
        ProjectionItem::Bucket(_) | ProjectionItem::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        order_output_column, projection_output_column, AggregateColumn, OrderExpression,
        ProjectionItem,
    };

    #[test]
    fn should_map_only_matching_rollup_order_expressions() {
        // Arrange
        let bucket = "time_bucket('1 day', event_at)";
        let mut lookups = 0;
        let aggregates = [("sum:amount", "total_amount"), ("sum:amount", "duplicate")];
        let expressions = [
            OrderExpression::Bucket,
            OrderExpression::Aggregate("sum:amount".to_owned()),
            OrderExpression::Aggregate("max:amount".to_owned()),
            OrderExpression::Other,
        ];

        // Act
        let columns = expressions.map(|expression| {
            let candidates = aggregates.into_iter().map(|(signature, alias)| {
                lookups += 1;
                AggregateColumn {
                    signature: signature.to_owned(),
                    alias,
                }
            });
            order_output_column(bucket, candidates, &expression)
        });

        // Assert
        assert_eq!(columns, [Some(bucket), Some("total_amount"), None, None]);
        assert_eq!(lookups, 3);
    }

    #[test]
    fn should_consume_stored_aggregate_aliases_in_projection_order() {
        // Arrange
        let bucket = "time_bucket('1 day', event_at)";
        let aggregate_aliases = ["total_amount", "row_count"];
        let projections = [
            ProjectionItem::Aggregate,
            ProjectionItem::Bucket(bucket.to_owned()),
            ProjectionItem::Aggregate,
            ProjectionItem::Bucket("time_bucket('1 hour', event_at)".to_owned()),
            ProjectionItem::Other,
        ];

        // Act
        let mut aliases = aggregate_aliases.into_iter();
        let columns = projections
            .map(|projection| projection_output_column(bucket, &mut aliases, &projection));

        // Assert
        assert_eq!(
            columns,
            [
                Some("total_amount"),
                Some(bucket),
                Some("row_count"),
                None,
                None
            ]
        );
    }
}
