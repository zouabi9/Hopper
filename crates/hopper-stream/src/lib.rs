//! Hopper's session transport, shared by the host and the client.
//!
//! One QUIC connection per session, over the tailnet:
//!
//! - a **control stream** (the first bidirectional stream, opened by the
//!   client) carries [`ClientMessage`]s and [`HostMessage`]s, postcard-encoded
//!   with a 4-byte length prefix ([`framing`]);
//! - **video** travels as unreliable QUIC datagrams, each frame split into
//!   fragments with a [`VideoFragmentHeader`] ([`fragment`]). A lost
//!   fragment loses the frame; the client then drops frames until the next
//!   keyframe and asks the host for one.
//!
//! The host side is [`host::serve`]; the client side is [`client::connect`].
//!
//! TLS uses a throwaway self-signed certificate and the client does not
//! verify it. That is deliberate: the tailnet (WireGuard) already encrypts
//! and authenticates both machines, and the host checks every connection
//! with Tailscale `WhoIs` before it sends anything. QUIC's TLS is only there
//! because QUIC requires it.

pub mod client;
pub mod clock;
pub mod fragment;
pub mod framing;
pub mod host;
pub mod quic;

pub use hopper_proto::{
    ClientMessage, Codec, Hello, HostMessage, HostStats, VideoFragmentHeader, Welcome,
};

/// Errors from setting up or running a session.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("QUIC setup failed: {0}")]
    Setup(String),
    #[error("could not connect: {0}")]
    Connect(#[from] quinn::ConnectError),
    #[error("connection lost: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("the host refused the session: {0}")]
    Refused(String),
    #[error("control stream: {0}")]
    Framing(#[from] framing::FramingError),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Application close codes on the QUIC connection.
pub mod close {
    use quinn::VarInt;

    /// Normal end of a session.
    pub const DONE: VarInt = VarInt::from_u32(0);
    /// The host's `WhoIs` check rejected the client.
    pub const UNAUTHORIZED: VarInt = VarInt::from_u32(1);
    /// Another client took over the host.
    pub const REPLACED: VarInt = VarInt::from_u32(2);
    /// The host could not start capture or encode.
    pub const HOST_ERROR: VarInt = VarInt::from_u32(3);
    /// Incompatible protocol version.
    pub const VERSION: VarInt = VarInt::from_u32(4);
    /// Someone at the host ended the session.
    pub const KICKED: VarInt = VarInt::from_u32(5);
}
