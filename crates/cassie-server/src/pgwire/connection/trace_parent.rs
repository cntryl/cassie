use opentelemetry::propagation::{Extractor, TextMapPropagator};
use opentelemetry::trace::{
    SpanContext, SpanId, TraceContextExt as _, TraceFlags, TraceId, TraceState,
};
use opentelemetry::Context;
use opentelemetry_sdk::propagation::TraceContextPropagator;

const TRACEPARENT_BYTES: usize = 55;
const COMMENT_START: &str = "/*traceparent='";
const COMMENT_END: &str = "'*/";
const PREPARED_MARKER_MAX_BYTES: usize =
    COMMENT_START.len() + TRACEPARENT_BYTES + COMMENT_END.len();
pub(super) const PREPARED_MARKER_NAME: &str = "_cassie.traceparent";

/// Fixed-size carrier fields for one wire execution. Debug output omits them.
#[derive(Clone, Copy)]
pub(super) struct RemoteParent {
    trace_id: [u8; 16],
    span_id: [u8; 8],
    flags: TraceFlags,
}

impl std::fmt::Debug for RemoteParent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteParent")
            .finish_non_exhaustive()
    }
}

impl RemoteParent {
    pub(super) fn context(self) -> Context {
        Context::new().with_remote_span_context(SpanContext::new(
            TraceId::from_bytes(self.trace_id),
            SpanId::from_bytes(self.span_id),
            self.flags,
            true,
            TraceState::default(),
        ))
    }
}

/// A reserved Parse carries a comment by itself rather than a SQL statement.
pub(super) fn prepared_marker(query: &str, oids: &[i32]) -> Result<Option<RemoteParent>, ()> {
    if query.len() > PREPARED_MARKER_MAX_BYTES || !oids.is_empty() {
        return Err(());
    }
    let (value, rest) = query
        .strip_prefix(COMMENT_START)
        .and_then(|body| body.split_once(COMMENT_END))
        .ok_or(())?;
    if !rest.is_empty() || value.contains('\'') || value.contains("/*") || value.contains("*/") {
        return Err(());
    }
    Ok(parse_remote_context(value).map(|context| {
        let span = context.span();
        let parent = span.span_context();
        RemoteParent {
            trace_id: parent.trace_id().to_bytes(),
            span_id: parent.span_id().to_bytes(),
            flags: parent.trace_flags(),
        }
    }))
}

/// Reads only the first, fixed-width SQL comment carrier on the wire request.
pub(super) fn leading_remote_parent(frontend_sql: &str) -> Option<Context> {
    let (value, rest) = frontend_sql
        .trim_ascii_start()
        .strip_prefix(COMMENT_START)?
        .split_at_checked(TRACEPARENT_BYTES)?;
    let statement = rest.strip_prefix(COMMENT_END)?.trim_ascii_start();
    if statement.is_empty()
        || statement.starts_with(';')
        || statement.starts_with("/*")
        || statement.starts_with("--")
    {
        return None;
    }

    parse_remote_context(value)
}

fn parse_remote_context(value: &str) -> Option<Context> {
    // The SDK supports later W3C versions and a permissive input shape. Both
    // carriers only accept the exact lowercase version 00 layout.
    let bytes = value.as_bytes();
    if bytes.len() != TRACEPARENT_BYTES
        || !bytes.starts_with(b"00-")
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

    use super::{leading_remote_parent, prepared_marker};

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
    fn should_reject_a_prepared_trace_marker_above_the_comment_size() {
        // Arrange
        let comment = "/*traceparent='00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01'*/";
        let oversized = comment.replace("-01'", "-001'");
        let invalid_at_size = comment.replace("-01'", "-z1'");

        // Act
        let rejected = prepared_marker(&oversized, &[]);
        let invalid = prepared_marker(&invalid_at_size, &[]);
        let parameterized = prepared_marker(comment, &[25]);

        // Assert
        assert!(rejected.is_err());
        assert!(matches!(invalid, Ok(None)));
        assert!(parameterized.is_err());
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
