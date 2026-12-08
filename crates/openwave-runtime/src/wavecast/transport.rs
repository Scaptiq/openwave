//! A private, explicitly paired QUIC connection for Wave Cast audio and control.
//! Each side pins the other side's certificate DER. Application traffic is
//! available only after mutual TLS and an exact end-entity certificate match.

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rcgen::CertifiedKey;
use rustls::{
    RootCertStore,
    crypto::ring::default_provider,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
};
use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
    time::Duration,
};
use tokio::time::timeout;

const PEER_NAME: &str = "wavecast.openwave.invalid";
const ALPN: &[u8] = b"openwave-wavecast/1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const DATAGRAM_POLL: Duration = Duration::from_millis(250);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);
const KEEP_ALIVE: Duration = Duration::from_secs(4);
const MAX_CERTIFICATE_BYTES: usize = 4096;
const MAX_KEY_BYTES: usize = 4096;
const MAX_DATAGRAM_BYTES: usize = 1100;
const DATAGRAM_QUEUE_BYTES: usize = 64 * 1024;
const CONTROL_STREAMS: u32 = 4;
pub const MAX_CONTROL_BYTES: usize = 16 * 1024;
pub(super) const MAX_MIXER_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("Invalid Wave Cast identity: {0}")]
    Identity(&'static str),
    #[error("Wave Cast requires a running Tokio I/O runtime")]
    Runtime,
    #[error("Cannot bind Wave Cast UDP socket: {0}")]
    Bind(#[from] io::Error),
    #[error("Wave Cast TLS configuration failed: {0}")]
    Tls(String),
    #[error("Wave Cast peer did not present the pinned certificate")]
    PeerCertificate,
    #[error("Wave Cast {0} timed out")]
    Timeout(&'static str),
    #[error("Wave Cast endpoint has been closed")]
    Closed,
    #[error("The Wave Cast peer disconnected")]
    PeerClosed,
    #[error("Wave Cast QUIC error: {0}")]
    Quic(String),
    #[error("Invalid Wave Cast datagram size")]
    DatagramSize,
    #[error("Invalid Wave Cast control message size")]
    ControlSize,
}

pub type Result<T> = std::result::Result<T, TransportError>;

/// One local certificate and its private key. The key must stay local when
/// exchanging pins. There is deliberately no Debug or Serialize implementation.
pub struct Identity {
    certificate: CertificateDer<'static>,
    private_key: PrivatePkcs8KeyDer<'static>,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![PEER_NAME.into()]).map_err(tls_error)?;
        Self::from_der(cert.der().to_vec(), signing_key.serialize_der())
    }

    pub fn from_der(certificate: Vec<u8>, private_key_pkcs8: Vec<u8>) -> Result<Self> {
        if certificate.is_empty() || certificate.len() > MAX_CERTIFICATE_BYTES {
            return Err(TransportError::Identity("invalid DER certificate size"));
        }
        if private_key_pkcs8.is_empty() || private_key_pkcs8.len() > MAX_KEY_BYTES {
            return Err(TransportError::Identity("invalid PKCS#8 private key size"));
        }
        let identity = Self {
            certificate: CertificateDer::from(certificate),
            private_key: PrivatePkcs8KeyDer::from(private_key_pkcs8),
        };
        rustls::sign::CertifiedKey::from_der(
            vec![identity.certificate.clone()],
            identity.private_key(),
            &default_provider(),
        )
        .map_err(tls_error)?;
        Ok(identity)
    }

    pub fn certificate_der(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    pub fn private_key_pkcs8_der(&self) -> &[u8] {
        self.private_key.secret_pkcs8_der()
    }

    fn private_key(&self) -> PrivateKeyDer<'static> {
        self.private_key.clone_key().into()
    }
}

/// Owns the UDP socket. The caller owns endpoint lifetime and chooses exactly
/// one accept or connect operation for each session. No discovery is started.
pub struct Endpoint {
    inner: quinn::Endpoint,
    pin: CertificateDer<'static>,
}

impl Endpoint {
    /// Must be called from within a Tokio runtime with I/O and time enabled.
    pub fn bind(bind: SocketAddr, identity: &Identity, pinned_peer: &[u8]) -> Result<Self> {
        tokio::runtime::Handle::try_current().map_err(|_| TransportError::Runtime)?;
        if pinned_peer.is_empty() || pinned_peer.len() > MAX_CERTIFICATE_BYTES {
            return Err(TransportError::Identity("invalid peer certificate size"));
        }
        if pinned_peer == identity.certificate_der() {
            return Err(TransportError::Identity(
                "local and peer certificates must differ",
            ));
        }
        let pin = CertificateDer::from(pinned_peer.to_vec());
        let mut roots = RootCertStore::empty();
        roots.add(pin.clone()).map_err(tls_error)?;
        let provider = Arc::new(default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
                .build()
                .map_err(tls_error)?;

        let mut server_tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls_error)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![identity.certificate.clone()], identity.private_key())
            .map_err(tls_error)?;
        server_tls.alpn_protocols = vec![ALPN.to_vec()];
        server_tls.send_tls13_tickets = 0;
        server_tls.max_early_data_size = 0;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(
            QuicServerConfig::try_from(server_tls).map_err(tls_error)?,
        ));
        server
            .migration(false)
            .max_incoming(8)
            .incoming_buffer_size(12 * 1024)
            .incoming_buffer_size_total(96 * 1024);

        let mut client_tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(tls_error)?
            .with_root_certificates(roots)
            .with_client_auth_cert(vec![identity.certificate.clone()], identity.private_key())
            .map_err(tls_error)?;
        client_tls.alpn_protocols = vec![ALPN.to_vec()];
        client_tls.resumption = rustls::client::Resumption::disabled();
        client_tls.enable_early_data = false;
        let mut client = quinn::ClientConfig::new(Arc::new(
            QuicClientConfig::try_from(client_tls).map_err(tls_error)?,
        ));

        let transport = transport_config()?;
        server.transport_config(transport.clone());
        client.transport_config(transport);
        let mut inner = quinn::Endpoint::server(server, bind)?;
        inner.set_default_client_config(client);
        Ok(Self { inner, pin })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.inner.local_addr()?)
    }

    pub async fn accept(&self) -> Result<Peer> {
        let connection = timeout(HANDSHAKE_TIMEOUT, async {
            let incoming = self.inner.accept().await.ok_or(TransportError::Closed)?;
            incoming.await.map_err(quic_error)
        })
        .await
        .map_err(|_| TransportError::Timeout("accept"))??;
        self.check_peer(connection)
    }

    pub async fn connect(&self, peer: SocketAddr) -> Result<Peer> {
        let connecting = self.inner.connect(peer, PEER_NAME).map_err(quic_error)?;
        let connection = timeout(HANDSHAKE_TIMEOUT, connecting)
            .await
            .map_err(|_| TransportError::Timeout("connect"))?
            .map_err(quic_error)?;
        self.check_peer(connection)
    }

    pub fn close(&self, reason: &str) {
        self.inner.close(0u8.into(), close_reason(reason));
    }

    /// Keep the endpoint driver alive long enough to send the close frame
    /// before the session drops its Tokio runtime and UDP socket.
    pub(super) async fn drain(&self) {
        let _ = timeout(Duration::from_secs(2), self.inner.wait_idle()).await;
    }

    fn check_peer(&self, connection: quinn::Connection) -> Result<Peer> {
        // The TLS trust store checks validity and signature. Exact equality
        // additionally rejects a different leaf signed by the pinned key.
        let peer = connection
            .peer_identity()
            .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok());
        if !peer.is_some_and(|chain| chain.as_slice() == std::slice::from_ref(&self.pin)) {
            connection.close(1u8.into(), b"peer certificate mismatch");
            return Err(TransportError::PeerCertificate);
        }
        Ok(Peer(connection))
    }
}

