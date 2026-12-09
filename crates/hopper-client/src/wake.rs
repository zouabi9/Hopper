//! Async client for the hopper-wake relay (one JSON line each way over TCP).

use std::time::Duration;

use hopper_wake::protocol::{HostInfo, MAX_REQUEST, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(5);
/// Per machine when looking for the relay on the tailnet.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Sends `req` to the relay at `relay` (`host[:port]`) and returns its answer.
/// A relay answer with `ok: false` is returned as an error.
pub async fn ask(relay: &str, req: &Request) -> Result<Response, String> {
    ask_within(relay, req, TIMEOUT).await
}

async fn ask_within(relay: &str, req: &Request, limit: Duration) -> Result<Response, String> {
    if relay.trim().is_empty() {
        return Err("No wake relay set. Add one in Settings.".into());
    }
    let target = crate::model::relay_target(relay);
    let resp = timeout(limit, exchange(&target, req))
        .await
        .map_err(|_| format!("{target} did not answer within {}s", limit.as_secs()))??;
    if resp.ok {
        Ok(resp)
    } else {
        Err(resp.message)
    }
}

/// Asks every candidate address at once for its host list and returns the
/// first (in `candidates` order) that answers as a relay, with its hosts.
pub async fn find(candidates: Vec<String>) -> Option<(String, Vec<HostInfo>)> {
    let probes = candidates.into_iter().map(|addr| async move {
        let r = ask_within(&addr, &Request::List, PROBE_TIMEOUT).await;
        (addr, r)
    });
    futures_join(probes)
        .await
        .into_iter()
        .find_map(|(addr, r)| r.ok().map(|resp| (addr, resp.hosts)))
}

/// Runs the futures concurrently and keeps their order.
async fn futures_join<F>(futs: impl IntoIterator<Item = F>) -> Vec<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let handles: Vec<_> = futs.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(v) = h.await {
            out.push(v);
        }
    }
    out
}

async fn exchange(target: &str, req: &Request) -> Result<Response, String> {
    let mut stream = TcpStream::connect(target)
        .await
        .map_err(|e| format!("can't reach the wake relay at {target}: {e}"))?;
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    debug_assert!(line.len() <= MAX_REQUEST);
    stream
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("sending to {target}: {e}"))?;
    let mut answer = String::new();
    BufReader::new(stream)
        .read_line(&mut answer)
        .await
        .map_err(|e| format!("reading from {target}: {e}"))?;
    serde_json::from_str(answer.trim())
        .map_err(|e| format!("unexpected answer from the relay at {target}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn fake_relay(reply: &'static str) -> String {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut line = String::new();
            BufReader::new(r).read_line(&mut line).await.unwrap();
            assert_eq!(line, "{\"op\":\"wake\",\"host\":\"pc\"}\n");
            w.write_all(reply.as_bytes()).await.unwrap();
        });
        addr
    }

    #[tokio::test]
    async fn wake_ok_and_err() {
        let req = Request::Wake { host: "pc".into() };
        let addr = fake_relay("{\"ok\":true,\"message\":\"sent\"}\n").await;
        assert_eq!(ask(&addr, &req).await.unwrap().message, "sent");
        let addr = fake_relay("{\"ok\":false,\"message\":\"unknown host pc\"}\n").await;
        assert_eq!(ask(&addr, &req).await.unwrap_err(), "unknown host pc");
        assert!(ask("", &req).await.is_err());
    }

    #[tokio::test]
    async fn find_picks_the_machine_that_answers() {
        let relay = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap().to_string();
            tokio::spawn(async move {
                let (s, _) = l.accept().await.unwrap();
                let (r, mut w) = s.into_split();
                let mut line = String::new();
                BufReader::new(r).read_line(&mut line).await.unwrap();
                w.write_all(b"{\"ok\":true,\"message\":\"1 hosts\",\"hosts\":[{\"name\":\"pc\",\"mac\":\"01:02:03:04:05:06\"}]}\n")
                    .await
                    .unwrap();
            });
            addr
        };
        // Nothing listens on the first one.
        let closed = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().to_string()
        };
        let (addr, hosts) = find(vec![closed, relay.clone()]).await.unwrap();
        assert_eq!(addr, relay);
        assert_eq!(hosts[0].name, "pc");
        assert!(find(vec![]).await.is_none());
    }
}
