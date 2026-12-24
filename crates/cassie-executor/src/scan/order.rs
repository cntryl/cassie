//! Ordering decisions for column-vector top-k reads.

use cassie_core::types::DataType;

/// Whether the top-k over stored rows orders a column of this type by value.
/// It compares the carriers of these types, and those of dates, times and
/// timestamps as values, because their text does not sort by time for every
/// year. A type that is not listed uses the shared typed top-k instead.
#[must_use]
pub const fn carrier_order_is_value_order(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Boolean
            | DataType::Name
            | DataType::Text
            | DataType::Char { .. }
            | DataType::Varchar { .. }
            | DataType::Uuid
            | DataType::Date
            | DataType::Time
            | DataType::Timestamp
    )
}

#[cfg(test)]
mod tests {
    use super::carrier_order_is_value_order;
    use cassie_core::types::DataType;

    #[test]
    fn should_order_listed_carriers_by_value() {
        // Arrange
        let ordered = [DataType::Int, DataType::Text, DataType::Timestamp];
        let declined = [DataType::Array(Box::new(DataType::Int))];

        // Act
        let ordered_result = ordered.iter().all(carrier_order_is_value_order);
        let declined_result = declined.iter().any(carrier_order_is_value_order);

        // Assert
        assert!(ordered_result);
        assert!(!declined_result);
    }
}
