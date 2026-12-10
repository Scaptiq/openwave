//! Owns one manually started Wave Cast session and all its network/audio work.
use super::{
    AudioPlan, AudioStats,
    remote::{self, MixerRequest, MixerSnapshot, WaveCastLoopProtection},
    run_audio_notifying,
    transport::{Endpoint, Peer, TransportError},
    transport_error,
};
use crate::{controller::RuntimeHandle, paths::RuntimePaths};
use openwave_core::model::{AppSnapshot, ErrorCode, Lifecycle, OperationError, Result};
use std::{
    net::{IpAddr, SocketAddr},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc, oneshot};

const ROUTE_TIMEOUT: Duration = Duration::from_secs(8);
const OBSERVE_INTERVAL: Duration = Duration::from_millis(100);

pub struct SessionConfig {
    pub bind: SocketAddr,
    /// No remote address means listen for the explicitly pinned peer.
    pub connect: Option<SocketAddr>,
    pub peer_certificate: Vec<u8>,
    pub audio: AudioPlan,
    pub allow_remote_mixer: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Preparing,
    Waiting {
        local_addr: SocketAddr,
    },
    Connecting {
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
    },
    Running {
        local_addr: SocketAddr,
        peer_addr: SocketAddr,
    },
    Stopped,
    Error(OperationError),
}

/// Current network RTT and counters from the latest sampling interval, which
/// is approximately one second. Audio directions that are disabled are absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSnapshot {
    pub network_rtt: Duration,
    /// Outgoing QUIC packets declared lost by the local transport.
    pub lost_network_packets: u64,
    /// Audio blocks queued for the transport.
    pub sent_audio_blocks: Option<u64>,
    pub receive_audio: Option<ReceiveAudioQuality>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiveAudioQuality {
    /// Incoming audio blocks accepted by the jitter buffers.
    pub received_blocks: u64,
    pub concealed_blocks: u64,
    pub rebufferings: u64,
    pub playback_backpressure: u64,
}

struct LinkCounters {
    lost_network_packets: u64,
    sent: u64,
    received: u64,
    concealed: u64,
    rebufferings: u64,
    playback_backpressure: u64,
}

impl LinkCounters {
    fn new(lost_network_packets: u64, audio: &AudioStats) -> Self {
        Self {
            lost_network_packets,
            sent: audio.sent,
            received: audio.received,
            concealed: audio.lost_at_playout,
            rebufferings: audio.receive_lanes.iter().map(|lane| lane.rebuffered).sum(),
            playback_backpressure: audio.unavailable_playback_pipe,
        }
    }

    fn since(&self, before: &Self, network_rtt: Duration, plan: &AudioPlan) -> LinkSnapshot {
        LinkSnapshot {
            network_rtt,
            lost_network_packets: self
                .lost_network_packets
                .saturating_sub(before.lost_network_packets),
            sent_audio_blocks: (!plan.send.is_empty())
                .then(|| self.sent.saturating_sub(before.sent)),
            receive_audio: (!plan.receive.is_empty()).then(|| ReceiveAudioQuality {
                received_blocks: self.received.saturating_sub(before.received),
                concealed_blocks: self.concealed.saturating_sub(before.concealed),
                rebufferings: self.rebufferings.saturating_sub(before.rebufferings),
                playback_backpressure: self
                    .playback_backpressure
                    .saturating_sub(before.playback_backpressure),
            }),
        }
    }
}

struct SessionState {
    status: SessionStatus,
    link: Option<LinkSnapshot>,
}

struct Shared {
    state: Mutex<SessionState>,
    cancel: AtomicBool,
    stop: Notify,
}

impl Shared {
    fn set_status(&self, status: SessionStatus) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.status = status;
        state.link = None;
    }

    fn set_link(&self, link: Option<LinkSnapshot>) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).link = link;
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn streaming(&self) -> bool {
        !self.cancelled()
            && matches!(
                self.state.lock().unwrap_or_else(|p| p.into_inner()).status,
                SessionStatus::Running { .. }
            )
    }
}

/// Keep this owner until the session stops. Requests and status reads are
/// nonblocking apart from the short status lock. Joining or dropping a live
/// session may wait for its media helpers to exit.
pub struct Session {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    mixer: mpsc::Sender<remote::Job>,
}

struct MixerLink {
    handle: Option<RuntimeHandle>,
    queue: mpsc::Receiver<remote::Job>,
}

impl Session {
    pub fn start(
        paths: RuntimePaths,
        handle: RuntimeHandle,
        config_root: PathBuf,
        config: SessionConfig,
    ) -> Result<Self> {
        let snapshot_handle = handle.clone();
        Self::start_inner(
            paths,
            move || snapshot_handle.snapshot(),
            Some(handle),
            config_root,
            config,
        )
    }

