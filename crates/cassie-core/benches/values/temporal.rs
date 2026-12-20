use cassie_core::types::{
    extended::temporal::{
        calendar::{Fields, USECS_PER_DAY, USECS_PER_HOUR},
        default_session, format, functions, ops, parse_date, parse_interval, parse_time,
        parse_timestamp, parse_timestamptz, zone, Interval,
    },
    temporal::{canonical_timestamp, timestamp_order_text},
};

use super::{kernel, text, CassieStressRunner, HEAVY, SHORT, TYPICAL};

pub(super) fn run(runner: &mut CassieStressRunner) {
    parse_inputs(runner);
    templates(runner);
    arithmetic(runner);
}

fn parse_inputs(runner: &mut CassieStressRunner) {
    text(
        runner,
        "core_date_leap",
        TYPICAL,
        "2000-02-29",
        |s| parse_date(s, default_session()),
        |result| assert_eq!(result, Ok(59)),
    );
    text(
        runner,
        "core_date_invalid",
        TYPICAL,
        "1900-02-29",
        |s| parse_date(s, default_session()),
        |result| assert_eq!(result.expect_err("not leap").sqlstate, "22008"),
    );
    text(
        runner,
        "core_time_precision",
        TYPICAL,
        "23:59:59.9999",
        |s| parse_time(s, default_session(), Some(3)),
        |result| assert_eq!(result, Ok(USECS_PER_DAY)),
    );
    text(
        runner,
        "core_timestamp_local",
        TYPICAL,
        "2000-01-02 01:00:00.000001",
        |s| parse_timestamp(s, default_session(), None),
        |result| assert_eq!(result, Ok(25 * USECS_PER_HOUR + 1)),
    );
    text(
        runner,
        "core_timestamp_offset",
        TYPICAL,
        "2000-01-01 05:30:00+05:30",
        |s| parse_timestamptz(s, default_session(), None),
        |result| assert_eq!(result, Ok(0)),
    );
    text(
        runner,
        "core_timestamp_named",
        HEAVY,
        "2000-01-01 00:00:00 America/New_York",
        |s| parse_timestamptz(s, default_session(), None),
        |result| assert_eq!(result, Ok(5 * USECS_PER_HOUR)),
    );
    text(
        runner,
        "core_timestamp_canonical",
        TYPICAL,
        "2000-01-01T05:30:00.100+05:30",
        canonical_timestamp,
        |result| assert_eq!(result.expect("UTC"), "2000-01-01T00:00:00.100000Z"),
    );
    // Feed a static slice through black_box so the returned Cow may borrow it.
    kernel(
        runner,
        "core_timestamp_legacy",
        SHORT,
        || "2000-01-01T00:00:00Z",
        |&s| timestamp_order_text(s),
        |result| assert_eq!(result, "2000-01-01T00:00:00.000000Z"),
    );
}

fn templates(runner: &mut CassieStressRunner) {
    const TEMPLATE: &str = "YYYY-MM-DD HH24:MI:SS.US";
    const TEXT: &str = "2000-02-29 23:45:12.345678";
    const FIELDS: Fields = Fields {
        year: 2000,
        month: 2,
        day: 29,
        hour: 23,
        minute: 45,
        second: 12,
        micros: 345_678,
    };
    kernel(
        runner,
        "core_timestamp_template",
        HEAVY,
        || (TEXT, TEMPLATE),
        |&(input, pattern)| format::parse(input, pattern),
        |result| assert_eq!(result.expect("timestamp").fields, FIELDS),
    );
    kernel(
        runner,
        "core_timestamp_render",
        HEAVY,
        || {
            (
                format::Moment {
                    fields: FIELDS,
                    zone_east: None,
                    is_interval: false,
                },
                TEMPLATE,
            )
        },
        |(moment, pattern)| format::to_char(moment, pattern, ""),
        |result| assert_eq!(result, TEXT),
    );
}

fn arithmetic(runner: &mut CassieStressRunner) {
    text(
        runner,
        "core_interval_parse",
        TYPICAL,
        "1 year 2 mons 3 days 04:05:06.123",
        |s| parse_interval(s, -1, default_session()),
        |result| assert_eq!(result, Ok(Interval::new(14, 3, 14_706_123_000))),
    );
    // End-of-month clipping in a leap year, from January 31 to February 29.
    kernel(
        runner,
        "core_interval_add",
        TYPICAL,
        || (30 * USECS_PER_DAY, Interval::new(1, 0, 0)),
        |(time, span)| ops::timestamp_plus_interval(*time, span, None),
        |result| assert_eq!(result, Ok(59 * USECS_PER_DAY)),
    );
    kernel(
        runner,
        "core_date_bin",
        SHORT,
        || (Interval::new(0, 0, 900_000_000), -1),
        |(span, t)| functions::date_bin(span, *t, 0),
        |result| assert_eq!(result, Ok(-900_000_000)),
    );
    text(
        runner,
        "core_zone_lookup",
        HEAVY,
        "America/New_York",
        zone::lookup_zone,
        |zone| assert_eq!(zone.expect("IANA").offset_at(0), -18_000),
    );
    // The New York spring-forward gap on 2000-04-02 at 02:30 uses the earlier offset.
    kernel(
        runner,
        "core_zone_transition",
        TYPICAL,
        || {
            (
                zone::lookup_zone("America/New_York").expect("IANA"),
                92 * USECS_PER_DAY + 9_000_000_000,
            )
        },
        |(zone, t)| zone.offset_for_local(*t),
        |offset| assert_eq!(offset, -18_000),
    );
}
