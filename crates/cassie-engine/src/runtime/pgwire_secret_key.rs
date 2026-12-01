//! Variable-length pgwire cancel secret (PostgreSQL protocol 3.2 allows 4 to 256 bytes).

use std::fmt;

/// Shortest cancel key the wire protocol allows (the 3.0 and 3.1 key length).
pub const PGWIRE_SECRET_KEY_MIN_BYTES: usize = 4;
/// Longest cancel key the wire protocol allows.
pub const PGWIRE_SECRET_KEY_MAX_BYTES: usize = 256;
/// Key length issued to protocol 3.2 sessions, matching PostgreSQL 18.
pub const PGWIRE_SECRET_KEY_LONG_BYTES: usize = 32;

/// Owned backend cancel secret. Equality is exact (length and bytes) and runs in
/// time independent of where the bytes first differ.
#[derive(Clone, Eq)]
#[doc(hidden)]
pub struct PgwireSecretKey(Box<[u8]>);

impl PgwireSecretKey {
    /// Builds a key from wire bytes, or `None` when the length is not allowed.
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        (PGWIRE_SECRET_KEY_MIN_BYTES..=PGWIRE_SECRET_KEY_MAX_BYTES)
            .contains(&bytes.len())
            .then(|| Self(bytes.into()))
    }

    /// Generates a nonzero random key of `length` bytes from the operating
    /// system CSPRNG.
    ///
    /// # Panics
    ///
    /// Panics if `length` is outside the allowed range or the operating system
    /// cannot supply randomness.
    #[must_use]
    pub fn generate(length: usize) -> Self {
        assert!(
            (PGWIRE_SECRET_KEY_MIN_BYTES..=PGWIRE_SECRET_KEY_MAX_BYTES).contains(&length),
            "pgwire secret key length out of range"
        );
        let mut bytes = vec![0_u8; length];
        loop {
            getrandom::fill(&mut bytes).expect("operating system randomness");
            if bytes.iter().any(|byte| *byte != 0) {
                return Self(bytes.into_boxed_slice());
            }
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl PartialEq for PgwireSecretKey {
    fn eq(&self, other: &Self) -> bool {
        if self.0.len() != other.0.len() {
            return false;
        }
        let difference = self
            .0
            .iter()
            .zip(other.0.iter())
            .fold(0_u8, |accumulated, (left, right)| {
                accumulated | std::hint::black_box(left ^ right)
            });
        difference == 0
    }
}

impl fmt::Debug for PgwireSecretKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "PgwireSecretKey({} bytes)", self.0.len())
    }
}

impl From<i32> for PgwireSecretKey {
    fn from(value: i32) -> Self {
        Self(value.to_be_bytes().into())
    }
}

impl From<&Self> for PgwireSecretKey {
    fn from(value: &Self) -> Self {
        value.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_accept_only_lengths_from_4_to_256_bytes() {
        // Arrange
        let lengths = [3_usize, 4, 5, 32, 256, 257];

        // Act
        let accepted: Vec<bool> = lengths
            .iter()
            .map(|length| PgwireSecretKey::from_bytes(&vec![7_u8; *length]).is_some())
            .collect();

        // Assert
        assert_eq!(accepted, [false, true, true, true, true, false]);
    }

    #[test]
    fn should_not_equate_a_key_with_its_own_prefix() {
        // Arrange
        let long = PgwireSecretKey::generate(PGWIRE_SECRET_KEY_LONG_BYTES);
        let prefix = PgwireSecretKey::from_bytes(&long.as_bytes()[..4]).expect("4-byte key");

        // Act
        let equal = [prefix == long, long == prefix].contains(&true);

        // Assert
        assert!(!equal);
    }

    #[test]
    fn should_equate_keys_with_identical_bytes() {
        // Arrange
        let key = PgwireSecretKey::generate(PGWIRE_SECRET_KEY_LONG_BYTES);
        let copy = PgwireSecretKey::from_bytes(key.as_bytes()).expect("copy");

        // Act
        let equal = key == copy;

        // Assert
        assert!(equal);
    }

    #[test]
    fn should_not_equate_keys_differing_in_the_last_byte() {
        // Arrange
        let key = PgwireSecretKey::generate(PGWIRE_SECRET_KEY_LONG_BYTES);
        let mut bytes = key.as_bytes().to_vec();
        bytes[PGWIRE_SECRET_KEY_LONG_BYTES - 1] ^= 1;
        let other = PgwireSecretKey::from_bytes(&bytes).expect("other");

        // Act
        let equal = key == other;

        // Assert
        assert!(!equal);
    }

    #[test]
    fn should_generate_the_requested_length_of_nonzero_random_bytes() {
        // Arrange
        let lengths = [4_usize, 32, 256];

        // Act
        let keys: Vec<PgwireSecretKey> = lengths
            .iter()
            .map(|n| PgwireSecretKey::generate(*n))
            .collect();

        // Assert
        for (key, length) in keys.iter().zip(lengths) {
            assert_eq!(key.len(), length);
            assert!(key.as_bytes().iter().any(|byte| *byte != 0));
        }
    }

    #[test]
    fn should_generate_distinct_keys_for_consecutive_calls() {
        // Arrange
        let first = PgwireSecretKey::generate(PGWIRE_SECRET_KEY_LONG_BYTES);

        // Act
        let second = PgwireSecretKey::generate(PGWIRE_SECRET_KEY_LONG_BYTES);

        // Assert
        assert_ne!(first, second);
    }

    #[test]
    fn should_encode_an_i32_as_a_4_byte_big_endian_key() {
        // Arrange
        let value = 0x0102_0304_i32;

        // Act
        let key = PgwireSecretKey::from(value);

        // Assert
        assert_eq!(key.as_bytes(), [1, 2, 3, 4]);
    }

    #[test]
    fn should_not_print_key_bytes_given_debug_formatting() {
        // Arrange
        let key = PgwireSecretKey::from_bytes(&[0xAB; 8]).expect("key");

        // Act
        let rendered = format!("{key:?}");

        // Assert
        assert_eq!(rendered, "PgwireSecretKey(8 bytes)");
    }
}
