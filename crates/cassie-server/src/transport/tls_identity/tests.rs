use super::ServerTls;
use cassie_runtime::CassieError;

type Loader = fn(
    Option<&str>,
    Option<&str>,
    Option<&str>,
    Option<&str>,
    u64,
) -> Result<Option<ServerTls>, CassieError>;

const LOADERS: [(&str, Loader); 2] = [
    ("pgwire", crate::pgwire::tls::load_server_config),
    ("REST", crate::rest::tls::load_server_config),
];

#[test]
fn should_use_the_process_provider_for_tls_builders() {
    // Arrange
    use rustls::crypto::CryptoProvider;
    use std::sync::Arc;

    // Act
    let server = super::server_config_builder();
    let client = super::client_config_builder();

    // Assert
    let installed = CryptoProvider::get_default().expect("process crypto provider");
    assert!(Arc::ptr_eq(server.crypto_provider(), installed));
    assert!(Arc::ptr_eq(client.crypto_provider(), installed));
}

#[test]
fn should_omit_retained_pem_from_tls_resolver_debug_output() {
    // Arrange
    let identity = identity();
    let certificate = format!("# synthetic-cert-sentinel\n{}", identity.cert.pem());
    let key = format!(
        "# synthetic-key-sentinel\n{}",
        identity.signing_key.serialize_pem()
    );

    for (transport, load) in LOADERS {
        // Act
        let config = load(None, None, Some(&certificate), Some(&key), 30_000)
            .expect("parse the test PEM identity")
            .expect("TLS enabled");
        let diagnostic = format!("{:#?}", config.config.cert_resolver);

        // Assert
        assert!(diagnostic.contains("ReloadingPemResolver"), "{transport}");
        assert!(!diagnostic.contains("synthetic-"), "{transport}");
        assert!(!diagnostic.contains("BEGIN PRIVATE KEY"), "{transport}");
    }
}

#[test]
fn should_omit_malformed_pem_input_from_tls_startup_errors() {
    // Arrange
    const SENTINEL: &str = "synthetic-parse-sentinel";
    let encoded = format!("{:?}", SENTINEL.as_bytes());
    let encoded = encoded.trim_matches(['[', ']']);
    let identity = identity();
    let certificate = identity.cert.pem();
    let key = identity.signing_key.serialize_pem();
    let path = std::env::temp_dir().join(format!("cassie-tls-redaction-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path).expect("own the TLS fixture directory");
    let certificate_path = path.join("cert.pem");
    let key_path = path.join("key.pem");
    let file_certificate = certificate_path.to_str();
    let file_key = key_path.to_str();
    let cases = [
        (
            format!("-----BEGIN {SENTINEL}\n"),
            "malformed PEM section header",
        ),
        (
            format!("-----BEGIN {SENTINEL}-----\n"),
            "missing PEM section end marker",
        ),
    ];

    for (invalid, reason) in &cases {
        for (transport, load) in LOADERS {
            // Act
            let inline_cert_error =
                load(None, None, Some(invalid), Some(&key), 30_000).unwrap_err();
            let inline_key_error =
                load(None, None, Some(&certificate), Some(invalid), 30_000).unwrap_err();
            std::fs::write(&certificate_path, invalid).unwrap();
            std::fs::write(&key_path, &key).unwrap();
            let file_cert_error = load(file_certificate, file_key, None, None, 30_000).unwrap_err();
            std::fs::write(&certificate_path, &certificate).unwrap();
            std::fs::write(&key_path, invalid).unwrap();
            let file_key_error = load(file_certificate, file_key, None, None, 30_000).unwrap_err();

            // Assert
            assert!(!file_cert_error
                .to_string()
                .contains(file_certificate.unwrap()));
            assert!(!file_key_error.to_string().contains(file_key.unwrap()));
            for (part, error) in [
                ("certificate", inline_cert_error),
                ("private key", inline_key_error),
                ("certificate", file_cert_error),
                ("private key", file_key_error),
            ] {
                let diagnostic = error.to_string();
                assert!(
                    !diagnostic.contains(SENTINEL),
                    "{transport} {part} exposed plaintext"
                );
                assert!(
                    !diagnostic.contains(encoded),
                    "{transport} {part} exposed input bytes"
                );
                assert!(diagnostic.contains(transport) && diagnostic.contains(part));
                assert!(diagnostic.contains(*reason));
            }
        }
    }
    std::fs::remove_dir_all(path).expect("remove the TLS redaction fixture");
}

#[test]
fn should_omit_tls_file_setting_values_from_startup_errors() {
    // Arrange
    const SENTINEL: &str = "synthetic-contents-in-path-setting";
    let path =
        std::env::temp_dir().join(format!("cassie-tls-file-source-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path).expect("own the TLS file source fixture directory");
    let certificate = path.join("cert.pem");
    std::fs::write(&certificate, identity().cert.pem()).unwrap();
    let misplaced = path.join(format!(
        "-----BEGIN PRIVATE KEY-----\n{SENTINEL}\n-----END PRIVATE KEY-----"
    ));

    for (transport, load) in LOADERS {
        // Act
        let certificate_error = load(misplaced.to_str(), misplaced.to_str(), None, None, 30_000)
            .expect_err("misplaced certificate settings must fail closed");
        let key_error = load(certificate.to_str(), misplaced.to_str(), None, None, 30_000)
            .expect_err("misplaced key settings must fail closed");

        // Assert
        for (error, setting) in [(certificate_error, "CERT_FILE"), (key_error, "KEY_FILE")] {
            let diagnostic = error.to_string();
            assert!(!diagnostic.contains(SENTINEL), "{transport}");
            assert!(!diagnostic.contains("BEGIN PRIVATE KEY"), "{transport}");
            assert!(diagnostic.contains(&format!(
                "CASSIE_{}_TLS_{setting}",
                transport.to_ascii_uppercase()
            )));
        }
    }
    std::fs::remove_dir_all(path).expect("remove the TLS file source fixture");
}

#[test]
fn should_reject_malformed_intermediate_certificates_at_tls_startup() {
    // Arrange
    let identity = identity();
    let certificate = format!(
        "{}-----BEGIN CERTIFICATE-----\nAA==\n-----END CERTIFICATE-----\n",
        identity.cert.pem()
    );
    let key = identity.signing_key.serialize_pem();
    let path = std::env::temp_dir().join(format!("cassie-tls-chain-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path).expect("own the TLS chain fixture directory");
    let certificate_path = path.join("cert.pem");
    let key_path = path.join("key.pem");
    std::fs::write(&certificate_path, &certificate).unwrap();
    std::fs::write(&key_path, &key).unwrap();

    for (transport, load) in LOADERS {
        // Act
        let pem_error = load(None, None, Some(&certificate), Some(&key), 30_000).unwrap_err();
        let file_error = load(
            certificate_path.to_str(),
            key_path.to_str(),
            None,
            None,
            30_000,
        )
        .unwrap_err();

        // Assert
        for error in [pem_error, file_error] {
            let diagnostic = error.to_string();
            assert!(diagnostic.contains(transport));
            assert!(diagnostic.contains("certificate chain contains invalid DER"));
        }
    }
    std::fs::remove_dir_all(path).expect("remove the TLS chain fixture");
}

fn identity() -> rcgen::CertifiedKey<rcgen::KeyPair> {
    rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("certificate fixture")
}
