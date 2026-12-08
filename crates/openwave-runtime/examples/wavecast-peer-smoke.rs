//! One side of the private, two-server installed Wave Cast audio smoke test.
use openwave_core::{
    model::{
        AppSnapshot, DesiredState, ErrorCode, LevelState, Mix, MixId, Source, SourceId, SourceKind,
        WaveCastRoutes,
    },
    wavecast::MAX_STREAMS,
};
use openwave_runtime::{
    meter::CaptureReadiness,
    mixer::{Mixer, MixerEvent},
    paths::RuntimePaths,
    process::require_user,
    wavecast::{
        AudioPlan, ReceiveMix,
        remote::{MixerMix, MixerRequest, MixerSnapshot, request},
        run_audio,
        transport::{Endpoint, Identity, Peer},
    },
};
use serde::Deserialize;
use std::{
    env,
    error::Error,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type LatestSnapshot = Arc<RwLock<Arc<AppSnapshot>>>;
const ROUTING_REVISION: u64 = 1;
const SEND: &str = "wavecast_tx";
const RECEIVE: &str = "wavecast_rx";
const REMOTE_SOURCE: &str = "wavecast_remote";
const LOCAL_SOURCE: &str = "wavecast_tone";
const READINESS: Duration = Duration::from_secs(24);
const REMOTE_TRIGGER: &str = "/work/wavecast-b/remote-start";
const REMOTE_CHANNEL: &str = "Wave Cast Remote Smoke Channel";
const REMOTE_APPLICATION: &str = "Wave Cast Remote Smoke App";
const REMOTE_MIX: &str = "Wave Cast Remote Smoke Mix";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    openwave: PathBuf,
    tone_app: String,
    bind: SocketAddr,
    connect: Option<SocketAddr>,
    certificate: PathBuf,
    private_key: PathBuf,
    peer_certificate: PathBuf,
    ready: PathBuf,
    monitor: Option<String>,
    #[serde(default = "one_lane")]
    lanes: usize,
    #[serde(default)]
    remote_mix: Option<MixId>,
    #[serde(default)]
    remote_mixer_test: bool,
}

fn one_lane() -> usize {
    1
}

fn lane_id(base: &str, lane: usize) -> String {
    if lane == 0 {
        base.into()
    } else {
        format!("{base}_{}", lane + 1)
    }
}

fn read_bounded(path: &Path, max: u64, private: bool) -> Result<Vec<u8>> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.len() > max
        || private
            && (metadata.uid() != rustix::process::geteuid().as_raw()
                || metadata.mode() & 0o077 != 0)
    {
        return Err(format!("Invalid or oversized smoke input: {}", path.display()).into());
    }
    let mut buffer = Vec::new();
    file.take(max + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > max {
        return Err(format!("Smoke input grew beyond its limit: {}", path.display()).into());
    }
    Ok(buffer)
}

fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)?;
    Ok(())
}

fn verify_private_graph() -> Result<()> {
    for name in ["XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "PIPEWIRE_RUNTIME_DIR"] {
        let directory =
            PathBuf::from(env::var_os(name).ok_or_else(|| format!("{name} is required"))?);
        if !directory.is_absolute() || !directory.is_dir() {
            return Err(format!("{name} must be an existing absolute directory").into());
        }
    }
    let remote = env::var("PIPEWIRE_REMOTE")?;
    if remote.is_empty() || remote.contains('/') {
        return Err("PIPEWIRE_REMOTE must name the private socket".into());
    }
    let runtime = PathBuf::from(env::var_os("PIPEWIRE_RUNTIME_DIR").unwrap());
    let socket = runtime.join(remote);
    if !fs::metadata(socket)?.file_type().is_socket() {
        return Err("Expected the explicit PipeWire socket".into());
    }
    let pulse = env::var("PULSE_SERVER")?;
    let path = Path::new(
        pulse
            .strip_prefix("unix:")
            .ok_or("Expected a private Pulse Unix socket")?,
    );
    if !path.is_absolute() || !fs::metadata(path)?.file_type().is_socket() {
        return Err("Expected an absolute Pulse Unix socket path".into());
    }
    Ok(())
}