#[derive(Clone)]
pub struct Peer(quinn::Connection);

impl Peer {
    pub fn remote_addr(&self) -> SocketAddr {
        self.0.remote_address()
    }

    pub(super) fn path_stats(&self) -> quinn::PathStats {
        self.0.stats().path
    }

    pub fn max_datagram_size(&self) -> Option<usize> {
        self.0
            .max_datagram_size()
            .map(|limit| limit.min(MAX_DATAGRAM_BYTES))
    }

    pub(super) fn datagram_send_buffer_space(&self) -> usize {
        self.0.datagram_send_buffer_space()
    }

    /// Old audio datagrams may be dropped by QUIC when its bounded queue fills.
    pub fn send_datagram(&self, data: &[u8]) -> Result<()> {
        if data.is_empty()
            || !self
                .max_datagram_size()
                .is_some_and(|limit| data.len() <= limit)
        {
            return Err(TransportError::DatagramSize);
        }
        self.0
            .send_datagram(data.to_vec().into())
            .map_err(quic_error)
    }

    /// An idle, healthy connection returns None so caller shutdown is bounded.
    pub async fn read_datagram(&self) -> Result<Option<Vec<u8>>> {
        let payload = match timeout(DATAGRAM_POLL, self.0.read_datagram()).await {
            Ok(result) => result.map_err(datagram_error)?,
            Err(_) => return Ok(None),
        };
        checked_datagram(&payload).map(Some)
    }

