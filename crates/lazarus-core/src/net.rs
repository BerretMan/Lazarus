//! TLS and HTTP clients.
//!
//! The program embeds two encryption engines: `aws-lc-rs` (reqwest) and `ring` (other libraries). Rustls can then no
//! longer choose a default provider by itself and *panics* at the first `ClientConfig::builder()`; with `panic =
//! "abort"` (release) the app closes at once. So we explicitly impose `aws-lc-rs`, here, for everyone.
use std::sync::{Arc, Once};
use tokio_rustls::rustls;

/// Installs `aws-lc-rs` as the default provider of the process (idempotent). To be called at start; the functions of
/// this module also call it to be safe.
pub fn crypto_init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // `Err` = other code has already installed a provider: very well.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// TLS client configuration with the `webpki-roots` roots (HTTP on Android, where the “platform” verifier would require
/// Java code missing from the APK).
pub fn tls_client_config() -> rustls::ClientConfig {
    crypto_init();
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth()
}

pub fn client_builder() -> reqwest::ClientBuilder {
    crypto_init();
    let b = reqwest::Client::builder();
    #[cfg(target_os = "android")]
    let b = b.use_preconfigured_tls(tls_client_config());
    b
}
