//! Independent fixtures for numeric parsing, comparison and scalar math.

use std::cmp::Ordering::{self, Equal, Greater, Less};

use cassie_core::types::extended::numeric::{self, Numeric};
use cassie_core::types::extended::TypeInputError;
use cassie_core::types::typed::TypedValue;
use cassie_core::types::Value;

type TemplateInput = (String, String);
type TemplateOutput = Result<Numeric, TypeInputError>;
type Comparison = ((Value, Value), Ordering);
type ComparisonFixture = (&'static str, fn() -> [Comparison; 8]);
type MathOutput = Result<Value, &'static str>;

const DECIMAL: [(&str, &str, &str); 8] = [
    ("7", "9", "7"),
    ("0009.00", "999D99", "9.00"),
    ("-12.5", "99.9", "-12.5"),
    ("1,234.56+", "9G999d99S", "1234.56"),
    ("12,454.8-", "99G999D9S", "-12454.8"),
    ("3.1.4", "9D99", "3.14"),
    ("€.25", "9d99", "0.25"),
    ("1 . 2 5", "9.99", "1.25"),
];

const SIGNED_PR: [(&str, &str, &str); 8] = [
    ("(1.50)", "9d99pR", "-1.50"),
    ("(8)", "9Pr", "-8"),
    ("((42)", "99pr", "-42"),
    ("(0.01)", "9D99PR", "-0.01"),
    ("(0.00)", "9D99PR", "0.00"),
    ("(23.3)-", "99D9PR", "-23.3"),
    ("5.77", "9D99PR", "5.77"),
    ("(81)", "99PR", "-81"),
];

const WITHOUT_PR: [(&str, &str, &str); 8] = [
    ("(1.50)", "9D99", "1.50"),
    ("(8)", "9p", "8"),
    ("((42)", "99r", "42"),
    ("(0.01)", "9D99", "0.01"),
    ("(12.00)", "99", "1200"),
    ("(23.3)-", "99D9", "-23.3"),
    ("(5.77", "9D99", "5.77"),
    ("(81)", "99PéR", "81"),
];

const ROMAN: [(&str, &str, &str); 8] = [
    (" i ", "RN", "1"),
    ("iV", "rn", "4"),
    ("XII", "€rN", "12"),
    ("ix", "Rn", "9"),
    ("mcmxcix", "rN", "1999"),
    ("XL", "9rnPR", "40"),
    ("xc", "D/RN", "90"),
    ("MMMCMXCIX", "fMrn", "3999"),
];

const INVALID: [(&str, &str, bool); 8] = [
    ("", "9D99", false),
    ("abc", "99", false),
    (" € ", "9pr", false),
    ("(.)", "9D", false),
    ("_", "9", false),
    ("é", "9.", false),
    ("MMMM", "RN", true),
    ("VX?", "rn", true),
];

fn template_rows(rows: &[(&str, &str, &str); 8]) -> [(TemplateInput, TemplateOutput); 8] {
    std::array::from_fn(|index| {
        let (input, template, expected) = rows[index];
        (
            (input.to_owned(), template.to_owned()),
            Ok(numeric::parse_text(expected).expect("exact reference decimal")),
        )
    })
}

fn invalid_templates() -> [(TemplateInput, TemplateOutput); 8] {
    INVALID.map(|(input, template, roman)| {
        let message = if roman {
            format!(r#"invalid Roman numeral "{input}""#)
        } else {
            format!(r#"invalid input syntax for type numeric: "{input}""#)
        };
        (
            (input.to_owned(), template.to_owned()),
            Err(TypeInputError::new("22P02", message)),
        )
    })
}

fn wide_decimals() -> [(TemplateInput, TemplateOutput); 8] {
    std::array::from_fn(|index| {
        // Forty-two significant digits also exercise the arbitrary-precision
        // path for implementations that optimize common machine-sized inputs.
        let integer = format!("{}{}98765", index + 1, "987654321".repeat(4));
        let fraction = format!("{index}07");
        let (open, close, sign) = if index.is_multiple_of(2) {
            ("(", ")", "-")
        } else {
            ("", "", "")
        };
        let expected = format!("{sign}{integer}.{fraction}");
        (
            (
                format!("{open} EUR {integer}.{fraction}{close}"),
                "9D999PR".to_owned(),
            ),
            Ok(numeric::parse_text(&expected).expect("wide reference decimal")),
        )
    })
}

fn long_templates(parenthesized: bool) -> [(TemplateInput, TemplateOutput); 8] {
    std::array::from_fn(|index| {
        let padding = "€É9.".repeat(32 + index);
        let (input, template, text) = if parenthesized {
            (
                format!("({index}.75)"),
                format!("{padding}pR"),
                format!("-{index}.75"),
            )
        } else {
            (
                format!("{index}.25+"),
                format!("{padding}D99"),
                format!("{index}.25"),
            )
        };
        (
            (input, template),
            Ok(numeric::parse_text(&text).expect("exact long-template decimal")),
        )
    })
}

fn numeric_value(text: &str) -> Value {
    Value::Typed(TypedValue::Numeric(
        numeric::parse_text(text).expect("benchmark numeric fixture"),
    ))
}

fn mixed_comparisons() -> [Comparison; 8] {
    [
        (9_007_199_254_740_993, 9_007_199_254_740_992.0, Greater),
        (9_007_199_254_740_991, 9_007_199_254_740_992.0, Less),
        (i64::MAX, 9_223_372_036_854_775_808.0, Less),
        (i64::MIN, -9_223_372_036_854_775_808.0, Equal),
        (-3, -3.5, Greater),
        (-3, -2.5, Less),
        (74, 74.0, Equal),
        (0, -0.0, Equal),
    ]
    .map(|(left, right, ordering)| ((Value::Int64(left), Value::Float64(right)), ordering))
}

fn scaled_comparisons() -> [Comparison; 8] {
    [
        ("12.00", "12", Equal),
        ("0.001", "0.0009", Greater),
        ("-0.001", "-0.0009", Less),
        ("100", "100.001", Less),
        ("-100.0010", "-100.001", Equal),
        (
            "1000000000000000000000000.1",
            "1000000000000000000000000",
            Greater,
        ),
        ("0.000000", "-0.00", Equal),
        ("9.090", "9.1000000000001", Less),
    ]
    .map(|(left, right, ordering)| ((numeric_value(left), numeric_value(right)), ordering))
}

fn special_comparisons() -> [Comparison; 8] {
    [
        (f64::NAN, f64::INFINITY, Greater),
        (f64::INFINITY, f64::NAN, Less),
        (f64::NAN, -f64::NAN, Equal),
        (f64::NEG_INFINITY, -f64::MAX, Less),
        (f64::INFINITY, f64::MAX, Greater),
        (f64::NEG_INFINITY, f64::NEG_INFINITY, Equal),
        (-0.0, 0.0, Equal),
        (0.0, f64::MIN_POSITIVE, Less),
    ]
    .map(|(left, right, ordering)| ((Value::Float64(left), Value::Float64(right)), ordering))
}

fn short_text_comparisons() -> [Comparison; 8] {
    [
        ("", "", Equal),
        ("alpha", "alph", Greater),
        ("alpha", "alpha ", Less),
        ("alpha", "alphi", Less),
        ("ABC", "abc", Less),
        ("0002", "0001", Greater),
        ("north", "south", Less),
        ("z", "Z", Greater),
    ]
    .map(|(left, right, ordering)| {
        (
            (Value::String(left.into()), Value::String(right.into())),
            ordering,
        )
    })
}

fn unicode_comparisons() -> [Comparison; 8] {
    std::array::from_fn(|index| {
        let prefix = "é漢💡ß".repeat(120 + index);
        let suffix = ["é", "ê", "☺", "🦀", "ß", "漢", "é", "🧪"][index];
        let (left, right, ordering) = match index % 3 {
            0 => (
                format!("{prefix}a{suffix}"),
                format!("{prefix}b{suffix}"),
                Less,
            ),
            1 => (
                format!("{prefix}ê{suffix}"),
                format!("{prefix}é{suffix}"),
                Greater,
            ),
            _ => (
                format!("{prefix}{suffix}"),
                format!("{prefix}{suffix}"),
                Equal,
            ),
        };
        ((Value::String(left), Value::String(right)), ordering)
    })
}

fn round_arguments() -> [([Value; 2], MathOutput); 8] {
    [
        ("2.25", 1, "2.3"),
        ("-2.25", 1, "-2.3"),
        ("99.95", 1, "100.0"),
        ("1.004", 2, "1.00"),
        ("0.005", 2, "0.01"),
        ("-0.004", 2, "0.00"),
        ("1250", -2, "1300"),
        ("-1250", -2, "-1300"),
    ]
    .map(|(input, scale, expected)| {
        (
            [numeric_value(input), Value::Int64(scale)],
            Ok(numeric_value(expected)),
        )
    })
}

fn power_arguments() -> [([Value; 2], MathOutput); 8] {
    [
        (2.0, 3.0, Ok(8.0)),
        (2.0, -3.0, Ok(0.125)),
        (1.0, f64::INFINITY, Ok(1.0)),
        (0.5, 2.0, Ok(0.25)),
        (-2.0, 3.0, Ok(-8.0)),
        (4.0, 0.0, Ok(1.0)),
        (f64::INFINITY, 1.0, Ok(f64::INFINITY)),
        (f64::MAX, 2.0, Err("22003")),
    ]
    .map(|(left, right, expected)| {
        (
            [Value::Float64(left), Value::Float64(right)],
            expected.map(Value::Float64),
        )
    })
}

fn bucket_arguments() -> [([Value; 4], MathOutput); 8] {
    [
        (0.0, -1e308, 1e308, 10, Ok(6)),
        (5e307, -1e308, 1e308, 10, Ok(8)),
        (0.0, 1e308, -1e308, 10, Ok(6)),
        (-5e307, 1e308, -1e308, 10, Ok(8)),
        (f64::INFINITY, -1e308, 1e308, 10, Ok(11)),
        (f64::NEG_INFINITY, -1e308, 1e308, 10, Ok(0)),
        (0.0, 0.0, -0.0, 10, Err("2201G")),
        (f64::NAN, 0.0, 1.0, 4, Err("2201G")),
    ]
    .map(|(operand, low, high, count, expected)| {
        (
            [
                Value::Float64(operand),
                Value::Float64(low),
                Value::Float64(high),
                Value::Int64(count),
            ],
            expected.map(Value::Int64),
        )
    })
}

pub(crate) fn run(runner: &mut crate::CassieStressRunner) {
    measure_templates(runner);
    measure_comparisons(runner);
    measure_math(runner);
}

fn measure_templates(runner: &mut crate::CassieStressRunner) {
    for (scale, rows) in [
        ("decimal-short", &DECIMAL),
        ("signed-pr", &SIGNED_PR),
        ("parenthesis-no-pr", &WITHOUT_PR),
        ("roman-mixed", &ROMAN),
    ] {
        measure_template(runner, scale, || template_rows(rows));
    }
    measure_template(runner, "invalid-text", invalid_templates);
    measure_template(runner, "wide-decimal", wide_decimals);
    measure_template(runner, "unicode-template", || long_templates(false));
    measure_template(runner, "wide-template-pr", || long_templates(true));
}

fn measure_template(
    runner: &mut crate::CassieStressRunner,
    scale: &str,
    fixtures: impl FnOnce() -> [(TemplateInput, TemplateOutput); 8],
) {
    crate::measure_kernel(
        runner,
        crate::kernel_case("expr_to_number", scale, crate::OperationUnit::Operation),
        32,
        fixtures,
        |(input, template)| cassie_expressions::eval::number_format::to_number(input, template),
    );
}

fn measure_comparisons(runner: &mut crate::CassieStressRunner) {
    use cassie_expressions::values::semantic::compare_values;

    let fixtures: [ComparisonFixture; 5] = [
        ("mixed-bounds", mixed_comparisons),
        ("numeric-scale", scaled_comparisons),
        ("float-special", special_comparisons),
        ("text-short", short_text_comparisons),
        ("text-unicode", unicode_comparisons),
    ];
    for (scale, data) in fixtures {
        crate::measure_observed_kernel(
            runner,
            crate::kernel_case(
                "expr_value_compare",
                scale,
                crate::OperationUnit::Comparison,
            ),
            64,
            data,
            |(left, right)| compare_values(left, right),
            |ordering| match ordering {
                Less => 1,
                Equal => 2,
                Greater => 3,
            },
        );
    }
}

fn measure_math(runner: &mut crate::CassieStressRunner) {
    measure_math_case(runner, "numeric-round", "round", round_arguments);
    measure_math_case(runner, "float-power", "power", power_arguments);
    measure_math_case(runner, "width-bucket", "width_bucket", bucket_arguments);
}

fn measure_math_case<const N: usize>(
    runner: &mut crate::CassieStressRunner,
    scale: &str,
    name: &str,
    fixture: impl FnOnce() -> [([Value; N], MathOutput); 8],
) {
    use cassie_expressions::math::Error;

    crate::measure_kernel(
        runner,
        crate::kernel_case("expr_math_scalar", scale, crate::OperationUnit::Operation),
        32,
        fixture,
        |arguments| {
            cassie_expressions::math::evaluate::<std::convert::Infallible>(
                name,
                arguments,
                |_, _| unreachable!("numeric power is engine-owned"),
                || Ok(()),
            )
            .expect("fixture name identifies a math function")
            .map_err(|error| match error {
                Error::TypeInput(error) => error.sqlstate,
                Error::FloatPowerOverflow | Error::FloatPowerUnderflow => "22003",
                other => panic!("unexpected math diagnostic: {other:?}"),
            })
        },
    );
}