    /// Read only a datagram already queued by the QUIC driver.
    pub(super) fn try_read_datagram(&self) -> Result<Option<Vec<u8>>> {
        let mut read = pin!(self.0.read_datagram());
        match read.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => checked_datagram(&result.map_err(datagram_error)?).map(Some),
            Poll::Pending => Ok(None),
        }
    }

    /// Send one bounded reliable message. A control protocol that requires an
    /// application acknowledgement must wait for its own reply message.
    pub async fn send_control(&self, message: &[u8]) -> Result<()> {
        if message.is_empty() || message.len() > MAX_CONTROL_BYTES {
            return Err(TransportError::ControlSize);
        }
        timeout(CONTROL_TIMEOUT, async {
            let mut stream = self.0.open_uni().await.map_err(quic_error)?;
            let length = (message.len() as u32).to_be_bytes();
            stream.write_all(&length).await.map_err(quic_error)?;
            stream.write_all(message).await.map_err(quic_error)?;
            stream.finish().map_err(quic_error)
        })
        .await
        .map_err(|_| TransportError::Timeout("control send"))?
    }

    pub async fn receive_control(&self) -> Result<Vec<u8>> {
        timeout(CONTROL_TIMEOUT, async {
            let mut stream = self.0.accept_uni().await.map_err(quic_error)?;
            let data = stream
                .read_to_end(MAX_CONTROL_BYTES + 4)
                .await
                .map_err(quic_error)?;
            let (length, message) = data
                .split_first_chunk::<4>()
                .ok_or(TransportError::ControlSize)?;
            if message.is_empty() || u32::from_be_bytes(*length) as usize != message.len() {
                return Err(TransportError::ControlSize);
            }
            Ok(message.to_vec())
        })
        .await
        .map_err(|_| TransportError::Timeout("control receive"))?
    }

    pub(super) async fn open_mixer_stream(&self) -> Result<(quinn::SendStream, quinn::RecvStream)> {
        self.0.open_bi().await.map_err(quic_error)
    }

    pub(super) async fn accept_mixer_stream(
        &self,
    ) -> Result<(quinn::SendStream, quinn::RecvStream)> {
        self.0.accept_bi().await.map_err(quic_error)
    }

    pub fn close(&self, reason: &str) {
        self.0.close(0u8.into(), close_reason(reason));
    }
}

fn transport_config() -> Result<Arc<quinn::TransportConfig>> {
    // Keep a small number of bounded control streams and allow at most a
    // short datagram backlog. There is no reliable stream for audio media.
    const WINDOW: u32 = MAX_CONTROL_BYTES as u32 + 4;
    const MIXER_WINDOW: u32 = MAX_MIXER_BYTES as u32;
    const CONNECTION_WINDOW: u32 = WINDOW * CONTROL_STREAMS + MIXER_WINDOW;
    let mut transport = quinn::TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(1u8.into())
        .max_concurrent_uni_streams(CONTROL_STREAMS.into())
        .stream_receive_window(MIXER_WINDOW.into())
        .receive_window(CONNECTION_WINDOW.into())
        .send_window(u64::from(CONNECTION_WINDOW))
        .datagram_receive_buffer_size(Some(DATAGRAM_QUEUE_BYTES))
        .datagram_send_buffer_size(DATAGRAM_QUEUE_BYTES)
        .keep_alive_interval(Some(KEEP_ALIVE))
        .max_idle_timeout(Some(IDLE_TIMEOUT.try_into().map_err(quic_error)?));
    Ok(Arc::new(transport))
}

fn close_reason(reason: &str) -> &[u8] {
    let mut end = reason.len().min(128);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason.as_bytes()[..end]
}

