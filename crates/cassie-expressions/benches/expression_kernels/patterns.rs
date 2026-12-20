//! Independent text, regex and binary-codec fixtures.

use cassie_core::types::Value;
use cassie_runtime::controls::{ExecutionSettings, QueryExecutionControls};

type LikeInput = (String, String, Option<char>, bool);
type LikeFixture = (&'static str, fn() -> [(LikeInput, bool); 8]);
type BoundedInput = (QueryExecutionControls, [Value; 2]);
type RegexOutput = Result<Value, &'static str>;

fn ordinary_patterns(rows: &[(&str, &str, bool); 8]) -> [(LikeInput, bool); 8] {
    std::array::from_fn(|index| {
        let (input, pattern, expected) = rows[index];
        ((input.into(), pattern.into(), Some('\\'), false), expected)
    })
}

fn exact_patterns() -> [(LikeInput, bool); 8] {
    ordinary_patterns(&[
        ("report", "report", true),
        ("report", "repor", false),
        ("report", "REPORT", false),
        ("status:ready", "status:ready", true),
        ("status:ready", "status:read", false),
        ("event-12345", "event-12346", false),
        ("event-00020", "event-00020", true),
        ("four words of text", "four words of text", true),
    ])
}

fn prefix_patterns() -> [(LikeInput, bool); 8] {
    ordinary_patterns(&[
        ("projection_002", "proj%", true),
        ("projection_456", "projection%", true),
        ("renewal_123", "projection%", false),
        ("changing_source", "chang%", true),
        ("chang", "changing%", false),
        ("prefix", "prefix%", true),
        ("prefix-", "prefix-%", true),
        ("prefix_", "prefix-%", false),
    ])
}

fn suffix_patterns() -> [(LikeInput, bool); 8] {
    ordinary_patterns(&[
        ("session.json", "%.json", true),
        ("session.jsonl", "%.json", false),
        ("journal.new", "%.new", true),
        ("journal.old", "%.new", false),
        ("backup-202605.tar", "%.tar", true),
        ("tar", "%.tar", false),
        ("zip.zip", "%zip", true),
        ("zip.zix", "%zip", false),
    ])
}

fn contains_patterns() -> [(LikeInput, bool); 8] {
    std::array::from_fn(|index| {
        let padding = "read-model row ; ".repeat(8 + index);
        let expected = index.is_multiple_of(2);
        let middle = if expected {
            "domain-event"
        } else {
            "domain-fact"
        };
        (
            (
                format!("{padding}{middle}{padding}"),
                "%domain-event%".into(),
                Some('\\'),
                false,
            ),
            expected,
        )
    })
}

fn escaped_patterns() -> [(LikeInput, bool); 8] {
    [
        ("é%_", "_§%§_", Some('§'), false, true),
        ("é%X", "_§%§_", Some('§'), false, false),
        ("_%💡", "§_§%_", Some('§'), false, true),
        ("xCAFÉ_z", "%café§_%", Some('§'), true, true),
        ("xCAFÉ-z", "%café§_%", Some('§'), true, false),
        ("x_À", "_\\_À", Some('\\'), false, true),
        ("é_", "_\\_", Some('\\'), false, true),
        ("ab\\", "%\\", None, false, true),
    ]
    .map(|(value, pattern, escape, folded, expected)| {
        ((value.into(), pattern.into(), escape, folded), expected)
    })
}

fn multi_wildcards() -> [(LikeInput, bool); 8] {
    ordinary_patterns(&[
        (
            "now start section then item then end",
            "%start%item%end",
            true,
        ),
        (
            "now start section then item then endless",
            "%start%item%end",
            false,
        ),
        ("prefixa-x-b-q-c-tail", "%a%b%c%", true),
        ("prefixa-x-c-q-b-tail", "%a%b%c%", false),
        ("α-record-δ", "α%δ", true),
        ("α-record-ε", "α%δ", false),
        (
            "note row A first then A second chapter",
            "%A%A%chapter",
            true,
        ),
        (
            "note row A first then B second chapter",
            "%A%A%chapter",
            false,
        ),
    ])
}

fn strings<const N: usize>(values: [&str; N]) -> [Value; N] {
    values.map(|text| Value::String(text.to_owned()))
}

fn regexp_like_arguments() -> [([Value; 3], RegexOutput); 8] {
    [
        ("Café 42", "^cafÉ [0-9]+$", "i", true),
        ("Cafè 42", "^cafÉ [0-9]+$", "i", false),
        ("Order-847", "^order-[0-9]+$", "i", true),
        ("Order-84Q", "^order-[0-9]+$", "i", false),
        ("漢字 2", "^漢. [0-9]$", "", true),
        ("漢字 24", "^漢. [0-9]$", "", false),
        ("header\nvalue", "^value$", "n", true),
        ("header\nvalue", "^value$", "s", false),
    ]
    .map(|(input, pattern, flags, matched)| {
        (strings([input, pattern, flags]), Ok(Value::Bool(matched)))
    })
}

fn regexp_count_arguments() -> [([Value; 3], RegexOutput); 8] {
    [
        ("id=3, id=27, id=400", "id=[0-9]+", 1, 3),
        ("xid=3, id=27, id=400", "id=[0-9]+", 3, 2),
        ("éé-é", "é", 2, 2),
        ("header: value", "[0-9]+", 1, 0),
        ("aababa", "ab", 1, 2),
        ("aaaaa", "a|aa", 1, 3),
        ("💡éxxéé", "é", 3, 2),
        ("abc", "a", 4, 0),
    ]
    .map(|(input, pattern, start, count)| {
        let [input, pattern] = strings([input, pattern]);
        (
            [input, pattern, Value::Int64(start)],
            Ok(Value::Int64(count)),
        )
    })
}

fn regexp_replace_arguments() -> [([Value; 4], RegexOutput); 8] {
    [
        ("row=4", "4:row"),
        ("x=2 y=7", "2:x 7:y"),
        ("label=1 / item=23", "1:label / 23:item"),
        ("header", "header"),
        ("x=99 x=9 x=0", "99:x 9:x 0:x"),
        ("💡 row=17", "💡 17:row"),
        ("a=000 b=1", "000:a 1:b"),
        ("none here; v=5", "none here; 5:v"),
    ]
    .map(|(input, output)| {
        (
            strings([input, "([a-z]+)=([0-9]+)", r"\2:\1", "g"]),
            Ok(Value::String(output.into())),
        )
    })
}

fn similar_arguments() -> [([Value; 1], RegexOutput); 8] {
    [
        ("abc%", "^(?:abc.*)$"),
        ("a.(b|c)_", r"^(?:a\.(?:b|c).)$"),
        ("[abc]_%", "^(?:[abc]..*)$"),
        ("_é%", "^(?:.é.*)$"),
        ("^end$", r"^(?:\^end\$)$"),
        ("price[0-9]{2}%", "^(?:price[0-9]{2}.*)$"),
        ("a\\%b", r"^(?:a\%b)$"),
        ("(a|b)%c", "^(?:(?:a|b).*c)$"),
    ]
    .map(|(input, output)| (strings([input]), Ok(Value::String(output.into()))))
}

fn bounded_arguments() -> [(BoundedInput, bool); 8] {
    std::array::from_fn(|index| {
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes: 1,
                ..ExecutionSettings::default()
            },
            std::time::Instant::now(),
        );
        let input = format!("event-{index}");
        ((controls, strings([input.as_str(), "[a-z]+-[0-9]+"])), true)
    })
}

