//! Connections to mail servers, shared by everything that needs one.

use crate::model::{Security, Server};
use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, crypto::CryptoProvider, pki_types::ServerName};

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + std::fmt::Debug {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + std::fmt::Debug> Stream for T {}

const PATIENCE: Duration = Duration::from_secs(15);

/// The one cryptography library of the program. It is marked as deprecated only because it
/// lacks key exchanges against quantum computers, which mail servers hardly offer yet.
#[allow(deprecated)]
pub fn crypto() -> CryptoProvider {
    tokio_rustls::rustls::crypto::ring::default_provider()
}

/// One configuration for all connections, so a later one can continue an earlier TLS session.
fn tls() -> Result<Arc<ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt;
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(c) = CONFIG.get() {
        return Ok(c.clone());
    }
    let config = ClientConfig::builder_with_provider(Arc::new(crypto()))
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(CONFIG.get_or_init(|| Arc::new(config)).clone())
}

/// Connects to the first address that answers. A server can have several, and one that is dead
/// or behind a broken IPv6 line must not hold up the others.
pub async fn dial(host: &str, port: u16) -> Result<TcpStream> {
    let found = timeout(PATIENCE, tokio::net::lookup_host((host, port))).await;
    let found: Vec<SocketAddr> = match found {
        Ok(Ok(a)) => a.collect(),
        Ok(Err(_)) => bail!("There is no server called {host}. Check the name, or the internet connection"),
        Err(_) => bail!("Looking up {host} took too long. Check the internet connection"),
    };
    let (new, old): (Vec<_>, Vec<_>) = found.into_iter().partition(|a| a.is_ipv6());
    // One of each kind in turn.
    let mut order: Vec<SocketAddr> = Vec::new();
    for i in 0..new.len().max(old.len()) {
        order.extend(old.get(i).copied());
        order.extend(new.get(i).copied());
    }
    let mut tries: FuturesUnordered<_> = order
        .into_iter()
        .take(6)
        .enumerate()
        .map(|(i, a)| async move {
            sleep(Duration::from_millis(250 * i as u64)).await;
            TcpStream::connect(a).await
        })
        .collect();
    let mut last = None;
    let all = async {
        while let Some(r) = tries.next().await {
            match r {
                Ok(s) => return Some(s),
                Err(e) => last = Some(e),
            }
        }
        None
    };
    match timeout(PATIENCE, all).await {
        Ok(Some(s)) => {
            s.set_nodelay(true).ok();
            Ok(s)
        }
        Ok(None) => {
            let e = last.unwrap_or_else(|| std::io::ErrorKind::NotFound.into());
            Err(anyhow::Error::from(e).context(format!("{host} does not accept connections on port {port}")))
        }
        Err(_) => {
            let e = std::io::Error::new(std::io::ErrorKind::TimedOut, "no answer");
            Err(anyhow::Error::from(e).context(format!("{host} does not answer on port {port}")))
        }
    }
}

pub async fn secure(host: &str, stream: Box<dyn Stream>) -> Result<Box<dyn Stream>> {
    let name = ServerName::try_from(host.to_string()).map_err(|_| anyhow!("{host} is not a valid server name"))?;
    let stream = match timeout(PATIENCE, TlsConnector::from(tls()?).connect(name, stream)).await {
        Ok(r) => r.with_context(|| format!("No secure connection to {host}"))?,
        Err(_) => bail!("{host} stopped answering during the secure connection"),
    };
    Ok(Box::new(stream))
}

/// Whether a mail server greets here over a secure connection with a valid certificate. `receives`
/// says whether it is the server for reading or the one for sending.
pub async fn greets(server: &Server, receives: bool) -> bool {
    async fn line(s: &mut Box<dyn Stream>) -> Option<String> {
        let mut text = Vec::new();
        while text.len() < 2000 && !text.ends_with(b"\n") {
            text.push(s.read_u8().await.ok()?);
        }
        String::from_utf8(text).ok()
    }
    let hello = if receives { "* OK" } else { "220" };
    let talk = async {
        let mut s: Box<dyn Stream> = Box::new(dial(&server.host, server.port).await.ok()?);
        if server.security == Security::Tls {
            s = secure(&server.host, s).await.ok()?;
            return line(&mut s).await?.starts_with(hello).then_some(());
        }
        let mut answer = line(&mut s).await?;
        while !receives && answer.starts_with("220-") {
            answer = line(&mut s).await?;
        }
        if !answer.starts_with(hello) {
            return None;
        }
        if !receives {
            s.write_all(b"EHLO [127.0.0.1]\r\n").await.ok()?;
            while !line(&mut s).await?.starts_with("250 ") {}
        }
        s.write_all(if receives { b"a STARTTLS\r\n" } else { b"STARTTLS\r\n" }).await.ok()?;
        line(&mut s).await?.starts_with(if receives { "a OK" } else { "220" }).then_some(())?;
        secure(&server.host, s).await.ok().map(|_| ())
    };
    matches!(timeout(Duration::from_secs(4), talk).await, Ok(Some(())))
}
