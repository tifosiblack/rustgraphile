//! TLS for database connections. The connection string's `sslmode` decides whether TLS is used:
//! `prefer` (the default) tries TLS and falls back to plain TCP, `require` needs it, and `disable`
//! skips it. Certificates are checked against the system's root store.

use tokio_postgres_rustls::MakeRustlsConnect;

/// The connector every connection uses. It does nothing unless the URL asks for TLS.
pub type Tls = MakeRustlsConnect;

/// A connector that trusts the system's root certificates.
pub fn tls_connector() -> Tls {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("the default protocol versions are supported")
    .with_root_certificates(roots)
    .with_no_client_auth();
    MakeRustlsConnect::new(config)
}
