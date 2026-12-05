//! Decoding of `Bind` parameter values, including parameters typed by a named
//! enum or enum array OID (#827).
//!
//! User-range OIDs have no builtin codec, so enum parameters bypass it: text
//! and binary input both carry label text, which the application layer parses
//! against the enum descriptor (`22P02` / `55P04`).
use super::super::codecs::enum_value;
use super::text_parameters::DecodedTextParameter;
use super::{
    decode_parameter_with_vector, format_for_index, Cassie, CassieSession, ExtendedQueryError,
};
use crate::app::enum_parameters::EnumParameter;
use crate::executor::EnumColumn;
use crate::runtime::{
    owned_memory::try_reserve_vec, QueryExecutionControls, QueryMemoryReservation,
};
use crate::types::Value;

/// The enum description of each parameter slot whose OID names an enum type.
/// Empty when the catalog has no enum types.
fn enum_columns(
    cassie: &Cassie,
    session: &CassieSession,
    parameter_types: &[i32],
) -> Vec<Option<EnumColumn>> {
    if !cassie.catalog.has_enum_types() {
        return Vec::new();
    }
    let database = session
        .current_database()
        .unwrap_or(cassie.default_database());
    parameter_types
        .iter()
        .map(|oid| {
            EnumParameter::for_oid(&cassie.catalog, database, *oid)
                .map(|parameter| parameter.column())
        })
        .collect()
}

/// The `(values, formats, declared OIDs)` triple of a `Bind` message.
pub(super) type WireParameters<'a> = (&'a [Option<Vec<u8>>], &'a [i16], &'a [i32]);

/// A parameter slot typed by a user-range OID, which has no builtin codec.
#[derive(Debug, Clone)]
pub(super) enum UserParameter {
    Enum(EnumColumn),
    Record(super::record_parameters::RecordParameter),
}

/// The session's vector OID and the user-type description of each parameter slot.
pub(super) type SpecialParameterTypes<'a> = (Option<i32>, &'a [Option<UserParameter>]);

/// The user-type description of each parameter slot: an enum, a composite or
/// an array of either. Empty when no slot names such a type.
pub(super) fn user_parameters(
    cassie: &Cassie,
    session: &CassieSession,
    parameter_types: &[i32],
) -> Vec<Option<UserParameter>> {
    let enums = enum_columns(cassie, session, parameter_types);
    let records = super::record_parameters::for_slots(cassie, session, parameter_types);
    if enums.is_empty() && records.is_empty() {
        return Vec::new();
    }
    (0..parameter_types.len())
        .map(|index| {
            enums
                .get(index)
                .copied()
                .flatten()
                .map(UserParameter::Enum)
                .or_else(|| {
                    records
                        .get(index)
                        .cloned()
                        .flatten()
                        .map(UserParameter::Record)
                })
        })
        .collect()
}

/// The decoded values and their admission move together through Bind planning.
pub(super) struct DecodedParameters {
    pub(super) values: Vec<Value>,
    pub(super) memory: QueryMemoryReservation,
}

/// Decodes every bound parameter. `wire` is the `(values, formats, declared
/// OIDs)` triple of the `Bind` message; `special` is the session's vector OID
/// and the enum description of each slot.
pub(super) fn decode(
    wire: WireParameters<'_>,
    controls: &QueryExecutionControls,
    special: SpecialParameterTypes<'_>,
) -> Result<DecodedParameters, ExtendedQueryError> {
    let (parameters, parameter_formats, parameter_types) = wire;
    let (vector_oid, user_parameters) = special;
    let admission = controls.reserve_query_memory(0)?;
    let (values, memory) = try_reserve_vec(parameters.len(), &admission)?;
    let mut decoded = DecodedParameters { values, memory };
    for (index, parameter) in parameters.iter().enumerate() {
        let format = format_for_index(parameter_formats, index);
        let input = parameter.as_deref();
        let part = match user_parameters.get(index).and_then(Option::as_ref) {
            Some(UserParameter::Enum(column)) => decode_enum(input, format, *column, controls),
            Some(UserParameter::Record(record)) => {
                super::record_parameters::decode(input, format, record, index, controls)
            }
            None => decode_parameter_with_vector(
                input,
                format,
                parameter_types[index],
                index,
                controls,
                vector_oid.is_some_and(|vector_oid| parameter_types[index] == vector_oid),
            ),
        }?;
        if let Some(memory) = part.memory {
            decoded.memory.absorb(memory);
        }
        decoded.values.push(part.value);
    }
    Ok(decoded)
}

