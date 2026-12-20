use cassie_core::types::Value;

#[derive(Debug)]
pub enum Validity {
    AllValid,
    AllNull,
    Bitmap(Vec<u64>),
}

impl Validity {
    #[must_use]
    pub fn from_values(values: &[Value]) -> Self {
        if values.iter().all(Value::is_null) {
            return Self::AllNull;
        }
        if values.iter().all(|value| !value.is_null()) {
            return Self::AllValid;
        }
        let mut words = vec![0; values.len().div_ceil(64)];
        for (lane, value) in values.iter().enumerate() {
            if !value.is_null() {
                words[lane / 64] |= 1_u64 << (lane % 64);
            }
        }
        Self::Bitmap(words)
    }

    /// # Panics
    /// Panics when a bitmap does not contain the requested lane.
    #[must_use]
    pub fn is_valid(&self, lane: usize) -> bool {
        match self {
            Self::AllValid => true,
            Self::AllNull => false,
            Self::Bitmap(words) => words[lane / 64] & (1_u64 << (lane % 64)) != 0,
        }
    }
}

impl Validity {
    /// Builds validity from little-endian bit words for `len` lanes.
    ///
    /// Returns `None` when the word count does not match `len` or a bit at or
    /// beyond `len` is set.
    #[must_use]
    pub fn from_words(words: &[u64], len: usize) -> Option<Self> {
        if words.len() != len.div_ceil(64) {
            return None;
        }
        let tail = len % 64;
        if tail != 0 && words[words.len() - 1] >> tail != 0 {
            return None;
        }
        let set = words
            .iter()
            .map(|word| usize::try_from(word.count_ones()).unwrap_or(usize::MAX))
            .sum::<usize>();
        Some(if set == len {
            Self::AllValid
        } else if set == 0 {
            Self::AllNull
        } else {
            Self::Bitmap(words.to_vec())
        })
    }

    #[must_use]
    pub fn from_flags(flags: &[bool]) -> Self {
        if flags.len() < 8 {
            let packed = pack_tail(flags);
            return if packed == (1_u8 << flags.len()) - 1 {
                Self::AllValid
            } else if packed == 0 {
                Self::AllNull
            } else {
                Self::Bitmap(vec![u64::from(packed)])
            };
        }
        if flags.iter().all(|valid| *valid) {
            return Self::AllValid;
        }
        if flags.iter().all(|valid| !*valid) {
            return Self::AllNull;
        }

        let (full_words, tail) = flags.as_chunks::<64>();
        let mut words = Vec::with_capacity(flags.len().div_ceil(64));
        words.extend(full_words.iter().map(|flags| {
            let (octets, _) = flags.as_chunks::<8>();
            u64::from_le_bytes(std::array::from_fn(|index| pack_octet(octets[index])))
        }));
        if !tail.is_empty() {
            words.push(pack_partial_word(tail));
        }
        Self::Bitmap(words)
    }
}

fn pack_octet(flags: [bool; 8]) -> u8 {
    // Each input byte is zero or one. The multiplier moves those low
    // bits into their respective lane positions in the high byte.
    u64::from_le_bytes(flags.map(u8::from))
        .wrapping_mul(0x0102_0408_1020_4080)
        .to_le_bytes()[7]
}

fn pack_tail(flags: &[bool]) -> u8 {
    flags
        .iter()
        .rev()
        .fold(0, |byte, &valid| (byte << 1) | u8::from(valid))
}

fn pack_partial_word(flags: &[bool]) -> u64 {
    let (octets, tail) = flags.as_chunks::<8>();
    let mut bytes = [0; 8];
    for (byte, flags) in bytes.iter_mut().zip(octets) {
        *byte = pack_octet(*flags);
    }
    if !tail.is_empty() {
        bytes[octets.len()] = pack_tail(tail);
    }
    u64::from_le_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_pack_every_octet_across_word_boundaries() {
        // Arrange
        for byte in 0..=u8::MAX {
            for octet in 0..9 {
                let mut flags = [false; 73];
                flags[72] = true;
                for bit in 0..8 {
                    flags[octet * 8 + bit] = byte & (1 << bit) != 0;
                }
                let mut expected = [0_u64, 1_u64 << 8];
                expected[octet / 8] |= u64::from(byte) << ((octet % 8) * 8);

                // Act
                let actual = Validity::from_flags(&flags);

                // Assert
                let Validity::Bitmap(words) = actual else {
                    panic!("one mixed octet fixture must retain bitmap words");
                };
                assert_eq!(words, expected, "octet {octet}, input {byte:#04x}");
            }
        }
    }

    #[test]
    fn should_keep_mixed_tail_bits_in_lane_order() {
        // Arrange
        for len in [3_usize, 7, 8, 9, 63, 64, 65, 127, 128, 129] {
            let mut flags = vec![false; len];
            let last = len - 1;
            flags[0] = true;
            flags[last] = true;
            let mut expected = vec![0_u64; len.div_ceil(64)];
            expected[0] = 1;
            expected[last / 64] |= 1_u64 << (last % 64);

            // Act
            let actual = Validity::from_flags(&flags);

            // Assert
            assert!(flags
                .iter()
                .enumerate()
                .all(|(lane, expected)| { actual.is_valid(lane) == *expected }));
            let Validity::Bitmap(words) = actual else {
                panic!("nonhomogeneous lanes require a bitmap");
            };
            assert_eq!(words, expected, "{len} flags");
        }
    }

    #[test]
    fn should_preserve_canonical_constructor_rules() {
        // Arrange
        let valid = [true; 129];
        let null = [false; 129];

        // Act
        let empty_flags = Validity::from_flags(&[]);
        let empty_values = Validity::from_values(&[]);
        let empty_words = Validity::from_words(&[], 0);
        let invalid_words = Validity::from_words(&[0, 2], 65);

        // Assert
        assert!(matches!(empty_flags, Validity::AllValid));
        assert!(matches!(empty_values, Validity::AllNull));
        assert!(matches!(empty_words, Some(Validity::AllValid)));
        assert!(invalid_words.is_none());
        for len in [1, 7, 8, 9, 63, 64, 65, 127, 128, 129] {
            assert!(matches!(
                Validity::from_flags(&valid[..len]),
                Validity::AllValid
            ));
            assert!(matches!(
                Validity::from_flags(&null[..len]),
                Validity::AllNull
            ));
        }
    }
}
