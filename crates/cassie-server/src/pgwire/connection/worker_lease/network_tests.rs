//! Connection, handshake, and worker ownership over a bound pgwire listener.
use super::*;
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::types::Value;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HANG_GUARD: Duration = Duration::from_secs(10);

async fn frame(socket: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let tag = socket.read_u8().await.unwrap();
    let size = usize::try_from(socket.read_u32().await.unwrap()).unwrap();
    let mut body = vec![0; size - 4];
    socket.read_exact(&mut body).await.unwrap();
    (tag, body)
}

async fn send(socket: &mut tokio::net::TcpStream, tag: u8, body: &[u8]) {
    socket.write_all(&[tag]).await.unwrap();
    socket
        .write_all(&u32::try_from(body.len() + 4).unwrap().to_be_bytes())
        .await
        .unwrap();
    socket.write_all(body).await.unwrap();
}

async fn submit_password(socket: &mut tokio::net::TcpStream, password: &str) {
    let mut body = 196_608_u32.to_be_bytes().to_vec();
    body.extend_from_slice(b"user\0root\0database\0postgres\0\0");
    socket
        .write_all(&u32::try_from(body.len() + 4).unwrap().to_be_bytes())
        .await
        .unwrap();
    socket.write_all(&body).await.unwrap();
    assert_eq!(frame(socket).await.0, b'R');
    let mut password = password.as_bytes().to_vec();
    password.push(0);
    send(socket, b'p', &password).await;
}

async fn startup_result(socket: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    loop {
        let response = frame(socket).await;
        if matches!(response.0, b'E' | b'Z') {
            return response;
        }
    }
}

async fn authenticate(socket: &mut tokio::net::TcpStream, password: &str) {
    submit_password(socket, password).await;
    let (tag, body) = startup_result(socket).await;
    assert_eq!(tag, b'Z', "startup error {body:?}");
}

async fn with_frozen_deadlines<T>(operation: impl Future<Output = T>) -> T {
    tokio::time::pause();
    let mut operation = std::pin::pin!(operation);
    let hang_guard = Instant::now() + HANG_GUARD;
    let outcome = loop {
        tokio::select! {
            biased;
            outcome = &mut operation => break outcome,
            // Keep the current-thread driver runnable so virtual time does
            // not advance while waiting for socket or semaphore events.
            () = tokio::task::yield_now() => {
                assert!(Instant::now() < hang_guard, "password admission fixture stalled");
            }
        }
    };
    tokio::time::resume();
    outcome
}

async fn wait_for_password_saturation(cassie: &Cassie) -> u64 {
    loop {
        let pgwire = cassie.runtime().snapshot().pgwire;
        if pgwire
            .admission_events_total
            .get("password_worker_saturated")
            .is_some_and(|count| *count > 0)
        {
            return pgwire.active_password_auth_workers;
        }
        tokio::task::yield_now().await;
    }
}

