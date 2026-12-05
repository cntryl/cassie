use super::*;
use hyper::body::Frame;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

struct SmallBody(std::vec::IntoIter<&'static [u8]>);

impl Body for SmallBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(
            self.get_mut()
                .0
                .next()
                .map(|value| Ok(Frame::data(Bytes::from_static(value)))),
        )
    }
}

#[test]
fn should_admit_fragmented_requests_across_live_readers_and_release_final_body_owner() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let controls = |budget| {
        QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                query_timeout_ms: 0,
                ..crate::config::CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };
    let run = |controls: &QueryExecutionControls| {
        let frames = vec![b"{\"sql\":".as_slice(), b"\"SELECT 1\"}"];
        let body = SmallBody(frames.into_iter());
        runtime.block_on(collect_request_body(body, Duration::from_secs(1), controls))
    };
    let baseline = controls(64 * 1024);
    let measured = run(&baseline).expect("fragmented request");
    let needed = baseline.peak_query_memory_bytes();
    let live = baseline.current_query_memory_bytes();
    drop(measured);
    let shared = controls(needed + live - 1);
    let first = run(&shared).expect("first fragmented request fits");
    let worker = first.clone();
    drop(first);

    // Act
    let denied = run(&shared);

    // Assert
    assert!(matches!(denied, Err(RestBodyReadError::Resource(_))));
    assert_eq!(worker.as_ref(), b"{\"sql\":\"SELECT 1\"}");
    assert_eq!(shared.current_query_memory_bytes(), live);
    drop(worker);
    assert_eq!(shared.current_query_memory_bytes(), 0);
    drop(run(&shared).expect("body capacity reusable"));
    assert_eq!(shared.current_query_memory_bytes(), 0);
}
