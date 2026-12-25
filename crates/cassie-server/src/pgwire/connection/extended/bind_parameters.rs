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
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::try_reserve_vec;
use cassie_runtime::EnumColumn;

/// The `(values, formats, declared OIDs)` triple of a `Bind` message.
pub(super) type WireParameters<'a> = (&'a [Option<Vec<u8>>], &'a [i16], &'a [i32]);

enum UserParameter {
    Enum(EnumColumn),
    Record(super::record_parameters::RecordParameter),
}

/// Resolves only the user-defined type for the slot currently being decoded.
pub(super) struct UserParameters<'a> {
    cassie: &'a Cassie,
    database: &'a str,
    enums: bool,
    records: bool,
}

impl<'a> UserParameters<'a> {
    pub(super) fn new(cassie: &'a Cassie, session: &'a CassieSession) -> Self {
        Self {
            cassie,
            database: session
                .current_database()
                .unwrap_or(cassie.default_database()),
            enums: cassie.catalog.has_enum_types(),
            records: cassie.catalog.has_composite_types(),
        }
    }

    fn get(&self, oid: i32) -> Option<UserParameter> {
        if self.enums {
            if let Some(parameter) =
                EnumParameter::for_oid(&self.cassie.catalog, self.database, oid)
            {
                return Some(UserParameter::Enum(parameter.column()));
            }
        }
        if self.records {
            return super::record_parameters::RecordParameter::for_oid(
                self.cassie,
                self.database,
                oid,
            )
            .map(UserParameter::Record);
        }
        None
    }
}

/// The connection's vector OID and user-type lookup.
pub(super) type SpecialParameterTypes<'a> = (Option<i32>, Option<UserParameters<'a>>);

/// The decoded values and their admission move together through Bind planning.
pub(super) struct DecodedParameters {
    pub(super) values: Vec<Value>,
    pub(super) memory: QueryMemoryReservation,
}

/// Whether the session's settings decide what the text of a parameter means.
pub(super) fn need_session(parameter_types: &[i32], user_types: &UserParameters<'_>) -> bool {
    parameter_types.iter().any(|oid| {
        crate::sql::binder::parameter_data_type_for_oid(*oid).map_or_else(
            || matches!(user_types.get(*oid), Some(UserParameter::Record(_))),
            |data_type| crate::types::session_text::is_read_by_session(&data_type),
        )
    })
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
        let oid = parameter_types[index];
        let parameter_type = user_parameters.as_ref().and_then(|types| types.get(oid));
        let part = match parameter_type {
            Some(UserParameter::Enum(column)) => decode_enum(input, format, column, controls),
            Some(UserParameter::Record(record)) => {
                super::record_parameters::decode(input, format, &record, index, controls)
            }
            None => decode_parameter_with_vector(
                input,
                format,
                oid,
                index,
                controls,
                vector_oid.is_some_and(|vector_oid| oid == vector_oid),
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
            let decoded = decode((&input, &[1], &[1009]), &controls, (None, None));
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
    fn should_retain_the_stored_text_of_binary_temporal_array_elements() {
        // Arrange
        let cases = [
            (1182, 1082, 4, "2000-01-01"),
            (1183, 1083, 8, "00:00:00"),
            (1115, 1114, 8, "2000-01-01T00:00:00.000000Z"),
        ];
        let controls =
            QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now());

        // Act
        let outcomes = cases.map(|(oid, element, width, _)| {
            let mut payload = [1_i32, 1, element, 2, 1, width]
                .into_iter()
                .flat_map(i32::to_be_bytes)
                .collect::<Vec<_>>();
            payload.extend(std::iter::repeat_n(0, usize::try_from(width).unwrap()));
            payload.extend_from_slice(&(-1_i32).to_be_bytes());
            let input = [Some(payload)];
            decode((&input, &[1], &[oid]), &controls, (None, None))
        });

        // Assert
        for (outcome, (_, _, _, text)) in outcomes.into_iter().zip(cases) {
            let decoded =
                outcome.unwrap_or_else(|error| panic!("binary temporal array {text}: {error:?}"));
            let Value::Array(array) = &decoded.values[0] else {
                panic!("array parameter");
            };
            assert_eq!(
                array.elements(),
                [Value::String(text.to_owned()), Value::Null]
            );
        }
        assert_eq!(controls.current_query_memory_bytes(), 0);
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
            let decoded = decode((&input, &[format], &[25]), &controls, (None, None));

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