#[test]
fn should_authenticate_when_a_saturated_password_worker_retires() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 2;
            config.limits.pgwire_max_pending_handshakes = 2;
            config.limits.max_password_auth_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let control = super::super::blocking::cleanup_test_hooks::install(&cassie, false);
            let mut first = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(HANG_GUARD, submit_password(&mut first, &config.password))
                .await
                .unwrap();
            let _ = tokio::time::timeout(HANG_GUARD, control.entered)
                .await
                .unwrap()
                .unwrap();

            // Act
            let (occupied, (tag, body)) = with_frozen_deadlines(async {
                let mut second = tokio::net::TcpStream::connect(address).await.unwrap();
                submit_password(&mut second, &config.password).await;
                let occupied = wait_for_password_saturation(&cassie).await;
                control.resume.send(()).unwrap();
                (occupied, startup_result(&mut second).await)
            })
            .await;
            drop(first);
            tokio::time::timeout(HANG_GUARD, control.completed)
                .await
                .unwrap()
                .unwrap();
            shutdown.request();
            tokio::time::timeout(HANG_GUARD, server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();

            // Assert
            assert_eq!(occupied, 1);
            assert_eq!(
                tag,
                b'Z',
                "password admission response {}",
                String::from_utf8_lossy(&body)
            );
            assert_eq!(body.as_slice(), b"I");
        });
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn should_retire_a_disconnected_password_handshake_while_its_worker_is_unavailable() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 2;
            config.limits.pgwire_max_pending_handshakes = 2;
            config.limits.max_password_auth_workers = 1;
            let cassie =
                Arc::new(Cassie::new_in_memory_with_config(config.clone()).expect("memory Cassie"));
            cassie.startup().expect("startup");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind listener");
            let address = listener.local_addr().expect("listener address");
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let occupied = super::super::blocking::cleanup_test_hooks::install(&cassie, false);
            let mut first = tokio::net::TcpStream::connect(address)
                .await
                .expect("first peer");
            tokio::time::timeout(HANG_GUARD, submit_password(&mut first, &config.password))
                .await
                .expect("first submits its password");
            let _ = tokio::time::timeout(HANG_GUARD, occupied.entered)
                .await
                .expect("first worker hang guard")
                .expect("sole worker held");

            // Act
            let retired = with_frozen_deadlines(async {
                let mut second = tokio::net::TcpStream::connect(address)
                    .await
                    .expect("second peer");
                submit_password(&mut second, &config.password).await;
                assert_eq!(wait_for_password_saturation(&cassie).await, 1);
                assert_eq!(cassie.runtime().snapshot().pgwire.active_sessions, 2);
                drop(second);
                loop {
                    let snapshot = cassie.runtime().snapshot().pgwire;
                    if snapshot.active_sessions == 1 {
                        break snapshot;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await;
            occupied.resume.send(()).expect("release first worker");
            let (tag, _) = tokio::time::timeout(HANG_GUARD, startup_result(&mut first))
                .await
                .expect("first authenticates");
            drop(first);
            tokio::time::timeout(HANG_GUARD, occupied.completed)
                .await
                .expect("first cleanup hang guard")
                .expect("first cleanup completes");
            shutdown.request();
            tokio::time::timeout(HANG_GUARD, server)
                .await
                .expect("shutdown hang guard")
                .expect("server task")
                .expect("listener shuts down");

            // Assert
            assert_eq!(retired.sessions_finished_total, 1);
            assert_eq!(retired.active_password_auth_workers, 1);
            assert_eq!(retired.blocking_started_total.get("pgwire_auth"), Some(&1));
            assert_eq!(retired.auth_failed_total, 0);
            assert_eq!(retired.protocol_errors_total, 0);
            assert_eq!(tag, b'Z');
        });
}

#[test]
fn should_retain_a_copy_where_connection_slot_until_worker_retirement() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 1;
            config.limits.max_query_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let setup = cassie.create_session("root", None);
            cassie
                .execute_sql(&setup, "CREATE TABLE lease_copy_rows (id INT)", vec![])
                .unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(
                Duration::from_secs(10),
                authenticate(&mut client, &config.password),
            )
            .await
            .unwrap();
            send(
                &mut client,
                b'Q',
                b"COPY lease_copy_rows FROM STDIN WHERE (id = 2)\0",
            )
            .await;
            let (tag, body) = tokio::time::timeout(Duration::from_secs(10), frame(&mut client))
                .await
                .unwrap();
            assert_eq!(tag, b'G', "COPY response {body:?}");
            let control = super::super::blocking::cleanup_test_hooks::install(&cassie, false);

            // Act
            send(&mut client, b'd', b"1\n2\n").await;
            send(&mut client, b'c', &[]).await;
            let observation = tokio::time::timeout(Duration::from_secs(10), control.entered)
                .await
                .unwrap()
                .unwrap();
            let admission = observation
                .connection_admission
                .expect("server worker captured its listener lease")
                .upgrade()
                .unwrap();
            let retained_before_disconnect = admission.try_acquire().is_err();
            drop(client);
            let mut rejected = tokio::net::TcpStream::connect(address).await.unwrap();
            rejected.write_all(&[0, 0, 0, 8, 0, 3, 0, 0]).await.unwrap();
            let (tag, rejection) =
                tokio::time::timeout(Duration::from_secs(10), frame(&mut rejected))
                    .await
                    .unwrap();
            shutdown.request();
            tokio::time::timeout(Duration::from_secs(10), async {
                while tokio::net::TcpStream::connect(address).await.is_ok() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let retained_after_shutdown = admission.try_acquire().is_err();
            let draining = !server.is_finished();
            control.resume.send(()).unwrap();
            let released = tokio::time::timeout(
                Duration::from_secs(10),
                Arc::clone(&admission).acquire_owned(),
            )
            .await
            .unwrap()
            .unwrap();
            control.completed.await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let rows = cassie
                .execute_sql(&setup, "SELECT id FROM lease_copy_rows", vec![])
                .unwrap();

            // Assert
            assert!(retained_before_disconnect);
            assert!(retained_after_shutdown);
            assert!(draining);
            assert_eq!(tag, b'E');
            assert!(rejection
                .split(|byte| *byte == 0)
                .any(|field| field == b"C53300"));
            assert_eq!(released.num_permits(), 1);
            assert_eq!(rows.rows(), &[vec![Value::Int64(2)]]);
        });
}

