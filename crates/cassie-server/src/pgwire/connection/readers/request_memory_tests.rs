use std::time::Instant;

use super::*;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;

#[test]
fn should_preserve_sync_when_existing_input_uses_remaining_parse_or_bind_capacity() {
    // Arrange
    let parse = b"s\0SELECT 1\0\0\0";
    let bind = b"p\0s\0\0\0\0\x01\0\0\0\x01x\0\0";
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let controls = |budget| {
        QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: budget,
                query_timeout_ms: 0,
                ..CassieRuntimeLimits::default()
            },
            Instant::now(),
        )
    };

    for (tag, payload) in [
        (b'Q', b"SELECT 1\0".as_slice()),
        (b'P', parse.as_slice()),
        (b'B', bind.as_slice()),
    ] {
        let baseline = controls(1024);
        let mut framed = vec![tag];
        framed.extend_from_slice(
            &(i32::try_from(payload.len()).expect("small payload") + 4).to_be_bytes(),
        );
        framed.extend_from_slice(payload);
        let request = runtime
            .block_on(read_accounted_frontend_message(
                &mut framed.as_slice(),
                &baseline,
            ))
            .expect("single input");
        let boundary = baseline.peak_query_memory_bytes();
        assert!(boundary > 0);
        drop(request);
        let shared = controls(boundary);
        let occupied = shared.reserve_query_memory(1).expect("other input is live");
        let mut pipelined = framed.clone();
        pipelined.extend_from_slice(b"S\0\0\0\x04");
        let mut reader = pipelined.as_slice();

        // Act
        let refused = runtime.block_on(read_accounted_frontend_message(&mut reader, &shared));
        let next = runtime.block_on(read_accounted_frontend_message(&mut reader, &shared));
        drop(occupied);
        let accepted = runtime.block_on(read_accounted_frontend_message(
            &mut framed.as_slice(),
            &shared,
        ));

        // Assert
        assert!(
            matches!(refused, Err(FrontendReadError::Memory { tag: denied, .. }) if denied == tag)
        );
        assert!(matches!(next, Ok((FrontendMessage::Sync, _))));
        assert!(accepted.is_ok());
        assert_eq!(shared.peak_query_memory_bytes(), boundary);
        drop(accepted);
        assert_eq!(shared.current_query_memory_bytes(), 0);
    }
}