fn routing(config: &Config) -> Result<(Arc<DesiredState>, AudioPlan)> {
    if config.tone_app.trim().is_empty() {
        return Err("The test tone requires an application name".into());
    }
    if !(1..=MAX_STREAMS).contains(&config.lanes) {
        return Err(format!("Wave Cast smoke requires 1..={MAX_STREAMS} lanes").into());
    }
    if config.remote_mix.is_some() && config.lanes != 1 {
        return Err("The installed GUI fixture's remote mix override needs one lane".into());
    }
    let mut desired = DesiredState::default();
    let mut plan = AudioPlan {
        send: Vec::with_capacity(config.lanes),
        receive: Vec::with_capacity(config.lanes),
    };
    for lane in 0..config.lanes {
        let out_id = MixId::new(lane_id(SEND, lane))?;
        let in_id = MixId::new(lane_id(RECEIVE, lane))?;
        let mut out = Mix::new(format!("Wave Cast smoke export {}", lane + 1));
        out.id = out_id.clone();
        out.sink = format!("openwave_mix_{out_id}");
        let mut inbound = Mix::new(format!("Wave Cast smoke receive {}", lane + 1));
        inbound.id = in_id.clone();
        inbound.sink = format!("openwave_mix_{in_id}");

        let mut source = Source::new(
            format!("Wave Cast smoke local tone {}", lane + 1),
            SourceKind::App,
        );
        source.id = SourceId::new(lane_id(LOCAL_SOURCE, lane))?;
        source.match_app_names = vec![if lane == 0 {
            config.tone_app.clone()
        } else {
            format!("{} {}", config.tone_app, lane + 1)
        }];
        let mut remote =
            Source::wavecast_input(format!("Wave Cast smoke network input {}", lane + 1));
        remote.id = SourceId::new(lane_id(REMOTE_SOURCE, lane))?;
        plan.send.push(out_id.clone());
        plan.receive.push(ReceiveMix {
            remote_mix: config.remote_mix.clone().unwrap_or_else(|| out_id.clone()),
            input: remote.id.clone(),
        });
        for (source, mix) in [(source, out), (remote, inbound)] {
            let unity = LevelState {
                volume: 1.0,
                muted: false,
                extra: Default::default(),
            };
            desired
                .matrix
                .cells
                .insert(format!("{}.{}", source.id, mix.id), unity.clone());
            desired.matrix.volumes.insert(mix.id.clone(), unity);
            desired.sources.insert(source.id.clone(), source);
            desired.mixes.insert(mix.id.clone(), mix);
        }
        // Only lane one may own the monitor sink. Every other lane still has
        // its own independently measurable capture publication.
        let monitor = if lane == 0 {
            config.monitor.as_deref().unwrap_or("none")
        } else {
            "none"
        };
        desired.matrix.assign_outputs(in_id, monitor.into())?;
        desired.matrix.assign_outputs(out_id, "none".into())?;
    }
    Ok((Arc::new(desired), plan))
}

fn consume_observations(
    events: mpsc::Receiver<MixerEvent>,
    desired: Arc<DesiredState>,
    latest: LatestSnapshot,
    cancel: Arc<AtomicBool>,
) {
    while !cancel.load(Ordering::Acquire) {
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(MixerEvent::Observed(observed)) => {
                let witness = (observed.observation.known().is_some()
                    && observed.revision == ROUTING_REVISION
                    && observed.errors.is_empty())
                .then(|| {
                    Arc::new(WaveCastRoutes {
                        observed_at: observed.observed_at,
                        publications: observed.mix_publications,
                        inputs: observed.source_inputs,
                    })
                });
                *latest.write().expect("smoke observation lock") = Arc::new(AppSnapshot {
                    revision: observed.revision,
                    desired: desired.clone(),
                    wavecast_routes: witness,
                    errors: Arc::new(observed.errors),
                    ..Default::default()
                });
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                *latest.write().expect("smoke observation lock") = Arc::new(AppSnapshot::default());
                return;
            }
        }
    }
}

fn snapshot(latest: &LatestSnapshot) -> Arc<AppSnapshot> {
    latest.read().expect("smoke observation lock").clone()
}

fn remote_mix<'a>(snapshot: &'a MixerSnapshot, id: &MixId) -> Result<&'a MixerMix> {
    snapshot
        .mixes
        .iter()
        .find(|mix| &mix.id == id)
        .ok_or_else(|| format!("Fixture mix {id} missing from the remote snapshot").into())
}

fn assert_send(mix: &MixerMix, source: &SourceId, level: f64, muted: bool) -> Result<()> {
    if mix
        .cells
        .iter()
        .find(|cell| &cell.source == source)
        .is_some_and(|cell| cell.level == level && cell.muted == muted)
    {
        return Ok(());
    }
    Err(format!(
        "Remote send {source} → {} did not report level {level} and mute {muted}",
        mix.id
    )
    .into())
}