fn hexadecimal_inputs() -> [(&'static str, Vec<u8>); 8] {
    [
        ("0001", &[0, 1][..]),
        (" 7F 80", &[127, 128]),
        ("0020 ff0a", &[0, 32, 255, 10]),
        ("deadbeef", &[222, 173, 190, 239]),
        ("Ff", &[255]),
        ("0a\n0b\t0c", &[10, 11, 12]),
        ("c3a9", &[195, 169]),
        ("40415a7a3039", b"@AZz09"),
    ]
    .map(|(input, bytes)| (input, bytes.to_vec()))
}

fn base64_inputs() -> [(Vec<u8>, String); 8] {
    [
        (b"f".to_vec(), "Zg==".to_owned()),
        (b"fo".to_vec(), "Zm8=".to_owned()),
        (b"foo".to_vec(), "Zm9v".to_owned()),
        (b"foobar".to_vec(), "Zm9vYmFy".to_owned()),
        (vec![255, 255, 255], "////".to_owned()),
        (vec![0; 56], format!("{}AAA=", "A".repeat(72))),
        (vec![0; 57], format!("{}\n", "A".repeat(76))),
        (vec![0; 58], format!("{}\nAA==", "A".repeat(76))),
    ]
}

pub(crate) fn run(runner: &mut crate::CassieStressRunner) {
    measure_like(runner);
    measure_regex(runner);
    measure_bytea(runner);
}

fn measure_like(runner: &mut crate::CassieStressRunner) {
    let fixtures: [LikeFixture; 6] = [
        ("exact", exact_patterns),
        ("prefix", prefix_patterns),
        ("suffix", suffix_patterns),
        ("contains", contains_patterns),
        ("unicode-escape", escaped_patterns),
        ("multi-wildcard", multi_wildcards),
    ];
    for (scale, data) in fixtures {
        crate::measure_observed_kernel(
            runner,
            crate::kernel_case("expr_like", scale, crate::OperationUnit::Comparison),
            64,
            data,
            |(value, pattern, escape, folded)| {
                cassie_expressions::like::controlled(value, pattern, *escape, *folded, || {
                    Ok::<_, std::convert::Infallible>(())
                })
                .expect("valid LIKE fixture")
            },
            u64::from,
        );
    }
}

fn measure_regex(runner: &mut crate::CassieStressRunner) {
    use cassie_sql::functions::FunctionId;

    measure_regex_case(
        runner,
        "unicode-predicate",
        FunctionId::RegexpLike,
        regexp_like_arguments,
    );
    measure_regex_case(
        runner,
        "count-matches",
        FunctionId::RegexpCount,
        regexp_count_arguments,
    );
    measure_regex_case(
        runner,
        "replace-captures",
        FunctionId::RegexpReplace,
        regexp_replace_arguments,
    );
    measure_regex_case(
        runner,
        "similar-translation",
        FunctionId::SimilarToEscape,
        similar_arguments,
    );
    crate::measure_kernel(
        runner,
        crate::kernel_case(
            "expr_regex",
            "bounded-refusal",
            crate::OperationUnit::Operation,
        )
        .parameter("query_memory_budget_bytes", "1"),
        16,
        || {
            let inputs = bounded_arguments();
            should_release_rejected_regex_workspace(&inputs);
            inputs
        },
        |(controls, arguments)| is_bounded_refusal(arguments, controls),
    );
}

fn measure_regex_case<const N: usize>(
    runner: &mut crate::CassieStressRunner,
    scale: &str,
    id: cassie_sql::functions::FunctionId,
    fixture: impl FnOnce() -> [([Value; N], RegexOutput); 8],
) {
    crate::measure_kernel(
        runner,
        crate::kernel_case("expr_regex", scale, crate::OperationUnit::Operation),
        1,
        fixture,
        |arguments| {
            cassie_expressions::regex::evaluate(id, arguments, None)
                .expect("known regular-expression scalar")
                .map_err(|error| error.sql_state())
        },
    );
}

fn is_bounded_refusal(arguments: &[Value], controls: &QueryExecutionControls) -> bool {
    matches!(
        cassie_expressions::regex::evaluate(
            cassie_sql::functions::FunctionId::RegexpLike,
            arguments,
            Some(controls),
        ),
        Some(Err(cassie_runtime::CassieError::ResourceLimit(_)))
    )
}

fn should_release_rejected_regex_workspace(inputs: &[(BoundedInput, bool); 8]) {
    // Arrange
    for ((controls, arguments), _) in inputs {
        // Act
        let rejected = is_bounded_refusal(arguments, controls);
        // Assert
        assert!(rejected);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

fn measure_bytea(runner: &mut crate::CassieStressRunner) {
    use cassie_expressions::eval::bytea_codec;

    crate::measure_kernel(
        runner,
        crate::kernel_case(
            "expr_bytea_codec",
            "hex-decode",
            crate::OperationUnit::Operation,
        ),
        64,
        hexadecimal_inputs,
        |input| {
            bytea_codec::decode(input, "hex", || Ok::<_, std::convert::Infallible>(()))
                .expect("valid bytea fixture")
        },
    );
    crate::measure_kernel(
        runner,
        crate::kernel_case(
            "expr_bytea_codec",
            "base64-encode",
            crate::OperationUnit::Operation,
        ),
        64,
        base64_inputs,
        |input| {
            bytea_codec::encode(input, "base64", || Ok::<_, std::convert::Infallible>(()))
                .expect("supported encoding")
        },
    );
}