#[test]
fn should_accept_only_matching_cancel_through_the_overflow_lane() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let mut held = tokio::net::TcpStream::connect(address).await.unwrap();
            authenticate(&mut held, &config.password).await;
            let registration = cassie.runtime().register_pgwire_backend();
            let query = registration.begin_query();
            let mut packet = 16_u32.to_be_bytes().to_vec();
            packet.extend_from_slice(&80_877_102_u32.to_be_bytes());
            packet.extend_from_slice(&registration.process_id().to_be_bytes());
            let mut wrong = registration.secret_key().as_bytes().to_vec();
            wrong[0] ^= 1;

            // Act
            let mut bad = tokio::net::TcpStream::connect(address).await.unwrap();
            bad.write_all(&packet).await.unwrap();
            bad.write_all(&wrong).await.unwrap();
            let mut response = [0];
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(10), bad.read(&mut response))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
            let remained = !query.handle().is_canceled();
            let mut valid = tokio::net::TcpStream::connect(address).await.unwrap();
            valid.write_all(&packet).await.unwrap();
            valid
                .write_all(registration.secret_key().as_bytes())
                .await
                .unwrap();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(10), valid.read(&mut response))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );

            // Assert
            assert!(remained);
            assert!(query.handle().is_canceled());
            shutdown.request();
            server.await.unwrap().unwrap();
        });
}

async fn wait_for_released_pgwire_capacity(cassie: &Cassie) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while cassie
            .runtime()
            .snapshot()
            .pgwire
            .active_overflow_connections
            != 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while cassie.runtime().snapshot().pgwire.active_sessions != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn should_recover_pgwire_admission_after_pending_handshake_saturation() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 1;
            config.limits.pgwire_max_pending_handshakes = 1;
            config.limits.pgwire_max_overflow_connections = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let mut held = tokio::net::TcpStream::connect(address).await.unwrap();
            held.write_all(&8_u32.to_be_bytes()).await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while cassie
                    .runtime()
                    .snapshot()
                    .pgwire
                    .admission_events_total
                    .get("connection_admitted")
                    .copied()
                    .unwrap_or(0)
                    == 0
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let mut overflow = tokio::net::TcpStream::connect(address).await.unwrap();
            overflow.write_all(&8_u32.to_be_bytes()).await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while cassie
                    .runtime()
                    .snapshot()
                    .pgwire
                    .active_overflow_connections
                    != 1
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();

            // Act
            let mut closed = tokio::net::TcpStream::connect(address).await.unwrap();
            let mut byte = [0];
            let read = tokio::time::timeout(Duration::from_secs(10), closed.read(&mut byte))
                .await
                .unwrap();
            drop(overflow);
            drop(held);
            wait_for_released_pgwire_capacity(&cassie).await;
            let mut recovered = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(
                Duration::from_secs(10),
                authenticate(&mut recovered, &config.password),
            )
            .await
            .unwrap();

            // Assert
            assert!(matches!(read, Ok(0) | Err(_)));
            assert!(
                cassie
                    .runtime()
                    .snapshot()
                    .pgwire
                    .admission_events_total
                    .get("overflow_saturated")
                    .copied()
                    .unwrap_or(0)
                    > 0
            );
            shutdown.request();
            server.await.unwrap().unwrap();
        });
}

