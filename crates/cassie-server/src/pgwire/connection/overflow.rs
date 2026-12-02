use super::{
    read_startup_frame, write_error_response, Arc, AsyncWriteExt, BufReader, Cassie, Duration,
    HandshakeError, PgWireError, PgwireTransport, StartupFrame, TcpStream,
};

pub(crate) async fn reject_too_many_connections(
    socket: TcpStream,
    cassie: Arc<Cassie>,
    tls_config: Option<Arc<rustls::ServerConfig>>,
    require_tls: bool,
    write_timeout: Duration,
    deadline: tokio::time::Instant,
    handshakes: Arc<tokio::sync::Semaphore>,
) {
    let runtime = cassie.runtime().clone();
    let work = async move {
        let Ok(_handshake) = handshakes.acquire_owned().await else {
            return;
        };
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
    if !crate::transport::run_before_deadline(deadline, work).await {
        runtime.record_pgwire_admission("overflow_timeout");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        read_startup_frame, write_error_response, Arc, AsyncWriteExt, BufReader, Cassie, Duration,
        HandshakeError, PgWireError, PgwireTransport, StartupFrame, TcpStream,
    };

    #[test]
    fn should_measure_timeout_from_overflow_admission_deadline() {
        // Arrange
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let cassie = Arc::new(
                    Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap(),
                );
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut client = TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                let deadline = tokio::time::Instant::now();
                let handshakes = Arc::new(tokio::sync::Semaphore::new(1));
                client.write_all(&[0, 0, 0, 8, 0, 3, 0, 0]).await.unwrap();

                // Act
                reject_too_many_connections(
                    socket,
                    Arc::clone(&cassie),
                    None,
                    false,
                    Duration::from_secs(10),
                    deadline,
                    handshakes,
                )
                .await;

                // Assert
                assert_eq!(
                    cassie
                        .runtime()
                        .snapshot()
                        .pgwire
                        .admission_events_total
                        .get("overflow_timeout"),
                    Some(&1)
                );
                let mut response = Vec::new();
                let read = client.read_to_end(&mut response).await;
                assert!(read.is_ok() || read.unwrap_err().kind() == io::ErrorKind::ConnectionReset);
                assert_eq!(response, [] as [u8; 0]);
            });
    }

    #[test]
    fn should_wait_for_shared_handshake_capacity_before_overflow_negotiation() {
        // Arrange
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let cassie = Arc::new(Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap());
            let handshakes = Arc::new(tokio::sync::Semaphore::new(1));
            let held = Arc::clone(&handshakes).acquire_owned().await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let worker = tokio::spawn(reject_too_many_connections(socket, cassie, None, false, Duration::from_secs(10), tokio::time::Instant::now() + Duration::from_secs(10), Arc::clone(&handshakes)));
            client.write_all(&[0, 0, 0, 8, 4, 210, 22, 47]).await.unwrap();
            tokio::task::yield_now().await;

            // Act
            let mut byte = [0];
            let before_release = client.try_read(&mut byte);
            drop(held);
            tokio::time::timeout(Duration::from_secs(10), client.read_exact(&mut byte)).await.unwrap().unwrap();
            client.write_all(&[0, 0, 0, 8, 0, 3, 0, 0]).await.unwrap();
            let mut tag = [0];
            client.read_exact(&mut tag).await.unwrap();
            worker.await.unwrap();

            // Assert
            assert!(matches!(before_release, Err(error) if error.kind() == io::ErrorKind::WouldBlock));
            assert_eq!(byte, *b"N");
            assert_eq!(tag, *b"E");
        });
    }

    #[test]
    fn should_expire_overflow_before_a_late_handshake_permit_is_used() {
        // Arrange
        use std::future::Future as _;
        use std::task::Poll;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::pause();
                let cassie = Arc::new(
                    Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap(),
                );
                let handshakes = Arc::new(tokio::sync::Semaphore::new(1));
                let held = Arc::clone(&handshakes).acquire_owned().await.unwrap();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut client = TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let (socket, _) = listener.accept().await.unwrap();
                client.write_all(&[0, 0, 0, 8, 0, 3, 0, 0]).await.unwrap();
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                let work = reject_too_many_connections(
                    socket,
                    Arc::clone(&cassie),
                    None,
                    false,
                    Duration::from_secs(10),
                    deadline,
                    handshakes,
                );
                tokio::pin!(work);
                std::future::poll_fn(|cx| {
                    assert!(work.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;

                // Act
                tokio::time::advance(Duration::from_secs(10)).await;
                drop(held);
                work.await;

                // Assert
                assert_eq!(
                    cassie
                        .runtime()
                        .snapshot()
                        .pgwire
                        .admission_events_total
                        .get("overflow_timeout"),
                    Some(&1)
                );
                let mut response = Vec::new();
                let read = client.read_to_end(&mut response).await;
                assert!(read.is_ok() || read.unwrap_err().kind() == io::ErrorKind::ConnectionReset);
                assert_eq!(response, [] as [u8; 0]);
            });
    }
}
