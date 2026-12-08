//! A minimal HTTP/1.1 client for the LocalAPI, over whichever transport the
//! [`Endpoint`] names. One connection per request, as the Go client does.

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::{Endpoint, Error, Status, WhoIs};

/// tailscaled rejects LocalAPI requests whose Host header isn't this (or
/// localhost), as a guard against DNS-rebinding from browsers.
const HOST: &str = "local-tailscaled.sock";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// Client for the local Tailscale daemon's LocalAPI.
#[derive(Debug, Clone)]
pub struct LocalClient {
    endpoint: Endpoint,
    timeout: Duration,
}

impl LocalClient {
    /// Connects to the Tailscale install on this machine (see [`Endpoint::discover`]).
    pub fn discover() -> Result<Self, Error> {
        Ok(Self::new(Endpoint::discover()?))
    }

    pub fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Per-request timeout, connection included. Default 5 s.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// `GET /localapi/v0/status`: this node, all peers and their owners.
    pub async fn status(&self) -> Result<Status, Error> {
        self.get_json("/localapi/v0/status").await
    }

    /// `GET /localapi/v0/whois`: which node and user own the tailnet address
    /// `remote` (the peer address of an incoming connection).
    ///
    /// Returns [`Error::UnknownPeer`] when the address isn't a tailnet node.
    pub async fn whois(&self, remote: SocketAddr) -> Result<WhoIs, Error> {
        let path = format!(
            "/localapi/v0/whois?addr={}",
            query_escape(&remote.to_string())
        );
        match self.get_json(&path).await {
            Err(Error::Http { status: 404, .. }) => Err(Error::UnknownPeer(remote)),
            other => other,
        }
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        let body = tokio::time::timeout(self.timeout, self.get(path))
            .await
            .map_err(|_| Error::Timeout(self.timeout))??;
        serde_json::from_slice(&body).map_err(Error::Decode)
    }

    async fn get(&self, path: &str) -> Result<Bytes, Error> {
        let mut req = Request::get(path).header(hyper::header::HOST, HOST);
        if let Endpoint::Tcp {
            token: Some(token), ..
        } = &self.endpoint
        {
            let creds = base64::engine::general_purpose::STANDARD.encode(format!(":{token}"));
            req = req.header(hyper::header::AUTHORIZATION, format!("Basic {creds}"));
        }
        let req = req
            .body(Empty::<Bytes>::new())
            .expect("static request is valid");

        match &self.endpoint {
            #[cfg(unix)]
            Endpoint::Unix(path) => {
                let s = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(|e| connect_error(&self.endpoint, e))?;
                send(s, req).await
            }
            #[cfg(windows)]
            Endpoint::NamedPipe(name) => {
                let s = open_pipe(name)
                    .await
                    .map_err(|e| connect_error(&self.endpoint, e))?;
                send(s, req).await
            }
            Endpoint::Tcp { addr, .. } => {
                let s = tokio::net::TcpStream::connect(addr)
                    .await
                    .map_err(|e| connect_error(&self.endpoint, e))?;
                send(s, req).await
            }
        }
    }
}

async fn send<S>(stream: S, req: Request<Empty<Bytes>>) -> Result<Bytes, Error>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(Error::Protocol)?;
    let conn = tokio::spawn(conn);
    let resp = sender.send_request(req).await.map_err(Error::Protocol)?;
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .map_err(Error::Protocol)?
        .to_bytes();
    conn.abort();
    if status != StatusCode::OK {
        let message = String::from_utf8_lossy(&body).trim().to_string();
        return Err(match status {
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => Error::AccessDenied(message),
            _ => Error::Http {
                status: status.as_u16(),
                message,
            },
        });
    }
    Ok(body)
}

fn connect_error(ep: &Endpoint, e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        Error::AccessDenied(format!("cannot open Tailscale LocalAPI at {ep:?}: {e}"))
    } else {
        Error::NotRunning(format!("cannot reach Tailscale LocalAPI at {ep:?}: {e}"))
    }
}

#[cfg(windows)]
async fn open_pipe(
    name: &str,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    // ERROR_PIPE_BUSY: every server instance is in use; wait briefly and retry.
    const ERROR_PIPE_BUSY: i32 = 231;
    loop {
        match ClientOptions::new().open(name) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => return other,
        }
    }
}

/// Percent-escapes a query value. Addresses only contain `[0-9a-f.:%[]]`,
/// so this escapes everything outside the unreserved set.
fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::query_escape;

    #[test]
    fn escapes_ipv4_and_ipv6_addresses() {
        assert_eq!(query_escape("100.64.0.1:5000"), "100.64.0.1%3A5000");
        assert_eq!(
            query_escape("[fd7a:115c:a1e0::1]:5000"),
            "%5Bfd7a%3A115c%3Aa1e0%3A%3A1%5D%3A5000"
        );
    }
}
