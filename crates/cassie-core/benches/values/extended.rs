use cassie_core::types::{
    extended::{bit_string, network, network_ops, pg_lsn},
    ExtendedType, TypedOperator, Value,
};

use super::{kernel, text, CassieStressRunner, TYPICAL};

pub(super) fn run(runner: &mut CassieStressRunner) {
    for (name, input) in [
        ("core_inet_ipv4", "192.0.2.43/24"),
        ("core_inet_ipv6", "2001:db8::1/64"),
    ] {
        text(
            runner,
            name,
            TYPICAL,
            input,
            |s| network::parse_network(s, false),
            |result| assert_eq!(network::format_network(result.expect("inet"), false), input),
        );
    }
    text(
        runner,
        "core_cidr_invalid",
        TYPICAL,
        "192.0.2.1/24",
        |s| network::parse_network(s, true),
        |result| assert_eq!(result.expect_err("host bits").sqlstate, "22P02"),
    );
    kernel(
        runner,
        "core_inet_contains",
        TYPICAL,
        || {
            (
                Value::Typed(
                    ExtendedType::Cidr
                        .parse_text("2001:db8::/32")
                        .expect("network"),
                ),
                Value::Typed(ExtendedType::Inet.parse_text("2001:db8::1").expect("host")),
            )
        },
        |(net, host)| network_ops::operator(TypedOperator::ContainsOrEqual, net, host),
        |result| assert_eq!(result, Some(Ok(Value::Bool(true)))),
    );
    text(
        runner,
        "core_macaddr",
        TYPICAL,
        "08:00:2b:01:02:03",
        network::parse_macaddr,
        |result| assert_eq!(result, Ok([8, 0, 43, 1, 2, 3])),
    );
    text(
        runner,
        "core_lsn",
        TYPICAL,
        "FFFF/12345678",
        pg_lsn::parse_text,
        |result| assert_eq!(result, Ok(0xffff_1234_5678)),
    );
    text(
        runner,
        "core_bit_hex",
        TYPICAL,
        "xFEDC",
        bit_string::parse_text,
        |result| assert_eq!(result.expect("bits").bytes(), &[0xfe, 0xdc]),
    );
    kernel(
        runner,
        "core_bit_position",
        TYPICAL,
        || {
            (
                bit_string::parse_text(&format!("{}101", "0".repeat(256))).expect("haystack"),
                bit_string::parse_text("101").expect("needle"),
            )
        },
        |(value, needle)| value.position(needle),
        |position| assert_eq!(position, 257),
    );
    kernel(
        runner,
        "core_bit_concat",
        TYPICAL,
        || {
            (
                bit_string::parse_text("11010").expect("left"),
                bit_string::parse_text("10100").expect("right"),
            )
        },
        |(left, right)| left.concat(right),
        |bits| assert_eq!(bit_string::format_text(&bits), "1101010100"),
    );
}
