//! Rustls configuration for RTSPS control connections.
use rtflow_core::error::{Error, Result};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use rustls_pemfile::{certs, private_key};
use std::{io::Cursor, sync::Arc, time::Duration};

/// Installs the process-wide rustls crypto provider (ring) if none is set.
///
/// The workspace pins the ring backend, so selecting it explicitly keeps the
/// `ClientConfig`/`ServerConfig` builders deterministic even when another
/// crate in the dependency graph enables a second provider feature.
fn ensure_crypto_provider() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        // ring is this workspace's TLS backend (no C/cmake toolchain); the
        // deprecation only names its lack of post-quantum algorithms.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Explicit ring provider for the builder_with_provider APIs (the plain
/// builder() forms are deprecated in newer rustls).
#[allow(deprecated)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Clone)]
#[non_exhaustive]
pub struct TlsServerConfig {
    pub config: Arc<ServerConfig>,
    pub handshake_timeout: Duration,
}

impl TlsServerConfig {
    pub fn new(config: Arc<ServerConfig>) -> Self {
        Self {
            config,
            handshake_timeout: Duration::from_secs(5),
        }
    }

    pub fn from_pem(certificate_chain: &[u8], private_key_pem: &[u8]) -> Result<Self> {
        ensure_crypto_provider();
        let certificates = certs(&mut Cursor::new(certificate_chain))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::Tls(error.to_string()))?;
        let key = private_key(&mut Cursor::new(private_key_pem))
            .map_err(|error| Error::Tls(error.to_string()))?
            .ok_or_else(|| Error::Tls("PEM contains no private key".into()))?;
        let config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| Error::Tls(error.to_string()))?
            .with_no_client_auth()
            .with_single_cert(certificates, key)
            .map_err(|error| Error::Tls(error.to_string()))?;
        Ok(Self::new(Arc::new(config)))
    }

    /// Build a server config that requires client certificates (mTLS):
    /// clients must present a certificate signed by one of `ca_certs_pem`.
    pub fn from_pem_with_client_auth(
        certificate_chain: &[u8],
        private_key_pem: &[u8],
        ca_certs_pem: &[u8],
    ) -> Result<Self> {
        use rustls::server::WebPkiClientVerifier;
        ensure_crypto_provider();
        let certificates = certs(&mut Cursor::new(certificate_chain))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::Tls(error.to_string()))?;
        let key = private_key(&mut Cursor::new(private_key_pem))
            .map_err(|error| Error::Tls(error.to_string()))?
            .ok_or_else(|| Error::Tls("PEM contains no private key".into()))?;
        let ca_certificates = certs(&mut Cursor::new(ca_certs_pem))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::Tls(error.to_string()))?;
        let mut roots = RootCertStore::empty();
        let (accepted, rejected) = roots.add_parsable_certificates(ca_certificates);
        if accepted == 0 || rejected != 0 {
            return Err(Error::Tls("no valid client CA certificates in PEM".into()));
        }
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), crypto_provider())
                .build()
                .map_err(|error| Error::Tls(error.to_string()))?;
        let config = ServerConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| Error::Tls(error.to_string()))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certificates, key)
            .map_err(|error| Error::Tls(error.to_string()))?;
        Ok(Self::new(Arc::new(config)))
    }
}

#[derive(Clone)]
#[non_exhaustive]
pub struct TlsClientConfig {
    pub config: Arc<ClientConfig>,
    pub server_name: Option<String>,
    pub handshake_timeout: Duration,
}

impl TlsClientConfig {
    pub fn new(config: Arc<ClientConfig>) -> Self {
        Self {
            config,
            server_name: None,
            handshake_timeout: Duration::from_secs(5),
        }
    }

    pub fn with_server_name(mut self, server_name: impl Into<String>) -> Self {
        self.server_name = Some(server_name.into());
        self
    }

    pub fn with_root_certificates(certificates_pem: &[u8]) -> Result<Self> {
        ensure_crypto_provider();
        let certificates = certs(&mut Cursor::new(certificates_pem))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::Tls(error.to_string()))?;
        let mut roots = RootCertStore::empty();
        let (accepted, rejected) = roots.add_parsable_certificates(certificates);
        if accepted == 0 || rejected != 0 {
            return Err(Error::Tls("no valid root certificates in PEM".into()));
        }
        let config = ClientConfig::builder_with_provider(crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| Error::Tls(error.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self::new(Arc::new(config)))
    }
}

impl std::fmt::Debug for TlsServerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TlsServerConfig")
            .field("handshake_timeout", &self.handshake_timeout)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for TlsClientConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TlsClientConfig")
            .field("server_name", &self.server_name)
            .field("handshake_timeout", &self.handshake_timeout)
            .finish_non_exhaustive()
    }
}
