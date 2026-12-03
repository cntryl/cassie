use std::collections::VecDeque;
use std::convert::Infallible;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_sdk_acm::config::{retry::RetryConfig, BehaviorVersion, Credentials};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use pkcs8::der::{asn1::OctetStringRef, pem::LineEnding};
use pkcs8::pkcs5::pbes2::{EncryptionScheme, Parameters, Pbkdf2Params, Pbkdf2Prf};
use pkcs8::{EncryptedPrivateKeyInfoRef, SecretDocument};
use rcgen::{CertificateParams, KeyPair};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use super::{
    validate_export, AcmError, AcmSource, BlockingValidation, Client, ExportCertificateOutput,
    Region, MAX_CERTIFICATE_BYTES, MAX_CHAIN_BYTES, MAX_ENCRYPTED_KEY_BYTES,
};
use crate::transport::tls_identity::ExpiryObserver;

const ARN: &str =
    "arn:aws:acm:us-west-2:123456789012:certificate/12345678-1234-1234-1234-123456789012";

#[test]
fn should_refresh_the_acm_identity_while_the_listener_is_idle() {
    // Arrange
    let first = Identity::new(2040);
    let replacement = Identity::new(2041);
    let first_certificate = first.certificate.clone();
    let replacement_certificate = replacement.certificate.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let traces = Arc::new(Mutex::new(Vec::new()));
    let capture = Arc::clone(&traces);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || CaptureWriter(Arc::clone(&capture)))
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    runtime.block_on(async {
        let (release_replacement, replacement_response) = oneshot::channel();
        let (release_late, late_response) = oneshot::channel();
        let (source, mut fixture) = offline_source([
            Reply::Reject,
            Reply::Export(first),
            Reply::Plaintext(Identity::new(2042)),
            Reply::Export(Identity::new(2038)),
            Reply::Hold(replacement, replacement_response),
            Reply::Hold(Identity::new(2043), late_response),
        ])
        .await;

        // Act
        tracing::trace!("ACM test caller trace before export");
        let rejected = source
            .clone()
            .load("pgwire", Duration::from_millis(1))
            .await;
        let tls = source
            .load("pgwire", Duration::from_millis(1))
            .await
            .unwrap();
        let active = tls.active_for_test();
        let (_config, observer) = ExpiryObserver::start(Some(tls), fixture_now());
        let task = observer.refresh_for_test();
        let first_key = active.key();
        let first_expiry = active.expires_at();
        for _ in 0..5 {
            fixture.await_request().await;
        }
        // The refresh loop is serial. The next request proves that the
        // rejected exports finished before the replacement is released.
        let after_failure = active.key();
        let expiry_after_failure = active.expires_at();
        release_replacement.send(()).unwrap();
        fixture.await_request().await;
        let final_key = active.key();
        let final_expiry = active.expires_at();
        drop(observer);
        release_late.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !task.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("listener-owned ACM refresh task finished");
        tracing::trace!("ACM test caller trace after export");

        // Assert
        assert!(matches!(rejected, Err(AcmError::Export)));
        assert!(Arc::ptr_eq(&first_key, &after_failure));
        assert_eq!(expiry_after_failure, first_expiry);
        assert_eq!(first_key.cert[0], first_certificate);
        assert_eq!(final_key.cert[0], replacement_certificate);
        assert_eq!(final_expiry, rcgen::date_time_ymd(2041, 1, 1));
        assert!(final_key.cert.len() > 1);
        assert!(Arc::ptr_eq(&active.key(), &final_key));
        assert_eq!(active.expires_at(), final_expiry);
        assert!(fixture.arrived.try_recv().is_err());
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 6);
        assert_safe_diagnostics(&traces.lock().unwrap(), &requests);
    });
}

#[test]
fn should_apply_the_managed_leaf_validity_window_at_startup() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (source, _fixture) = offline_source([
            Reply::Export(Identity::with_window(2038, 2039)),
            Reply::Export(Identity::with_window(2040, 2041)),
            Reply::Export(Identity::with_window(2039, 2040)),
        ])
        .await;
        let interval = Duration::from_secs(30);

        // Act
        let expired_at_now = source.clone().load("rest", interval).await;
        let future = source.clone().load("rest", interval).await;
        let starts_at_now = source.load("rest", interval).await;

        // Assert
        assert!(matches!(expired_at_now, Err(AcmError::Validity)));
        assert!(matches!(future, Err(AcmError::Validity)));
        assert!(starts_at_now.is_ok());
    });
}

