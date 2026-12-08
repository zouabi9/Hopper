//! Where the local Tailscale daemon serves its LocalAPI, per platform.
//!
//! - Windows: the named pipe `\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled`.
//! - macOS, Tailscale app from the App Store (`IPNExtension`): a localhost TCP
//!   port whose port and token are in the name of a `sameuserproof-PORT-TOKEN`
//!   file the extension keeps open, found with `lsof`.
//! - macOS, standalone Tailscale app ("macsys"): a localhost TCP port named by
//!   the `/Library/Tailscale/ipnport` symlink, with the token in
//!   `/Library/Tailscale/sameuserproof-PORT` (readable by the `admin` group).
//! - macOS with open-source `tailscaled`: `/var/run/tailscaled.socket`.
//! - Linux: `/var/run/tailscale/tailscaled.sock`.
//!
//! This mirrors Go's `tailscale.com/safesocket`.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

use crate::Error;

/// Default Windows pipe served by `tailscaled`.
pub const WINDOWS_PIPE: &str = r"\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled";
/// Socket of the open-source `tailscaled` on macOS.
pub const MACOS_TAILSCALED_SOCKET: &str = "/var/run/tailscaled.socket";
/// Socket of `tailscaled` on Linux.
pub const LINUX_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
/// Shared directory of the standalone macOS app.
pub const MACSYS_DIR: &str = "/Library/Tailscale";

/// Environment variable that overrides discovery. Accepts a socket path, a
/// pipe name (`\\.\pipe\...`), or `tcp://127.0.0.1:PORT[#TOKEN]`.
pub const ENV_OVERRIDE: &str = "HOPPER_TAILSCALE_LOCALAPI";

/// A way to reach the LocalAPI.
#[derive(Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Unix domain socket (Linux, macOS open-source `tailscaled`).
    #[cfg(unix)]
    Unix(PathBuf),
    /// Windows named pipe.
    #[cfg(windows)]
    NamedPipe(String),
    /// Localhost TCP, with the same-user-proof token sent as the basic-auth password.
    Tcp {
        addr: SocketAddr,
        token: Option<String>,
    },
}

