use std::net::SocketAddr;

use super::{CassieRuntimeConfig, CassieRuntimeConfigError};

const PGWIRE_ACM_ARN: &str = "CASSIE_PGWIRE_TLS_ACM_CERT_ARN";
const REST_ACM_ARN: &str = "CASSIE_REST_TLS_ACM_CERT_ARN";

pub(super) fn validate_transport_tls_policy(
    config: &CassieRuntimeConfig,
) -> Result<(), CassieRuntimeConfigError> {
    validate_pgwire_tls_source(config)?;
    validate_rest_source(config)?;
    let pgwire_address = config.pgwire_listen.parse::<SocketAddr>().map_err(|_| {
        CassieRuntimeConfigError::InvalidPgwireListener {
            listener: config.pgwire_listen.clone(),
        }
    })?;
    let rest_address = config.rest_listen.parse::<SocketAddr>().map_err(|_| {
        CassieRuntimeConfigError::InvalidRestListener {
            listener: config.rest_listen.clone(),
        }
    })?;
    if !config.allow_insecure_non_loopback_listen {
        require_tls_for_address(pgwire_address, pgwire_tls_configured(config), |listener| {
            CassieRuntimeConfigError::PgwireTlsRequired { listener }
        })?;
    }
    validate_rest_listener_transport(
        config.rest_tls_cert_file.as_deref(),
        config.rest_tls_key_file.as_deref(),
        config.rest_tls_cert_pem.as_deref(),
        config.rest_tls_key_pem.as_deref(),
        config.rest_tls_acm_cert_arn.as_deref(),
        config.allow_insecure_non_loopback_listen || config.rest_external_https,
        rest_address,
    )
}

#[doc(hidden)]
pub fn validate_pgwire_listener_transport(
    config: &CassieRuntimeConfig,
    listener: SocketAddr,
) -> Result<(), CassieRuntimeConfigError> {
    validate_pgwire_tls_source(config)?;
    if config.allow_insecure_non_loopback_listen {
        return Ok(());
    }
    require_tls_for_address(listener, pgwire_tls_configured(config), |listener| {
        CassieRuntimeConfigError::PgwireTlsRequired { listener }
    })
}

#[doc(hidden)]
pub fn validate_rest_listener_transport(
    certificate: Option<&str>,
    key: Option<&str>,
    certificate_pem: Option<&str>,
    key_pem: Option<&str>,
    acm_cert_arn: Option<&str>,
    allow_plain_http: bool,
    listener: SocketAddr,
) -> Result<(), CassieRuntimeConfigError> {
    let file_source = certificate.is_some() || key.is_some();
    let pem_source = certificate_pem.is_some() || key_pem.is_some();
    validate_acm_source(acm_cert_arn, file_source || pem_source, REST_ACM_ARN)?;
    if file_source && pem_source {
        return Err(CassieRuntimeConfigError::RestTlsPair);
    }
    validate_pair(certificate, key, CassieRuntimeConfigError::RestTlsPair)?;
    validate_pair(
        certificate_pem,
        key_pem,
        CassieRuntimeConfigError::RestTlsPair,
    )?;
    if allow_plain_http {
        return Ok(());
    }
    require_tls_for_address(
        listener,
        certificate.is_some() || certificate_pem.is_some() || acm_cert_arn.is_some(),
        |listener| CassieRuntimeConfigError::RestTlsRequired { listener },
    )
}

fn validate_pair<T: ?Sized>(
    certificate: Option<&T>,
    key: Option<&T>,
    error: CassieRuntimeConfigError,
) -> Result<(), CassieRuntimeConfigError> {
    if certificate.is_some() == key.is_some() {
        Ok(())
    } else {
        Err(error)
    }
}

fn pgwire_tls_configured(config: &CassieRuntimeConfig) -> bool {
    config.pgwire_tls_cert_file.is_some()
        || config.pgwire_tls_cert_pem.is_some()
        || config.pgwire_tls_acm_cert_arn.is_some()
}

/// # Errors
///
/// Returns a source configuration error if the pgwire identity settings conflict.
#[doc(hidden)]
pub fn validate_pgwire_tls_source(
    config: &CassieRuntimeConfig,
) -> Result<(), CassieRuntimeConfigError> {
    let file_source = config.pgwire_tls_cert_file.is_some() || config.pgwire_tls_key_file.is_some();
    let pem_source = config.pgwire_tls_cert_pem.is_some() || config.pgwire_tls_key_pem.is_some();
    validate_acm_source(
        config.pgwire_tls_acm_cert_arn.as_deref(),
        file_source || pem_source,
        PGWIRE_ACM_ARN,
    )?;
    if file_source && pem_source {
        return Err(CassieRuntimeConfigError::PgwireTlsPair);
    }
    validate_pair(
        config.pgwire_tls_cert_file.as_ref(),
        config.pgwire_tls_key_file.as_ref(),
        CassieRuntimeConfigError::PgwireTlsPair,
    )?;
    validate_pair(
        config.pgwire_tls_cert_pem.as_ref(),
        config.pgwire_tls_key_pem.as_ref(),
        CassieRuntimeConfigError::PgwireTlsPair,
    )
}

