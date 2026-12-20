use std::path::PathBuf;
use std::sync::Arc;

use rustls::client::Resumption;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::support_temp_dirs::IsolatedDataDir;

pub(crate) struct TlsIdentityFiles {
    _directory: IsolatedDataDir,
    pub(crate) certificate: PathBuf,
    pub(crate) key: PathBuf,
}

impl TlsIdentityFiles {
    pub(crate) fn new(label: &str, identity: &rcgen::CertifiedKey<rcgen::KeyPair>) -> Self {
        let directory = IsolatedDataDir::new(label);
        std::fs::create_dir(directory.path()).expect("create TLS fixture directory");
        let files = Self {
            certificate: directory.path().join("cert.pem"),
            key: directory.path().join("key.pem"),
            _directory: directory,
        };
        files.install(identity);
        files
    }

    pub(crate) fn install(&self, identity: &rcgen::CertifiedKey<rcgen::KeyPair>) {
        std::fs::write(&self.certificate, identity.cert.pem()).expect("write test certificate");
        std::fs::write(&self.key, identity.signing_key.serialize_pem()).expect("write test key");
    }
}

pub(crate) fn generate_tls_identity() -> rcgen::CertifiedKey<rcgen::KeyPair> {
    rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("TLS identity")
}

pub(crate) async fn connect_with_expected_leaf(
    socket: TcpStream,
    expected: CertificateDer<'static>,
) -> TlsStream<TcpStream> {
    let mut roots = RootCertStore::empty();
    roots.add(expected.clone()).expect("test root certificate");
    if CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
    let provider = CryptoProvider::get_default().expect("process TLS crypto provider");
    let mut config = ClientConfig::builder_with_provider(Arc::clone(provider))
        .with_safe_default_protocol_versions()
        .expect("process TLS provider supports safe default protocols")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.resumption = Resumption::disabled();
    let stream = TlsConnector::from(Arc::new(config))
        .connect(
            ServerName::try_from("localhost").expect("server name"),
            socket,
        )
        .await
        .expect("fresh TLS handshake");
    let leaf = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .expect("server leaf certificate");
    assert_eq!(leaf, &expected);
    stream
}