impl std::fmt::Debug for Endpoint {
    // Hand-written so the token never ends up in logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(unix)]
            Endpoint::Unix(p) => f.debug_tuple("Unix").field(p).finish(),
            #[cfg(windows)]
            Endpoint::NamedPipe(p) => f.debug_tuple("NamedPipe").field(p).finish(),
            Endpoint::Tcp { addr, token } => f
                .debug_struct("Tcp")
                .field("addr", addr)
                .field("token", &token.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

impl Endpoint {
    /// Finds the LocalAPI of the Tailscale install on this machine.
    pub fn discover() -> Result<Endpoint, Error> {
        if let Ok(v) = std::env::var(ENV_OVERRIDE)
            && !v.is_empty()
        {
            return Endpoint::parse_override(&v);
        }
        platform_default()
    }

    /// Parses the value of [`ENV_OVERRIDE`].
    pub fn parse_override(v: &str) -> Result<Endpoint, Error> {
        if let Some(rest) = v.strip_prefix("tcp://") {
            let (addr, token) = match rest.split_once('#') {
                Some((a, t)) => (a, Some(t.to_string())),
                None => (rest, None),
            };
            let addr = addr
                .parse()
                .map_err(|_| Error::NotRunning(format!("bad {ENV_OVERRIDE} address: {addr}")))?;
            return Ok(Endpoint::Tcp { addr, token });
        }
        #[cfg(windows)]
        {
            Ok(Endpoint::NamedPipe(v.to_string()))
        }
        #[cfg(unix)]
        {
            Ok(Endpoint::Unix(PathBuf::from(v)))
        }
    }
}

#[cfg(windows)]
fn platform_default() -> Result<Endpoint, Error> {
    Ok(Endpoint::NamedPipe(WINDOWS_PIPE.to_string()))
}

#[cfg(target_os = "macos")]
fn platform_default() -> Result<Endpoint, Error> {
    // Same order as Go's safesocket: App Store app, then standalone app,
    // then the open-source daemon's socket.
    if let Some(ep) = macos_app_store_endpoint() {
        return Ok(ep);
    }
    match macsys_endpoint(Path::new(MACSYS_DIR)) {
        Ok(Some(ep)) => return Ok(ep),
        Ok(None) => {}
        Err(e) => return Err(e),
    }
    let sock = Path::new(MACOS_TAILSCALED_SOCKET);
    if sock.exists() {
        return Ok(Endpoint::Unix(sock.to_path_buf()));
    }
    Err(Error::NotRunning(
        "no Tailscale LocalAPI found; is the Tailscale app running and signed in?".into(),
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform_default() -> Result<Endpoint, Error> {
    Ok(Endpoint::Unix(PathBuf::from(LINUX_SOCKET)))
}

/// App Store build: ask `lsof` which `sameuserproof-PORT-TOKEN` file the
/// current user's `IPNExtension` process holds open.
#[cfg(target_os = "macos")]
fn macos_app_store_endpoint() -> Option<Endpoint> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let out = std::process::Command::new("/usr/sbin/lsof")
        .args(["-n", "-a", "-c", "IPNExtension", "-F", "n", "-u"])
        .arg(uid.to_string())
        .output()
        .ok()?;
    let (port, token) = parse_lsof_same_user_proof(&String::from_utf8_lossy(&out.stdout))?;
    Some(Endpoint::Tcp {
        addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        token: Some(token),
    })
}

/// Finds `.tailscale.ipn.macos/sameuserproof-PORT-TOKEN` in `lsof` output.
pub fn parse_lsof_same_user_proof(output: &str) -> Option<(u16, String)> {
    const NEEDLE: &str = ".tailscale.ipn.macos/sameuserproof-";
    output.lines().find_map(|line| {
        let rest = &line[line.find(NEEDLE)? + NEEDLE.len()..];
        let (port, token) = rest.split_once('-')?;
        let port = port.parse().ok()?;
        let token = token.trim();
        (!token.is_empty()).then(|| (port, token.to_string()))
    })
}

/// Standalone ("macsys") build: `DIR/ipnport` is a symlink whose target is the
/// port number, and `DIR/sameuserproof-PORT` holds the token.
///
/// Returns `Ok(None)` when that install isn't present, and an error when it is
/// present but the token can't be read (the user isn't in the `admin` group).
pub fn macsys_endpoint(dir: &Path) -> Result<Option<Endpoint>, Error> {
    let Ok(target) = std::fs::read_link(dir.join("ipnport")) else {
        return Ok(None);
    };
    let Some(port) = target.to_str().and_then(|s| s.trim().parse::<u16>().ok()) else {
        return Ok(None);
    };
    let token_path = dir.join(format!("sameuserproof-{port}"));
    let token = std::fs::read_to_string(&token_path).map_err(|e| {
        Error::NotRunning(format!(
            "Tailscale is running but {} is not readable ({e}); Hopper must run as an admin user",
            token_path.display()
        ))
    })?;
    Ok(Some(Endpoint::Tcp {
        addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        token: Some(token.trim().to_string()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_output_gives_port_and_token() {
        let out = "p812\nf4\nn/Users/m/Library/Group Containers/io.tailscale.ipn.macos/sameuserproof-49152-3f2a9c0d1e\nf5\nn127.0.0.1:49152\n";
        assert_eq!(
            parse_lsof_same_user_proof(out),
            Some((49152, "3f2a9c0d1e".to_string()))
        );
    }

    #[test]
    fn lsof_output_without_proof_file() {
        assert_eq!(parse_lsof_same_user_proof("p812\nf4\nn/dev/null\n"), None);
        assert_eq!(parse_lsof_same_user_proof(""), None);
        // Port that isn't a number.
        assert_eq!(
            parse_lsof_same_user_proof("n/x/io.tailscale.ipn.macos/sameuserproof-abc-def"),
            None
        );
    }

    #[test]
    fn override_parsing() {
        let ep = Endpoint::parse_override("tcp://127.0.0.1:41112#tok").unwrap();
        assert_eq!(
            ep,
            Endpoint::Tcp {
                addr: "127.0.0.1:41112".parse().unwrap(),
                token: Some("tok".into())
            }
        );
        let ep = Endpoint::parse_override("tcp://127.0.0.1:41112").unwrap();
        assert!(matches!(ep, Endpoint::Tcp { token: None, .. }));
        assert!(Endpoint::parse_override("tcp://nope").is_err());
    }

    #[test]
    fn debug_hides_token() {
        let ep = Endpoint::Tcp {
            addr: "127.0.0.1:1".parse().unwrap(),
            token: Some("secret".into()),
        };
        assert!(!format!("{ep:?}").contains("secret"));
    }

    #[cfg(unix)]
    #[test]
    fn macsys_reads_port_symlink_and_token() {
        let dir = std::env::temp_dir().join(format!("hopper-macsys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(macsys_endpoint(&dir).unwrap().is_none());

        std::os::unix::fs::symlink("50123", dir.join("ipnport")).unwrap();
        // Symlink present but token file missing: a clear error.
        assert!(macsys_endpoint(&dir).is_err());

        std::fs::write(dir.join("sameuserproof-50123"), "abcdef\n").unwrap();
        let ep = macsys_endpoint(&dir).unwrap().unwrap();
        assert_eq!(
            ep,
            Endpoint::Tcp {
                addr: "127.0.0.1:50123".parse().unwrap(),
                token: Some("abcdef".into())
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
