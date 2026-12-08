//! Owned, bounded obs-websocket v5 transport for the local OBS instance.
//!
//! The password is borrowed only while answering Hello; it is never retained.
//! Upstream tungstenite frame tracing must be suppressed by the application
//! logger because authentication proofs and OBS settings are private payloads.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use openwave_core::model::{ErrorCode, OperationError, Result};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{
    Error as WsError, Message, WebSocket, client::client_with_config, handshake::HandshakeError,
    protocol::WebSocketConfig,
};

const MAX_HTTP_BYTES: usize = 16 * 1024;
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_AUXILIARY_MESSAGES: usize = 256;
const MAX_PASSWORD_BYTES: usize = 4096;
const MAX_CHALLENGE_BYTES: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const RETRY_TICK: Duration = Duration::from_millis(5);

/// A definitive OBS rejection has a status code. Transport failures do not.
/// After request bytes have been written, losing the result leaves its outcome
/// unknown; callers must reread state rather than retry a mutation automatically.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{error}")]
pub struct ObsError {
    pub error: OperationError,
    pub status: Option<u16>,
    pub outcome_unknown: bool,
}
pub type ObsResult<T> = std::result::Result<T, ObsError>;

impl ObsError {
    pub fn known(error: OperationError) -> Self {
        Self {
            error,
            status: None,
            outcome_unknown: false,
        }
    }
    pub fn rejected(request_type: &str, status: u16) -> Self {
        Self {
            error: OperationError::unavailable(format!(
                "OBS rejected {request_type} (status {status})"
            )),
            status: Some(status),
            outcome_unknown: false,
        }
    }
}
impl From<OperationError> for ObsError {
    fn from(error: OperationError) -> Self {
        Self::known(error)
    }
}
impl From<ObsError> for OperationError {
    fn from(error: ObsError) -> Self {
        error.error
    }
}

/// Domain operations can use a deterministic fixture without a socket. Neither
/// implementation nor caller should retry a failed mutation implicitly.
pub trait ObsRequest {
    fn request(&mut self, request_type: &str, data: Value) -> ObsResult<Value>;
    fn check(&self) -> Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Limits {
    handshake: Duration,
    request: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(5),
            request: Duration::from_secs(5),
        }
    }
}

/// Checks deadlines even when the peer keeps sending partial frames, so a busy
/// websocket parser cannot postpone cancellation by avoiding WouldBlock.
struct BoundedSocket {
    stream: TcpStream,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    http_remaining: Option<usize>,
    written: u64,
}
impl BoundedSocket {
    fn check_io(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "OBS operation cancelled",
            ));
        }
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "OBS operation timed out",
            ));
        }
        Ok(())
    }
}
impl Read for BoundedSocket {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.check_io()?;
        if bytes.is_empty() {
            return Ok(0);
        }
        let length = bytes.len().min(self.http_remaining.unwrap_or(usize::MAX));
        if length == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "OBS HTTP upgrade exceeds its byte limit",
            ));
        }
        let count = self.stream.read(&mut bytes[..length])?;
        if let Some(remaining) = &mut self.http_remaining {
            *remaining -= count;
        }
        Ok(count)
    }
}
impl Write for BoundedSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check_io()?;
        let count = self.stream.write(bytes)?;
        self.written = self.written.saturating_add(count as u64);
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.check_io()?;
        self.stream.flush()
    }
}

/// One exclusively owned loopback connection, used only by an OBS worker.
/// It deliberately has no Debug implementation containing private payloads.
pub struct ObsClient {
    socket: WebSocket<BoundedSocket>,
    cancelled: Arc<AtomicBool>,
    limits: Limits,
    failed: bool,
    request_nonce: String,
    next_request: u64,
}

impl ObsClient {
    pub fn connect(port: u16, password: &str, cancelled: Arc<AtomicBool>) -> Result<Self> {
        Self::connect_with_limits(port, password, cancelled, Limits::default())
    }

