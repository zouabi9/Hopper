//! End-to-end tests against a fake tailscaled LocalAPI on each transport.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};

use hopper_tailscale::{Authorizer, Denied, Endpoint, Error, LocalClient, Policy, devices};

const STATUS: &str = include_str!("fixtures/status.json");
const WHOIS_PC: &str = include_str!("fixtures/whois_pc.json");
const TOKEN: &str = "0123456789abcdef";

/// Answers like tailscaled: requires the `local-tailscaled.sock` Host, checks the
/// basic-auth token when `token` is set, serves status and whois.
async fn handle(req: Request<Incoming>, token: Option<&'static str>) -> Response<Full<Bytes>> {
    let reply = |code: StatusCode, body: &str| {
        Response::builder()
            .status(code)
            .body(Full::new(Bytes::from(body.to_string())))
            .unwrap()
    };
    if req.headers().get("Host").map(|v| v.as_bytes()) != Some(b"local-tailscaled.sock") {
        return reply(StatusCode::FORBIDDEN, "invalid localapi request");
    }
    if let Some(token) = token {
        use base64::Engine as _;
        let want = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!(":{token}"))
        );
        if req.headers().get("Authorization").map(|v| v.as_bytes()) != Some(want.as_bytes()) {
            return reply(StatusCode::FORBIDDEN, "localapi: invalid token");
        }
    }
    match (req.uri().path(), req.uri().query()) {
        ("/localapi/v0/status", _) => reply(StatusCode::OK, STATUS),
        ("/localapi/v0/whois", Some("addr=100.101.1.11%3A50000")) => {
            reply(StatusCode::OK, WHOIS_PC)
        }
        ("/localapi/v0/whois", _) => reply(StatusCode::NOT_FOUND, "no match for IP:port"),
        _ => reply(StatusCode::NOT_FOUND, "404 page not found"),
    }
}

fn serve<S>(stream: S, token: Option<&'static str>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let svc = service_fn(move |req| async move {
            Ok::<_, std::convert::Infallible>(handle(req, token).await)
        });
        let _ = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), svc)
            .await;
    });
}

async fn tcp_server(token: Option<&'static str>) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            serve(s, token);
        }
    });
    addr
}

async fn exercise(client: LocalClient) {
    let status = client.status().await.unwrap();
    assert_eq!(devices(&status).len(), 6);

    let pc: SocketAddr = "100.101.1.11:50000".parse().unwrap();
    let whois = client.whois(pc).await.unwrap();
    assert_eq!(
        whois.user_profile.unwrap().login_name,
        "muhammed@example.com"
    );

    let stranger: SocketAddr = "192.168.1.99:50000".parse().unwrap();
    assert!(matches!(client.whois(stranger).await, Err(Error::UnknownPeer(a)) if a == stranger));

    let auth = Authorizer::new(client, Policy::default());
    let peer = auth.authorize(pc).await.unwrap().unwrap();
    assert_eq!(peer.node_name, "gaming-pc");
    assert_eq!(
        auth.authorize(stranger).await.unwrap(),
        Err(Denied::NotInTailnet(stranger))
    );
}

#[tokio::test]
async fn tcp_with_same_user_proof_token() {
    let addr = tcp_server(Some(TOKEN)).await;
    exercise(LocalClient::new(Endpoint::Tcp {
        addr,
        token: Some(TOKEN.into()),
    }))
    .await;
}

#[tokio::test]
async fn tcp_with_wrong_token_is_access_denied() {
    let addr = tcp_server(Some(TOKEN)).await;
    let client = LocalClient::new(Endpoint::Tcp {
        addr,
        token: Some("wrong".into()),
    });
    assert!(matches!(client.status().await, Err(Error::AccessDenied(_))));
}

#[tokio::test]
async fn nothing_listening_is_not_running() {
    // Bind then drop to get a port that is very likely closed.
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let client = LocalClient::new(Endpoint::Tcp { addr, token: None });
    assert!(matches!(client.status().await, Err(Error::NotRunning(_))));
}

#[tokio::test]
async fn silent_daemon_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            held.push(listener.accept().await.unwrap());
        }
    });
    let client = LocalClient::new(Endpoint::Tcp { addr, token: None })
        .with_timeout(Duration::from_millis(200));
    assert!(matches!(client.status().await, Err(Error::Timeout(_))));
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket() {
    let path = std::env::temp_dir().join(format!("hopper-ts-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        loop {
            let (s, _) = listener.accept().await.unwrap();
            serve(s, None);
        }
    });
    exercise(LocalClient::new(Endpoint::Unix(path.clone()))).await;
    let _ = std::fs::remove_file(&path);
}

#[cfg(windows)]
#[tokio::test]
async fn windows_named_pipe() {
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = format!(r"\\.\pipe\hopper-ts-test-{}", std::process::id());
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&name)
        .unwrap();
    let pipe_name = name.clone();
    tokio::spawn(async move {
        loop {
            server.connect().await.unwrap();
            let connected = server;
            server = ServerOptions::new().create(&pipe_name).unwrap();
            serve(connected, None);
        }
    });
    exercise(LocalClient::new(Endpoint::NamedPipe(name))).await;
}
