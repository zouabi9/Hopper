//! QUIC endpoints for the host (server) and client.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, Endpoint, ServerConfig, TransportConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::Error;

/// The server name the client asks for. Only used inside TLS.
pub const SERVER_NAME: &str = "hopper";

// ring, not aws-lc-rs: aws-lc needs CMake and NASM to build on Windows, and
// the WireGuard tunnel underneath is what actually protects the traffic.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn setup<E: std::fmt::Display>(e: E) -> Error {
    Error::Setup(e.to_string())
}

/// Bytes of datagrams QUIC may hold while congestion control lets them out.
/// The host keeps far less than this queued (see `FrameSink::send`); the
/// headroom is for keyframes, which are always sent.
pub(crate) const DATAGRAM_SEND_BUFFER: usize = 2 << 20;

/// Transport tuned for live video: big datagram buffers, keepalives so a
/// dead peer is noticed in seconds, and a larger initial congestion window so
/// the first keyframe doesn't crawl through slow start.
fn transport() -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    t.max_idle_timeout(Some(Duration::from_secs(10).try_into().expect("10s fits")));
    t.keep_alive_interval(Some(Duration::from_secs(2)));
    t.datagram_receive_buffer_size(Some(8 << 20));
    // Kept modest on purpose: on a congested link a deep queue only adds
    // latency. The sender skips frames that don't fit and sends a keyframe.
    t.datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    let mut cubic = quinn::congestion::CubicConfig::default();
    cubic.initial_window(512 * 1024);
    t.congestion_controller_factory(Arc::new(cubic));
    Arc::new(t)
}

/// A host endpoint listening on `bind`, with a fresh self-signed certificate.
pub fn server(bind: SocketAddr) -> Result<Endpoint, Error> {
    let cert = rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_string()]).map_err(setup)?;
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(setup)?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key)
        .map_err(setup)?;
    tls.alpn_protocols = vec![hopper_proto::ALPN.to_vec()];
    tls.max_early_data_size = 0;
    let mut cfg =
        ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).map_err(setup)?));
    cfg.transport_config(transport());
    Endpoint::server(cfg, bind).map_err(Error::Io)
}

/// A client endpoint bound to an ephemeral port of the right address family.
pub fn client(for_remote: SocketAddr) -> Result<Endpoint, Error> {
    let bind: SocketAddr = if for_remote.is_ipv6() {
        "[::]:0".parse().expect("valid")
    } else {
        "0.0.0.0:0".parse().expect("valid")
    };
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(setup)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TailnetTrust(provider())))
        .with_no_client_auth();
    tls.alpn_protocols = vec![hopper_proto::ALPN.to_vec()];
    let mut cfg = ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).map_err(setup)?));
    cfg.transport_config(transport());
    let mut ep = Endpoint::client(bind)?;
    ep.set_default_client_config(cfg);
    Ok(ep)
}

/// Accepts any host certificate (see the crate docs for why that is fine on a
/// tailnet) but still checks the handshake signatures, so the TLS session is
/// keyed to whatever certificate the host presented.
#[derive(Debug)]
struct TailnetTrust(Arc<CryptoProvider>);

impl ServerCertVerifier for TailnetTrust {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
