use std::net::SocketAddr;

use super::{CassieRuntimeConfig, CassieRuntimeConfigError};

pub(super) fn validate_transport_tls_policy(
    config: &CassieRuntimeConfig,
) -> Result<(), CassieRuntimeConfigError> {
    validate_pgwire_source(config)?;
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
        require_tls_for_address(
            pgwire_address,
            config.pgwire_tls_cert_file.is_some() || config.pgwire_tls_cert_pem.is_some(),
            |listener| CassieRuntimeConfigError::PgwireTlsRequired { listener },
        )?;
    }
    validate_rest_listener_transport(
        config.rest_tls_cert_file.as_deref(),
        config.rest_tls_key_file.as_deref(),
        config.rest_tls_cert_pem.as_deref(),
        config.rest_tls_key_pem.as_deref(),
        config.allow_insecure_non_loopback_listen || config.rest_external_https,
        rest_address,
    )
}

#[doc(hidden)]
pub fn validate_pgwire_listener_transport(
    config: &CassieRuntimeConfig,
    listener: SocketAddr,
) -> Result<(), CassieRuntimeConfigError> {
    validate_pgwire_source(config)?;
    if config.allow_insecure_non_loopback_listen {
        return Ok(());
    }
    require_tls_for_address(
        listener,
        config.pgwire_tls_cert_file.is_some() || config.pgwire_tls_cert_pem.is_some(),
        |listener| CassieRuntimeConfigError::PgwireTlsRequired { listener },
    )
}

#[doc(hidden)]
pub fn validate_rest_listener_transport(
    certificate: Option<&str>,
    key: Option<&str>,
    certificate_pem: Option<&str>,
    key_pem: Option<&str>,
    allow_plain_http: bool,
    listener: SocketAddr,
) -> Result<(), CassieRuntimeConfigError> {
    let file_source = certificate.is_some() || key.is_some();
    let pem_source = certificate_pem.is_some() || key_pem.is_some();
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
        certificate.is_some() || certificate_pem.is_some(),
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

fn validate_pgwire_source(config: &CassieRuntimeConfig) -> Result<(), CassieRuntimeConfigError> {
    let file_source = config.pgwire_tls_cert_file.is_some() || config.pgwire_tls_key_file.is_some();
    let pem_source = config.pgwire_tls_cert_pem.is_some() || config.pgwire_tls_key_pem.is_some();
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
        let result = validate_rest_listener_transport(None, None, None, None, false, listener);

        // Assert
        assert!(result.is_ok());
    }
}
