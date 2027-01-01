//! Decimal digits of coefficients without the detour through big-integer text.
//!
//! Most decimals have at most 38 digits, which a `u128` holds.
use num_bigint::{BigInt, BigUint};
use num_traits::{ToPrimitive, Zero};

/// Every number with this many digits fits a `u128`.
const SMALL_DIGITS: usize = 38;

/// The decimal digits of `magnitude`; `0` has one.
pub(super) fn digit_count(magnitude: &BigUint) -> usize {
    match magnitude.to_u128() {
        Some(value) => value
            .checked_ilog10()
            .map_or(1, |digits| digits as usize + 1),
        None => magnitude.to_string().len(),
    }
}

pub(super) fn digits(magnitude: &BigUint) -> String {
    magnitude
        .to_u128()
        .map_or_else(|| magnitude.to_string(), |value| value.to_string())
}

/// The number that the digits of `integer` and then `fraction` spell. Both hold
/// only ASCII digits.
pub(super) fn coefficient(integer: &str, fraction: &str) -> BigInt {
    if integer.len() + fraction.len() <= SMALL_DIGITS {
        return integer
            .bytes()
            .chain(fraction.bytes())
            .fold(0u128, |value, digit| value * 10 + u128::from(digit - b'0'))
            .into();
    }
    BigInt::parse_bytes(format!("{integer}{fraction}").as_bytes(), 10).unwrap_or_default()
}

/// The number of these base-10000 digits, moved by `shift` decimal places.
pub(super) fn from_base_10000(words: &[[u8; 2]], shift: i64) -> Option<BigInt> {
    let places = u32::try_from(shift.unsigned_abs()).ok()?;
    let word = |word: &[u8; 2]| u16::from_be_bytes(*word);
    let widened = usize::try_from(shift.max(0)).ok()?;
    if words.len() * 4 + widened <= SMALL_DIGITS && places as usize <= SMALL_DIGITS {
        let value = words.iter().fold(0u128, |value, digit| {
            value * 10_000 + u128::from(word(digit))
        });
        let factor = 10u128.pow(places);
        return Some(BigInt::from(if shift >= 0 {
            value * factor
        } else {
            value / factor
        }));
    }
    let value = words.iter().fold(BigInt::zero(), |value, digit| {
        value * 10_000u32 + u32::from(word(digit))
    });
    let factor = super::pow10(places);
    Some(if shift >= 0 {
        value * factor
    } else {
        value / factor
    })
}

#[cfg(test)]
mod tests {
    use super::{coefficient, digit_count, digits, from_base_10000, SMALL_DIGITS};
    use num_bigint::{BigInt, BigUint};

    #[test]
    fn should_give_the_same_digits_for_small_coefficients_as_for_large_ones() {
        // Arrange
        let texts =
            ["0", "9", "10", "99999", "100000"]
                .map(str::to_owned)
                .into_iter()
                .chain((37..=41).flat_map(|length| {
                    ["9".repeat(length), format!("1{}", "0".repeat(length - 1))]
                }))
                .chain([u128::MAX.to_string()])
                .collect::<Vec<_>>();

        // Act
        let read = texts
            .iter()
            .map(|text| {
                let (integer, fraction) = text.split_at(text.len() / 2);
                let value: BigUint = coefficient(integer, fraction).magnitude().clone();
                (digits(&value), digit_count(&value))
            })
            .collect::<Vec<_>>();

        // Assert
        let expected = texts.iter().map(|text| (text.clone(), text.len()));
        assert_eq!(read, expected.collect::<Vec<_>>());
    }

    #[test]
    fn should_read_binary_digits_on_both_sides_of_the_small_limit() {
        // Arrange
        let word = 1234u16.to_be_bytes();
        let cases = (0..=11).flat_map(|words| (-9..=9_i32).map(move |shift| (words, shift)));

        // Act
        let wrong = cases
            .filter(|(words, shift)| {
                let text = format!("0{}", "1234".repeat(*words));
                let whole = BigInt::parse_bytes(text.as_bytes(), 10).expect("digits");
                let factor = BigInt::from(10u128.pow(shift.unsigned_abs()));
                let expected = if *shift >= 0 {
                    whole * factor
                } else {
                    whole / factor
                };
                from_base_10000(&vec![word; *words], i64::from(*shift)) != Some(expected)
            })
            .collect::<Vec<(usize, i32)>>();

        // Assert
        assert!(wrong.is_empty(), "{wrong:?} around {SMALL_DIGITS} digits");
    }
}