    fn connect_with_limits(
        port: u16,
        password: &str,
        cancelled: Arc<AtomicBool>,
        limits: Limits,
    ) -> Result<Self> {
        if port == 0 || password.len() > MAX_PASSWORD_BYTES {
            return Err(OperationError::invalid(
                "Invalid OBS port or password length",
            ));
        }
        let deadline = Instant::now() + limits.handshake;
        check_progress(&cancelled, deadline)?;
        // A numeric address avoids DNS, proxy settings and redirects. A local
        // connection attempt itself is bounded independently of HTTP/OBS auth.
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|_| {
            OperationError::unavailable("Cannot connect to OBS on the selected port")
        })?;
        stream
            .set_nonblocking(true)
            .and_then(|_| stream.set_nodelay(true))
            .map_err(|_| OperationError::unavailable("Cannot configure the OBS connection"))?;
        check_progress(&cancelled, deadline)?;
        let stream = BoundedSocket {
            stream,
            cancelled: cancelled.clone(),
            deadline,
            http_remaining: Some(MAX_HTTP_BYTES),
            written: 0,
        };
        let config = WebSocketConfig::default()
            .read_buffer_size(8192)
            .write_buffer_size(0)
            .max_write_buffer_size(MAX_REQUEST_BYTES + 1024)
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let endpoint = format!("ws://127.0.0.1:{port}/");
        let mut handshake = client_with_config(endpoint, stream, Some(config));
        let (mut socket, response) = loop {
            check_progress(&cancelled, deadline)?;
            match handshake {
                Ok(connected) => break connected,
                Err(HandshakeError::Interrupted(interrupted)) => {
                    wait_progress(&cancelled, deadline)?;
                    handshake = interrupted.handshake();
                }
                Err(HandshakeError::Failure(_)) => {
                    check_progress(&cancelled, deadline)?;
                    return Err(OperationError::unavailable("OBS WebSocket upgrade failed"));
                }
            }
        };
        // No extensions were requested. Do not silently accept an unsupported
        // one even if the websocket implementation tolerates that HTTP header.
        if response.headers().contains_key("Sec-WebSocket-Extensions") {
            return Err(OperationError::unavailable(
                "OBS selected an unsupported WebSocket extension",
            ));
        }
        socket.get_mut().http_remaining = None;
        let mut client = Self {
            socket,
            cancelled,
            limits,
            failed: false,
            request_nonce: uuid::Uuid::new_v4().simple().to_string(),
            next_request: 0,
        };
        let mut auxiliary = 0;
        let hello = client.receive_json(deadline, &mut auxiliary)?;
        if opcode(&hello)? != 0 {
            return Err(protocol_error("OBS did not send Hello"));
        }
        let data = &hello["d"];
        if !data["rpcVersion"]
            .as_u64()
            .is_some_and(|version| version >= 1)
        {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "OBS does not support WebSocket RPC version 1",
            ));
        }
        let mut identify = json!({"rpcVersion":1,"eventSubscriptions":0});
        if let Some(auth) = data.get("authentication") {
            let salt = challenge_field(auth, "salt")?;
            let challenge = challenge_field(auth, "challenge")?;
            identify["authentication"] = authentication(password, salt, challenge).into();
        }
        client.send_json(json!({"op":1,"d":identify}), deadline)?;
        let identified = client.receive_json(deadline, &mut auxiliary)?;
        if opcode(&identified)? != 2 || identified["d"]["negotiatedRpcVersion"] != 1 {
            return Err(protocol_error(
                "OBS did not confirm WebSocket RPC version 1",
            ));
        }
        Ok(client)
    }

    fn invalidate(&mut self) {
        self.failed = true;
        let _ = self.socket.get_mut().stream.shutdown(Shutdown::Both);
    }

    fn send_json(&mut self, value: Value, deadline: Instant) -> Result<()> {
        let text = serde_json::to_string(&value)
            .map_err(|_| OperationError::invalid("Cannot encode an OBS request"))?;
        if text.len() > MAX_REQUEST_BYTES {
            return Err(OperationError::invalid(
                "OBS request exceeds its size limit",
            ));
        }
        self.socket.get_mut().deadline = deadline;
        check_progress(&self.cancelled, deadline)?;
        match self.socket.write(Message::Text(text.into())) {
            Ok(()) => {}
            // The frame is already queued. Only flush it: writing it again on
            // WouldBlock would duplicate the OBS operation.
            Err(error) if would_block(&error) => {}
            Err(_) => {
                check_progress(&self.cancelled, deadline)?;
                return Err(protocol_error("Cannot write to the OBS connection"));
            }
        }
        loop {
            check_progress(&self.cancelled, deadline)?;
            match self.socket.flush() {
                Ok(()) => return Ok(()),
                Err(error) if would_block(&error) => wait_progress(&self.cancelled, deadline)?,
                Err(_) => {
                    check_progress(&self.cancelled, deadline)?;
                    return Err(protocol_error("Cannot flush the OBS connection"));
                }
            }
        }
    }

    fn receive_json(&mut self, deadline: Instant, auxiliary: &mut usize) -> Result<Value> {
        self.socket.get_mut().deadline = deadline;
        loop {
            check_progress(&self.cancelled, deadline)?;
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(text.as_str())
                        .map_err(|_| protocol_error("OBS sent invalid JSON"));
                }
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => count_auxiliary(auxiliary)?,
                Ok(Message::Close(frame)) => {
                    return Err(match frame.map(|frame| u16::from(frame.code)) {
                        Some(4009) => {
                            protocol_error("OBS authentication failed; check the password")
                        }
                        Some(4010) => OperationError::new(
                            ErrorCode::Unsupported,
                            "OBS rejected WebSocket RPC version 1",
                        ),
                        _ => protocol_error("OBS closed the WebSocket connection"),
                    });
                }
                Ok(_) => return Err(protocol_error("OBS sent an unsupported WebSocket message")),
                Err(error) if would_block(&error) => wait_progress(&self.cancelled, deadline)?,
                Err(_) => {
                    check_progress(&self.cancelled, deadline)?;
                    return Err(protocol_error(
                        "OBS connection failed or exceeded its message limit",
                    ));
                }
            }
        }
    }

    fn request_inner(&mut self, request_type: &str, data: Value) -> ObsResult<Value> {
        self.check()?;
        if request_type.is_empty()
            || request_type.len() > 128
            || !request_type
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || !data.is_object()
        {
            return Err(OperationError::invalid("Invalid OBS request type or data").into());
        }
        self.next_request = self
            .next_request
            .checked_add(1)
            .ok_or_else(|| OperationError::unavailable("OBS request identity counter exhausted"))?;
        let identity = format!("openwave-{}-{}", self.request_nonce, self.next_request);
        let deadline = Instant::now() + self.limits.request;
        let before = self.socket.get_ref().written;
        let message = json!({"op":6,"d":{
            "requestType":request_type,"requestId":identity,"requestData":data
        }});
        if let Err(error) = self.send_json(message, deadline) {
            return Err(self.transport_failure(error, before));
        }
        let mut auxiliary = 0;
        loop {
            let message = match self.receive_json(deadline, &mut auxiliary) {
                Ok(message) => message,
                Err(error) => return Err(self.transport_failure(error, before)),
            };
            let op = match opcode(&message) {
                Ok(op) => op,
                Err(error) => return Err(self.transport_failure(error, before)),
            };
            if op == 5 {
                if let Err(error) = count_auxiliary(&mut auxiliary) {
                    return Err(self.transport_failure(error, before));
                }
                continue;
            }
            let response = &message["d"];
            let parsed = || -> Result<(bool, u16)> {
                if op != 7
                    || response["requestId"].as_str() != Some(identity.as_str())
                    || response["requestType"].as_str() != Some(request_type)
                {
                    return Err(protocol_error(
                        "OBS response does not match the outstanding request",
                    ));
                }
                let success = response["requestStatus"]["result"]
                    .as_bool()
                    .ok_or_else(|| protocol_error("OBS response has an invalid request status"))?;
                let status = response["requestStatus"]["code"]
                    .as_u64()
                    .and_then(|number| u16::try_from(number).ok())
                    .ok_or_else(|| protocol_error("OBS response has an invalid status code"))?;
                if success != (status == 100) {
                    return Err(protocol_error(
                        "OBS response has inconsistent success and status",
                    ));
                }
                Ok((success, status))
            };
            let (success, status) = match parsed() {
                Ok(status) => status,
                Err(error) => return Err(self.transport_failure(error, before)),
            };
            if !success {
                // Server comments can contain settings or other private text;
                // expose only the typed numeric rejection to the caller.
                return Err(ObsError::rejected(request_type, status));
            }
            return match response.get("responseData") {
                None => Ok(json!({})),
                Some(data) if data.is_object() => Ok(data.clone()),
                _ => Err(self.transport_failure(
                    protocol_error("OBS response data is not an object"),
                    before,
                )),
            };
        }
    }

    fn transport_failure(&mut self, error: OperationError, before: u64) -> ObsError {
        let outcome_unknown = self.socket.get_ref().written != before;
        self.invalidate();
        if outcome_unknown {
            ObsError {
                error: OperationError::unavailable(format!(
                    "{}; OBS request outcome unknown; inspect OBS before retrying",
                    error.message
                )),
                status: None,
                outcome_unknown: true,
            }
        } else {
            ObsError::known(error)
        }
    }
}

