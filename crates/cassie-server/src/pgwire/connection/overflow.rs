use super::*;

pub(crate) async fn reject_too_many_connections(
    socket: TcpStream,
    cassie: Arc<Cassie>,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    require_tls: bool,
    write_timeout: Duration,
) {
    let runtime = cassie.runtime().clone();
    let work = async move {
        let Ok(transport) = PgwireTransport::negotiate(socket, tls_config).await else {
            return;
        };
        if require_tls && !transport.is_tls() {
            return;
        }
        let transport = crate::transport::TimedWriteTransport::new(transport, write_timeout);
        let (read, mut write) = tokio::io::split(transport);
        let mut reader = BufReader::new(read);
        match read_startup_frame(&mut reader).await {
            Ok(StartupFrame::CancelRequest {
                process_id,
                secret_key,
            }) => {
                cassie
                    .runtime()
                    .cancel_pgwire_backend(process_id, secret_key);
            }
            Ok(_)
            | Err(
                HandshakeError::Invalid(_)
                | HandshakeError::InvalidEncoding(_)
                | HandshakeError::Oversize(_)
                | HandshakeError::Fatal(_),
            ) => {
                let _ =
                    write_error_response(&mut write, &PgWireError::too_many_connections()).await;
            }
            Err(HandshakeError::Closed) => {}
        }
        let _ = write.shutdown().await;
    };
    if tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .is_err()
    {
        runtime.record_pgwire_admission("overflow_timeout");
    }
}