fn tls_error(error: impl std::fmt::Display) -> TransportError {
    TransportError::Tls(error.to_string())
}

fn checked_datagram(payload: &[u8]) -> Result<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_DATAGRAM_BYTES {
        return Err(TransportError::DatagramSize);
    }
    Ok(payload.to_vec())
}

fn datagram_error(error: quinn::ConnectionError) -> TransportError {
    match error {
        quinn::ConnectionError::ApplicationClosed(close) if close.error_code.into_inner() == 0 => {
            TransportError::PeerClosed
        }
        error => quic_error(error),
    }
}

fn quic_error(error: impl std::fmt::Display) -> TransportError {
    TransportError::Quic(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(local: &Identity, remote: &Identity) -> Endpoint {
        Endpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            local,
            remote.certificate_der(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn paired_endpoints_exchange_control_and_stereo_sized_datagrams() {
        let alice = Identity::generate().unwrap();
        let bob = Identity::generate().unwrap();
        let listener = bind(&alice, &bob);
        let dialer = bind(&bob, &alice);
        let (a, b) = tokio::try_join!(
            listener.accept(),
            dialer.connect(listener.local_addr().unwrap())
        )
        .unwrap();
        assert_eq!(a.remote_addr(), dialer.local_addr().unwrap());
        assert_eq!(b.remote_addr(), listener.local_addr().unwrap());
        assert_eq!(a.try_read_datagram().unwrap(), None);
        let media_a = vec![7; 984];
        let media_b = vec![3; 984];
        a.send_datagram(&media_a).unwrap();
        b.send_datagram(&media_b).unwrap();
        let buffered_at_a = timeout(Duration::from_secs(2), async {
            loop {
                if let Some(payload) = a.try_read_datagram().unwrap() {
                    break payload;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        let (at_a, at_b) = tokio::join!(buffered_at_a, b.read_datagram());
        assert_eq!(at_a.unwrap(), media_b);
        assert_eq!(at_b.unwrap(), Some(media_a));
        tokio::try_join!(
            a.send_control(b"send five mixes"),
            b.send_control(b"receive five mixes")
        )
        .unwrap();
        let (at_a, at_b) = tokio::try_join!(a.receive_control(), b.receive_control()).unwrap();
        assert_eq!(at_a, b"receive five mixes");
        assert_eq!(at_b, b"send five mixes");
        assert!(matches!(
            a.send_datagram(&vec![0; MAX_DATAGRAM_BYTES + 1]),
            Err(TransportError::DatagramSize)
        ));
        assert!(matches!(
            a.send_control(&vec![0; MAX_CONTROL_BYTES + 1]).await,
            Err(TransportError::ControlSize)
        ));
        assert_eq!(a.read_datagram().await.unwrap(), None);
        a.close("finished");
        assert!(a.read_datagram().await.is_err());
    }

    #[tokio::test]
    async fn either_side_can_reject_an_unpaired_certificate() {
        let alice = Identity::generate().unwrap();
        let bob = Identity::generate().unwrap();
        let stranger = Identity::generate().unwrap();
        let wrong_client = bind(&stranger, &alice);
        let listener = bind(&alice, &bob);
        let attempt = wrong_client.connect(listener.local_addr().unwrap());
        let (incoming, _) = tokio::join!(listener.accept(), attempt);
        assert!(
            incoming.is_err(),
            "unpaired client certificate was accepted"
        );

        let dialer = bind(&bob, &stranger);
        let attempt = dialer.connect(listener.local_addr().unwrap());
        let (_, outgoing) = tokio::join!(listener.accept(), attempt);
        assert!(
            outgoing.is_err(),
            "unpaired server certificate was accepted"
        );
    }

    #[test]
    fn identity_der_roundtrip_rejects_mismatched_private_key() {
        let identity = Identity::generate().unwrap();
        let imported = Identity::from_der(
            identity.certificate_der().to_vec(),
            identity.private_key_pkcs8_der().to_vec(),
        )
        .unwrap();
        assert_eq!(identity.certificate_der(), imported.certificate_der());
        let stranger = Identity::generate().unwrap();
        assert!(
            Identity::from_der(
                identity.certificate_der().to_vec(),
                stranger.private_key_pkcs8_der().to_vec(),
            )
            .is_err()
        );
    }
}