impl ObsRequest for ObsClient {
    fn request(&mut self, request_type: &str, data: Value) -> ObsResult<Value> {
        self.request_inner(request_type, data)
    }
    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(cancelled())
        } else if self.failed {
            Err(protocol_error("OBS connection is no longer available"))
        } else {
            Ok(())
        }
    }
}

impl Drop for ObsClient {
    fn drop(&mut self) {
        // Do not block on a close handshake or flush an uncertain queued
        // mutation from Drop. The worker exclusively owns and closes this TCP
        // stream; no reader/background task remains after it is dropped.
        let _ = self.socket.get_mut().stream.shutdown(Shutdown::Both);
    }
}

fn cancelled() -> OperationError {
    OperationError::new(ErrorCode::Cancelled, "OBS operation cancelled")
}
fn protocol_error(message: &str) -> OperationError {
    OperationError::unavailable(message)
}
fn check_progress(cancelled_flag: &AtomicBool, deadline: Instant) -> Result<()> {
    if cancelled_flag.load(Ordering::Acquire) {
        return Err(cancelled());
    }
    if Instant::now() >= deadline {
        return Err(protocol_error("OBS operation timed out"));
    }
    Ok(())
}
fn wait_progress(cancelled_flag: &AtomicBool, deadline: Instant) -> Result<()> {
    check_progress(cancelled_flag, deadline)?;
    thread::sleep(RETRY_TICK.min(deadline.saturating_duration_since(Instant::now())));
    check_progress(cancelled_flag, deadline)
}
fn would_block(error: &WsError) -> bool {
    matches!(error, WsError::Io(error) if error.kind() == io::ErrorKind::WouldBlock)
}
fn opcode(message: &Value) -> Result<u64> {
    if !message["d"].is_object() {
        return Err(protocol_error("OBS message data is not an object"));
    }
    message["op"]
        .as_u64()
        .ok_or_else(|| protocol_error("OBS message has no valid opcode"))
}
fn count_auxiliary(count: &mut usize) -> Result<()> {
    *count += 1;
    if *count > MAX_AUXILIARY_MESSAGES {
        return Err(protocol_error("OBS exceeded the unsolicited message limit"));
    }
    Ok(())
}
fn challenge_field<'a>(authentication: &'a Value, field: &str) -> Result<&'a str> {
    authentication[field]
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= MAX_CHALLENGE_BYTES)
        .ok_or_else(|| protocol_error("OBS sent an invalid authentication challenge"))
}
fn authentication(password: &str, salt: &str, challenge: &str) -> String {
    let mut secret = Sha256::new();
    secret.update(password.as_bytes());
    secret.update(salt.as_bytes());
    let secret = STANDARD.encode(secret.finalize());
    let mut answer = Sha256::new();
    answer.update(secret.as_bytes());
    answer.update(challenge.as_bytes());
    STANDARD.encode(answer.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, sync::mpsc};
    use tungstenite::{accept, protocol::CloseFrame, protocol::frame::coding::CloseCode};

    fn fixture(
        action: impl FnOnce(WebSocket<TcpStream>) + Send + 'static,
    ) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            action(accept(stream).unwrap());
        });
        (port, server)
    }
    fn read_json(server: &mut WebSocket<TcpStream>) -> Value {
        let Message::Text(text) = server.read().unwrap() else {
            panic!("expected JSON text")
        };
        serde_json::from_str(text.as_str()).unwrap()
    }
    fn send_json(server: &mut WebSocket<TcpStream>, message: Value) {
        server
            .send(Message::Text(message.to_string().into()))
            .unwrap();
    }
    fn identify(server: &mut WebSocket<TcpStream>) {
        send_json(server, json!({"op":0,"d":{"rpcVersion":1}}));
        let request = read_json(server);
        assert_eq!(
            request,
            json!({"op":1,"d":{"rpcVersion":1,"eventSubscriptions":0}})
        );
        send_json(server, json!({"op":2,"d":{"negotiatedRpcVersion":1}}));
    }
    fn response(request: &Value, status: u16, data: Value) -> Value {
        json!({"op":7,"d":{
            "requestId":request["d"]["requestId"],
            "requestType":request["d"]["requestType"],
            "requestStatus":{"result":status==100,"code":status},
            "responseData":data
        }})
    }
    fn flag() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }
    fn connect(port: u16, cancelled: Arc<AtomicBool>) -> ObsClient {
        ObsClient::connect_with_limits(
            port,
            "",
            cancelled,
            Limits {
                handshake: Duration::from_secs(1),
                request: Duration::from_millis(500),
            },
        )
        .unwrap()
    }

    #[test]
    fn authentication_matches_independent_sha256_base64_fixture() {
        assert_eq!(
            authentication(
                "supersecretpassword",
                "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=",
                "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY="
            ),
            "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4="
        );
    }

    #[test]
    fn authenticated_roundtrip_handles_events_and_preserves_numeric_rejection() {
        let (port, server) = fixture(move |mut server| {
            send_json(
                &mut server,
                json!({"op":0,"d":{"rpcVersion":1,"authentication":{"salt":"fixture salt","challenge":"fixture challenge"}}}),
            );
            let request = read_json(&mut server);
            assert_eq!(
                request["d"]["authentication"],
                authentication("fixture password", "fixture salt", "fixture challenge")
            );
            assert_eq!(request["d"]["eventSubscriptions"], 0);
            send_json(&mut server, json!({"op":2,"d":{"negotiatedRpcVersion":1}}));
            let first = read_json(&mut server);
            server.send(Message::Ping(vec![1, 2, 3].into())).unwrap();
            send_json(
                &mut server,
                json!({"op":5,"d":{"eventType":"InputMuteStateChanged","eventIntent":8,"eventData":{}}}),
            );
            send_json(&mut server, response(&first, 100, json!({"answer":42})));
            // The client's next operation flushes its automatic Pong before its
            // next JSON request; permit exactly that WebSocket control message.
            let second = loop {
                match server.read().unwrap() {
                    Message::Pong(_) => {}
                    Message::Text(text) => {
                        break serde_json::from_str::<Value>(text.as_str()).unwrap();
                    }
                    message => panic!("unexpected fixture message {message:?}"),
                }
            };
            assert_ne!(first["d"]["requestId"], second["d"]["requestId"]);
            let mut denied = response(&second, 604, json!({}));
            denied["d"]["requestStatus"]["comment"] = "private server detail".into();
            send_json(&mut server, denied);
        });
        let mut client = ObsClient::connect(port, "fixture password", flag()).unwrap();
        assert_eq!(
            client.request("GetVersion", json!({})).unwrap(),
            json!({"answer":42})
        );
        let rejected = client
            .request("GetInputVolume", json!({"inputName":"fixture"}))
            .unwrap_err();
        assert_eq!(rejected.status, Some(604));
        assert!(!rejected.outcome_unknown);
        assert!(!rejected.error.message.contains("private server detail"));
        server.join().unwrap();
    }

    #[test]
    fn wrong_identity_or_request_type_is_unknown_and_poisoned_not_retried() {
        for field in ["requestId", "requestType"] {
            let (port, server) = fixture(move |mut server| {
                identify(&mut server);
                let request = read_json(&mut server);
                let mut reply = response(&request, 100, json!({}));
                reply["d"][field] = "unrelated".into();
                send_json(&mut server, reply);
                assert!(
                    server.read().is_err(),
                    "client must close the ambiguous session"
                );
            });
            let mut client = connect(port, flag());
            let result = client
                .request(
                    "SetInputMute",
                    json!({"inputName":"fixture","inputMuted":true}),
                )
                .unwrap_err();
            assert!(result.outcome_unknown);
            assert_eq!(result.status, None);
            assert_eq!(result.error.code, ErrorCode::Unavailable);
            assert!(
                !client
                    .request("SetInputMute", json!({}))
                    .unwrap_err()
                    .outcome_unknown
            );
            server.join().unwrap();
        }
    }

    #[test]
    fn disconnect_after_request_never_reports_cancelled_or_applied() {
        let (port, server) = fixture(|mut server| {
            identify(&mut server);
            let _ = read_json(&mut server);
            server.close(None).unwrap();
        });
        let mut client = connect(port, flag());
        let error = client
            .request(
                "SetInputMute",
                json!({"inputName":"fixture","inputMuted":true}),
            )
            .unwrap_err();
        assert!(error.outcome_unknown);
        assert_eq!(error.error.code, ErrorCode::Unavailable);
        assert!(error.error.message.contains("outcome unknown"));
        server.join().unwrap();
    }

    #[test]
    fn cancellation_before_send_is_known_but_after_send_is_unknown() {
        let cancelled = flag();
        cancelled.store(true, Ordering::Release);
        assert_eq!(
            ObsClient::connect(4455, "not retained", cancelled)
                .err()
                .unwrap()
                .code,
            ErrorCode::Cancelled
        );
        let (sent, received) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            let _ = read_json(&mut server);
            sent.send(()).unwrap();
            let _ = released.recv_timeout(Duration::from_secs(2));
        });
        let cancelled = flag();
        let mut client = connect(port, cancelled.clone());
        let request = thread::spawn(move || {
            client.request(
                "SetInputMute",
                json!({"inputName":"fixture","inputMuted":true}),
            )
        });
        received.recv_timeout(Duration::from_secs(1)).unwrap();
        let start = Instant::now();
        cancelled.store(true, Ordering::Release);
        let error = request.join().unwrap().unwrap_err();
        assert!(start.elapsed() < Duration::from_millis(250));
        assert!(error.outcome_unknown);
        assert_eq!(error.error.code, ErrorCode::Unavailable);
        release.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn malformed_binary_oversize_and_unsolicited_flood_are_bounded() {
        for kind in 0..4 {
            let (port, server) = fixture(move |mut server| {
                identify(&mut server);
                let _ = read_json(&mut server);
                match kind {
                    0 => {
                        let _ = server.send(Message::Text("not JSON".into()));
                    }
                    1 => {
                        let _ = server.send(Message::Binary(vec![1, 2, 3].into()));
                    }
                    2 => {
                        let _ =
                            server.send(Message::Text("x".repeat(MAX_MESSAGE_BYTES + 1).into()));
                    }
                    _ => {
                        for _ in 0..=MAX_AUXILIARY_MESSAGES {
                            if server
                                .send(Message::Text(
                                    json!({"op":5,"d":{"eventType":"fixture"}})
                                        .to_string()
                                        .into(),
                                ))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
            let mut client = connect(port, flag());
            let started = Instant::now();
            let error = client.request("GetVersion", json!({})).unwrap_err();
            assert!(error.outcome_unknown);
            assert!(started.elapsed() < Duration::from_secs(2));
            server.join().unwrap();
        }
    }

    #[test]
    fn delayed_reply_times_out_without_reusing_or_repeating_request() {
        let (port, server) = fixture(|mut server| {
            identify(&mut server);
            let request = read_json(&mut server);
            thread::sleep(Duration::from_millis(200));
            let _ = server.send(Message::Text(
                response(&request, 100, json!({})).to_string().into(),
            ));
            assert!(server.read().is_err());
        });
        let mut client = ObsClient::connect_with_limits(
            port,
            "",
            flag(),
            Limits {
                handshake: Duration::from_secs(1),
                request: Duration::from_millis(60),
            },
        )
        .unwrap();
        let started = Instant::now();
        let error = client
            .request("SetInputMute", json!({"inputMuted":true}))
            .unwrap_err();
        assert!(error.outcome_unknown);
        assert!(started.elapsed() < Duration::from_millis(180));
        assert!(error.error.message.contains("timed out"));
        assert!(client.check().is_err());
        server.join().unwrap();
    }

    #[test]
    fn authentication_failure_does_not_expose_server_reason_or_password() {
        let (port, server) = fixture(|mut server| {
            send_json(
                &mut server,
                json!({"op":0,"d":{"rpcVersion":1,"authentication":{"salt":"salt","challenge":"challenge"}}}),
            );
            let _ = read_json(&mut server);
            server
                .close(Some(CloseFrame {
                    code: CloseCode::Library(4009),
                    reason: "sensitive reflected text".into(),
                }))
                .unwrap();
        });
        let error = ObsClient::connect(port, "never log this password", flag())
            .err()
            .unwrap();
        assert!(error.message.contains("authentication failed"));
        assert!(!error.message.contains("sensitive reflected text"));
        assert!(!error.message.contains("never log this password"));
        server.join().unwrap();
    }

    #[test]
    fn http_upgrade_limit_and_deadline_apply_before_obs_authentication() {
        for oversized in [false, true] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).unwrap();
                if oversized {
                    let _ = stream.write_all(
                        format!(
                            "HTTP/1.1 101 Switching Protocols\r\nX-Filler: {}",
                            "x".repeat(MAX_HTTP_BYTES + 1)
                        )
                        .as_bytes(),
                    );
                }
                thread::sleep(Duration::from_millis(200));
            });
            let started = Instant::now();
            let error = ObsClient::connect_with_limits(
                port,
                "",
                flag(),
                Limits {
                    handshake: Duration::from_millis(60),
                    request: Duration::from_secs(1),
                },
            )
            .err()
            .unwrap();
            assert!(started.elapsed() < Duration::from_millis(180));
            assert_eq!(error.code, ErrorCode::Unavailable);
            server.join().unwrap();
        }
    }
}
