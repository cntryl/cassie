//! Index key order rules by column type: which types store keys whose byte
//! order (and equality) match SQL value order, so index probes and ordered
//! scans may use the key encoding in place of the SQL filter or sort.

use cassie_core::types::DataType;

/// Types whose stored key order and equality are their value order and
/// equality, so an index probe reaches exactly the matching rows. A type that
/// is not listed here is not assumed exact: its probes fall back to the SQL
/// filter until its key encoding is proven order-preserving.
#[must_use]
pub fn key_order_matches_value_order(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Boolean
            | DataType::Text
            | DataType::Varchar { .. }
            | DataType::Name
            | DataType::Uuid
            | DataType::Bytea
            | DataType::Date
            | DataType::Time
            | DataType::Timestamp
            | DataType::Json
            | DataType::Jsonb
    ) || matches!(
        data_type,
        DataType::Domain(domain)
            if matches!(
                &domain.base,
                DataType::SmallInt | DataType::Int | DataType::BigInt
            )
    )
}

/// Types whose index key byte order is the SQL sort order, so an ordered index
/// scan may stand in for `ORDER BY`. Anything not listed is sorted by SQL.
#[must_use]
pub fn index_key_order_is_sort_order(data_type: Option<&DataType>) -> bool {
    use cassie_core::types::extended::ExtendedType;
    matches!(
        data_type,
        Some(
            DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Boolean
                | DataType::Text
                | DataType::Varchar { .. }
                | DataType::Name
                | DataType::Uuid
                | DataType::Bytea
                | DataType::Date
                | DataType::Time
                | DataType::Timestamp
                | DataType::Extended(
                    ExtendedType::Numeric(_)
                        | ExtendedType::Real
                        | ExtendedType::TimestampTz { .. }
                )
        )
    )
}

#[cfg(test)]
#[path = "index_key_order_tests.rs"]
mod tests;
