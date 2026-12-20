use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::CertificateDer;
use serde::{Deserialize, Serialize};
use tokio_tungstenite::Connector;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TlsTrustPolicy {
    pub strict_certificate_validation: bool,
    pub insecure_opt_out_supported: bool,
    pub custom_ca_cert: Option<String>,
    pub rejected_insecure_env: Vec<String>,
    pub guidance: String,
}

/// Inspect TLS trust environment variables and enforce Helm's strict certificate policy.
/// Invalid certificates are NEVER accepted; operators with private CAs must supply
/// `--ca-cert` / `HELM_CA_CERT`.
pub fn evaluate_tls_policy(ca_cert: Option<&Path>) -> TlsTrustPolicy {
    let mut rejected = Vec::new();
    for key in ["HELM_TLS_INSECURE", "HELM_INSECURE_SKIP_VERIFY", "NODE_TLS_REJECT_UNAUTHORIZED"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim().to_ascii_lowercase();
            let wants_disable = if key == "NODE_TLS_REJECT_UNAUTHORIZED" {
                trimmed == "0" || trimmed == "false"
            } else {
                matches!(trimmed.as_str(), "1" | "true" | "yes" | "on")
            };
            if wants_disable {
                rejected.push(key.to_string());
            }
        }
    }
    TlsTrustPolicy {
        strict_certificate_validation: true,
        insecure_opt_out_supported: false,
        custom_ca_cert: ca_cert.map(|p| p.to_string_lossy().to_string()),
        rejected_insecure_env: rejected,
        guidance: "Helm enforces strict TLS certificate validation and does not allow disabling verification. Supply a private CA bundle via --ca-cert or HELM_CA_CERT.".to_string(),
    }
}

/// Ensure the process-wide Rustls ring CryptoProvider is installed before creating custom TLS configs.
#[allow(deprecated)]
fn ensure_rustls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Load one or more PEM-encoded X.509 certificates from `ca_cert_path`.
pub fn load_pem_certificates(ca_cert_path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let bytes = std::fs::read(ca_cert_path)
        .with_context(|| format!("reading CA certificate file {}", ca_cert_path.display()))?;
    let mut certs = Vec::new();
    for item in CertificateDer::pem_slice_iter(&bytes) {
        let cert = item.with_context(|| {
            format!(
                "parsing PEM certificate entry in {}",
                ca_cert_path.display()
            )
        })?;
        certs.push(cert);
    }
    if certs.is_empty() {
        return Err(anyhow!(
            "No valid PEM certificates found in {}",
            ca_cert_path.display()
        ));
    }
    Ok(certs)
}

/// Build a `reqwest::Client` that strictly validates TLS certificates, optionally trusting
/// additional private root CAs from `ca_cert_path`.
pub fn build_http_client(
    ca_cert_path: Option<&Path>,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    no_redirect: bool,
) -> Result<reqwest::Client> {
    let policy = evaluate_tls_policy(ca_cert_path);
    if !policy.rejected_insecure_env.is_empty() {
        tracing::warn!(
            vars = ?policy.rejected_insecure_env,
            "Ignoring unsupported TLS verification opt-out; strict certificate validation remains enabled. Use --ca-cert / HELM_CA_CERT for private CAs."
        );
    }

    let mut builder = reqwest::Client::builder();
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    if let Some(ct) = connect_timeout {
        builder = builder.connect_timeout(ct);
    }
    let redirects = if no_redirect {
        reqwest::redirect::Policy::none()
    } else {
        reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().first().is_some_and(|url| url.scheme() == "https")
                && attempt.url().scheme() != "https"
            {
                return attempt.error("HTTPS requests cannot redirect to an insecure URL");
            }
            reqwest::redirect::Policy::default().redirect(attempt)
        })
    };
    builder = builder.redirect(redirects);

    if let Some(path) = ca_cert_path {
        let certs = load_pem_certificates(path)?;
        for der in &certs {
            let req_cert = reqwest::Certificate::from_der(der.as_ref()).with_context(|| {
                format!(
                    "loading DER certificate from {} for HTTP client",
                    path.display()
                )
            })?;
            builder = builder.add_root_certificate(req_cert);
        }
    }

    builder.build().context("building TLS-verified HTTP client")
}

