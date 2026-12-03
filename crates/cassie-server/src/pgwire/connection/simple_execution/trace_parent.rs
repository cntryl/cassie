use opentelemetry::propagation::{Extractor, TextMapPropagator};
use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::Context;
use opentelemetry_sdk::propagation::TraceContextPropagator;

const TRACEPARENT_BYTES: usize = 55;

/// Reads only the first, fixed-width SQL comment carrier on the wire request.
pub(super) fn leading_remote_parent(frontend_sql: &str) -> Option<Context> {
    let (value, rest) = frontend_sql
        .trim_ascii_start()
        .strip_prefix("/*traceparent='")?
        .split_at_checked(TRACEPARENT_BYTES)?;
    let statement = rest.strip_prefix("'*/")?.trim_ascii_start();
    if statement.is_empty()
        || statement.starts_with(';')
        || statement.starts_with("/*")
        || statement.starts_with("--")
    {
        return None;
    }

    // The SDK supports later W3C versions and a permissive input shape. The
    // SQL carrier only accepts the exact lowercase version 00 layout.
    let bytes = value.as_bytes();
    if !bytes.starts_with(b"00-")
        || bytes[35] != b'-'
        || bytes[52] != b'-'
        || !bytes[3..35]
            .iter()
            .chain(&bytes[36..52])
            .chain(&bytes[53..])
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }

    let context =
        TraceContextPropagator::new().extract_with_context(&Context::new(), &TraceParent(value));
    let accepted = {
        let span = context.span();
        let parent = span.span_context();
        parent.is_remote() && parent.is_valid()
    };
    accepted.then_some(context)
}

struct TraceParent<'a>(&'a str);

impl Extractor for TraceParent<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        (key == "traceparent").then_some(self.0)
    }

    fn keys(&self) -> Vec<&str> {
        vec!["traceparent"]
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry::trace::TraceContextExt as _;

    use super::leading_remote_parent;

    #[test]
    fn should_read_only_the_canonical_leading_pgwire_trace_parent() {
        // Arrange
        let sql =
            " \n/*traceparent='00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-00'*/ SELECT 1";

        // Act
        let context = leading_remote_parent(sql).expect("valid trace carrier");
        let span = context.span();
        let parent = span.span_context();

        // Assert
        assert!(parent.is_remote());
        assert_eq!(
            parent.trace_id().to_bytes(),
            0x0af7_6519_16cd_43dd_8448_eb21_1c80_319c_u128.to_be_bytes()
        );
        assert_eq!(
            parent.span_id().to_bytes(),
            0xb7ad_6b71_6920_3331_u64.to_be_bytes()
        );
        assert!(!parent.is_sampled());
    }

    #[test]
    fn should_ignore_ineligible_pgwire_trace_carriers() {
        // Arrange
        const VALID: &str =
            "/*traceparent='00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01'*/";
        let cases = [
            "SELECT 1".to_owned(),
            format!("SELECT 1 {VALID}"),
            format!("SELECT $q${VALID}$q$"),
            format!("{VALID}{VALID} SELECT 1"),
            format!("{VALID} /* not the statement */ SELECT 1"),
            format!("{VALID} -- not the statement\n SELECT 1"),
            format!("{VALID}; SELECT 1"),
            VALID.to_owned(),
            format!("/* outer {VALID} */ SELECT 1"),
            format!("{} SELECT 1", VALID.replace("00-0af7", "01-0af7")),
            format!("{} SELECT 1", VALID.replace("b7ad6b", "b7Ad6b")),
            format!("{} SELECT 1", VALID.replace("-01'", "-001'")),
            format!("{} SELECT 1", VALID.replace("-01'", "-0é'")),
            format!("{} SELECT 1", VALID.replace("-01'", "-01-extra'")),
            format!(
                "{} SELECT 1",
                VALID.replace(
                    "0af7651916cd43dd8448eb211c80319c",
                    "00000000000000000000000000000000"
                )
            ),
            format!(
                "{} SELECT 1",
                VALID.replace("b7ad6b7169203331", "0000000000000000")
            ),
        ];

        for sql in cases {
            // Act
            let parent = leading_remote_parent(&sql);

            // Assert
            assert!(parent.is_none(), "{sql}");
        }
    }
}
