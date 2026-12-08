//! Wire protocol: the client sends one JSON request line, the relay answers with one JSON
//! response line and closes the connection. Easy to poke at with `nc` when debugging:
//!
//! ```text
//! $ echo '{"op":"list"}' | nc 100.101.102.103 9009
//! {"ok":true,"message":"2 hosts","hosts":[...]}
//! ```

use serde::{Deserialize, Serialize};

/// Longest request line the relay accepts, in bytes.
pub const MAX_REQUEST: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum Request {
    /// Send a magic packet for the named host.
    Wake { host: String },
    /// List the hosts this relay can wake.
    List,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<HostInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub name: String,
    pub mac: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Response {
    pub fn ok(message: impl Into<String>) -> Self {
        Response {
            ok: true,
            message: message.into(),
            hosts: Vec::new(),
        }
    }
    pub fn err(message: impl Into<String>) -> Self {
        Response {
            ok: false,
            message: message.into(),
            hosts: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_format() {
        let r: Request = serde_json::from_str(r#"{"op":"wake","host":"pc"}"#).unwrap();
        assert_eq!(r, Request::Wake { host: "pc".into() });
        let r: Request = serde_json::from_str(r#"{"op":"list"}"#).unwrap();
        assert_eq!(r, Request::List);
        assert!(serde_json::from_str::<Request>(r#"{"op":"reboot"}"#).is_err());
        assert_eq!(
            serde_json::to_string(&Request::Wake { host: "pc".into() }).unwrap(),
            r#"{"op":"wake","host":"pc"}"#
        );
    }
}