/// Build an optional `tokio_tungstenite::Connector` trusting standard WebPKI roots plus any
/// additional PEM certificates in `ca_cert_path`.
pub fn build_ws_connector(ca_cert_path: Option<&Path>) -> Result<Option<Connector>> {
    let Some(path) = ca_cert_path else {
        return Ok(None);
    };
    ensure_rustls_provider();
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let certs = load_pem_certificates(path)?;
    let (added, _ignored) = root_store.add_parsable_certificates(certs);
    if added == 0 {
        return Err(anyhow!(
            "Failed to load any usable root CA certificates from {}",
            path.display()
        ));
    }

    let config = rustls::ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(Some(Connector::Rustls(Arc::new(config))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use rustls_pki_types::PrivateKeyDer;

    fn generate_test_ca_and_server_cert(dir: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)> {
        if StdCommand::new("openssl").arg("version").output().is_err() {
            return None;
        }
        let ca_key = dir.join("ca.key");
        let ca_crt = dir.join("ca.crt");
        let srv_key = dir.join("server.key");
        let srv_csr = dir.join("server.csr");
        let srv_crt = dir.join("server.crt");
        let ext = dir.join("san.ext");
        std::fs::write(
            &ext,
            "subjectAltName=IP:127.0.0.1,DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n",
        )
        .ok()?;

        let run = |args: &[&str]| {
            StdCommand::new("openssl")
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
        };

        run(&[
            "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", ca_key.to_str()?, "-out", ca_crt.to_str()?,
            "-days", "1", "-subj", "/CN=Helm Test Private CA",
        ])?;
        run(&[
            "req", "-newkey", "rsa:2048", "-nodes",
            "-keyout", srv_key.to_str()?, "-out", srv_csr.to_str()?,
            "-subj", "/CN=127.0.0.1",
        ])?;
        run(&[
            "x509", "-req", "-in", srv_csr.to_str()?,
            "-CA", ca_crt.to_str()?, "-CAkey", ca_key.to_str()?, "-CAcreateserial",
            "-out", srv_crt.to_str()?, "-days", "1", "-extfile", ext.to_str()?,
        ])?;

        Some((ca_crt, srv_crt, srv_key))
    }

    #[tokio::test]
    async fn custom_ca_accepts_private_tls_while_default_client_rejects_untrusted_cert() {
        let dir = tempfile::tempdir().unwrap();
        let Some((ca_crt, srv_crt, srv_key)) = generate_test_ca_and_server_cert(dir.path()) else {
            return;
        };

        ensure_rustls_provider();
        let certs = load_pem_certificates(&srv_crt).unwrap();
        let key = PrivateKeyDer::from_pem_file(&srv_key).unwrap();
        let server_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls) = acceptor.accept(stream).await {
                        let mut buf = [0u8; 1024];
                        let _ = tls.read(&mut buf).await;
                        let body = r#"{"ok":true}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = tls.write_all(resp.as_bytes()).await;
                        let _ = tls.shutdown().await;
                    }
                });
            }
        });

        let url = format!("https://127.0.0.1:{}/health", addr.port());

        // 1. Default client MUST reject private self-signed CA cert.
        let default_client = build_http_client(None, Some(Duration::from_secs(5)), None, false).unwrap();
        let untrusted_err = default_client.get(&url).send().await;
        assert!(
            untrusted_err.is_err(),
            "Default client must reject untrusted self-signed certificate"
        );

        // 2. Client configured with private CA MUST succeed.
        let trusted_client =
            build_http_client(Some(&ca_crt), Some(Duration::from_secs(5)), None, false).unwrap();
        let resp = trusted_client.get(&url).send().await.unwrap();
        assert!(resp.status().is_success());
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["ok"], true);

        // 3. WebSocket connector with private CA builds cleanly.
        let connector = build_ws_connector(Some(&ca_crt)).unwrap();
        assert!(connector.is_some());

        server_task.abort();
    }

    #[test]
    fn tls_policy_never_allows_insecure_opt_out() {
        let policy = evaluate_tls_policy(None);
        assert!(policy.strict_certificate_validation);
        assert!(!policy.insecure_opt_out_supported);
    }
}
