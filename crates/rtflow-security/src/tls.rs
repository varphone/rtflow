//! Rustls configuration for RTSPS control connections.
use rtflow_core::error::{Error, Result};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use rustls_pemfile::{certs, private_key};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    config: Arc<ServerConfig>,
    source: Option<Arc<CertSource>>,
    pub handshake_timeout: Duration,
}

struct CertSource {
    certificate_path: PathBuf,
    private_key_path: PathBuf,
    ca_path: Option<PathBuf>,
    state: Mutex<CertSourceState>,
}

struct CertSourceState {
    config: Arc<ServerConfig>,
    certificate_mtime: Option<SystemTime>,
    private_key_mtime: Option<SystemTime>,
    ca_mtime: Option<SystemTime>,
    last_check: Instant,
}

fn mtime_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

fn build_server_config(
    certificates: &[rustls::pki_types::CertificateDer<'static>],
    key: &rustls::pki_types::PrivateKeyDer<'_>,
    ca_pem: Option<&[u8]>,
) -> Result<Arc<ServerConfig>> {
    ensure_crypto_provider();
    let builder = ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|error| Error::Tls(error.to_string()))?;
    let builder = if let Some(ca_pem) = ca_pem {
        use rustls::server::WebPkiClientVerifier;
        let ca_certificates = certs(&mut Cursor::new(ca_pem))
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
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };
    let config = builder
        .with_single_cert(certificates.to_vec(), key.clone_key())
        .map_err(|error| Error::Tls(error.to_string()))?;
    Ok(Arc::new(config))
}

fn cert_expiry_unix(cert: &rustls::pki_types::CertificateDer<'_>) -> Option<i64> {
    use x509_parser::prelude::FromDer;
    let (_, parsed) = x509_parser::certificate::X509Certificate::from_der(cert.as_ref()).ok()?;
    Some(parsed.validity().not_after.to_datetime().unix_timestamp())
}

/// Days until the leaf certificate in `certificate_path` expires
/// (negative once expired), for expiry monitoring scrapes.
pub fn cert_days_remaining(certificate_path: &Path) -> Option<i64> {
    let pem = std::fs::read(certificate_path).ok()?;
    let certificates = certs(&mut Cursor::new(&pem))
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    let expires_unix = cert_expiry_unix(certificates.first()?)?;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    Some(expires_unix.saturating_sub(now_unix) / 86_400)
}

fn warn_if_expiring_soon(certificates: &[rustls::pki_types::CertificateDer<'_>]) {
    let Some(leaf) = certificates.first() else {
        return;
    };
    let Some(expires_unix) = cert_expiry_unix(leaf) else {
        return;
    };
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    let remaining_days = expires_unix.saturating_sub(now_unix) / 86_400;
    if remaining_days < 14 {
        tracing::warn!(days = remaining_days, "TLS certificate expires soon");
    }
}

fn load_server_material(
    certificate_path: &Path,
    private_key_path: &Path,
    ca_path: Option<&Path>,
) -> Result<(
    Arc<ServerConfig>,
    Vec<rustls::pki_types::CertificateDer<'static>>,
)> {
    let certificate_pem = std::fs::read(certificate_path)
        .map_err(|error| Error::Tls(format!("read {}: {error}", certificate_path.display())))?;
    let private_key_pem = std::fs::read(private_key_path)
        .map_err(|error| Error::Tls(format!("read {}: {error}", private_key_path.display())))?;
    let certificates = certs(&mut Cursor::new(&certificate_pem))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| Error::Tls(error.to_string()))?;
    let key = private_key(&mut Cursor::new(&private_key_pem))
        .map_err(|error| Error::Tls(error.to_string()))?
        .ok_or_else(|| Error::Tls("PEM contains no private key".into()))?;
    let ca_pem = match ca_path {
        Some(path) => Some(
            std::fs::read(path)
                .map_err(|error| Error::Tls(format!("read {}: {error}", path.display())))?,
        ),
        None => None,
    };
    let config = build_server_config(&certificates, &key, ca_pem.as_deref())?;
    Ok((config, certificates))
}

