use std::cmp::Ordering;

use cassie_core::types::extended::{
    index_key,
    numeric::{self, math, Numeric, NumericTypmod},
};
use serde_json::json;

use super::{kernel, text, CassieStressRunner, HEAVY, SHORT, TYPICAL};

fn number(s: &str) -> Numeric {
    numeric::parse_text(s).expect("decimal fixture")
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    decimal_input(runner);
    arithmetic(runner);
    encoding(runner);
    indexes(runner);
}

fn decimal_input(runner: &mut CassieStressRunner) {
    text(
        runner,
        "core_decimal_parse",
        TYPICAL,
        "-123.40",
        numeric::parse_text,
        |n| assert_eq!(n.expect("decimal").to_string(), "-123.40"),
    );
    kernel(
        runner,
        "core_decimal_wide",
        HEAVY,
        || "1234567890".repeat(100),
        |s| numeric::parse_text(s),
        |n| {
            assert_eq!(
                n.expect("1000 digits").to_string(),
                "1234567890".repeat(100)
            );
        },
    );
    text(
        runner,
        "core_decimal_exponent",
        TYPICAL,
        "1.2345e50",
        numeric::parse_text,
        |n| {
            assert_eq!(
                n.expect("exponent").to_string(),
                format!("12345{}", "0".repeat(46))
            );
        },
    );
    for (name, input, expected) in [
        ("core_decimal_typmod", "-12.345", Ok("-12.35")),
        ("core_decimal_overflow", "999.995", Err("22003")),
    ] {
        kernel(
            runner,
            name,
            TYPICAL,
            || (input, NumericTypmod::new(5, 2).expect("numeric(5,2)")),
            |&(s, typmod)| numeric::parse_with_typmod(s, Some(typmod)),
            |result| {
                assert_eq!(
                    result.map(|n| n.to_string()).map_err(|e| e.sqlstate),
                    expected.map(str::to_string)
                );
            },
        );
    }
    kernel(
        runner,
        "core_float_to_decimal",
        TYPICAL,
        || -9.125,
        |&f| Numeric::from_f64(f),
        |n| assert_eq!(n.expect("finite").to_string(), "-9.125"),
    );
    kernel(
        runner,
        "core_decimal_to_float",
        TYPICAL,
        || number("-9.125"),
        Numeric::to_f64,
        |f| assert_eq!(f.to_bits(), (-9.125_f64).to_bits()),
    );
}

fn arithmetic(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "core_decimal_add",
        TYPICAL,
        || (number("123.45"), number("6.55")),
        |(a, b)| math::add(a, b),
        |n| assert_eq!(n.expect("sum").to_string(), "130.00"),
    );
    kernel(
        runner,
        "core_decimal_align",
        TYPICAL,
        || (number("1"), number("1e-120")),
        |(a, b)| math::add(a, b),
        |n| {
            assert_eq!(
                n.expect("sum").to_string(),
                format!("1.{}1", "0".repeat(119))
            );
        },
    );
    kernel(
        runner,
        "core_decimal_multiply",
        TYPICAL,
        || (number("12.5"), number("-2.50")),
        |(a, b)| math::multiply(a, b),
        |n| assert_eq!(n.expect("product").to_string(), "-31.250"),
    );
    kernel(
        runner,
        "core_decimal_divide",
        TYPICAL,
        || (number("1"), number("8")),
        |(a, b)| math::divide(a, b),
        |n| {
            assert_eq!(
                n.expect("quotient").compare(&number("0.125")),
                Ordering::Equal
            );
        },
    );
    kernel(
        runner,
        "core_decimal_div_zero",
        TYPICAL,
        || (number("1"), number("0")),
        |(a, b)| math::divide(a, b),
        |n| assert_eq!(n.expect_err("zero divisor").sqlstate, "22012"),
    );
    kernel(
        runner,
        "core_decimal_power",
        HEAVY,
        || (number("2"), number("64")),
        |(a, b)| math::power(a, b),
        |n| {
            assert_eq!(
                n.expect("power").compare(&number("18446744073709551616")),
                Ordering::Equal
            );
        },
    );
    kernel(
        runner,
        "core_decimal_sqrt",
        HEAVY,
        || number("15241578750190521"),
        math::sqrt,
        |n| {
            assert_eq!(
                n.expect("root").compare(&number("123456789")),
                Ordering::Equal
            );
        },
    );
    kernel(
        runner,
        "core_decimal_compare",
        TYPICAL,
        || (number("-123.456"), number("-123.4560001")),
        |(a, b)| a.compare(b),
        |order| assert_eq!(order, Ordering::Greater),
    );
}

fn encoding(runner: &mut CassieStressRunner) {
    // PostgreSQL numeric: two base-10000 digits [12, 3400], weight 0,
    // positive sign, display scale 2.
    const FRAME: [u8; 12] = [0, 2, 0, 0, 0, 0, 0, 2, 0, 12, 13, 72];
    kernel(
        runner,
        "core_decimal_key",
        TYPICAL,
        || number("-123.45000000"),
        Numeric::order_key,
        |key| assert_eq!(key, number("-123.45").order_key()),
    );
    kernel(
        runner,
        "core_decimal_format",
        TYPICAL,
        || number("-1.23e-50"),
        ToString::to_string,
        |text| assert_eq!(text, format!("-0.{}123", "0".repeat(49))),
    );
    kernel(
        runner,
        "core_decimal_send",
        TYPICAL,
        || number("12.34"),
        Numeric::send_binary,
        |bytes| assert_eq!(bytes, FRAME),
    );
    kernel(
        runner,
        "core_decimal_receive",
        TYPICAL,
        || FRAME,
        |bytes| numeric::receive_binary(bytes),
        |n| assert_eq!(n.expect("frame").to_string(), "12.34"),
    );
    kernel(
        runner,
        "core_decimal_invalid_binary",
        TYPICAL,
        || &FRAME[..11],
        |bytes| numeric::receive_binary(bytes),
        |n| assert!(n.is_err()),
    );
}

fn indexes(runner: &mut CassieStressRunner) {
    kernel(
        runner,
        "core_numeric_index",
        TYPICAL,
        || json!("12.34000"),
        index_key::numeric_index_carrier,
        |key| assert_eq!(key, Some(json!("340000000000000011234"))),
    );
    kernel(
        runner,
        "core_numeric_probe_exact",
        SHORT,
        || json!(12.25),
        index_key::numeric_probe_is_lossless,
        |exact| assert!(exact),
    );
    kernel(
        runner,
        "core_numeric_probe_lossy",
        SHORT,
        || serde_json::from_str("0.1234567890123456").expect("16 digits"),
        index_key::numeric_probe_is_lossless,
        |exact| assert!(!exact),
    );
    // Storing 0.1 rounds to float4 first. Probing 0.1 keeps the float8 value.
    kernel(
        runner,
        "core_real_index",
        TYPICAL,
        || json!(0.1),
        index_key::real_stored_index_carrier,
        |key| assert_eq!(key, Some(json!("bfb99999a0000000"))),
    );
    kernel(
        runner,
        "core_real_probe",
        TYPICAL,
        || json!(0.1),
        index_key::real_probe_index_carrier,
        |key| assert_eq!(key, Some(json!("bfb999999999999a"))),
    );
}
