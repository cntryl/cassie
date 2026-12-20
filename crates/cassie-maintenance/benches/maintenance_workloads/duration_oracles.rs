use cassie_maintenance::retention::window;
use time::OffsetDateTime;

const EMPTY: &str = "retention duration cannot be empty";
const NUMBER: &str = "retention duration requires a number";
const UNIT: &str = "retention duration requires a unit";
const MALFORMED: &str = "retention duration must be '<positive number> <unit>'";
const UNSUPPORTED: &str = "retention duration supports minutes, hours, or days";
const OVERFLOW: &str = "retention duration exceeds the supported range";
const CUTOFF: &str = "retention deletion boundary exceeds the supported timestamp range";

pub type DurationCase = (&'static str, Result<i64, &'static str>);

pub const DURATIONS: [(&str, [DurationCase; 8]); 6] = [
    (
        "short",
        [
            ("1 minute", Ok(60)),
            ("2 hours", Ok(7_200)),
            ("3 days", Ok(259_200)),
            ("17 minutes", Ok(1_020)),
            ("24 hours", Ok(86_400)),
            ("1 day", Ok(86_400)),
            ("7 days", Ok(604_800)),
            ("4 hour", Ok(14_400)),
        ],
    ),
    (
        "case-plural",
        [
            ("2 HOURS", Ok(7_200)),
            ("1 MiNuTe", Ok(60)),
            ("30 MiNuTeS", Ok(1_800)),
            ("3 DAY", Ok(259_200)),
            ("7 dAyS", Ok(604_800)),
            ("1 hOuR", Ok(3_600)),
            ("+0002 MINUTES", Ok(120)),
            ("45 mInUtES", Ok(2_700)),
        ],
    ),
    (
        "unicode-space",
        [
            ("\u{a0}3\u{2003}DAYS\u{2028}", Ok(259_200)),
            ("\u{85}7\u{2009}days", Ok(604_800)),
            ("2\u{b}hours", Ok(7_200)),
            ("\u{3000}6 minutes", Ok(360)),
            ("1\u{202f}HOUR", Ok(3_600)),
            ("2\u{2000}DAYS", Ok(172_800)),
            ("\u{2002}5 MINUTES\u{205f}", Ok(300)),
            ("4\t\u{1680} hOuRs", Ok(14_400)),
        ],
    ),
    (
        "malformed",
        [
            ("", Err(EMPTY)),
            ("\u{a0}\u{2028}", Err(EMPTY)),
            ("+", Err(NUMBER)),
            ("1.5 day", Err(NUMBER)),
            ("0", Err(UNIT)),
            ("-1", Err(UNIT)),
            ("0 bogus", Err(MALFORMED)),
            ("1 bogus extra", Err(MALFORMED)),
        ],
    ),
    (
        "unknown-unit",
        [
            ("1 week", Err(UNSUPPORTED)),
            ("1 miNuTeSS", Err(UNSUPPORTED)),
            ("1 dáy", Err(UNSUPPORTED)),
            ("1 hour\u{200b}", Err(UNSUPPORTED)),
            ("2 seconds", Err(UNSUPPORTED)),
            ("1 s", Err(UNSUPPORTED)),
            ("1 MONTH", Err(UNSUPPORTED)),
            ("5 hour-second", Err(UNSUPPORTED)),
        ],
    ),
    (
        "overflow",
        [
            ("153722867280912930 minutes", Ok(9_223_372_036_854_775_800)),
            ("153722867280912931 minute", Err(OVERFLOW)),
            ("2562047788015215 HOUR", Ok(9_223_372_036_854_774_000)),
            ("2562047788015216 hOuRs", Err(OVERFLOW)),
            ("106751991167300 day", Ok(9_223_372_036_854_720_000)),
            ("106751991167301 dAyS", Err(OVERFLOW)),
            ("9223372036854775807 minute", Err(OVERFLOW)),
            ("9223372036854775808", Err(NUMBER)),
        ],
    ),
];

type TimestampCase = (&'static str, Result<i64, &'static str>);
pub const TIMESTAMPS: [TimestampCase; 4] = [
    ("1970-01-01T00:00:00.123456Z", Ok(123_456)),
    ("1969-12-31T23:59:59.999999Z", Ok(-1)),
    ("1970-01-02T01:00:00+01:00", Ok(86_400_000_000)),
    ("bad_timestamp", Err("retention timestamp must be RFC3339")),
];

pub const CONVERSIONS: [(i64, u64); 4] = [
    (-1_999, 0),
    (1_999, 1),
    (1_234_567, 1_234),
    (86_400_000_000, 86_400_000),
];

pub const CUTOFFS: [(i64, DurationCase); 4] = [
    (0, ("1 day", Ok(-86_400_000_000))),
    (86_400_123_456, ("6 hours", Ok(64_800_123_456))),
    (0, ("153722867280912930 minutes", Err(CUTOFF))),
    (360_000, ("153722867280912931 minutes", Err(OVERFLOW))),
];

pub fn should_parse_exact_duration_or_diagnostic(cases: &[DurationCase]) {
    // Arrange
    for &(input, expected) in cases {
        // Act
        let result = window::parse_duration(input).map(time::Duration::whole_seconds);
        // Assert
        assert_eq!(
            result.as_ref().copied().map_err(String::as_str),
            expected,
            "{input:?}"
        );
    }
}

pub fn should_parse_exact_utc_microseconds() {
    // Arrange
    for (input, expected) in TIMESTAMPS {
        // Act
        let result = window::parse_timestamp(input).and_then(window::micros);
        // Assert
        assert_eq!(
            result.as_ref().copied().map_err(String::as_str),
            expected,
            "{input:?}"
        );
    }
}

pub fn should_preserve_microsecond_precision_and_saturate_pre_epoch_millis() {
    // Arrange
    let nanos = OffsetDateTime::from_unix_timestamp_nanos(-999).expect("valid timestamp");
    // Act
    let converted = CONVERSIONS.map(|(input, _)| {
        let timestamp = window::from_micros(input).expect("valid timestamp");
        (
            window::micros(timestamp).expect("UTC micros"),
            window::millis(timestamp),
        )
    });
    // Assert
    assert_eq!(converted, CONVERSIONS);
    assert_eq!(window::micros(nanos), Ok(0));
    assert_eq!(window::millis(nanos), 0);
}

pub fn should_distinguish_duration_overflow_and_timestamp_underflow() {
    // Arrange
    for (instant, (duration, expected)) in CUTOFFS {
        let timestamp = window::from_micros(instant).expect("valid timestamp");
        // Act
        let cutoff = window::delete_before(timestamp, duration).and_then(window::micros);
        // Assert
        assert_eq!(
            cutoff.as_ref().copied().map_err(String::as_str),
            expected,
            "{duration:?}"
        );
    }
}
