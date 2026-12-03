use std::future::{poll_fn, Future};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

use super::{ActiveIdentity, ExpiryObserver, CHECK_PERIOD};
use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::shutdown::Shutdown;
use crate::transport::tls_identity::{stage_identity, ValidatedIdentity};

#[test]
fn should_report_the_served_leaf_expiry_from_bound_tls_listeners() {
    // Arrange
    let certificate = fixed_identity("2020-02-03T04:05:06Z");
    let cert = certificate.cert.pem();
    let key = certificate.signing_key.serialize_pem();
    let config = CassieRuntimeConfig {
        password: "test password".to_owned(),
        pgwire_tls_cert_pem: Some(cert.clone()),
        pgwire_tls_key_pem: Some(key.clone()),
        rest_tls_cert_pem: Some(cert),
        rest_tls_key_pem: Some(key),
        ..CassieRuntimeConfig::default()
    };

    // Act
    let diagnostics = capture(|| {
        runtime().block_on(async {
            for pgwire in [true, false] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let shutdown = Arc::new(Shutdown::new());
                let cassie = Cassie::new_in_memory_with_config(config.clone()).unwrap();
                let server = async {
                    if pgwire {
                        crate::pgwire::server::run_with_listener_and_shutdown(
                            listener,
                            Arc::new(cassie),
                            config.clone(),
                            Arc::clone(&shutdown),
                        )
                        .await
                    } else {
                        crate::rest::router::run_with_listener_and_shutdown(
                            listener,
                            cassie,
                            Arc::clone(&shutdown),
                        )
                        .await
                    }
                };
                tokio::pin!(server);
                poll_fn(|cx| {
                    assert!(server.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                shutdown.request();
                tokio::time::timeout(std::time::Duration::from_secs(10), server)
                    .await
                    .expect("bound TLS listener stopped")
                    .unwrap();
            }
        });
    });

    // Assert
    for protocol in ["pgwire", "rest"] {
        let matching: Vec<_> = diagnostics
            .lines()
            .filter(|line| {
                line.contains(&format!("protocol={protocol}"))
                    && line.contains("expires_at=2020-02-03T04:05:06Z")
            })
            .collect();
        assert_eq!(matching.len(), 2, "{diagnostics}");
        assert!(matching.iter().any(|line| line.contains("change=startup")));
        assert!(matching.iter().any(|line| line.contains("status=expired")));
    }
    assert!(!diagnostics.contains("BEGIN PRIVATE KEY"));
    assert!(!diagnostics.contains("BEGIN CERTIFICATE"));
}

#[test]
fn should_report_idle_tls_expiry_until_listener_drop() {
    // Arrange
    let expiry = date("2040-03-01T00:00:00Z");
    let identity = fixed_identity("2040-03-01T00:00:00Z");
    let active = Arc::new(ActiveIdentity::new("pgwire", staged(&identity)));

    // Act
    let diagnostics = capture(|| {
        runtime().block_on(async {
            tokio::time::pause();
            let mut observer =
                ExpiryObserver::observe(Arc::clone(&active), expiry - Duration::days(31));
            {
                let check = observer.tick(|| expiry - Duration::days(30));
                tokio::pin!(check);
                poll_fn(|cx| {
                    assert!(check.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                tokio::time::advance(CHECK_PERIOD).await;
                tokio::time::timeout(CHECK_PERIOD, check).await.unwrap();
            }
            tokio::time::advance(CHECK_PERIOD).await;
            tokio::time::timeout(CHECK_PERIOD, observer.tick(|| expiry))
                .await
                .unwrap();
            tokio::time::advance(CHECK_PERIOD).await;
            tokio::time::timeout(CHECK_PERIOD, observer.tick(|| expiry + Duration::days(1)))
                .await
                .unwrap();
            drop(observer);
            active.install(
                staged(&fixed_identity("2040-04-01T00:00:00Z")),
                expiry + Duration::days(60),
            );
        });
    });

    // Assert
    assert_eq!(
        diagnostics.matches("change=startup").count(),
        1,
        "{diagnostics}"
    );
    assert_eq!(
        diagnostics.matches("status=expiring").count(),
        1,
        "{diagnostics}"
    );
    assert_eq!(
        diagnostics.matches("status=expired").count(),
        1,
        "{diagnostics}"
    );
    assert!(!diagnostics.contains("2040-04-01"), "{diagnostics}");
}

#[test]
fn should_report_tls_leaf_expiry_only_for_a_different_active_chain() {
    // Arrange
    let initial = fixed_identity("2040-03-01T00:00:00Z");
    let replacement = fixed_identity("2040-04-01T00:00:00Z");
    let now = date("2040-01-01T00:00:00Z");
    let active = Arc::new(ActiveIdentity::new("rest", staged(&initial)));

    // Act
    let diagnostics = capture(|| {
        runtime().block_on(async {
            let _observer = ExpiryObserver::observe(Arc::clone(&active), now);
            active.install(staged(&initial), now);
            active.install(staged(&replacement), now);
            active.install(staged(&replacement), now);
        });
    });

    // Assert
    assert_eq!(
        diagnostics.matches("change=startup").count(),
        1,
        "{diagnostics}"
    );
    assert_eq!(
        diagnostics.matches("change=replacement").count(),
        1,
        "{diagnostics}"
    );
    assert!(
        diagnostics.lines().any(|line| {
            line.contains("change=replacement") && line.contains("expires_at=2040-04-01T00:00:00Z")
        }),
        "{diagnostics}"
    );
    assert_eq!(
        active.key().cert[0].as_ref(),
        replacement.cert.der().as_ref()
    );
}

#[test]
fn should_leave_plaintext_without_an_expiry_schedule() {
    // Arrange
    let now = date("2040-01-01T00:00:00Z");

    // Act
    let diagnostics = capture(|| {
        runtime().block_on(async {
            let (tls, mut observer) = ExpiryObserver::start(None, now);
            assert!(tls.is_none());
            let check = observer.tick(|| panic!("plaintext has no expiry to check"));
            tokio::pin!(check);
            poll_fn(|cx| {
                assert!(check.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        });
    });

    // Assert
    assert!(diagnostics.is_empty(), "{diagnostics}");
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn date(value: &str) -> OffsetDateTime {
    OffsetDateTime::parse(value, &Rfc3339).unwrap()
}

fn fixed_identity(expiry: &str) -> rcgen::CertifiedKey<rcgen::KeyPair> {
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    params.not_after = date(expiry);
    params.not_before = params.not_after - Duration::days(90);
    let signing_key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&signing_key).unwrap();
    rcgen::CertifiedKey { cert, signing_key }
}

fn staged(identity: &rcgen::CertifiedKey<rcgen::KeyPair>) -> ValidatedIdentity {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        identity.signing_key.serialize_der(),
    ));
    stage_identity(vec![identity.cert.der().clone()], &key).unwrap()
}

struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl Write for CaptureWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn capture(run: impl FnOnce()) -> String {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&bytes);
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || CaptureWriter(Arc::clone(&captured)))
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let captured = bytes.lock().unwrap().clone();
    String::from_utf8(captured).unwrap()
}
