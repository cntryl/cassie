use crate::app::{Cassie, CassieSession};
use crate::catalog::{ConstraintCheck, ConstraintOperator, FieldConstraint};
use cassie_runtime::CassieError;
use uuid::Uuid;

impl Cassie {
    pub(super) fn validate_payload_schema(
        collection: &str,
        schema: &cassie_catalog::CollectionSchema,
        payload: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let object = payload
            .as_object()
            .ok_or_else(|| Self::type_input_error("document", payload))?;

        for (field, value) in object {
            let expected = schema
                .fields
                .iter()
                .find(|entry| entry.name == *field)
                .ok_or_else(|| {
                    cassie_runtime::DiagnosticError::new(
                        "42703",
                        format!("field '{field}' is not defined on collection '{collection}'"),
                    )
                })?
                .data_type
                .clone();
            Self::validate_value_against_data_type(field, &expected, value)?;
        }

        Ok(())
    }

    /// `value` in the form that a row stores it in `field`.
    ///
    /// # Errors
    ///
    /// Returns an error when the column cannot hold the value.
    pub(crate) fn stored_field_value(
        field: &cassie_catalog::FieldMeta,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, CassieError> {
        let mut payload = serde_json::json!({ field.name.as_str(): value });
        super::canonical_values::canonicalize_typed_values(
            std::slice::from_ref(field),
            &mut payload,
        );
        let value = payload[field.name.as_str()].take();
        Self::validate_value_against_data_type(&field.name, &field.data_type, &value)?;
        Ok(value)
    }

    pub(crate) fn validate_value_against_data_type(
        field: &str,
        expected: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        if value.is_null() {
            return Ok(());
        }

        match expected {
            crate::types::DataType::Null => Self::invalid_type_input("null", value),
            crate::types::DataType::SmallInt => crate::app::integer_range::validate_in_range(
                field,
                value,
                "smallint",
                "smallint",
                |number| i16::try_from(number).is_ok(),
            ),
            crate::types::DataType::Int => crate::app::integer_range::validate_in_range(
                field,
                value,
                "integer",
                "integer",
                |number| i32::try_from(number).is_ok(),
            ),
            crate::types::DataType::BigInt => {
                crate::app::integer_range::validate_bigint(field, value)
            }
            crate::types::DataType::Extended(kind) => kind
                .from_json(value)
                .map(|_| ())
                .map_err(CassieError::TypeInput),
            crate::types::DataType::ObjectId(kind) => crate::app::integer_range::validate_in_range(
                field,
                value,
                kind.name(),
                kind.name(),
                |number| (0..=crate::types::object_id::MAX_OID).contains(&number),
            ),
            crate::types::DataType::Float => Self::validate_float(field, value),
            crate::types::DataType::Boolean => Self::validate_boolean(field, value),
            crate::types::DataType::Name => {
                if value
                    .as_str()
                    .is_some_and(|text| text.len() <= crate::types::name::MAX_NAME_BYTES)
                {
                    Ok(())
                } else if value.is_string() {
                    Err(cassie_runtime::DiagnosticError::new(
                        "22001",
                        "value too long for type name",
                    )
                    .into())
                } else {
                    Self::invalid_type_input("name", value)
                }
            }
            crate::types::DataType::Text | crate::types::DataType::Uuid => {
                Self::validate_text_or_uuid(field, expected, value)
            }
            crate::types::DataType::Char { length } => Self::validate_char(field, *length, value),
            crate::types::DataType::Varchar { length } => {
                Self::validate_varchar(field, *length, value)
            }
            crate::types::DataType::Bytea => Self::validate_bytea(field, value),
            crate::types::DataType::Date
            | crate::types::DataType::Time
            | crate::types::DataType::Timestamp => {
                Self::validate_string_only(field, expected, value)
            }
            crate::types::DataType::Jsonb => crate::types::jsonb::format(value)
                .map(|_| ())
                .map_err(CassieError::TypeInput),
            crate::types::DataType::JsonPath => Err(CassieError::Unsupported(
                "JSONPATH values cannot be stored in table columns".to_string(),
            )),
            crate::types::DataType::Json => Self::validate_json(field, value),
            crate::types::DataType::Vector(dimensions) => {
                Self::validate_vector(field, *dimensions, value)
            }
            crate::types::DataType::Array(inner) => Self::validate_array(field, inner, value),
            crate::types::DataType::Composite(descriptor) => {
                Self::validate_record(field, descriptor, value)
            }
            crate::types::DataType::Domain(descriptor) => {
                Self::validate_value_against_data_type(field, &descriptor.base, value)
            }
            crate::types::DataType::Enum(e) if e.has_storage_member(value) => Ok(()),
            crate::types::DataType::Enum(_) => Self::invalid_type_input("enum", value),
        }
    }

    fn invalid_vector<T>(field: &str, expected: T) -> Result<(), CassieError>
    where
        T: std::fmt::Display,
    {
        Err(CassieError::InvalidVector(format!(
            "field '{field}' expects {expected}"
        )))
    }

    fn invalid_type_input<T>(type_name: &str, value: T) -> Result<(), CassieError>
    where
        T: std::fmt::Display,
    {
        Err(Self::type_input_error(type_name, value))
    }

    fn type_input_error<T>(type_name: &str, value: T) -> CassieError
    where
        T: std::fmt::Display,
    {
        cassie_runtime::DiagnosticError::new(
            "22P02",
            format!("invalid input syntax for type {type_name}: {value}"),
        )
        .into()
    }

    fn validate_float(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if crate::types::float_input::from_json(value).is_some() {
            Ok(())
        } else {
            Self::invalid_type_input("double precision", value)
        }
    }

    fn validate_boolean(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if value.is_boolean() {
            Ok(())
        } else {
            Self::invalid_type_input("boolean", value)
        }
    }

    fn validate_text_or_uuid(
        _field: &str,
        expected: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        if !value.is_string() {
            return Self::invalid_type_input(&expected.type_name(), value);
        }

        if let crate::types::DataType::Uuid = expected {
            let value = value.as_str().unwrap_or_default();
            if Uuid::parse_str(value).is_err() {
                return Self::invalid_type_input("uuid", serde_json::json!(value));
            }
        }

        Ok(())
    }

    fn validate_char(
        _field: &str,
        length: Option<u32>,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let value = value
            .as_str()
            .ok_or_else(|| Self::type_input_error("character", value))?;

        let max = length.unwrap_or(1) as usize;
        if value.chars().count() <= max {
            Ok(())
        } else {
            Err(cassie_runtime::DiagnosticError::new(
                "22001",
                format!("value too long for type character({max})"),
            )
            .into())
        }
    }

    fn validate_varchar(
        _field: &str,
        length: Option<u32>,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let value = value
            .as_str()
            .ok_or_else(|| Self::type_input_error("character varying", value))?;

        if let Some(length) = length {
            if value.chars().count() <= (length as usize) {
                Ok(())
            } else {
                Err(cassie_runtime::DiagnosticError::new(
                    "22001",
                    format!("value too long for type character varying({length})"),
                )
                .into())
            }
        } else {
            Ok(())
        }
    }

    fn validate_bytea(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if !value.is_string() {
            return Self::invalid_type_input("bytea", value);
        }

        Self::decode_bytea(value.as_str().unwrap_or_default())?;
        Ok(())
    }

    fn validate_string_only(
        _field: &str,
        expected: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let Some(text) = value.as_str() else {
            return Self::invalid_type_input(&expected.type_name(), value);
        };
        let valid = match expected {
            crate::types::DataType::Date => crate::types::temporal::canonical_date(text).is_ok(),
            crate::types::DataType::Time => crate::types::temporal::canonical_time(text).is_ok(),
            crate::types::DataType::Timestamp => {
                crate::types::temporal::canonical_timestamp(text).is_ok()
            }
            _ => true,
        };
        if valid {
            Ok(())
        } else {
            Self::invalid_type_input(&expected.type_name(), value)
        }
    }

    fn validate_json(_field: &str, value: &serde_json::Value) -> Result<(), CassieError> {
        if value.is_object()
            || value.is_array()
            || value.is_string()
            || value.is_number()
            || value.is_boolean()
            || value.is_null()
        {
            Ok(())
        } else {
            Self::invalid_type_input("json", value)
        }
    }

    fn validate_vector(
        field: &str,
        dimensions: Option<usize>,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let expected =
            dimensions.map_or_else(|| "vector".to_string(), |size| format!("vector({size})"));
        let Some(array) = value.as_array() else {
            return Self::invalid_vector(field, expected);
        };
        if !(1..=16_000).contains(&array.len())
            || dimensions.is_some_and(|size| array.len() != size)
            || array.iter().any(|value| value.as_f64().is_none())
        {
            Self::invalid_vector(field, expected)
        } else {
            Ok(())
        }
    }

    fn validate_record(
        field: &str,
        descriptor: &crate::types::CompositeRef,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        let stored = value
            .as_object()
            .and_then(|object| object.get(crate::types::composite::RECORD_STORAGE_KEY))
            .and_then(serde_json::Value::as_object)
            .and_then(|body| body.get("fields"))
            .and_then(serde_json::Value::as_array);
        let Some(stored) = stored else {
            return Self::invalid_type_input("record", value);
        };
        if stored.len() != descriptor.physical_len() {
            return Self::invalid_type_input("record", value);
        }
        for (declared, slot) in descriptor
            .fields
            .iter()
            .zip(descriptor.physical_positions())
        {
            let Some(value) = stored.get(slot) else {
                continue;
            };
            if !value.is_null() {
                Self::validate_value_against_data_type(
                    &format!("{field}.{}", declared.name),
                    &declared.data_type,
                    value,
                )?;
            }
        }
        Ok(())
    }

    fn validate_array(
        field: &str,
        inner: &crate::types::DataType,
        value: &serde_json::Value,
    ) -> Result<(), CassieError> {
        if value
            .as_object()
            .is_some_and(|object| object.contains_key("$cassie_array_v1"))
        {
            let array = crate::types::SqlArray::from_storage_json(value).map_err(|error| {
                cassie_runtime::DiagnosticError::new(
                    "22P02",
                    format!("field '{field}' has invalid SQL array: {error}"),
                )
            })?;
            let element_type = Self::array_element_type(inner);
            for element in array.elements_as_json() {
                Self::validate_value_against_data_type(field, element_type, &element)?;
            }
            return Ok(());
        }
        let Some(values) = value.as_array() else {
            return Self::invalid_type_input("array", value);
        };

        // COPY supplies nested JSON rows. A SQL array has one scalar type
        // regardless of its rank, while a JSON or vector element can itself be an array.
        if !matches!(
            Self::array_element_type(inner),
            crate::types::DataType::Json
                | crate::types::DataType::Jsonb
                | crate::types::DataType::Vector(_)
        ) && values.iter().any(serde_json::Value::is_array)
        {
            let array = crate::types::SqlArray::from_nested_json(value, false)
                .map_err(CassieError::ArrayInput)?;
            let element_type = Self::array_element_type(inner);
            for element in array.elements_as_json() {
                Self::validate_value_against_data_type(field, element_type, &element)?;
            }
            return Ok(());
        }
        for value in values {
            Self::validate_value_against_data_type(field, inner, value)?;
        }

        Ok(())
    }

    fn array_element_type(mut data_type: &crate::types::DataType) -> &crate::types::DataType {
        while let crate::types::DataType::Array(inner) = data_type {
            data_type = inner;
        }
        data_type
    }

    fn decode_bytea(value: &str) -> Result<Vec<u8>, CassieError> {
        if !value.starts_with("\\x") {
            return Err(cassie_runtime::DiagnosticError::new(
                "22P02",
                "bytea expects hex format '\\x'",
            )
            .into());
        }

        if value.len() == 2 {
            return Ok(Vec::new());
        }

        if (value.len() - 2).rem_euclid(2) != 0 {
            return Err(cassie_runtime::DiagnosticError::new(
                "22P02",
                "bytea expects an even number of hex digits",
            )
            .into());
        }

        let raw = value.as_bytes();
        let mut out = Vec::with_capacity((value.len() - 2) / 2);
        let mut index = 2;
        while index < value.len() {
            let high = Self::decode_hex_digit(raw[index]).ok_or_else(|| {
                cassie_runtime::DiagnosticError::new("22P02", "invalid bytea hex digit")
            })?;
            let low = Self::decode_hex_digit(raw[index + 1]).ok_or_else(|| {
                cassie_runtime::DiagnosticError::new("22P02", "invalid bytea hex digit")
            })?;
            out.push(high << 4 | low);
            index += 2;
        }

        Ok(out)
    }

    fn decode_hex_digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    pub(super) fn validate_constraints_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        payload: &serde_json::Value,
        constraints: &[FieldConstraint],
        exclude_id: Option<&str>,
    ) -> Result<(), CassieError> {
        self.validate_row_constraints(collection, payload, constraints)?;
        self.validate_unique_rules(session, collection, payload, exclude_id)
    }