impl TlsServerConfig {
    pub fn new(config: Arc<ServerConfig>) -> Self {
        Self {
            config,
            source: None,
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
        Ok(Self::new(build_server_config(&certificates, &key, None)?))
    }

    /// Build a server config that requires client certificates (mTLS):
    /// clients must present a certificate signed by one of the CA certs.
    pub fn from_pem_with_client_auth(
        certificate_chain: &[u8],
        private_key_pem: &[u8],
        ca_certs_pem: &[u8],
    ) -> Result<Self> {
        ensure_crypto_provider();
        let certificates = certs(&mut Cursor::new(certificate_chain))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::Tls(error.to_string()))?;
        let key = private_key(&mut Cursor::new(private_key_pem))
            .map_err(|error| Error::Tls(error.to_string()))?
            .ok_or_else(|| Error::Tls("PEM contains no private key".into()))?;
        Ok(Self::new(build_server_config(
            &certificates,
            &key,
            Some(ca_certs_pem),
        )?))
    }

    /// Load TLS material from files. The config auto-reloads when
    /// the files change (mtime-based, checked at most every 5 s), so
    /// external ACME clients (certbot, acme.sh) can renew
    /// certificates without restarting the process. A failed reload
    /// keeps the previous config and is retried on the next check.
    pub fn from_files(certificate_path: &Path, private_key_path: &Path) -> Result<Self> {
        Self::from_files_inner(certificate_path, private_key_path, None)
    }

    /// File-backed variant requiring client certificates (mTLS).
    pub fn from_files_with_client_auth(
        certificate_path: &Path,
        private_key_path: &Path,
        ca_path: &Path,
    ) -> Result<Self> {
        Self::from_files_inner(
            certificate_path,
            private_key_path,
            Some(ca_path.to_path_buf()),
        )
    }

    fn from_files_inner(
        certificate_path: &Path,
        private_key_path: &Path,
        ca_path: Option<PathBuf>,
    ) -> Result<Self> {
        let (config, certificates) =
            load_server_material(certificate_path, private_key_path, ca_path.as_deref())?;
        warn_if_expiring_soon(&certificates);
        Ok(Self {
            config: config.clone(),
            source: Some(Arc::new(CertSource {
                certificate_path: certificate_path.to_path_buf(),
                private_key_path: private_key_path.to_path_buf(),
                ca_path: ca_path.clone(),
                state: Mutex::new(CertSourceState {
                    config,
                    certificate_mtime: mtime_of(certificate_path),
                    private_key_mtime: mtime_of(private_key_path),
                    ca_mtime: ca_path.as_deref().and_then(mtime_of),
                    last_check: Instant::now(),
                }),
            })),
            handshake_timeout: Duration::from_secs(5),
        })
    }