#[test]
fn should_hold_password_handshake_capacity_through_disconnect_cleanup() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                auth_user_attempts_per_minute: 1,
                auth_ip_attempts_per_minute: 1,
                ..CassieRuntimeConfig::default()
            };
            config.limits.max_password_auth_workers = 1;
            config.limits.pgwire_max_pending_handshakes = 2;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let control = super::super::blocking::cleanup_test_hooks::install(&cassie, false);
            let mut first = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(HANG_GUARD, submit_password(&mut first, &config.password))
                .await
                .unwrap();
            tokio::time::timeout(HANG_GUARD, control.entered)
                .await
                .unwrap()
                .unwrap();

            // Act
            drop(first);
            let (tag, rejection) = with_frozen_deadlines(async {
                let mut second = tokio::net::TcpStream::connect(address).await.unwrap();
                submit_password(&mut second, &config.password).await;
                let _ = wait_for_password_saturation(&cassie).await;
                // Advance past the documented wait and the timer's millisecond rounding.
                tokio::time::advance(PASSWORD_WORKER_ADMISSION_WAIT + Duration::from_millis(1))
                    .await;
                startup_result(&mut second).await
            })
            .await;
            let active_during_cleanup = cassie
                .runtime()
                .snapshot()
                .pgwire
                .active_password_auth_workers;
            control.resume.send(()).unwrap();
            control.completed.await.unwrap();
            tokio::time::timeout(Duration::from_secs(10), async {
                while cassie
                    .runtime()
                    .snapshot()
                    .pgwire
                    .active_password_auth_workers
                    != 0
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let mut recovered = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(
                Duration::from_secs(10),
                authenticate(&mut recovered, &config.password),
            )
            .await
            .unwrap();

            // Assert
            assert_eq!(tag, b'E');
            assert!(rejection
                .split(|byte| *byte == 0)
                .any(|field| field == b"C53300"));
            assert!(String::from_utf8_lossy(&rejection)
                .contains("password authentication capacity exhausted"));
            assert_eq!(active_during_cleanup, 1);
            shutdown.request();
            server.await.unwrap().unwrap();
        });
}

#[test]
fn should_authenticate_when_a_password_worker_frees_after_a_second() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 2;
            config.limits.pgwire_max_pending_handshakes = 2;
            config.limits.max_password_auth_workers = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let control = super::super::blocking::cleanup_test_hooks::install(&cassie, false);
            let mut first = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(HANG_GUARD, submit_password(&mut first, &config.password))
                .await
                .unwrap();
            let _ = tokio::time::timeout(HANG_GUARD, control.entered)
                .await
                .unwrap()
                .unwrap();

            // Act
            let (tag, body) = with_frozen_deadlines(async {
                let mut second = tokio::net::TcpStream::connect(address).await.unwrap();
                submit_password(&mut second, &config.password).await;
                wait_for_password_saturation(&cassie).await;
                tokio::time::advance(Duration::from_secs(1)).await;
                control.resume.send(()).unwrap();
                startup_result(&mut second).await
            })
            .await;
            drop(first);
            tokio::time::timeout(HANG_GUARD, control.completed)
                .await
                .unwrap()
                .unwrap();
            shutdown.request();
            tokio::time::timeout(HANG_GUARD, server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();

            // Assert
            assert_eq!(
                tag,
                b'Z',
                "password admission response {}",
                String::from_utf8_lossy(&body)
            );
        });
}

#[test]
fn should_queue_a_connection_for_a_handshake_slot_below_the_connection_cap() {
    // Arrange
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut config = CassieRuntimeConfig {
                password: uuid::Uuid::new_v4().to_string(),
                ..CassieRuntimeConfig::default()
            };
            config.limits.pgwire_max_connections = 2;
            config.limits.pgwire_max_pending_handshakes = 1;
            let cassie = Arc::new(Cassie::new_in_memory_with_config(config.clone()).unwrap());
            cassie.startup().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let shutdown = Arc::new(crate::shutdown::Shutdown::new());
            let server = tokio::spawn(crate::pgwire::server::run_with_listener_and_shutdown(
                listener,
                Arc::clone(&cassie),
                config.clone(),
                Arc::clone(&shutdown),
            ));
            let event = |name: &str| {
                cassie
                    .runtime()
                    .snapshot()
                    .pgwire
                    .admission_events_total
                    .get(name)
                    .copied()
                    .unwrap_or(0)
            };
            let mut held = tokio::net::TcpStream::connect(address).await.unwrap();
            held.write_all(&8_u32.to_be_bytes()).await.unwrap();
            tokio::time::timeout(HANG_GUARD, async {
                while event("connection_admitted") == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let mut queued = tokio::net::TcpStream::connect(address).await.unwrap();
            tokio::time::timeout(HANG_GUARD, async {
                while event("handshake_saturated") == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();

            // Act
            drop(held);
            tokio::time::timeout(HANG_GUARD, authenticate(&mut queued, &config.password))
                .await
                .unwrap();
            shutdown.request();
            tokio::time::timeout(HANG_GUARD, server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();

            // Assert
            assert_eq!(event("handshake_queued_admitted"), 1);
            assert_eq!(event("overflow_admitted"), 0);
        });
}
