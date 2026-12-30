//! Five checked Simple Query exchanges and a separate byte-level witness.

use std::net::SocketAddr;
use std::time::Duration;

use cassie_test_support::support_pgwire as wire;
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio_postgres::{Client, SimpleQueryMessage};

use super::{ExchangeTrace, PASSWORD};

pub(super) const WORKLOAD: &str = "empty_query";
const EXCHANGES: usize = 5;

// EmptyQueryResponse has an empty body. ReadyForQuery has the idle status byte.
const IDLE_RESPONSE: &[u8; 11] = b"I\0\0\0\x04Z\0\0\0\x05I";

pub(super) async fn sample(
    client: &Client,
    trace: &mut ExchangeTrace<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    for exchange in 0..EXCHANGES {
        let response = client.simple_query("").await?;
        // tokio-postgres 0.7.19 maps EmptyQueryResponse to CommandComplete(0)
        // and collects through ReadyForQuery, whose status it does not expose.
        if !matches!(
            response.as_slice(),
            [SimpleQueryMessage::CommandComplete(0)]
        ) {
            return Err(std::io::Error::other("unexpected empty Simple Query result").into());
        }
        trace.finish_exchange(exchange);
    }
    Ok(())
}

pub(super) async fn verify_wire(address: SocketAddr) -> std::io::Result<()> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut socket = TcpStream::connect(address).await?;
        let (mut reader, mut writer) = socket.split();
        wire::complete_startup_with_password(&mut reader, &mut writer, PASSWORD).await;
        for _ in 0..EXCHANGES {
            wire::write_frames(&mut writer, vec![wire::simple_query_frame("")]).await;
            let mut response = [0; IDLE_RESPONSE.len()];
            reader.read_exact(&mut response).await?;
            if response != *IDLE_RESPONSE {
                return Err(std::io::Error::other(
                    "expected EmptyQueryResponse followed by idle ReadyForQuery",
                ));
            }
        }
        Ok(())
    })
    .await?
}

pub(super) fn receipt(iterations: usize) -> serde_json::Value {
    json!({
        "verified_client_exchanges": iterations * EXCHANGES,
        "client_result": "CommandComplete(0)",
        "raw_witness": {
            "cycles": EXCHANGES,
            "separate_connection": true,
            "frontend": "Query",
            "empty_query_response_payload_bytes": 0,
            "ready_for_query_status": "I",
            "data_frames": 0,
        }
    })
}
