use anyhow::{ensure, Context, Result};
use std::path::Path;
use tracing_subscriber::{fmt::writer::MakeWriterExt, EnvFilter};
use url::Url;

pub fn endpoint(
    server: Option<String>,
    ip: Option<std::net::IpAddr>,
    port: Option<u16>,
) -> Result<String> {
    let raw = match (server, ip, port) {
        (Some(s), None, None) => s,
        (None, Some(host), port) => format!(
            "http://{}",
            std::net::SocketAddr::new(host, port.unwrap_or(8484))
        ),
        _ => anyhow::bail!("Supply --server or --server-ip with an optional --server-port"),
    };
    let url = Url::parse(&raw).context("Invalid node server URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https" | "ws" | "wss")
            && url.host().is_some()
            && url.password().is_none()
            && url.username().is_empty()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Use a server URL without credentials, query or fragment. Supply a separate node token."
    );
    Ok(raw)
}

pub fn logging(path: Option<&Path>) -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if let Some(path) = path {
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(path).context("Opening node log file")?;
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::io::stderr.and(std::sync::Mutex::new(file)))
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ipv6_and_legacy_port_are_unambiguous() {
        let ip = "::1".parse().unwrap();
        assert_eq!(
            endpoint(None, Some(ip), Some(8888)).unwrap(),
            "http://[::1]:8888"
        );
        assert!(endpoint(Some("https://host".into()), Some(ip), None).is_err());
        assert!(endpoint(Some("https://user:secret@host/".into()), None, None).is_err());
        assert!(endpoint(Some("https://host?secret=value".into()), None, None).is_err());
    }
}