async fn remote_mixer_smoke(peer: &Peer) -> Result<()> {
    // Let the acceptance runner record the unchanged mix before any edits.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        match fs::symlink_metadata(REMOTE_TRIGGER) {
            Ok(metadata) if metadata.is_file() && metadata.len() == 0 => break,
            Ok(_) => return Err("Invalid remote-mixer fixture trigger".into()),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(format!("Remote-mixer fixture trigger: {error}").into()),
        }
    }

    let personal = MixId::new("personal")?;
    let music = SourceId::new("music")?;
    let initial = request(peer, &MixerRequest::Snapshot).await?;
    assert_send(remote_mix(&initial, &personal)?, &music, 1.0, false)?;
    let received = initial
        .sources
        .iter()
        .find(|source| source.name == "Wave Cast Smoke Input")
        .ok_or("Missing live Wave Cast receive input")?;
    match request(
        peer,
        &MixerRequest::SetSendLevel {
            source: received.id.clone(),
            mix: personal.clone(),
            level: 0.5,
        },
    )
    .await
    {
        Err(error) if error.code == ErrorCode::Invalid => (),
        Err(error) => return Err(format!("Expected a feedback rejection, got {error}").into()),
        Ok(_) => return Err("Remote mixer allowed a return to the same peer".into()),
    }

    let adjusted = request(
        peer,
        &MixerRequest::SetSendLevel {
            source: music.clone(),
            mix: personal.clone(),
            level: 0.5,
        },
    )
    .await?;
    if adjusted.revision <= initial.revision {
        return Err("Remote fader receipt did not advance the mixer revision".into());
    }
    assert_send(remote_mix(&adjusted, &personal)?, &music, 0.5, false)?;

    let added_source = request(
        peer,
        &MixerRequest::CreateSource {
            name: REMOTE_CHANNEL.into(),
            application: Some(REMOTE_APPLICATION.into()),
        },
    )
    .await?;
    let source = added_source
        .sources
        .iter()
        .find(|source| source.name == REMOTE_CHANNEL)
        .ok_or("New channel missing from its remote receipt")?
        .id
        .clone();
    let added_mix = request(
        peer,
        &MixerRequest::CreateMix {
            name: REMOTE_MIX.into(),
        },
    )
    .await?;
    let mix = added_mix
        .mixes
        .iter()
        .find(|mix| mix.name == REMOTE_MIX)
        .ok_or("New mix missing from its remote receipt")?
        .id
        .clone();
    let master = request(
        peer,
        &MixerRequest::SetMasterLevel {
            mix: mix.clone(),
            level: 0.75,
        },
    )
    .await?;
    if remote_mix(&master, &mix)?.level != 0.75 {
        return Err("Remote master level missing from its receipt".into());
    }
    let master_muted = request(
        peer,
        &MixerRequest::SetMasterMute {
            mix: mix.clone(),
            muted: true,
        },
    )
    .await?;
    let master = remote_mix(&master_muted, &mix)?;
    if master.level != 0.75 || !master.muted {
        return Err("Remote master mute did not preserve the accepted level".into());
    }
    let send = request(
        peer,
        &MixerRequest::SetSendLevel {
            source: source.clone(),
            mix: mix.clone(),
            level: 0.625,
        },
    )
    .await?;
    assert_send(remote_mix(&send, &mix)?, &source, 0.625, false)?;
    let send_muted = request(
        peer,
        &MixerRequest::SetSendMute {
            source: source.clone(),
            mix: mix.clone(),
            muted: true,
        },
    )
    .await?;
    assert_send(remote_mix(&send_muted, &mix)?, &source, 0.625, true)?;
    assert_send(remote_mix(&send_muted, &personal)?, &music, 0.5, false)?;

    println!("WAVECAST_REMOTE_MIXER_APPLIED {source} {mix}");
    Ok(())
}