    pub(super) fn validate_row_constraints(
        &self,
        collection: &str,
        payload: &serde_json::Value,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        let schema = self.catalog.get_schema(collection);
        Self::validate_row_constraints_in(schema.as_ref(), collection, payload, constraints)
    }

    /// `NOT NULL` and `CHECK` of one row whose columns have the types of
    /// `schema`, for a caller that already holds the schema.
    pub(crate) fn validate_row_constraints_in(
        schema: Option<&cassie_catalog::CollectionSchema>,
        collection: &str,
        payload: &serde_json::Value,
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        let object = payload
            .as_object()
            .ok_or_else(|| Self::type_input_error("document", payload))?;

        crate::sql::definition_guard::constraints(constraints)?;
        for constraint in constraints {
            let existing = object.get(&constraint.field);

            if (constraint.not_null || constraint.primary_key)
                && crate::app::field_value_is_sql_null(existing, schema, &constraint.field)
            {
                let constraint_name = if constraint.primary_key {
                    Some(constraint.primary_key_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(
                            collection,
                            &constraint.field,
                            "PRIMARY KEY",
                        )
                    }))
                } else if constraint.not_null {
                    Some(constraint.not_null_name.clone().unwrap_or_else(|| {
                        crate::catalog::generated_constraint_name(
                            collection,
                            &constraint.field,
                            "NOT NULL",
                        )
                    }))
                } else {
                    None
                };
                return Err(CassieError::NotNullViolation {
                    table: collection.to_string(),
                    column: constraint.field.clone(),
                    constraint: constraint_name,
                });
            }