    fn start_inner(
        paths: RuntimePaths,
        snapshot: impl Fn() -> Arc<AppSnapshot> + Send + 'static,
        handle: Option<RuntimeHandle>,
        config_root: PathBuf,
        config: SessionConfig,
    ) -> Result<Self> {
        config.audio.offer()?;
        if config.peer_certificate.is_empty() {
            return Err(OperationError::invalid(
                "A Wave Cast peer certificate is required",
            ));
        }
        if let Some(peer) = config.connect
            && (peer.port() == 0
                || peer.ip().is_unspecified()
                || peer.ip().is_multicast()
                || matches!(peer.ip(), IpAddr::V4(ip) if ip.is_broadcast()))
        {
            return Err(OperationError::invalid(
                "Enter a unicast Wave Cast peer address and port",
            ));
        }
        if snapshot().lifecycle != Lifecycle::Running {
            return Err(OperationError::new(
                ErrorCode::Frozen,
                "OpenWave is not running",
            ));
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(SessionState {
                status: SessionStatus::Preparing,
                link: None,
            }),
            cancel: AtomicBool::new(false),
            stop: Notify::new(),
        });
        let loop_guard = Arc::new(WaveCastLoopProtection {
            sends: config.audio.send.clone(),
            receives: config
                .audio
                .receive
                .iter()
                .map(|lane| lane.input.clone())
                .collect(),
        });
        if let Some(handle) = &handle {
            handle.guard_wavecast_loop(&loop_guard);
        }
        let worker_shared = shared.clone();
        let (mixer, queue) = mpsc::channel(1);
        let worker = thread::Builder::new()
            .name("openwave-wavecast".into())
            .spawn(move || {
                // The local loop guard lives exactly as long as the session.
                let _loop_guard = loop_guard;
                let result = panic::catch_unwind(AssertUnwindSafe(|| {
                    if worker_shared.cancelled() {
                        return Ok(());
                    }
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(run(
                        &paths,
                        &snapshot,
                        &config_root,
                        &config,
                        &worker_shared,
                        MixerLink { handle, queue },
                    ))
                }));
                worker_shared.set_status(match result {
                    Ok(Ok(())) => SessionStatus::Stopped,
                    Ok(Err(error)) if error.code == ErrorCode::Cancelled => SessionStatus::Stopped,
                    Ok(Err(error)) => SessionStatus::Error(error),
                    Err(_) => SessionStatus::Error(OperationError::unavailable(
                        "The Wave Cast session worker panicked",
                    )),
                });
            })?;
        Ok(Self {
            shared,
            worker: Some(worker),
            mixer,
        })
    }

    pub fn status(&self) -> SessionStatus {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .status
            .clone()
    }

    /// The latest complete sample for this session, while it is streaming.
    pub fn link_snapshot(&self) -> Option<LinkSnapshot> {
        if self.shared.cancelled() {
            return None;
        }
        self.shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .link
    }

    pub fn request_stop(&self) {
        self.shared.cancel.store(true, Ordering::Release);
        self.shared.stop.notify_one();
    }

    /// Queue a request for the connected peer without blocking the caller.
    pub fn remote_mixer(
        &self,
        request: MixerRequest,
    ) -> Result<oneshot::Receiver<Result<MixerSnapshot>>> {
        if !self.shared.streaming() {
            return Err(OperationError::unavailable("Wave Cast is not streaming"));
        }
        let (response, receive) = oneshot::channel();
        self.mixer
            .try_send(remote::Job { request, response })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    OperationError::new(ErrorCode::Busy, "The remote mixer is busy")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    OperationError::unavailable("The Wave Cast session ended")
                }
            })?;
        Ok(receive)
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn join(&mut self) -> Result<SessionStatus> {
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| {
                OperationError::unavailable("The Wave Cast session worker panicked")
            })?;
        }
        Ok(self.status())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.request_stop();
        if let Err(error) = self.join() {
            log::warn!("Failed to join Wave Cast session: {error}");
        }
    }
}

async fn watch_stop(shared: &Shared, snapshot: &impl Fn() -> Arc<AppSnapshot>) {
    while !shared.cancelled() && snapshot().lifecycle == Lifecycle::Running {
        tokio::select! {
            _ = shared.stop.notified() => {}
            _ = tokio::time::sleep(OBSERVE_INTERVAL) => {}
        }
    }
    shared.cancel.store(true, Ordering::Release);
}

async fn wait_for_routes(plan: &AudioPlan, snapshot: &impl Fn() -> Arc<AppSnapshot>) -> Result<()> {
    let deadline = Instant::now() + ROUTE_TIMEOUT;
    loop {
        match plan.ports(&snapshot()) {
            Ok(_) => return Ok(()),
            Err(error) if error.code == ErrorCode::Unavailable && Instant::now() < deadline => {
                tokio::time::sleep(OBSERVE_INTERVAL).await;
            }
            Err(error) => return Err(error),
        }
    }
}

