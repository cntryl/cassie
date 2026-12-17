//! Query-owned decoding for deferred index guard records.
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::adapter::CassieError;
use crate::adapter::{QueryMemoryReservation, StorageRequestContext};

pub(in crate::adapter) struct Decoded<T> {
    pub(in crate::adapter) value: T,
    _memory: Option<QueryMemoryReservation>,
}

struct CheckingReader<'a> {
    bytes: &'a [u8],
    position: usize,
    controls: Option<&'a StorageRequestContext<'a>>,
}

impl Read for CheckingReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.position.is_multiple_of(4096) {
            if let Some(controls) = self.controls {
                controls
                    .check_interruption()
                    .map_err(|_| io::Error::other("query interrupted"))?;
            }
        }
        let remaining = &self.bytes[self.position..];
        let count = remaining
            .len()
            .min(output.len())
            .min(4096 - self.position % 4096);
        output[..count].copy_from_slice(&remaining[..count]);
        self.position += count;
        Ok(count)
    }
}

#[cfg(test)]
#[path = "schema_cleanup_guard_decode_tests.rs"]
mod tests;

/// Descriptors larger than this are decoded per request and never retained.
pub(in crate::adapter) const SHARED_DECODE_MAX_BYTES: usize = 64 * 1024;
const SHARED_DECODE_ENTRIES: usize = 1024;

type SharedDecodes = HashMap<(TypeId, u64), (Box<[u8]>, Arc<dyn Any + Send + Sync>)>;

fn shared_decodes() -> &'static Mutex<SharedDecodes> {
    static DECODES: OnceLock<Mutex<SharedDecodes>> = OnceLock::new();
    DECODES.get_or_init(Mutex::default)
}

/// Decodes a stored descriptor, sharing one immutable value among requests
/// that read identical bytes. The value is a pure function of the bytes and
/// the type, so the cache needs no invalidation: changed metadata is changed
/// bytes. Accounting and interruption checks run as for [`decode`].
pub(in crate::adapter) fn decode_shared<T>(
    raw: &[u8],
    controls: Option<&StorageRequestContext<'_>>,
    label: &str,
) -> Result<Decoded<Arc<T>>, CassieError>
where
    T: serde::de::DeserializeOwned + Send + Sync + 'static,
{
    let memory = reserve_decode(raw, controls)?;
    let mut hasher = DefaultHasher::new();
    raw.hash(&mut hasher);
    let key = (TypeId::of::<T>(), hasher.finish());
    let shared = shared_decodes()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .filter(|(bytes, _)| **bytes == *raw)
        .and_then(|(_, value)| Arc::clone(value).downcast::<T>().ok());
    let value = if let Some(value) = shared {
        value
    } else {
        let value = Arc::new(decode_value::<T>(raw, controls, label)?);
        if raw.len() <= SHARED_DECODE_MAX_BYTES {
            let mut decodes = shared_decodes()
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if decodes.len() >= SHARED_DECODE_ENTRIES {
                decodes.clear();
            }
            let retained: Arc<dyn Any + Send + Sync> = value.clone();
            decodes.insert(key, (raw.into(), retained));
        }
        value
    };
    Ok(Decoded {
        value,
        _memory: memory,
    })
}

/// The decode [`decode_shared`] returns for `raw_len` stored bytes that
/// decoded to `value`, with the same reservation and interruption check.
pub(in crate::adapter) fn shared_hit<T>(
    value: Arc<T>,
    raw_len: usize,
    controls: Option<&StorageRequestContext<'_>>,
) -> Result<Decoded<Arc<T>>, CassieError> {
    Ok(Decoded {
        value,
        _memory: reserve_decode_len(raw_len, controls)?,
    })
}

/// Keys [`decode_owned`] values apart from [`decode_shared`] values of the
/// same type, whose decodes may post-process differently.
struct Owned<T>(std::marker::PhantomData<T>);

/// Decodes `raw` with `parse` once per distinct byte string and type, and
/// returns a clone of the shared value. `parse` must be a pure function of
/// the bytes, and every caller for one `T` must parse alike. A failed parse
/// is returned as `parse` reported it and is never retained.
pub(in crate::adapter) fn decode_owned<T>(
    raw: &[u8],
    parse: impl FnOnce(&[u8]) -> Result<T, CassieError>,
) -> Result<T, CassieError>
where
    T: Clone + Send + Sync + 'static,
{
    let mut hasher = DefaultHasher::new();
    raw.hash(&mut hasher);
    let key = (TypeId::of::<Owned<T>>(), hasher.finish());
    let shared = shared_decodes()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .filter(|(bytes, _)| **bytes == *raw)
        .and_then(|(_, value)| Arc::clone(value).downcast::<T>().ok());
    if let Some(value) = shared {
        return Ok((*value).clone());
    }
    let value = parse(raw)?;
    if raw.len() <= SHARED_DECODE_MAX_BYTES {
        let mut decodes = shared_decodes()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if decodes.len() >= SHARED_DECODE_ENTRIES {
            decodes.clear();
        }
        let retained: Arc<dyn Any + Send + Sync> = Arc::new(value.clone());
        decodes.insert(key, (raw.into(), retained));
    }
    Ok(value)
}

fn reserve_decode(
    raw: &[u8],
    controls: Option<&StorageRequestContext<'_>>,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    reserve_decode_len(raw.len(), controls)
}

fn reserve_decode_len(
    raw_len: usize,
    controls: Option<&StorageRequestContext<'_>>,
) -> Result<Option<QueryMemoryReservation>, CassieError> {
    controls
        .map(|controls| {
            controls.check_interruption()?;
            controls.reserve_query_memory(
                cassie_core::request::accounted::json::serialized_decode_bytes(raw_len)?,
            )
        })
        .transpose()
}

pub(in crate::adapter) fn decode<T: serde::de::DeserializeOwned>(
    raw: &[u8],
    controls: Option<&StorageRequestContext<'_>>,
    label: &str,
) -> Result<Decoded<T>, CassieError> {
    let memory = reserve_decode(raw, controls)?;
    let value = decode_value(raw, controls, label)?;
    Ok(Decoded {
        value,
        _memory: memory,
    })
}

fn decode_value<T: serde::de::DeserializeOwned>(
    raw: &[u8],
    controls: Option<&StorageRequestContext<'_>>,
    label: &str,
) -> Result<T, CassieError> {
    match serde_json::from_reader(CheckingReader {
        bytes: raw,
        position: 0,
        controls,
    }) {
        Ok(value) => Ok(value),
        Err(error) => {
            if let Some(controls) = controls {
                controls.check_interruption()?;
            }
            Err(CassieError::Parse(format!("invalid {label}: {error}")))
        }
    }
}

pub(in crate::adapter) fn names_match(
    stored: &str,
    requested: &str,
    controls: Option<&StorageRequestContext<'_>>,
) -> Result<bool, CassieError> {
    if let Some(controls) = controls {
        use cassie_core::catalog::controlled_name::name_matches_controlled;
        use cassie_core::request::{
            text::{TextError, TextRequest},
            InterruptionError,
        };
        let request = TextRequest::new(controls.interruption(), controls.memory());
        name_matches_controlled(stored, requested, &request).map_err(|error| match error {
            TextError::Interrupted(InterruptionError::Canceled) => CassieError::QueryCanceled,
            TextError::Interrupted(InterruptionError::DeadlineExceeded) => {
                CassieError::DeadlineExceeded
            }
            TextError::ResourceLimit(message) => CassieError::ResourceLimit(message),
        })
    } else {
        Ok(crate::catalog::name_matches(stored, requested))
    }
}