/// Decodes one enum parameter to label text, or an array of label text.
fn decode_enum(
    parameter: Option<&[u8]>,
    format: i16,
    column: EnumColumn,
    controls: &QueryExecutionControls,
) -> Result<DecodedTextParameter, ExtendedQueryError> {
    let Some(parameter) = parameter else {
        return Ok(DecodedTextParameter::unaccounted(Value::Null));
    };
    if format == 0 {
        let text = super::super::codecs::utf8_text::decode(parameter)
            .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
        return super::text_parameters::admit_owned_text(text, controls);
    }
    let bytes = if column.is_array {
        super::super::codecs::input_memory::binary_array(parameter, |label| Ok(label.len()))?
    } else {
        parameter.len()
    };
    let memory = controls.reserve_query_memory(bytes)?;
    let value = enum_value::decode_labels(parameter, column)
        .map_err(|error| ExtendedQueryError::protocol_from_io(&error))?;
    DecodedTextParameter::admitted(value, memory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CassieRuntimeLimits;
    use std::mem::size_of;
    use std::time::Instant;

    #[test]
    fn should_retain_binary_array_elements_after_releasing_the_raw_bind() {
        // Arrange
        let mut payload = [1_i32, 0, 25, 1, 1, 4]
            .into_iter()
            .flat_map(i32::to_be_bytes)
            .collect::<Vec<_>>();
        payload.extend_from_slice(b"test");
        let raw_bytes = payload.len();
        let element_heap = size_of::<crate::types::ArrayDimension>() + size_of::<Value>() + 4;
        let decoded_bytes = size_of::<Value>() + element_heap;
        for budget in [raw_bytes + decoded_bytes - 1, raw_bytes + decoded_bytes] {
            let input = [Some(payload.clone())];
            let controls = QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            );
            let raw = controls.reserve_query_memory(raw_bytes).expect("raw input");

            // Act
            let decoded = decode((&input, &[1], &[1009]), &controls, (None, &[]));
            drop(input);
            drop(raw);

            // Assert
            if budget == raw_bytes + decoded_bytes {
                let decoded = decoded.expect("both array owners fit");
                assert_eq!(controls.current_query_memory_bytes(), decoded_bytes);
                let Value::Array(array) = &decoded.values[0] else {
                    panic!("bound text array");
                };
                assert_eq!(array.elements(), [Value::String("test".into())]);
                drop(decoded);
            } else {
                assert!(matches!(decoded, Err(error) if error.pg_error.code == "54000"));
            }
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }

    #[test]
    fn should_admit_text_bind_decode_with_the_raw_input_still_live() {
        for (format, shortfall) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            // Arrange
            let input = [Some(b"test".to_vec())];
            let input_bytes = input[0].as_ref().expect("text").len();
            let decoded_bytes = input_bytes + size_of::<Value>();
            let budget = input_bytes + decoded_bytes - shortfall;
            let controls = QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            );
            let raw = controls
                .reserve_query_memory(input_bytes)
                .expect("raw input");

            // Act
            let decoded = decode((&input, &[format], &[25]), &controls, (None, &[]));

            // Assert
            if shortfall == 0 {
                let decoded = decoded.expect("raw and decoded text fit together");
                assert_eq!(decoded.values, [Value::String("test".into())]);
                assert_eq!(controls.current_query_memory_bytes(), budget);
                drop(decoded);
            } else {
                assert!(matches!(decoded, Err(error) if error.pg_error.code == "54000"));
            }
            assert_eq!(controls.current_query_memory_bytes(), input_bytes);
            drop(input);
            drop(raw);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}