            if let Some(check) = &constraint.check {
                let value_of = |field: &str| object.get(field);
                if !Self::row_satisfies_check(schema, &constraint.field, check, value_of)? {
                    return Err(CassieError::CheckViolation {
                        table: collection.to_string(),
                        column: check.field.clone(),
                        constraint: constraint
                            .check_name
                            .clone()
                            .unwrap_or_else(|| constraint.generated_check_name(collection)),
                    });
                }
            }
        }

        Ok(())
    }

    pub(in crate::app) fn satisfies_check_constraint(
        value: &serde_json::Value,
        check: &ConstraintCheck,
        value_is_sql_null: bool,
    ) -> Result<bool, CassieError> {
        if matches!(
            check.operator,
            ConstraintOperator::IsDistinctFrom
                | ConstraintOperator::IsNotDistinctFrom
                | ConstraintOperator::Expression
        ) {
            if let Some(expression) = check.bound_expression.as_deref() {
                return super::null_safe_checks::evaluate(
                    value,
                    check,
                    expression,
                    value_is_sql_null,
                );
            }
            let equal = if check.value.is_null() {
                value_is_sql_null
            } else {
                !value_is_sql_null && crate::app::check_numbers::values_equal(value, &check.value)
            };
            return Ok(if check.operator == ConstraintOperator::IsNotDistinctFrom {
                equal
            } else {
                !equal
            });
        }
        // A CHECK whose comparison evaluates to NULL is satisfied under SQL
        // three-valued logic, so a NULL operand never violates it.
        if value_is_sql_null || check.value.is_null() {
            return Ok(true);
        }
        Ok(match check.operator {
            ConstraintOperator::IsDistinctFrom
            | ConstraintOperator::IsNotDistinctFrom
            | ConstraintOperator::Expression => {
                unreachable!("null-safe checks handled above")
            }
            ConstraintOperator::Eq => crate::app::check_numbers::values_equal(value, &check.value),
            ConstraintOperator::NotEq => {
                !crate::app::check_numbers::values_equal(value, &check.value)
            }
            ConstraintOperator::Lt => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_lt),
            ConstraintOperator::Lte => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_le),
            ConstraintOperator::Gt => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_gt),
            ConstraintOperator::Gte => Self::compare_constraint_values(value, &check.value)
                .is_some_and(std::cmp::Ordering::is_ge),
            ConstraintOperator::Like => {
                let (Some(value), Some(expected)) = (value.as_str(), check.value.as_str()) else {
                    return Ok(false);
                };
                cassie_expressions::like::like_matches(value, expected)
                    .map_err(|error| CassieError::Execution(error.to_string()))?
            }
        })
    }

    fn compare_constraint_values(
        left: &serde_json::Value,
        right: &serde_json::Value,
    ) -> Option<std::cmp::Ordering> {
        match (left, right) {
            (serde_json::Value::Number(left), serde_json::Value::Number(right)) => {
                crate::app::check_numbers::compare_numbers(left, right)
            }
            (serde_json::Value::String(left), serde_json::Value::String(right)) => {
                Some(left.cmp(right))
            }
            (serde_json::Value::Bool(left), serde_json::Value::Bool(right)) => {
                Some(left.cmp(right))
            }
            _ => None,
        }
    }

    pub(super) fn validate_foreign_keys_for_session(
        &self,
        session: Option<&CassieSession>,
        collection: &str,
        row: (Option<&str>, &serde_json::Value),
        constraints: &[FieldConstraint],
    ) -> Result<(), CassieError> {
        let checks = crate::app::foreign_key_timing::KeyChecks::Immediate;
        let keys = self.keys_to_check(session, collection, constraints, row, checks)?;
        let mut references = crate::app::foreign_key_checks::ForeignKeyReferences::default();
        let schema = self.catalog.get_schema(collection);
        references.collect(collection, &keys, row.1, schema.as_ref())?;
        self.validate_foreign_key_references(session, collection, &references)
    }
}
