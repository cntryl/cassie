use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Mutex;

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

use super::{AcmError, AcmSource, Client, Region};

const ARN: &str =
    "arn:aws:acm:us-west-2:123456789012:certificate/12345678-1234-1234-1234-123456789012";

#[test]
fn should_load_then_replace_the_validated_acm_identity() {
    // Arrange
    let first = Identity::new(2040);
    let replacement = Identity::new(2041);
    let first_certificate = first.certificate.clone();
    let replacement_certificate = replacement.certificate.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (source, requests, server) = offline_source([
            Reply::Reject,
            Reply::Export(first),
            Reply::Plaintext(Identity::new(2042)),
            Reply::Export(replacement),
        ])
        .await;

        // Act
        let rejected = source.export().await;
        let active = std::sync::Arc::new(super::super::ActiveIdentity::new(
            "pgwire",
            source.export().await.unwrap(),
        ));
        let _observer = super::super::ExpiryObserver::observe(
            std::sync::Arc::clone(&active),
            rcgen::date_time_ymd(2039, 1, 1),
        );
        let first_key = active.key();
        let first_expiry = active.expires_at();
        let failed_refresh = source.refresh(&active).await;
        let after_failure = active.key();
        let expiry_after_failure = active.expires_at();
        source.refresh(&active).await.unwrap();
        let final_key = active.key();
        let final_expiry = active.expires_at();
        server.abort();

        // Assert
        assert!(matches!(rejected, Err(AcmError::Export)));
        assert!(matches!(failed_refresh, Err(AcmError::EncryptedKey)));
        assert!(std::sync::Arc::ptr_eq(&first_key, &after_failure));
        assert_eq!(expiry_after_failure, first_expiry);
        assert_eq!(first_key.cert[0], first_certificate);
        assert_eq!(final_key.cert[0], replacement_certificate);
        assert_eq!(final_expiry, rcgen::date_time_ymd(2041, 1, 1));
        assert!(final_key.cert.len() > 1);
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests.iter().all(|request| request.len() == 64));
        assert_eq!(
            requests
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            requests.len()
        );
    });
}

struct Identity {
    certificate: rustls::pki_types::CertificateDer<'static>,
    certificate_pem: String,
    chain_pem: String,
    key: KeyPair,
}

impl Identity {
    fn new(expiry_year: i32) -> Self {
        let root_key = KeyPair::generate().unwrap();
        let mut root = CertificateParams::new(vec!["issuer.invalid".to_owned()]).unwrap();
        root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let root_certificate = root.self_signed(&root_key).unwrap();
        let issuer = rcgen::Issuer::new(root, root_key);
        let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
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

enum Reply {
    Reject,
    Export(Identity),
    Plaintext(Identity),
}

type Requests = std::sync::Arc<Mutex<Vec<Vec<u8>>>>;

async fn offline_source(
    replies: impl IntoIterator<Item = Reply>,
) -> (AcmSource, Requests, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let requests: Requests = std::sync::Arc::default();
    let saved_requests = std::sync::Arc::clone(&requests);
    let replies = std::sync::Arc::new(Mutex::new(replies.into_iter().collect::<VecDeque<_>>()));
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let replies = std::sync::Arc::clone(&replies);
            let requests = std::sync::Arc::clone(&saved_requests);
            let service = service_fn(move |request| {
                handle_request(
                    request,
                    std::sync::Arc::clone(&replies),
                    std::sync::Arc::clone(&requests),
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
        },
        requests,
        server,
    )
}

async fn handle_request(
    request: Request<hyper::body::Incoming>,
    replies: std::sync::Arc<Mutex<VecDeque<Reply>>>,
    requests: Requests,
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
    let (status, payload) = match replies.lock().unwrap().pop_front().unwrap() {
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
    };
    requests.lock().unwrap().push(passphrase);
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