    /// Current server config, reloading from disk first if the
    /// certificate files changed since the last check.
    pub fn server_config(&self) -> Arc<ServerConfig> {
        let Some(source) = &self.source else {
            return self.config.clone();
        };
        self.reload_if_changed(source);
        source
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    fn reload_if_changed(&self, source: &CertSource) {
        let mut state = source
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.last_check.elapsed() < Duration::from_secs(5) {
            return;
        }
        state.last_check = Instant::now();
        let certificate_mtime = mtime_of(&source.certificate_path);
        let private_key_mtime = mtime_of(&source.private_key_path);
        let ca_mtime = source.ca_path.as_deref().and_then(mtime_of);
        if certificate_mtime == state.certificate_mtime
            && private_key_mtime == state.private_key_mtime
            && ca_mtime == state.ca_mtime
        {
            return;
        }
        match load_server_material(
            &source.certificate_path,
            &source.private_key_path,
            source.ca_path.as_deref(),
        ) {
            Ok((config, certificates)) => {
                warn_if_expiring_soon(&certificates);
                tracing::info!(
                    cert = %source.certificate_path.display(),
                    "TLS certificate reloaded"
                );
                state.config = config;
                state.certificate_mtime = certificate_mtime;
                state.private_key_mtime = private_key_mtime;
                state.ca_mtime = ca_mtime;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    cert = %source.certificate_path.display(),
                    "TLS certificate reload failed; keeping previous config"
                );
            }
        }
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

#[cfg(test)]
mod cert_reload_tests {
    use super::*;
    const CERT1: &str = r#####"
-----BEGIN CERTIFICATE-----
MIIDETCCAfmgAwIBAgIUekkpU5khGCPdNtQPcgye0wplMyQwDQYJKoZIhvcNAQEL
BQAwGDEWMBQGA1UEAwwNcnRmbG93LXRlc3QtMTAeFw0yNjEyMjgwMTUxMjRaFw0z
NjEyMjUwMTUxMjRaMBgxFjAUBgNVBAMMDXJ0Zmxvdy10ZXN0LTEwggEiMA0GCSqG
SIb3DQEBAQUAA4IBDwAwggEKAoIBAQCc7xpmzlg40j5m0ITv+SHTm0Xg6oDgt73A
qQJK5fiYeVuyF/harbCprZTyB5lfwHBPgTGSB/rewZkyOLudWTR3cdSm51Yg83Kq
DhsVJ4vevnp8tcnxleUWge1Rs8TLQ1pKfXrh01WW2U9n93mLoLNoI+QrfWBdF2/g
jYBFNB0ep+Nb/5HtsUTcCx/RhaVZNxi2wOjFSvdut3db3qpY6iWcipY7LciueAiI
zsjg0RL2bCZktAtdS22lA559LGyWEPnRhq6MAZAY/rMw6V7j+j1Mi6zMGnrDC2bS
AsYRT6bDLFMnpGHrT3lyX1BleH8Rdhx01bSZN50Md40v4YLvkSoXAgMBAAGjUzBR
MB0GA1UdDgQWBBSL0DanLt2iu0oHDfsDPYuWJr/DDzAfBgNVHSMEGDAWgBSL0Dan
Lt2iu0oHDfsDPYuWJr/DDzAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3DQEBCwUA
A4IBAQAHOJJPGuF/zRGhMr7tSROe7Uem0wex2dRFcmpUdY/9DRzik7Z0RCBHWUOp
r4oSNGy392UASQ1eQi6mMnNYQ9qy5sii04l/pA9iubaVuB8EEW9Y6r29jKJ1P2yt
smpQQhwLCWCUWlqgcfS45MDLEThuLwzGJOP/Uq653Pdqyi+u6MKtNaQiov8onHZh
+0DVFDjZSTOTgHKU9u+30nf+WOITMKgqSG/WCCv3psFc8t2x60ptnchlbt/jLhR1
8ou0N9TZ+IWjuKhM38A6nY6Rgk3vbED9CzIjxRNmQot/bXbDjMhckPb1mD4AgOXa
jF61nE84KYbFSH3w5t65D07+wHy/
-----END CERTIFICATE-----
"#####;
    const KEY1: &str = r#####"
-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQCc7xpmzlg40j5m
0ITv+SHTm0Xg6oDgt73AqQJK5fiYeVuyF/harbCprZTyB5lfwHBPgTGSB/rewZky
OLudWTR3cdSm51Yg83KqDhsVJ4vevnp8tcnxleUWge1Rs8TLQ1pKfXrh01WW2U9n
93mLoLNoI+QrfWBdF2/gjYBFNB0ep+Nb/5HtsUTcCx/RhaVZNxi2wOjFSvdut3db
3qpY6iWcipY7LciueAiIzsjg0RL2bCZktAtdS22lA559LGyWEPnRhq6MAZAY/rMw
6V7j+j1Mi6zMGnrDC2bSAsYRT6bDLFMnpGHrT3lyX1BleH8Rdhx01bSZN50Md40v
4YLvkSoXAgMBAAECggEAKkzkv+tEqmQ5P7ta6dgsPv5ucnajMG82bXTg0lF0lZy4
k6OUZNTGdqX8LNTRiZa0bymys9sEywBCC+Bw6bO+yadcG3TlqVIViTLuJ+CV+f87
wtu5SC4QJuX0kv4ywFsyPjveYHp3aoa+uZZiI7m4QgzSlspfrBgCJvPdLEokwzsv
hvpFizn3avTfm1HODnLrHkZrOQWNnF5q5tx1UvMw3dTKQaIhY+77cUGkzymwBOSv
/AxyMwrVxmZ2UynU5InwBZHKMauFMR+EYyx9SFqCDBIsGq9xbh29VRgVvGHrbBA8
5lSuW86G09Q3bdX/yy0VvUo/ZsoQ3teu8QprgbTA+QKBgQDSQFmUYWX7L+30imN8
HLnSCt0yrcE/TgwdBs8qc7w+hOHIwYLU9CChAzs1uT637h1bhZbmNT8p3vb2qUGm
l3/vNpDxDfv8SS98OY1+f6DWvX2aURwYRmxHdUoyVmcxStrhuJzgXLvoUXVJ4LRK
TjcVn+ijkn3NYYrE0A0fnAV+PQKBgQC/FM+lrRxlpJLsHoVleb9DnGAWncetdnJa
J4HWmDSHNqXq344RvWEbyJJIuhA+j9cxO1z+NaQOTzoE8aNE96RScu+ZW3K7jcYe
8W74ZJWJTVS0DZYOPLH4UsYDeHtlOYtENew1MR6fT577hLsyjq+LFGahGsLqxNfN
MI09OajC4wKBgQCjKZMbBlbpDvIAI2E/EN/Xs9yjFppwcTYPVJhynmxIrEC31gyd
DHNB4MsTTxXwERaxTsOjFVFWQhSvqPwst0duMY9bsnmJ+JWkNtmqgIsl+tm9ZxKB
eC1RayFQXSMp6qhgIS+FIhIlIQn/ciUXwQkYfAdC4U1FlFvnjnmQvTi6FQKBgGkZ
ekkHWXoytjk3ZGn3OBNpHJTz/dNUNfuOhWTSXPoOPd5dThhF0PbmMEfeR3cRyOwk
WbbdLDpOq3vyqLoTeAd9fnociZPNnC6C32WydWmK5k8Otf1otv7+EDnyd/SqXQaM
njp3pP89XRW84PYi8z0NYJG2VYWp9YS/8r+9Siy/AoGBAM59bfafpROuc8ywqZuX
31j/Fr+O4I3lJFftaLFj5ps1FdmtSJ4E1B/VEbJOvBvMiOv9YlBByel7ViLv3vwP
MwXTXIpwm3IuRXnEDnqoNprzFKuzw+WNfJHcTWYHBURhRq9rHQsl0iHV9a58YRi2
84LCP+u/WDNidRIP2Qo5ofxU
-----END PRIVATE KEY-----
"#####;
    const CERT2: &str = r#####"
-----BEGIN CERTIFICATE-----
MIIDETCCAfmgAwIBAgIUIxQOi0GSpdwkfrP4LIIYTtMWNs4wDQYJKoZIhvcNAQEL
BQAwGDEWMBQGA1UEAwwNcnRmbG93LXRlc3QtMjAeFw0yNjEyMjgwMTUxMjRaFw0z
NjEyMjUwMTUxMjRaMBgxFjAUBgNVBAMMDXJ0Zmxvdy10ZXN0LTIwggEiMA0GCSqG
SIb3DQEBAQUAA4IBDwAwggEKAoIBAQCY8E+Qr0LIrn+iahVdSX5XXJcL+343h2e3
NCZBJj8wNcWEkMjG04L9LqkQ1f2Yu2VyzbPQlIfsTZSEs+JaIVt23AUkd7dbbda1
IpVooxa5me3buKs49AyM3OzAywPUsyeLHFiDfqPMiyGIDN0GiK0V2kVKmEBqrCSO
ZcnJ+YUoyj8yBWW+3/GYGfRFjisM5l7OpIi8aESjZGAIpWq2laPSRK6AGNYtwofY
BucCcxt3cDgPdoloOhvGibt3lDwNolfusvGRSbjkkyQE2bPDyp2DMoZJM4hsRwdw
fJZ9a/WWOwhe5euDT7pMRHd/6oLlG31I2Zv2hvWqf2xWry399bI7AgMBAAGjUzBR
MB0GA1UdDgQWBBRn+bDOJh8pTxAUk+zf2AFyvPeW7TAfBgNVHSMEGDAWgBRn+bDO
Jh8pTxAUk+zf2AFyvPeW7TAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3DQEBCwUA
A4IBAQCMYEEJBbTPrQufeS+Tah4CaD1ImwyPRTeJG5x9sEvzh7Kb0OPdhrnvSQZn
5YeNdJ76PPrXZ+udKwd/MejeBL3wJf06K4EFMxz2fYZRsq4heLrjWpC7oJitiGCf
plY/XOaWL/cyxnoXW+3A4BOID35dqbSUjFVC/Z/ZZfe2NNF5rDz/k1GWDW800lsI
Jfp/jxQmAltfwPinv60g269loMdh7HpJt0orxK4q2GpnfMFmbR4etAZa6ixGblAr
QNTQhFdnSIV+maNtjPpord+Q/o/kJxK4q6OXQkKGNJEoEAUrzFS8dpD+ztjrf3J/
UkRv9HM9YSujrWcFX+0Z8Wf5b7rH
-----END CERTIFICATE-----
"#####;
    const KEY2: &str = r#####"
-----BEGIN PRIVATE KEY-----
MIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQCY8E+Qr0LIrn+i
ahVdSX5XXJcL+343h2e3NCZBJj8wNcWEkMjG04L9LqkQ1f2Yu2VyzbPQlIfsTZSE
s+JaIVt23AUkd7dbbda1IpVooxa5me3buKs49AyM3OzAywPUsyeLHFiDfqPMiyGI
DN0GiK0V2kVKmEBqrCSOZcnJ+YUoyj8yBWW+3/GYGfRFjisM5l7OpIi8aESjZGAI
pWq2laPSRK6AGNYtwofYBucCcxt3cDgPdoloOhvGibt3lDwNolfusvGRSbjkkyQE
2bPDyp2DMoZJM4hsRwdwfJZ9a/WWOwhe5euDT7pMRHd/6oLlG31I2Zv2hvWqf2xW
ry399bI7AgMBAAECggEALQ8MGhAQyIhk0UiY78mh4AJG/EBF0P1jSL4kESjAECef
gG2Zwb56RrazF+M8Gn4HpxnEwwynuS6oNaq74xsV1ACBwVtGGblUOzyrsU7veJJJ
2mTfiWGZuvyyAiEuCUIZQeqBh4hNoQtSvz8u9WhaOmh65r3RqLv77zo9B/UsTrZG
gBhT43cecGJnNccd3DcsuFxExsJsw6Br8VxukQR5pBMW1Aa4/lVAhDaR4/EhXChN
9VYgLT4GL3qbZYIRussK1RYJl8USjFpDLA7Ivs+RAVJwHDsjZzyVH//ixsfqb6v4
Dnt7+NaF+lZVUahTvGXHP5X4p17VMfHDoqWIAiDHyQKBgQDXgvg7X6kLU5g6YZ9r
us4UqiFI/jwZn/7pwzRMD0QJmsVUBWUOqVnOMbRqTon1gbpIyALtj1AttgUuIrd4
EVHXPB+SQQpWeeV0CuNrZDZplP4aJEzA/TxQkjQBILMRl7pLo2FPCsnRo4TuniR7
gmsITwlm+XotI6SOzyT0cbDlowKBgQC1q+Xw05i/cLgQgVGgca69gp1JZQUzhJIP
9zLzt4bQHI9Z2skIRvWwyyV0HHWrj5yz0DKdqlxgoxQ4y1ps9Y/0r+LNE2Vb41AH
mNTeFFVTyQkbrTbq709+gXYVKGU2wjRzsv4IRvusJk7NkTapE1FQCiomG6aImQGZ
Rr5vMiraiQKBgFAdfQA9eI8gXWfeoLAgurmN4V/MOzVfeBkYmxlnV2imo5Kvirjf
leYELkiSt9CPkFu8FvKPI0RK9TQIbeHxtlXoIOhyy1AIcpcn8REcKOopHClFs07P
FRvyreh5angwym2R5/vFS+9l9WXrXi6X9ggZsaoZNiUPqf343YkNtrA3AoGANf8k
tgK+WNBQ9R7quwxvCobC5yiudhSGMVag/01iNYL3nJZpwBsPNX/73toCo35o7g0I
rlIPaO2vuf2/H7mREwIgICIOs1QJ2mgzhNp4ThHnsiE2vHdqokgqZ7l889yfKHBg
DufCL/Wm4HSz0WcbePW8d10qj1ki34LmYTiBAjkCgYB9VT6oLMphsbdnMJemXGgz
j9cVQaCiCP9PJh5vU9gm/5qovcEFx+ayjBR0AOI8uJMqBe4lhlyJMS3UbwinD4D9
tyUny9aw092+hQA1CDLBqj+VQDjl5ZOjFbJ/tC44HduHutBTdKNr+jahOJDwQq+7
SFSso0s2p67WB/7rkqrN3w==
-----END PRIVATE KEY-----
"#####;

    #[test]
    fn from_files_reloads_on_mtime_change() {
        let dir = std::env::temp_dir().join(format!("rtflow-tls-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        std::fs::write(&cert_path, CERT1).unwrap();
        std::fs::write(&key_path, KEY1).unwrap();
        let cfg = TlsServerConfig::from_files(&cert_path, &key_path).unwrap();
        let first = cfg.server_config();
        std::fs::write(&cert_path, CERT2).unwrap();
        std::fs::write(&key_path, KEY2).unwrap();
        {
            let source = cfg.source.as_ref().unwrap();
            let mut state = source.state.lock().unwrap();
            state.certificate_mtime = None;
            state.private_key_mtime = None;
            state.last_check = Instant::now() - Duration::from_secs(60);
        }
        let second = cfg.server_config();
        assert!(!Arc::ptr_eq(&first, &second));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_files_missing_errors() {
        assert!(
            TlsServerConfig::from_files(
                Path::new("/nonexistent-rtflow/cert.pem"),
                Path::new("/nonexistent-rtflow/key.pem"),
            )
            .is_err()
        );
    }
}