async fn run(
    paths: &RuntimePaths,
    snapshot: &impl Fn() -> Arc<AppSnapshot>,
    config_root: &Path,
    config: &SessionConfig,
    shared: &Shared,
    mixer: MixerLink,
) -> Result<()> {
    // Let the controller converge on freshly created receive inputs before
    // opening a socket. Stopping the session or closing the app cancels this wait.
    tokio::select! {
        biased;
        _ = watch_stop(shared, snapshot) => return Ok(()),
        result = wait_for_routes(&config.audio, snapshot) => result?,
    }
    let identity = super::identity::load_or_create(config_root)?;
    if shared.cancelled() || snapshot().lifecycle != Lifecycle::Running {
        return Ok(());
    }
    let endpoint = Endpoint::bind(config.bind, &identity, &config.peer_certificate)
        .map_err(transport_error)?;
    let local_addr = endpoint.local_addr().map_err(transport_error)?;
    let paired = tokio::select! {
        biased;
        _ = watch_stop(shared, snapshot) => Ok(None),
        result = pair(&endpoint, local_addr, config.connect, shared) => result.map(Some),
    };
    let result = match &paired {
        Ok(Some(peer)) => tokio::select! {
            biased;
            _ = watch_stop(shared, snapshot) => Ok(()),
            result = run_peer(peer, local_addr, paths, snapshot, config, shared, mixer) => result,
        },
        Ok(None) => Ok(()),
        Err(error) => Err(error.clone()),
    };
    // Drop media and outstanding mixer receipts before draining. Retain the
    // paired connection itself so the driver can send the close frame.
    endpoint.close("OpenWave Wave Cast stopped");
    endpoint.drain().await;
    result
}

async fn accept_paired(endpoint: &Endpoint) -> Result<Peer> {
    loop {
        match endpoint.accept().await {
            Ok(peer) => return Ok(peer),
            Err(TransportError::Timeout(_)) => {}
            Err(TransportError::Quic(_) | TransportError::PeerCertificate) => {
                // Failed incoming handshakes do not close a manually opened
                // listener or allow a burst of retries to monopolize it.
                tokio::time::sleep(OBSERVE_INTERVAL).await;
            }
            Err(error) => return Err(transport_error(error)),
        }
    }
}

async fn pair(
    endpoint: &Endpoint,
    local_addr: SocketAddr,
    connect: Option<SocketAddr>,
    shared: &Shared,
) -> Result<Peer> {
    if let Some(peer_addr) = connect {
        shared.set_status(SessionStatus::Connecting {
            local_addr,
            peer_addr,
        });
        endpoint.connect(peer_addr).await.map_err(transport_error)
    } else {
        shared.set_status(SessionStatus::Waiting { local_addr });
        accept_paired(endpoint).await
    }
}

