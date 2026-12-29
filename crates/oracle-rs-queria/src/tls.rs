use std::sync::Arc;

use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::error::{Error, Result};
use crate::wire::Stream;

impl Stream for TlsStream<TcpStream> {
    fn into_tcp(self: Box<Self>) -> TcpStream {
        self.into_inner().0
    }
}

/// How to encrypt a connection. The server's certificate is always checked.
#[derive(Clone, Debug)]
pub struct TlsConfig(Arc<ClientConfig>);

impl TlsConfig {
    /// Trusts the public authorities.
    pub fn new() -> Result<Self> {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self::build(roots, None)
    }

    /// Trusts the authorities in a PEM file. If the file has a private key too, which can't be
    /// encrypted, the first certificate shows the server who is connecting.
    pub fn from_pem_file(path: &str) -> Result<Self> {
        let failed = |e: &dyn std::fmt::Display| {
            Error::Config(format!("can't use the certificates in {path}: {e}"))
        };
        let pem = std::fs::read(path).map_err(|e| failed(&e))?;
        let certificates = CertificateDer::pem_slice_iter(&pem);
        let certificates: Vec<_> =
            certificates.collect::<Result<_, _>>().map_err(|e| failed(&e))?;
        let key = match PrivateKeyDer::from_pem_slice(&pem) {
            Ok(key) => Some(key),
            Err(rustls::pki_types::pem::Error::NoItemsFound) => None,
            Err(e) => return Err(failed(&e)),
        };
        let mut roots = RootCertStore::empty();
        for certificate in &certificates {
            roots.add(certificate.clone()).map_err(|e| failed(&e))?;
        }
        Self::build(roots, key.map(|key| (certificates, key)))
    }

    /// Uses a configuration of `rustls`.
    pub fn from_rustls(config: Arc<ClientConfig>) -> Self {
        TlsConfig(config)
    }

    fn build(
        roots: RootCertStore,
        own: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
    ) -> Result<Self> {
        let failed = |e: rustls::Error| Error::Config(format!("can't use these certificates: {e}"));
        #[allow(deprecated, reason = "the other provider, aws-lc, needs a C compiler and CMake")]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(failed)?
            .with_root_certificates(roots);
        let config = match own {
            Some((certificates, key)) => {
                config.with_client_auth_cert(certificates, key).map_err(failed)?
            }
            None => config.with_no_client_auth(),
        };
        Ok(TlsConfig(Arc::new(config)))
    }

    pub(crate) async fn connect(&self, tcp: TcpStream, host: &str) -> Result<TlsStream<TcpStream>> {
        let name = ServerName::try_from(host.to_owned())
            .map_err(|_| Error::Config(format!("`{host}` isn't the name of a server")))?;
        Ok(TlsConnector::from(Arc::clone(&self.0)).connect(name, tcp).await?)
    }
}
