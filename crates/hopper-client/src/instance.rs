//! One Hopper window per machine. Opening Hopper again (or the login item
//! starting it while it already runs) brings the running one forward instead
//! of starting a second copy that would fight over the host port.
//!
//! The first instance listens on a loopback TCP port; later ones connect,
//! say "show", and exit. Anything that can reach loopback can only ask the
//! window to show itself.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

const PORT: u16 = 47_309;
const SHOW: &str = "hopper show";

/// This process is the first: [`Primary::serve`] hears later launches.
pub struct Primary(TcpListener);

/// Claims the port, or asks the running Hopper to show itself and returns
/// `None`. If neither works (port taken by something else), runs anyway.
pub fn claim() -> Option<Primary> {
    claim_on(PORT)
}

fn claim_on(port: u16) -> Option<Primary> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpListener::bind(addr) {
        Ok(l) => Some(Primary(l)),
        Err(_) => match ask_to_show(addr) {
            Ok(()) => None,
            Err(e) => {
                log::warn!("port {port} is busy but not with Hopper ({e}); starting anyway");
                Some(Primary(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?))
            }
        },
    }
}

fn ask_to_show(addr: SocketAddr) -> std::io::Result<()> {
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(1))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(s, "{SHOW}")?;
    let mut answer = String::new();
    BufReader::new(s).read_line(&mut answer)?;
    if answer.trim() == "ok" {
        Ok(())
    } else {
        Err(std::io::Error::other("unexpected answer"))
    }
}

impl Primary {
    /// Calls `show` on its own thread whenever another launch asks.
    pub fn serve(self, show: impl Fn() + Send + 'static) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("hopper-instance".into())
            .spawn(move || {
                for conn in self.0.incoming().flatten() {
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut line = String::new();
                    let mut reader = BufReader::new(&conn);
                    if reader.read_line(&mut line).is_ok() && line.trim() == SHOW {
                        let _ = (&conn).write_all(b"ok\n");
                        // Queue the request before waking the app, so it
                        // finds it when it looks.
                        if tx.send(()).is_err() {
                            break;
                        }
                        show();
                    }
                }
            })
            .expect("spawn instance thread");
        rx
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn second_launch_asks_the_first_to_show() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let first = super::claim_on(port).expect("first claims");
        let (woke_tx, woke) = std::sync::mpsc::channel();
        let rx = first.serve(move || {
            let _ = woke_tx.send(());
        });
        assert!(super::claim_on(port).is_none(), "second defers to the first");
        // The app is woken, and then finds the request waiting.
        woke.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(rx.try_iter().count(), 1);
    }
}
