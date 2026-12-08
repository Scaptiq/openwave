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
const IDLE_BUDGET: Duration = Duration::from_millis(100);
const MAX_IDLE_MESSAGES: usize = 32;
const MAX_IDLE_EVENT_BYTES: usize = 64 * 1024;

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
    observing_changes: bool,
    changes: bool,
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
            observing_changes: false,
            changes: false,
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

    /// Subscribe only to low-rate configuration, scene and input changes. The
    /// Identified acknowledgement must be consumed before another request.
    /// https://github.com/obsproject/obs-websocket/blob/master/docs/generated/protocol.md
    pub fn observe_changes(&mut self, enabled: bool) -> Result<()> {
        self.check()?;
        if self.observing_changes == enabled {
            return Ok(());
        }
        let result = (|| {
            let deadline = Instant::now() + self.limits.request;
            // Config | Scenes | Inputs, without volume meters or active-state
            // notifications. No event names, settings or payloads are retained.
            let subscriptions = if enabled {
                (1 << 1) | (1 << 2) | (1 << 3)
            } else {
                0
            };
            self.send_json(
                json!({"op":3,"d":{"eventSubscriptions":subscriptions}}),
                deadline,
            )?;
            self.observing_changes = enabled;
            self.changes = false;
            let mut auxiliary = 0;
            loop {
                let message = self.receive_json(deadline, &mut auxiliary)?;
                match opcode(&message)? {
                    5 => {
                        count_auxiliary(&mut auxiliary)?;
                        self.note_change();
                    }
                    2 if message["d"]["negotiatedRpcVersion"] == 1 => return Ok(()),
                    _ => return Err(protocol_error("OBS did not confirm the event subscription")),
                }
            }
        })();
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    pub fn take_changes(&mut self) -> bool {
        std::mem::take(&mut self.changes)
    }

    fn note_change(&mut self) {
        self.changes |= self.observing_changes;
    }

    /// Drive control frames without waiting for an application response. The
    /// worker calls this only while it has no outstanding request. WouldBlock
    /// preserves tungstenite's partial frame/message state for the next poll.
    pub fn poll_idle(&mut self) -> Result<()> {
        let result = self.poll_idle_inner();
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    fn poll_idle_inner(&mut self) -> Result<()> {
        self.check()?;
        let deadline = Instant::now() + IDLE_BUDGET;
        self.socket.get_mut().deadline = deadline;
        let mut messages = 0;
        loop {
            check_progress(&self.cancelled, deadline)?;
            // Ping and Close responses are queued by read(). Flush that queue
            // before reading again; never write a duplicate control frame.
            match self.socket.flush() {
                Ok(()) => {}
                Err(error) if would_block(&error) => return Ok(()),
                Err(_) => {
                    check_progress(&self.cancelled, deadline)?;
                    return Err(protocol_error("OBS closed the WebSocket connection"));
                }
            }
            match self.socket.read() {
                Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => {}
                Ok(Message::Text(text)) => {
                    if text.len() > MAX_IDLE_EVENT_BYTES {
                        return Err(protocol_error("OBS idle event exceeds its size limit"));
                    }
                    let message: Value = serde_json::from_str(text.as_str())
                        .map_err(|_| protocol_error("OBS sent invalid idle JSON"))?;
                    // Tolerate a bounded event burst, but a response without a request
                    // cannot become a later operation's response.
                    if opcode(&message)? != 5 {
                        return Err(protocol_error("OBS sent an unexpected idle message"));
                    }
                    self.note_change();
                }
                Ok(Message::Close(frame)) => {
                    let authentication_failed = frame
                        .as_ref()
                        .is_some_and(|frame| u16::from(frame.code) == 4009);
                    self.finish_idle_close(deadline)?;
                    return Err(if authentication_failed {
                        OperationError::new(
                            ErrorCode::Identity,
                            "OBS authentication failed; check the password",
                        )
                    } else {
                        protocol_error("OBS closed the WebSocket connection")
                    });
                }
                Ok(_) => {
                    return Err(protocol_error(
                        "OBS sent an unsupported idle WebSocket message",
                    ));
                }
                Err(error) if would_block(&error) => return Ok(()),
                Err(_) => {
                    check_progress(&self.cancelled, deadline)?;
                    return Err(protocol_error(
                        "OBS idle connection failed or exceeded its message limit",
                    ));
                }
            }
            messages += 1;
            if messages >= MAX_IDLE_MESSAGES {
                // Large imports and a slow desktop-keyring interaction can
                // leave a legitimate event backlog. Yield this bounded batch
                // to the worker; keep later frames queued for its next poll.
                return Ok(());
            }
        }
    }

    fn finish_idle_close(&mut self, deadline: Instant) -> Result<()> {
        // Acknowledge the peer's Close promptly. Waiting for the peer's TCP
        // closure is bounded independently of normal request deadlines.
        loop {
            if self.cancelled.load(Ordering::Acquire) {
                return Err(cancelled());
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
            match self.socket.flush() {
                Ok(()) => {}
                Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => return Ok(()),
                Err(error) if would_block(&error) => {
                    thread::sleep(
                        RETRY_TICK.min(deadline.saturating_duration_since(Instant::now())),
                    );
                    continue;
                }
                Err(_) => {
                    if self.cancelled.load(Ordering::Acquire) {
                        return Err(cancelled());
                    }
                    return Ok(());
                }
            }
            match self.socket.read() {
                Err(error) if would_block(&error) => {
                    thread::sleep(
                        RETRY_TICK.min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                // There is no outstanding application response. After Close,
                // any further result terminates this connection regardless.
                _ => {
                    if self.cancelled.load(Ordering::Acquire) {
                        return Err(cancelled());
                    }
                    return Ok(());
                }
            }
        }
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
                        Some(4009) => OperationError::new(
                            ErrorCode::Identity,
                            "OBS authentication failed; check the password",
                        ),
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
                self.note_change();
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

    #[test]
    fn subscription_acknowledgement_and_dirty_events_never_become_request_responses() {
        let (ready, waiting) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            assert_eq!(
                read_json(&mut server),
                json!({"op":3,"d":{"eventSubscriptions":14}})
            );
            send_json(
                &mut server,
                json!({"op":5,"d":{"eventType":"InputMuteStateChanged","eventIntent":8,"eventData":{"private":"discarded"}}}),
            );
            send_json(&mut server, json!({"op":2,"d":{"negotiatedRpcVersion":1}}));
            let request = read_json(&mut server);
            assert_eq!(request["d"]["requestType"], "GetVersion");
            send_json(
                &mut server,
                json!({"op":5,"d":{"eventType":"InputSettingsChanged","eventIntent":8}}),
            );
            send_json(
                &mut server,
                response(&request, 100, json!({"fixture":true})),
            );
            assert_eq!(
                read_json(&mut server),
                json!({"op":3,"d":{"eventSubscriptions":0}})
            );
            send_json(&mut server, json!({"op":2,"d":{"negotiatedRpcVersion":1}}));
            ready.send(()).unwrap();
            let _ = proceed.recv_timeout(Duration::from_secs(1));
        });
        let mut client = connect(port, flag());
        client.observe_changes(true).unwrap();
        assert!(client.take_changes());
        assert!(!client.take_changes());
        client.observe_changes(true).unwrap(); // Coalesces without another frame.
        assert_eq!(
            client.request("GetVersion", json!({})).unwrap(),
            json!({"fixture":true})
        );
        assert!(client.take_changes());
        client.observe_changes(false).unwrap();
        assert!(!client.take_changes());
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        let _ = release.send(());
        server.join().unwrap();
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
        assert_eq!(error.code, ErrorCode::Identity);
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

    fn idle_until<T>(client: &mut ObsClient, received: &mpsc::Receiver<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            client.poll_idle().unwrap();
            if let Ok(value) = received.try_recv() {
                return value;
            }
            assert!(Instant::now() < deadline, "idle socket fixture deadline");
            thread::sleep(RETRY_TICK);
        }
    }

    #[test]
    fn idle_ping_is_answered_and_never_duplicates_the_next_request() {
        let (ready, waiting) = mpsc::channel();
        let (pong, received) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            server.send(Message::Ping(vec![11, 22, 33].into())).unwrap();
            ready.send(()).unwrap();
            assert!(
                matches!(server.read().unwrap(), Message::Pong(bytes) if bytes.as_ref() == [11, 22, 33])
            );
            pong.send(()).unwrap();
            let request = read_json(&mut server);
            assert_eq!(request["d"]["requestType"], "SetInputMute");
            send_json(&mut server, response(&request, 100, json!({})));
            // No second application request may be written by polling/flushing.
            assert!(server.read().is_err());
        });
        let mut client = connect(port, flag());
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        // Idle polling must replace an old operation's expired deadline.
        client.socket.get_mut().deadline = Instant::now() - Duration::from_secs(1);
        idle_until(&mut client, &received);
        client
            .request(
                "SetInputMute",
                json!({"inputName":"fixture","inputMuted":true}),
            )
            .unwrap();
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn idle_peer_close_is_acknowledged_and_never_exposes_its_reason() {
        let (acknowledged, received) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            server
                .close(Some(CloseFrame {
                    code: CloseCode::Away,
                    reason: "private server detail".into(),
                }))
                .unwrap();
            assert!(matches!(server.read().unwrap(), Message::Close(_)));
            acknowledged.send(()).unwrap();
        });
        let mut client = connect(port, flag());
        let started = Instant::now();
        let error = loop {
            if let Err(error) = client.poll_idle() {
                break error;
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            thread::sleep(RETRY_TICK);
        };
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(!error.message.contains("private server detail"));
        assert!(!error.message.contains("outcome unknown"));
        received.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(client.check().is_err());
        server.join().unwrap();
    }

    #[test]
    fn cancelling_idle_poll_closes_its_owned_socket() {
        let (ready, waiting) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            ready.send(()).unwrap();
            assert!(server.read().is_err());
        });
        let stopping = flag();
        let mut client = connect(port, stopping.clone());
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        stopping.store(true, Ordering::Release);
        assert_eq!(client.poll_idle().unwrap_err().code, ErrorCode::Cancelled);
        assert!(client.failed);
        server.join().unwrap();
    }

    #[test]
    fn partial_idle_frames_and_fragmented_events_survive_would_block() {
        let (stage, reached) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let (pong, received) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            let prefix = br#"{"op":5,"d":{"eventType":"#;
            let suffix = br#""fixture"}}"#;
            let mut first = vec![0x01, prefix.len() as u8]; // Non-final Text.
            first.extend_from_slice(prefix);
            server.get_mut().write_all(&first[..1]).unwrap();
            stage.send(1).unwrap();
            proceed.recv_timeout(Duration::from_secs(1)).unwrap();
            server.get_mut().write_all(&first[1..3]).unwrap();
            stage.send(2).unwrap();
            proceed.recv_timeout(Duration::from_secs(1)).unwrap();
            let mut rest = first[3..].to_vec();
            rest.extend_from_slice(&[0x89, 1, 7]); // Ping inside fragmented Text.
            rest.extend_from_slice(&[0x80, suffix.len() as u8]); // Final continuation.
            rest.extend_from_slice(suffix);
            server.get_mut().write_all(&rest).unwrap();
            stage.send(3).unwrap();
            assert!(
                matches!(server.read().unwrap(), Message::Pong(bytes) if bytes.as_ref() == [7])
            );
            pong.send(()).unwrap();
            let request = read_json(&mut server);
            send_json(
                &mut server,
                response(&request, 100, json!({"still_aligned":true})),
            );
        });
        let mut client = connect(port, flag());
        for expected in [1, 2] {
            assert_eq!(
                reached.recv_timeout(Duration::from_secs(1)).unwrap(),
                expected
            );
            let started = Instant::now();
            client.poll_idle().unwrap();
            assert!(started.elapsed() < Duration::from_millis(250));
            assert!(client.check().is_ok());
            release.send(()).unwrap();
        }
        assert_eq!(reached.recv_timeout(Duration::from_secs(1)).unwrap(), 3);
        idle_until(&mut client, &received);
        assert_eq!(
            client.request("GetVersion", json!({})).unwrap()["still_aligned"],
            true
        );
        server.join().unwrap();
    }

    #[test]
    fn invalid_unsolicited_idle_messages_poison_the_connection_without_a_request() {
        for kind in 0..5 {
            let (ready, waiting) = mpsc::channel();
            let (release, proceed) = mpsc::channel();
            let (port, server) = fixture(move |mut server| {
                identify(&mut server);
                let messages = match kind {
                    0 => vec![Message::Text(
                        json!({"op":7,"d":{"requestId":"not outstanding"}})
                            .to_string()
                            .into(),
                    )],
                    1 => vec![Message::Text("not JSON".into())],
                    2 => vec![Message::Binary(vec![1, 2, 3].into())],
                    3 => vec![Message::Text("x".repeat(MAX_IDLE_EVENT_BYTES + 1).into())],
                    _ => {
                        let mut events: Vec<_> = (0..=MAX_IDLE_MESSAGES)
                            .map(|_| Message::Text(json!({"op":5,"d":{}}).to_string().into()))
                            .collect();
                        events.push(Message::Text(
                            json!({"op":7,"d":{"requestId":"not outstanding"}})
                                .to_string()
                                .into(),
                        ));
                        events
                    }
                };
                // Queue a single burst so the idle limit is independent of
                // thread scheduling and TCP packet boundaries.
                for message in messages {
                    server.write(message).unwrap();
                }
                server.flush().unwrap();
                ready.send(()).unwrap();
                let _ = proceed.recv_timeout(Duration::from_secs(1));
            });
            let mut client = connect(port, flag());
            waiting.recv_timeout(Duration::from_secs(1)).unwrap();
            let started = Instant::now();
            // A flushed TCP message can still arrive in multiple reads. In
            // particular the oversized text may end in a later idle poll.
            let error = loop {
                if let Err(error) = client.poll_idle() {
                    break error;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(1),
                    "invalid idle data must close the session (case {kind})"
                );
                thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(error.code, ErrorCode::Unavailable);
            assert!(!error.message.contains("outcome unknown"));
            assert!(started.elapsed() < Duration::from_millis(250));
            assert!(client.request("SetInputMute", json!({})).is_err());
            let _ = release.send(());
            server.join().unwrap();
        }
    }

    #[test]
    fn legitimate_idle_event_backlogs_yield_bounded_batches_and_keep_the_next_rpc_aligned() {
        let (ready, waiting) = mpsc::channel();
        let (drained, received) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let (port, server) = fixture(move |mut server| {
            identify(&mut server);
            assert_eq!(
                read_json(&mut server),
                json!({"op":3,"d":{"eventSubscriptions":14}})
            );
            send_json(&mut server, json!({"op":2,"d":{"negotiatedRpcVersion":1}}));
            for index in 0..(MAX_IDLE_MESSAGES * 3 + 1) {
                server
                    .write(Message::Text(
                        json!({"op":5,"d":{
                            "eventType":"InputMuteStateChanged", "eventIntent":8,
                            "eventData":{"inputName":format!("fixture-{index}"),"inputMuted":true}
                        }})
                        .to_string()
                        .into(),
                    ))
                    .unwrap();
            }
            // This pong is an observable barrier after the entire event burst.
            server
                .write(Message::Ping(b"backlog-drained".to_vec().into()))
                .unwrap();
            server.flush().unwrap();
            ready.send(()).unwrap();
            assert!(
                matches!(server.read().unwrap(), Message::Pong(bytes) if bytes.as_ref() == b"backlog-drained")
            );
            drained.send(()).unwrap();
            let request = read_json(&mut server);
            assert_eq!(request["d"]["requestType"], "GetVersion");
            send_json(
                &mut server,
                response(&request, 100, json!({"fixture":true})),
            );
            let _ = proceed.recv_timeout(Duration::from_secs(1));
        });
        let mut client = connect(port, flag());
        client.observe_changes(true).unwrap();
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        let started = Instant::now();
        let mut dirty_batches = 0;
        while received.try_recv().is_err() {
            let poll_started = Instant::now();
            client
                .poll_idle()
                .expect("valid event batches keep the session healthy");
            assert!(poll_started.elapsed() < Duration::from_millis(250));
            if client.take_changes() {
                dirty_batches += 1;
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            dirty_batches >= 4,
            "97 events need at least four bounded idle batches"
        );
        assert_eq!(
            client.request("GetVersion", json!({})).unwrap(),
            json!({"fixture":true})
        );
        assert!(!client.take_changes());
        let _ = release.send(());
        server.join().unwrap();
    }
}