#[test]
fn should_reject_oversized_acm_export_members_before_decoding() {
    // Arrange
    let cases = [
        ExportCertificateOutput::builder()
            .certificate("x".repeat(MAX_CERTIFICATE_BYTES + 1))
            .certificate_chain("x")
            .private_key("x")
            .build(),
        ExportCertificateOutput::builder()
            .certificate("x")
            .certificate_chain("x".repeat(MAX_CHAIN_BYTES + 1))
            .private_key("x")
            .build(),
        ExportCertificateOutput::builder()
            .certificate("x")
            .certificate_chain("x")
            .private_key("x".repeat(MAX_ENCRYPTED_KEY_BYTES + 1))
            .build(),
    ];

    for export in cases {
        // Act
        let result = validate_export(&export, b"synthetic-passphrase");

        // Assert
        assert!(matches!(result, Err(AcmError::ResponseLimit)));
    }
}

#[test]
fn should_abort_queued_acm_validation_on_drop() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (entered, started) = oneshot::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let held = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        started.await.unwrap();
        let ran = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&ran);
        let validation = BlockingValidation(tokio::task::spawn_blocking(move || {
            observed.store(true, Ordering::Relaxed);
        }));

        // Act
        drop(validation);
        release.send(()).unwrap();
        held.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();

        // Assert
        assert!(!ran.load(Ordering::Relaxed));
    });
}

fn assert_safe_diagnostics(traces: &[u8], requests: &[Vec<u8>]) {
    assert!(requests.iter().all(|request| request.len() == 64));
    assert_eq!(
        requests
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        requests.len(),
    );
    let diagnostics = std::str::from_utf8(traces).unwrap();
    assert!(diagnostics.contains("ACM test caller trace before export"));
    assert!(diagnostics.contains("ACM test caller trace after export"));
    assert!(diagnostics.contains("ACM export private key is missing or cannot be decrypted"));
    assert!(diagnostics.contains("ACM export leaf certificate is outside its UTC validity window"));
    assert!(!diagnostics.contains("-----BEGIN CERTIFICATE-----"));
    assert!(!diagnostics.contains("-----BEGIN PRIVATE KEY-----"));
    assert!(!diagnostics.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----"));
    assert!(!diagnostics.contains("synthetic-secret"));
    assert!(!diagnostics.contains(ARN));
    for passphrase in requests {
        assert!(!diagnostics.contains(std::str::from_utf8(passphrase).unwrap()));
        assert!(!diagnostics.contains(&STANDARD.encode(passphrase)));
    }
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

struct Identity {
    certificate: rustls::pki_types::CertificateDer<'static>,
    certificate_pem: String,
    chain_pem: String,
    key: KeyPair,
}

impl Identity {
    fn new(expiry_year: i32) -> Self {
        Self::with_window(1975, expiry_year)
    }

    fn with_window(start_year: i32, expiry_year: i32) -> Self {
        let root_key = KeyPair::generate().unwrap();
        let mut root = CertificateParams::new(vec!["issuer.invalid".to_owned()]).unwrap();
        root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let root_certificate = root.self_signed(&root_key).unwrap();
        let issuer = rcgen::Issuer::new(root, root_key);
        let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        params.not_before = rcgen::date_time_ymd(start_year, 1, 1);
        params.not_after = rcgen::date_time_ymd(expiry_year, 1, 1);
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &issuer).unwrap();
        Self {
            certificate: certificate.der().clone(),
            certificate_pem: certificate.pem(),
            chain_pem: root_certificate.pem(),
            key,
        }
    }

    fn reply(&self, private_key: &str) -> Value {
        json!({
            "Certificate": self.certificate_pem,
            "CertificateChain": self.chain_pem,
            "PrivateKey": private_key,
        })
    }
}

fn fixture_now() -> time::OffsetDateTime {
    rcgen::date_time_ymd(2039, 1, 1)
}

enum Reply {
    Reject,
    Export(Identity),
    Plaintext(Identity),
    Hold(Identity, oneshot::Receiver<()>),
}

type Requests = Arc<Mutex<Vec<Vec<u8>>>>;

struct Fixture {
    requests: Requests,
    arrived: mpsc::UnboundedReceiver<()>,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn await_request(&mut self) {
        tokio::time::timeout(Duration::from_secs(3), self.arrived.recv())
            .await
            .expect("loopback ACM request arrived")
            .expect("fixture is active");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn offline_source(replies: impl IntoIterator<Item = Reply>) -> (AcmSource, Fixture) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests: Requests = Arc::default();
    let saved_requests = Arc::clone(&requests);
    let replies = Arc::new(Mutex::new(replies.into_iter().collect::<VecDeque<_>>()));
    let (notify, arrived) = mpsc::unbounded_channel();
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let replies = Arc::clone(&replies);
            let requests = Arc::clone(&saved_requests);
            let notify = notify.clone();
            let service = service_fn(move |request| {
                handle_request(
                    request,
                    Arc::clone(&replies),
                    Arc::clone(&requests),
                    notify.clone(),
                )
            });
            tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(socket), service));
        }
    });
    let client = Client::from_conf(
        aws_sdk_acm::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-west-2"))
            .credentials_provider(Credentials::new(
                "synthetic-access",
                "synthetic-secret",
                None,
                None,
                "loopback-test",
            ))
            .endpoint_url(endpoint)
            .retry_config(RetryConfig::disabled())
            .build(),
    );
    (
        AcmSource {
            client,
            arn: ARN.to_owned(),
            clock: fixture_now,
        },
        Fixture {
            requests,
            arrived,
            server,
        },
    )
}