async fn run_peer(
    peer: &Peer,
    local_addr: SocketAddr,
    paths: &RuntimePaths,
    snapshot: &impl Fn() -> Arc<AppSnapshot>,
    config: &SessionConfig,
    shared: &Shared,
    mixer: MixerLink,
) -> Result<()> {
    let peer_addr = peer.remote_addr();
    shared.set_status(SessionStatus::Connecting {
        local_addr,
        peer_addr,
    });
    let mut previous = None;
    let audio = run_audio_notifying(
        peer,
        paths,
        &config.audio,
        snapshot,
        &shared.cancel,
        || {
            shared.set_status(SessionStatus::Running {
                local_addr,
                peer_addr,
            });
        },
        |stats| {
            let path = peer.path_stats();
            let counters = LinkCounters::new(path.lost_packets, stats);
            let sample = previous
                .as_ref()
                .map(|before| counters.since(before, path.rtt, &config.audio));
            previous = Some(counters);
            shared.set_link(sample);
        },
    );
    let protected = Arc::new(WaveCastLoopProtection {
        sends: config.audio.send.clone(),
        receives: config
            .audio
            .receive
            .iter()
            .map(|lane| lane.input.clone())
            .collect(),
    });
    let control = async {
        tokio::join!(
            remote::serve(
                peer,
                mixer.handle.as_ref(),
                || config.allow_remote_mixer && shared.streaming(),
                &protected,
            ),
            remote::dispatch(peer, mixer.queue),
        );
    };
    let result = tokio::select! {
        biased;
        result = audio => result.map(|_| ()),
        _ = control => Ok(()),
    };
    shared.set_link(None);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wavecast::{ReceiveMix, transport::Identity};
    use openwave_core::model::{DesiredState, Mix, MixId, NodeIdentity, SourceId, WaveCastRoutes};
    use std::{net::UdpSocket, sync::RwLock};

    #[test]
    fn link_snapshot_reports_interval_changes_and_configured_directions() {
        let mix = MixId::new("program").unwrap();
        let mut plan = AudioPlan {
            send: vec![mix.clone()],
            receive: vec![ReceiveMix {
                remote_mix: mix,
                input: SourceId::new("incoming").unwrap(),
            }],
        };
        let mut audio = AudioStats {
            sent: 15,
            received: 22,
            lost_at_playout: 2,
            unavailable_playback_pipe: 4,
            ..Default::default()
        };
        audio.receive_lanes[0].rebuffered = 5;
        audio.receive_lanes[1].rebuffered = 7;
        let before = LinkCounters::new(8, &audio);
        audio.sent += 193;
        audio.received += 179;
        audio.lost_at_playout += 1;
        audio.receive_lanes[0].rebuffered += 2;
        audio.receive_lanes[1].rebuffered += 1;
        audio.unavailable_playback_pipe += 5;
        let current = LinkCounters::new(10, &audio);
        let network_rtt = Duration::from_micros(4500);
        assert_eq!(
            current.since(&before, network_rtt, &plan),
            LinkSnapshot {
                network_rtt,
                lost_network_packets: 2,
                sent_audio_blocks: Some(193),
                receive_audio: Some(ReceiveAudioQuality {
                    received_blocks: 179,
                    concealed_blocks: 1,
                    rebufferings: 3,
                    playback_backpressure: 5,
                }),
            },
        );

        plan.send.clear();
        let quiet = LinkCounters::new(0, &audio).since(&current, network_rtt, &plan);
        assert_eq!(quiet.lost_network_packets, 0);
        assert_eq!(quiet.sent_audio_blocks, None);
        assert_eq!(
            quiet.receive_audio,
            Some(ReceiveAudioQuality {
                received_blocks: 0,
                concealed_blocks: 0,
                rebufferings: 0,
                playback_backpressure: 0,
            }),
        );

        plan.receive.clear();
        plan.send.push(MixId::new("program").unwrap());
        let send_only = current.since(&before, network_rtt, &plan);
        assert_eq!(send_only.sent_audio_blocks, Some(193));
        assert_eq!(send_only.receive_audio, None);
    }

    #[test]
    fn stopping_or_freezing_an_idle_listener_releases_its_udp_socket() {
        for explicit_stop in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_path_buf();
            // Media helpers are never spawned: the paired peer does not dial.
            let paths = RuntimePaths {
                executable: path.join("openwave"),
                prefix: None,
                data: path.clone(),
                identity: path.clone(),
                maintenance: path.join("maintenance"),
                source: None,
            };
            let mix = MixId::new("program").unwrap();
            let mut desired = DesiredState::default();
            let mut output = Mix::new("Program".into());
            output.id = mix.clone();
            desired.mixes.insert(mix.clone(), output);
            let snapshot = Arc::new(RwLock::new(AppSnapshot {
                lifecycle: Lifecycle::Running,
                desired: Arc::new(desired),
                wavecast_routes: Some(Arc::new(WaveCastRoutes {
                    observed_at: Instant::now(),
                    publications: [(
                        mix.clone(),
                        NodeIdentity {
                            server_cookie: 12,
                            object_serial: "42".into(),
                        },
                    )]
                    .into_iter()
                    .collect(),
                    inputs: Default::default(),
                })),
                ..Default::default()
            }));
            let observed = snapshot.clone();
            let pin = Identity::generate().unwrap().certificate_der().to_vec();
            let mut session = Session::start_inner(
                paths,
                move || Arc::new(observed.read().unwrap().clone()),
                None,
                path,
                SessionConfig {
                    bind: "127.0.0.1:0".parse().unwrap(),
                    connect: None,
                    peer_certificate: pin,
                    allow_remote_mixer: false,
                    audio: AudioPlan {
                        send: vec![mix],
                        receive: vec![],
                    },
                },
            )
            .unwrap();
            let ready = Instant::now() + Duration::from_secs(3);
            let listener = loop {
                match session.status() {
                    SessionStatus::Waiting { local_addr } => break local_addr,
                    SessionStatus::Preparing if Instant::now() < ready => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    status => panic!("listener never became ready: {status:?}"),
                }
            };
            assert_eq!(session.link_snapshot(), None);
            if explicit_stop {
                session.request_stop();
            } else {
                snapshot.write().unwrap().lifecycle = Lifecycle::Frozen;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while !session.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(session.is_finished(), "listener still waiting for the peer");
            assert_eq!(session.join().unwrap(), SessionStatus::Stopped);
            assert_eq!(session.link_snapshot(), None);
            UdpSocket::bind(listener).expect("Wave Cast still owns its listening socket");
        }
    }
}