fn validate_rest_source(config: &CassieRuntimeConfig) -> Result<(), CassieRuntimeConfigError> {
    let file_source = config.rest_tls_cert_file.is_some() || config.rest_tls_key_file.is_some();
    let pem_source = config.rest_tls_cert_pem.is_some() || config.rest_tls_key_pem.is_some();
    validate_acm_source(
        config.rest_tls_acm_cert_arn.as_deref(),
        file_source || pem_source,
        REST_ACM_ARN,
    )?;
    if file_source && pem_source {
        return Err(CassieRuntimeConfigError::RestTlsPair);
    }
    validate_pair(
        config.rest_tls_cert_file.as_ref(),
        config.rest_tls_key_file.as_ref(),
        CassieRuntimeConfigError::RestTlsPair,
    )?;
    validate_pair(
        config.rest_tls_cert_pem.as_ref(),
        config.rest_tls_key_pem.as_ref(),
        CassieRuntimeConfigError::RestTlsPair,
    )
}

fn validate_acm_source(
    arn: Option<&str>,
    another_source: bool,
    key: &'static str,
) -> Result<(), CassieRuntimeConfigError> {
    let Some(arn) = arn else {
        return Ok(());
    };
    if another_source {
        return Err(CassieRuntimeConfigError::ConflictingTlsAcmSource { key });
    }
    if acm_certificate_region(arn).is_none() {
        return Err(CassieRuntimeConfigError::InvalidTlsAcmArn { key });
    }
    Ok(())
}

#[doc(hidden)]
#[must_use]
pub fn acm_certificate_region(arn: &str) -> Option<&str> {
    let mut parts = arn.split(':');
    let ("arn", partition, "acm", region, account, resource) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    ) else {
        return None;
    };
    let name = |part: &str| {
        !part.is_empty()
            && part.len() <= 63
            && part
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    };
    let id = resource.strip_prefix("certificate/")?;
    (parts.next().is_none()
        && (partition == "aws" || partition.strip_prefix("aws-").is_some_and(name))
        && name(region)
        && region.contains('-')
        && account.len() == 12
        && account.bytes().all(|byte| byte.is_ascii_digit())
        && id.len() == 36
        && uuid::Uuid::parse_str(id).is_ok())
    .then_some(region)
}

fn require_tls_for_address(
    listener: SocketAddr,
    tls_configured: bool,
    error: impl FnOnce(String) -> CassieRuntimeConfigError,
) -> Result<(), CassieRuntimeConfigError> {
    if listener.ip().is_loopback() || tls_configured {
        Ok(())
    } else {
        Err(error(listener.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use super::{validate_pgwire_listener_transport, validate_rest_listener_transport};
    use crate::config::CassieRuntimeConfig;

    const ACM_ARN: &str =
        "arn:aws:acm:us-west-2:123456789012:certificate/12345678-1234-1234-1234-123456789012";

    #[test]
    fn should_admit_an_acm_identity_for_either_network_listener() {
        // Arrange
        let listener = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 5432);
        let config = CassieRuntimeConfig {
            pgwire_tls_acm_cert_arn: Some(ACM_ARN.to_owned()),
            ..CassieRuntimeConfig::default()
        };

        // Act
        let pgwire = validate_pgwire_listener_transport(&config, listener);
        let rest = validate_rest_listener_transport(
            None,
            None,
            None,
            None,
            Some(ACM_ARN),
            false,
            listener,
        );

        // Assert
        assert!(pgwire.is_ok());
        assert!(rest.is_ok());
        assert_eq!(super::acm_certificate_region(ACM_ARN), Some("us-west-2"));
    }

    #[test]
    fn should_reject_mixed_or_invalid_acm_identity_settings() {
        // Arrange
        let listener = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5432);
        let cases = [
            (Some("file"), None, ACM_ARN, "one TLS identity source"),
            (None, Some("pem"), ACM_ARN, "one TLS identity source"),
            (
                None,
                None,
                "synthetic-invalid-acm-arn",
                "valid ACM certificate ARN",
            ),
        ];

        for (file, pem, arn, expected) in cases {
            let config = CassieRuntimeConfig {
                pgwire_tls_cert_file: file.map(str::to_owned),
                pgwire_tls_key_pem: pem.map(str::to_owned),
                pgwire_tls_acm_cert_arn: Some(arn.to_owned()),
                ..CassieRuntimeConfig::default()
            };

            // Act
            let pgwire = validate_pgwire_listener_transport(&config, listener).unwrap_err();
            let rest =
                validate_rest_listener_transport(file, None, None, pem, Some(arn), false, listener)
                    .unwrap_err();

            // Assert
            assert!(pgwire
                .to_string()
                .contains("CASSIE_PGWIRE_TLS_ACM_CERT_ARN"));
            assert!(rest.to_string().contains("CASSIE_REST_TLS_ACM_CERT_ARN"));
            for error in [pgwire, rest] {
                assert!(error.to_string().contains(expected));
                assert!(!error.to_string().contains(arn));
            }
        }
    }

    #[test]
    fn should_allow_loopback_pgwire_without_tls() {
        // Arrange
        let config = CassieRuntimeConfig::default();
        let listener = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5432);

        // Act
        let result = validate_pgwire_listener_transport(&config, listener);

        // Assert
        assert!(result.is_ok());
    }

    #[test]
    fn should_allow_loopback_rest_without_tls() {
        // Arrange
        let listener = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);

        // Act
        let result =
            validate_rest_listener_transport(None, None, None, None, None, false, listener);

        // Assert
        assert!(result.is_ok());
    }
}