async fn handle_request(
    request: Request<hyper::body::Incoming>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Requests,
    notify: mpsc::UnboundedSender<()>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    assert_eq!(
        request.headers()["x-amz-target"],
        "CertificateManager.ExportCertificate"
    );
    assert!(request.headers()["authorization"]
        .to_str()
        .unwrap()
        .contains("/us-west-2/acm/aws4_request"));
    let bytes = request.into_body().collect().await.unwrap().to_bytes();
    let request: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(request["CertificateArn"], ARN);
    let passphrase = STANDARD
        .decode(request["Passphrase"].as_str().unwrap())
        .unwrap();
    let reply = replies.lock().unwrap().pop_front().unwrap();
    requests.lock().unwrap().push(passphrase.clone());
    notify.send(()).unwrap();
    let (status, payload) = match reply {
        Reply::Reject => (
            StatusCode::BAD_REQUEST,
            json!({"__type": "ResourceNotFoundException"}),
        ),
        Reply::Export(identity) => (
            StatusCode::OK,
            identity.reply(&encrypt_aws_fixture(&identity.key, &passphrase)),
        ),
        Reply::Plaintext(identity) => (
            StatusCode::OK,
            identity.reply(&identity.key.serialize_pem()),
        ),
        Reply::Hold(identity, release) => {
            release.await.unwrap();
            (
                StatusCode::OK,
                identity.reply(&encrypt_aws_fixture(&identity.key, &passphrase)),
            )
        }
    };
    Ok(Response::builder()
        .status(status)
        .header("content-type", "application/x-amz-json-1.1")
        .body(Full::new(Bytes::from(payload.to_string())))
        .unwrap())
}

fn encrypt_aws_fixture(key: &KeyPair, passphrase: &[u8]) -> String {
    let mut kdf = Pbkdf2Params::hmac_sha256(2048, b"saltdata").unwrap();
    // The encoder omits this default PRF in the PBES2 DER used by AWS's example.
    kdf.prf = Pbkdf2Prf::HmacWithSha1;
    let params = Parameters {
        kdf: kdf.into(),
        encryption: EncryptionScheme::Aes256Cbc { iv: [7; 16] },
    };
    let encrypted = params.encrypt(passphrase, &key.serialize_der()).unwrap();
    let document = SecretDocument::try_from(EncryptedPrivateKeyInfoRef {
        encryption_algorithm: params.into(),
        encrypted_data: OctetStringRef::new(&encrypted).unwrap(),
    })
    .unwrap();
    document
        .to_pem("ENCRYPTED PRIVATE KEY", LineEnding::LF)
        .unwrap()
        .to_string()
}