async fn run(
    config: &Config,
    identity: &Identity,
    peer_certificate: &[u8],
    paths: &RuntimePaths,
    plan: &AudioPlan,
    latest: &LatestSnapshot,
    cancel: &AtomicBool,
) -> Result<()> {
    let deadline = Instant::now() + READINESS;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("Smoke cancelled before graph readiness".into());
        }
        let observed = snapshot(latest);
        if observed.wavecast_routes.as_ref().is_some_and(|routes| {
            routes.observed_at.elapsed() < Duration::from_secs(2)
                && observed
                    .desired
                    .mixes
                    .keys()
                    .all(|mix| routes.publications.contains_key(mix))
                && plan
                    .receive
                    .iter()
                    .all(|lane| routes.inputs.contains_key(&lane.input))
        }) {
            break;
        }
        if Instant::now() >= deadline {
            let errors = observed
                .errors
                .iter()
                .take(6)
                .map(|error| format!("{}: {}", error.target, error.message))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(
                format!("Timed out waiting for the owned Wave Cast graph: {errors}").into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let endpoint = Endpoint::bind(config.bind, identity, peer_certificate)?;
    write_new(
        &config.ready,
        format!("{}\n", endpoint.local_addr()?).as_bytes(),
    )?;
    let peer = if let Some(remote) = config.connect {
        endpoint.connect(remote).await?
    } else {
        endpoint.accept().await?
    };
    println!("WAVECAST_PEER_CONNECTED {}", peer.remote_addr());
    let audio: Result<_> = async {
        let audio = run_audio(&peer, paths, plan, || snapshot(latest), cancel);
        tokio::pin!(audio);
        if config.remote_mixer_test {
            tokio::select! {
                result = remote_mixer_smoke(&peer) => result?,
                result = &mut audio => {
                    result?;
                    return Err("Audio ended before the remote mixer fixture completed".into());
                }
            }
        }
        Ok(audio.await?)
    }
    .await;
    endpoint.close("Wave Cast smoke ended");
    let stats = audio?;
    for (stream, lane) in stats
        .receive_lanes
        .iter()
        .take(plan.receive.len())
        .enumerate()
    {
        println!(
            "WAVECAST_RECEIVE_LANE stream={stream} accepted={} duplicate={} late={} too_far_ahead={} concealed={} rebuffered={} peak_queue={}",
            lane.accepted,
            lane.duplicate,
            lane.late,
            lane.too_far_ahead,
            lane.concealed,
            lane.rebuffered,
            lane.peak_queue
        );
    }
    println!(
        "WAVECAST_RECEIVE_INVALID malformed={} unassigned={}",
        stats.malformed_datagrams, stats.unassigned_datagrams
    );
    println!(
        "WAVECAST_PEER_STOPPED sent={} received={} concealed={} backpressure={} discarded={}",
        stats.sent,
        stats.received,
        stats.lost_at_playout,
        stats.unavailable_playback_pipe,
        stats.discarded_datagrams
    );
    if stats.sent == 0 || stats.received == 0 {
        return Err("Wave Cast stopped before both directions exchanged PCM".into());
    }
    Ok(())
}

fn peer(config_path: &Path) -> Result<()> {
    require_user()?;
    verify_private_graph()?;
    let config: Config = serde_json::from_slice(&read_bounded(config_path, 8192, false)?)?;
    if !config.bind.ip().is_loopback() || config.connect.is_some_and(|a| !a.ip().is_loopback()) {
        return Err("Wave Cast smoke accepts loopback addresses only".into());
    }
    if config.remote_mixer_test
        && (env::var("OPENWAVE_SMOKE_SANDBOX").as_deref() != Ok("1")
            || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/work/wavecast-b/run")
            || Path::new("/dev/snd").exists()
            || Path::new("/dev/bus/usb").exists())
    {
        return Err("Remote mixer smoke requires the installed fixture sandbox".into());
    }
    let paths = RuntimePaths::for_executable(&config.openwave)?;
    let identity = Identity::from_der(
        read_bounded(&config.certificate, 4096, false)?,
        read_bounded(&config.private_key, 4096, true)?,
    )?;
    let pin = read_bounded(&config.peer_certificate, 4096, false)?;
    let (desired, plan) = routing(&config)?;
    let cancel = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, cancel.clone())?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (mut mixer, events) = Mixer::start(paths.clone(), CaptureReadiness::default())?;
    mixer.set_desired(ROUTING_REVISION, desired.clone(), Default::default())?;
    let latest = Arc::new(RwLock::new(Arc::new(AppSnapshot::default())));
    let monitor = {
        let latest = latest.clone();
        let cancel = cancel.clone();
        thread::Builder::new()
            .name("wavecast-smoke-observation".into())
            .spawn(move || {
                consume_observations(events, desired, latest, cancel);
            })?
    };
    let outcome = runtime.block_on(run(
        &config, &identity, &pin, &paths, &plan, &latest, &cancel,
    ));
    cancel.store(true, Ordering::Release);
    let cleanup = mixer.stop().map_err(Into::into);
    let observation = monitor
        .join()
        .map_err(|_| "Mixer observation thread panicked".into());
    outcome.and(cleanup).and(observation)
}

fn cli() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [verb, certificate, key] if verb == "identity" => {
            let identity = Identity::generate()?;
            write_new(Path::new(certificate), identity.certificate_der())?;
            write_new(Path::new(key), identity.private_key_pkcs8_der())
        }
        [verb, config] if verb == "peer" => peer(Path::new(config)),
        _ => Err("Usage: wavecast-peer-smoke identity <cert> <key> | peer <config.json>".into()),
    }
}

fn main() -> std::process::ExitCode {
    match cli() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wavecast-peer-smoke: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
