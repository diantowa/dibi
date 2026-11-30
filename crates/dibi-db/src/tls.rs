//! TLS for connections to servers that require it. Four modes, as in `libpq`'s `sslmode`:
//!
//! - `Disable`: never use TLS.
//! - `Prefer`: use TLS if the server offers it, otherwise carry on without (the usual default).
//! - `Require`: TLS or fail, but the certificate is not checked (encryption without authentication).
//! - `VerifyFull`: TLS with the certificate chain and host name checked, against the system-independent
//!   Mozilla roots and, if given, a CA file.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

/// The TLS connector for one connection. It remembers whether the server actually took the upgrade: in
/// `Prefer` mode a server without TLS is quietly used unencrypted, and the app must not claim otherwise.
#[derive(Clone)]
pub struct Connector {
    inner: tokio_postgres_rustls::MakeRustlsConnect,
    negotiated: Arc<std::sync::atomic::AtomicBool>,
}

impl Connector {
    fn new(inner: tokio_postgres_rustls::MakeRustlsConnect) -> Self {
        Self {
            inner,
            negotiated: Arc::default(),
        }
    }

    /// True once the server agreed to TLS and the handshake was started for this connection.
    pub fn negotiated(&self) -> bool {
        self.negotiated.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl<S> tokio_postgres::tls::MakeTlsConnect<S> for Connector
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    type Stream = <tokio_postgres_rustls::MakeRustlsConnect as tokio_postgres::tls::MakeTlsConnect<S>>::Stream;
    type TlsConnect = Tracked<<tokio_postgres_rustls::MakeRustlsConnect as tokio_postgres::tls::MakeTlsConnect<S>>::TlsConnect>;
    type Error =
        <tokio_postgres_rustls::MakeRustlsConnect as tokio_postgres::tls::MakeTlsConnect<S>>::Error;

    fn make_tls_connect(&mut self, hostname: &str) -> Result<Self::TlsConnect, Self::Error> {
        let inner =
            tokio_postgres::tls::MakeTlsConnect::<S>::make_tls_connect(&mut self.inner, hostname)?;
        Ok(Tracked {
            inner,
            negotiated: self.negotiated.clone(),
        })
    }
}

/// A TLS handshake that notes it was started. tokio-postgres only calls `connect` after the server answered
/// `S` to the SSL request, so a started handshake on a connection that then works means it is encrypted.
pub struct Tracked<T> {
    inner: T,
    negotiated: Arc<std::sync::atomic::AtomicBool>,
}

impl<S, T> tokio_postgres::tls::TlsConnect<S> for Tracked<T>
where
    T: tokio_postgres::tls::TlsConnect<S>,
{
    type Stream = T::Stream;
    type Error = T::Error;
    type Future = T::Future;

    fn connect(self, stream: S) -> Self::Future {
        self.negotiated
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.inner.connect(stream)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyFull,
}

impl SslMode {
    pub const ALL: [SslMode; 4] = [
        SslMode::Disable,
        SslMode::Prefer,
        SslMode::Require,
        SslMode::VerifyFull,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SslMode::Disable => "DISABLE",
            SslMode::Prefer => "PREFER",
            SslMode::Require => "REQUIRE",
            SslMode::VerifyFull => "VERIFY FULL",
        }
    }

    /// The name used in the config file and in connection URLs (`sslmode=`).
    pub fn key(self) -> &'static str {
        match self {
            SslMode::Disable => "disable",
            SslMode::Prefer => "prefer",
            SslMode::Require => "require",
            SslMode::VerifyFull => "verify-full",
        }
    }

    pub fn from_key(text: &str) -> Option<SslMode> {
        match text.trim().to_ascii_lowercase().as_str() {
            "disable" | "allow" => Some(SslMode::Disable),
            "prefer" => Some(SslMode::Prefer),
            "require" => Some(SslMode::Require),
            // `verify-ca` is stricter than `require` but this build checks the host name too, which is the
            // safe reading of it.
            "verify-full" | "verify-ca" => Some(SslMode::VerifyFull),
            _ => None,
        }
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// Builds the connector for a mode. `ca_file` is a PEM file of extra trusted roots, used by `VerifyFull`.
pub fn connector(mode: SslMode, ca_file: Option<&str>) -> Result<Connector> {
    let builder = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .context("TLS protocol versions")?;
    let config = match mode {
        SslMode::VerifyFull => {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            if let Some(path) = ca_file.filter(|p| !p.trim().is_empty()) {
                let pem = std::fs::read(path)
                    .with_context(|| format!("cannot read the CA file {path}"))?;
                let mut added = 0;
                for cert in rustls_pemfile::certs(&mut pem.as_slice()) {
                    roots
                        .add(cert.context("the CA file is not valid PEM")?)
                        .context("a certificate in the CA file was rejected")?;
                    added += 1;
                }
                anyhow::ensure!(added > 0, "the CA file {path} holds no certificate");
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        // Prefer and Require encrypt without authenticating the server, like libpq does for those modes.
        _ => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider())))
            .with_no_client_auth(),
    };
    Ok(Connector::new(
        tokio_postgres_rustls::MakeRustlsConnect::new(config),
    ))
}

/// Accepts any certificate. Used for `Prefer` and `Require`, where TLS is for encryption only.
#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_round_trip_through_their_key() {
        for mode in SslMode::ALL {
            assert_eq!(SslMode::from_key(mode.key()), Some(mode));
        }
        assert_eq!(SslMode::from_key("VERIFY-CA"), Some(SslMode::VerifyFull));
        assert_eq!(SslMode::from_key("nonsense"), None);
    }

    #[test]
    fn a_missing_or_empty_ca_file_is_reported() {
        assert!(connector(SslMode::VerifyFull, Some("/no/such/file.pem")).is_err());
        let empty = std::env::temp_dir().join("dibi_empty_ca.pem");
        std::fs::write(&empty, "").unwrap();
        assert!(connector(SslMode::VerifyFull, Some(empty.to_str().unwrap())).is_err());
        let _ = std::fs::remove_file(empty);
        assert!(connector(SslMode::VerifyFull, None).is_ok());
        assert!(connector(SslMode::Require, None).is_ok());
    }
}
