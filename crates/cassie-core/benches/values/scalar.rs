use cassie_core::types::{
    boolean, bytea_input, char_text, extended::real, float_input, float_text, integer, name,
    uuid_text, ByteaInputError, FloatInputError, IntegerArithmeticError, IntegerInputError,
    IntegerOperation, IntegerWidth, Value,
};

use super::{kernel, text, CassieStressRunner, SHORT, TYPICAL};

pub(super) fn run(runner: &mut CassieStressRunner) {
    integers(runner);
    floats(runner);
    strings(runner);
}

fn integers(runner: &mut CassieStressRunner) {
    for (name, input, expected) in [
        ("core_integer_decimal", "12345", Ok(12_345)),
        (
            "core_integer_radix",
            " -0x8000_0000_0000_0000 ",
            Ok(i64::MIN),
        ),
        (
            "core_integer_range",
            "9223372036854775808",
            Err(IntegerInputError::Range),
        ),
        (
            "core_integer_invalid",
            "0b1010__0111",
            Err(IntegerInputError::Syntax),
        ),
    ] {
        text(
            runner,
            name,
            SHORT,
            input,
            |s| integer::parse(s, IntegerWidth::I64),
            |result| assert_eq!(result, expected),
        );
    }
    kernel(
        runner,
        "core_integer_mul",
        SHORT,
        || (1_024, -7),
        |&(a, b)| integer::arithmetic(IntegerWidth::I32, IntegerOperation::Mul, a, b),
        |result| assert_eq!(result, Ok(-7_168)),
    );
    kernel(
        runner,
        "core_integer_div_zero",
        SHORT,
        || (30, 0),
        |&(a, b)| integer::arithmetic(IntegerWidth::I16, IntegerOperation::Div, a, b),
        |result| assert_eq!(result, Err(IntegerArithmeticError::DivisionByZero)),
    );
}

fn floats(runner: &mut CassieStressRunner) {
    text(
        runner,
        "core_float_parse",
        SHORT,
        "-1.2345e+3",
        float_input::parse,
        |result| assert_eq!(result.map(f64::to_bits), Ok((-1_234.5_f64).to_bits())),
    );
    text(
        runner,
        "core_float_overflow",
        SHORT,
        "1e400",
        float_input::parse,
        |result| assert_eq!(result, Err(FloatInputError::Range)),
    );
    text(
        runner,
        "core_float_nan",
        SHORT,
        "NaN",
        float_input::parse,
        |result| assert!(result.is_ok_and(f64::is_nan)),
    );
    for (name, value, expected) in [
        ("core_float_format", 123.125, "123.125"),
        ("core_float_subnormal", f64::from_bits(1), "5e-324"),
    ] {
        kernel(
            runner,
            name,
            TYPICAL,
            || value,
            |&v| float_text::format(v),
            |result| assert_eq!(result, expected),
        );
    }
    text(
        runner,
        "core_real_parse",
        SHORT,
        "-0.125",
        real::parse_text,
        |result| assert_eq!(result.map(f32::to_bits), Ok((-0.125_f32).to_bits())),
    );
    // The first integer not exactly representable in a double rounds to even.
    kernel(
        runner,
        "core_int_to_float",
        SHORT,
        || Value::Int64(9_007_199_254_740_993),
        Value::as_f64,
        |result| {
            assert_eq!(
                result.map(f64::to_bits),
                Some(9_007_199_254_740_992_f64.to_bits())
            );
        },
    );
    kernel(
        runner,
        "core_float_to_int",
        SHORT,
        || Value::Float64(-1_234.0),
        Value::as_i64,
        |result| assert_eq!(result, Some(-1_234)),
    );
}

fn strings(runner: &mut CassieStressRunner) {
    text(
        runner,
        "core_boolean",
        SHORT,
        " YeS ",
        boolean::parse_text,
        |result| assert_eq!(result, Some(true)),
    );
    kernel(
        runner,
        "core_bytea_hex",
        TYPICAL,
        || format!(r"\x{}", "aF00".repeat(128)),
        |s| bytea_input::canonical(s),
        |result| assert_eq!(result.expect("hex"), format!(r"\x{}", "af00".repeat(128))),
    );
    text(
        runner,
        "core_bytea_escape",
        TYPICAL,
        r"a\000\377\\",
        bytea_input::canonical,
        |result| assert_eq!(result.expect("escape"), r"\x6100ff5c"),
    );
    text(
        runner,
        "core_bytea_invalid",
        SHORT,
        r"\xdeadbee",
        bytea_input::validate,
        |result| assert_eq!(result, Err(ByteaInputError::HexOdd)),
    );
    text(
        runner,
        "core_uuid",
        SHORT,
        "00112233-4455-6677-8899-aabbccddeeff",
        uuid_text::parse,
        |result| {
            assert_eq!(
                result.expect("uuid").as_u128(),
                0x0011_2233_4455_6677_8899_aabb_ccdd_eeff
            );
        },
    );
    text(
        runner,
        "core_uuid_invalid",
        SHORT,
        "{00112233445566778899aabbccddeefx}",
        uuid_text::parse,
        |result| assert!(result.is_none()),
    );
    kernel(
        runner,
        "core_name_utf8",
        SHORT,
        || "é".repeat(32),
        |s| name::parse_text(s),
        |result| assert_eq!(result, "é".repeat(31)),
    );
    text(
        runner,
        "core_char_padding",
        SHORT,
        "é猫",
        |s| char_text::conversion_plan(s, Some(5), true, false),
        |result| {
            let plan = result.expect("valid width");
            assert_eq!(
                (plan.prefix_bytes, plan.padding, plan.output_bytes),
                (5, 3, 8)
            );
        },
    );
}
