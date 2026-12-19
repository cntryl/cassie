//! Admit native text renderings before result publication allocates strings.

use std::mem::size_of;

use cassie_core::request::accounted::{retained, AccountingError};
use cassie_core::request::RequestMemoryReservation;
use cassie_core::types::extended::{numeric::Numeric, temporal::TemporalSession};
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;

use super::{ResultControls, ResultRenderError};

pub(super) fn context_bytes(session: &TemporalSession) -> Result<usize, AccountingError> {
    let name = match &session.zone {
        cassie_core::types::extended::temporal::zone::Zone::Fixed { name, .. }
        | cassie_core::types::extended::temporal::zone::Zone::Rules { name, .. } => name.capacity(),
    };
    retained::add(size_of::<TemporalSession>() + 2 * size_of::<usize>(), name)
}

pub(super) fn admit<'a, C: ResultControls>(
    mut values: impl Iterator<Item = &'a Value>,
    controls: &C,
    session: &TemporalSession,
) -> Result<Option<RequestMemoryReservation>, C::Error> {
    let bytes = values.try_fold(0, |bytes, value| -> Result<usize, C::Error> {
        controls.check_interruption()?;
        let Value::Typed(value) = value else {
            return Ok(bytes);
        };
        let bound = bound(value, session)?;
        Ok(retained::add(bytes, retained::mul(bound.max(128), 4)?)?)
    })?;
    if bytes == 0 {
        return Ok(None);
    }
    let reservation = controls
        .request_memory()
        .reserve(bytes)
        .map_err(AccountingError::from)?;
    Ok(Some(reservation))
}

#[doc(hidden)]
pub fn bound(value: &TypedValue, session: &TemporalSession) -> Result<usize, ResultRenderError> {
    match value {
        TypedValue::Numeric(Numeric::Finite { mantissa, scale }) => {
            // log10(2) < 1: binary digit count bounds decimal magnitude without
            // allocating the decimal digits. Scale covers leading fractional zeros.
            let bits = usize::try_from(mantissa.bits()).map_err(|_| {
                ResultRenderError::ResourceLimit("numeric rendering bound overflow".into())
            })?;
            let scale = usize::try_from(*scale).map_err(|_| {
                ResultRenderError::ResourceLimit("numeric scale bound overflow".into())
            })?;
            retained::add(retained::add(bits, scale)?, 16).map_err(Into::into)
        }
        TypedValue::Bit(value) | TypedValue::VarBit(value) => {
            retained::add(retained::mul(value.heap_bytes(), 8)?, 128).map_err(Into::into)
        }
        TypedValue::TimestampTz(_) => {
            retained::add(session.zone.name().len(), 256).map_err(Into::into)
        }
        // Each field renders at most a few times its retained bytes, plus quoting.
        TypedValue::Record(record) => {
            retained::add(retained::mul(record.heap_bytes().max(128), 8)?, 256).map_err(Into::into)
        }
        // A label is at most 63 bytes; leave room for escaping.
        TypedValue::Enum(_) => Ok(512),
        TypedValue::Real(_)
        | TypedValue::Numeric(_)
        | TypedValue::Inet(_)
        | TypedValue::Cidr(_)
        | TypedValue::Macaddr(_)
        | TypedValue::Macaddr8(_)
        | TypedValue::PgLsn(_)
        | TypedValue::Date(_)
        | TypedValue::Time(_)
        | TypedValue::TimeTz(_)
        | TypedValue::Timestamp(_)
        | TypedValue::Interval(_) => Ok(128),
    }
}

pub(super) fn format(value: &TypedValue, session: &TemporalSession) -> String {
    #[cfg(test)]
    RENDER_COUNT.with(|count| count.set(count.get() + 1));
    value.text_in(session)
}

#[cfg(test)]
thread_local! { static RENDER_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(test)]
mod tests {
    use super::super::QueryResult;
    use super::*;
    use cassie_core::request::RequestMemory;
    use std::sync::Arc;

    #[derive(Debug)]
    enum TestError {
        Accounting(AccountingError),
        ResourceLimit,
    }

    impl From<AccountingError> for TestError {
        fn from(error: AccountingError) -> Self {
            Self::Accounting(error)
        }
    }

    impl From<ResultRenderError> for TestError {
        fn from(error: ResultRenderError) -> Self {
            match error {
                ResultRenderError::Accounting(error) => Self::Accounting(error),
                ResultRenderError::ResourceLimit(_) => Self::ResourceLimit,
            }
        }
    }

    struct TestControls(RequestMemory, std::cell::Cell<usize>);

    impl ResultControls for TestControls {
        type Error = TestError;

        fn check_interruption(&self) -> Result<(), Self::Error> {
            self.1.set(self.1.get() + 1);
            Ok(())
        }

        fn check_interruption_at(&self, _lane: usize) -> Result<(), Self::Error> {
            Ok(())
        }

        fn check_canceled(&self) -> Result<(), Self::Error> {
            Ok(())
        }

        fn request_memory(&self) -> &RequestMemory {
            &self.0
        }

        fn temporal_session(&self) -> Option<Arc<TemporalSession>> {
            None
        }

        fn builtin_array_element_oid(&self, _array_oid: u32) -> Option<u32> {
            None
        }
    }

    #[test]
    fn should_check_every_plain_value_without_taking_a_rendering_lease() {
        // Arrange
        let controls = TestControls(RequestMemory::new(0), std::cell::Cell::new(0));
        let plain = [Value::String("id".into()), Value::Null, Value::Int64(2)];
        // Act
        let lease = admit(plain.iter(), &controls, &TemporalSession::default()).expect("plain row");
        // Assert
        assert!(lease.is_none());
        assert_eq!(controls.1.get(), plain.len());
    }

    #[test]
    fn should_admit_native_numeric_rendering_before_either_result_text_allocation() {
        // Arrange
        let value = Value::Typed(TypedValue::Numeric(
            cassie_core::types::extended::numeric::parse_text("1e-4096").expect("numeric input"),
        ));

        for (budget, accepted, expected_renders) in [(4_096, false, 0), (32_768, true, 2)] {
            // Arrange
            let controls = TestControls(RequestMemory::new(budget), std::cell::Cell::new(0));
            RENDER_COUNT.with(|count| count.set(0));
            let mut builder = QueryResult::try_builder(&controls).expect("result owner");

            // Act
            let result = builder.try_push_row(std::slice::from_ref(&value));

            // Assert
            assert_eq!(result.is_ok(), accepted);
            if !accepted {
                assert!(matches!(
                    result,
                    Err(TestError::Accounting(AccountingError::Budget(_)))
                ));
            }
            assert_eq!(RENDER_COUNT.with(std::cell::Cell::get), expected_renders);
            drop(builder);
            assert_eq!(controls.0.current_bytes(), 0);
        }
    }
}
