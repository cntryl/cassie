use std::num::NonZeroUsize;
use std::time::Instant;

use http_body_util::BodyExt;

use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::rest::body::RestBody;
use crate::types::DataType;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

use super::{try_catalog_json_response, Response, StatusCode};

const BUDGET: usize = 32 * 1024;

fn fixture() -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = BUDGET;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(BUDGET);
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", Some("postgres".to_owned()));
    cassie.catalog.register_collection(
        "postgres.public.scope_target",
        vec![
            ("id".to_owned(), DataType::BigInt),
            ("name".to_owned(), DataType::Text),
        ],
    );
    cassie.catalog.register_collection(
        "peer.public.large_catalog",
        (0..12)
            .map(|column| {
                (
                    format!("field_{column}_{}", "x".repeat(2048)),
                    DataType::Text,
                )
            })
            .collect(),
    );
    (cassie, session)
}

fn response(
    cassie: &Cassie,
    session: &CassieSession,
    controls: &QueryExecutionControls,
) -> Result<Response<RestBody>, CassieError> {
    let result = crate::rest::query::schema_with_session(cassie, session, controls)?;
    try_catalog_json_response(StatusCode::OK, &result, controls)
}

#[test]
fn should_bound_each_catalog_response_construction_phase() {
    // Arrange
    let (cassie, session) = fixture();
    let controls = cassie.runtime().query_controls(Instant::now());
    let pressure = cassie.runtime().query_controls(Instant::now());
    let blocker = pressure
        .reserve_query_memory(BUDGET)
        .expect("reserve all bytes");

    // Act
    let projection = crate::rest::query::schema_with_session(&cassie, &session, &controls);
    drop(blocker);
    let sized = crate::rest::query::schema_with_session(&cassie, &session, &controls)
        .expect("authorized database fits without projecting the other database");
    let projection_bytes = controls.current_query_memory_bytes();
    let blocker = pressure
        .reserve_query_memory(BUDGET - projection_bytes)
        .expect("occupy bytes available to serialization");
    let encoding = try_catalog_json_response(StatusCode::OK, &sized, &controls);
    let after_encoding = controls.current_query_memory_bytes();
    drop(blocker);
    drop(sized);

    // Assert
    assert!(matches!(projection, Err(CassieError::ResourceLimit(_))));
    assert!(matches!(encoding, Err(CassieError::ResourceLimit(_))));
    assert!(projection_bytes > 0);
    assert_eq!(after_encoding, projection_bytes);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(
        super::super::map_error(&CassieError::ResourceLimit("catalog budget".to_owned())).0,
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn should_hold_catalog_response_admission_until_its_final_owner_drops() {
    // Arrange
    let (cassie, session) = fixture();
    let baseline = cassie.runtime().query_controls(Instant::now());
    drop(response(&cassie, &session, &baseline).expect("measure response working set"));
    let peak = baseline.peak_query_memory_bytes();
    let pressure = cassie.runtime().query_controls(Instant::now());
    let ballast = pressure
        .reserve_query_memory(BUDGET - peak)
        .expect("leave one request headroom");
    let first = cassie.runtime().query_controls(Instant::now());
    let second = cassie.runtime().query_controls(Instant::now());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    // Act
    let queued = response(&cassie, &session, &first).expect("first response fits");
    let status = queued.status();
    let while_queued = response(&cassie, &session, &second);
    let mut body = queued.into_body();
    let bytes = runtime
        .block_on(body.frame())
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    let alias = bytes.clone();
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("catalog JSON");
    drop(body);
    drop(bytes);
    let while_frame_retained = response(&cassie, &session, &second);
    let first_live = first.current_query_memory_bytes();
    drop(alias);
    let after_send = response(&cassie, &session, &second).expect("frame completed");
    drop(after_send);
    let disconnected = response(&cassie, &session, &first).expect("new queued response");
    drop(disconnected);
    let after_disconnect = response(&cassie, &session, &second).expect("queued body released");
    drop(after_disconnect);
    drop(ballast);

    // Assert
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["sections"][0]["items"][0]["name"], "scope_target");
    assert_eq!(value["sections"][0]["items"].as_array().unwrap().len(), 1);
    assert_eq!(value["sections"][0]["items"][0]["columns"][0]["name"], "id");
    assert!(matches!(while_queued, Err(CassieError::ResourceLimit(_))));
    assert!(matches!(
        while_frame_retained,
        Err(CassieError::ResourceLimit(_))
    ));
    assert!(first_live > 0);
    assert_eq!(first.current_query_memory_bytes(), 0);
    assert_eq!(second.current_query_memory_bytes(), 0);
}
