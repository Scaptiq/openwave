use super::*;
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, TcpListener},
    sync::atomic::AtomicUsize,
    thread,
};
use tungstenite::{Error as WsError, Message, accept};

enum Action {
    ChangeCollection(String),
    PauseNextCapture(mpsc::Sender<()>, mpsc::Receiver<()>),
    Close,
    Stop,
}
struct Fixture {
    port: u16,
    actions: mpsc::Sender<Action>,
    subscriptions: Arc<AtomicUsize>,
    requests: Arc<AtomicUsize>,
    close_acknowledged: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Fixture {
    fn new() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (actions, receive) = mpsc::channel();
        let subscriptions = Arc::new(AtomicUsize::new(0));
        let observed = subscriptions.clone();
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let close_acknowledged = Arc::new(AtomicBool::new(false));
        let acknowledged = close_acknowledged.clone();
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut socket = accept(stream).unwrap();
            socket
                .send(Message::Text(
                    json!({"op":0,"d":{"rpcVersion":1}}).to_string().into(),
                ))
                .unwrap();
            let Message::Text(text) = socket.read().unwrap() else {
                panic!("expected identification");
            };
            let identify: Value = serde_json::from_str(text.as_str()).unwrap();
            assert_eq!(
                identify,
                json!({"op":1,"d":{"rpcVersion":1,"eventSubscriptions":0}})
            );
            socket
                .send(Message::Text(
                    json!({"op":2,"d":{"negotiatedRpcVersion":1}})
                        .to_string()
                        .into(),
                ))
                .unwrap();
            socket.get_mut().set_nonblocking(true).unwrap();
            let mut collection = "Fixture collection".to_owned();
            let mut pause = None;
            loop {
                while let Ok(action) = receive.try_recv() {
                    match action {
                        Action::ChangeCollection(name) => {
                            collection = name;
                            if observed.load(Ordering::Acquire) != 0 {
                                socket.write(Message::Text(json!({"op":5,"d":{"eventType":"CurrentSceneCollectionChanged","eventIntent":2,"eventData":{"sceneCollectionName":collection}}}).to_string().into())).unwrap();
                            }
                        }
                        Action::PauseNextCapture(ready, resume) => pause = Some((ready, resume)),
                        Action::Close => {
                            socket.close(None).unwrap();
                        }
                        Action::Stop => return,
                    }
                }
                match socket.flush() {
                    Ok(()) => {}
                    Err(WsError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
                let message = match socket.read() {
                    Ok(message) => message,
                    Err(WsError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(_) => break,
                };
                let Message::Text(text) = message else {
                    if matches!(message, Message::Close(_)) {
                        acknowledged.store(true, Ordering::Release);
                    }
                    continue;
                };
                let request: Value = serde_json::from_str(text.as_str()).unwrap();
                if request["op"] == 3 {
                    let bits = request["d"]["eventSubscriptions"].as_u64().unwrap() as usize;
                    assert!(matches!(bits, 0 | 14));
                    observed.store(bits, Ordering::Release);
                    socket
                        .write(Message::Text(
                            json!({"op":2,"d":{"negotiatedRpcVersion":1}})
                                .to_string()
                                .into(),
                        ))
                        .unwrap();
                    continue;
                }
                assert_eq!(request["op"], 6);
                counted.fetch_add(1, Ordering::AcqRel);
                let kind = request["d"]["requestType"].as_str().unwrap();
                // This worker fixture has no inputs: capture still performs
                // both consistent collection/identity reads and capabilities.
                let data = match kind {
                    "GetVersion" => {
                        json!({"obsVersion":"33.0.3","obsWebSocketVersion":"5.7.6","platform":"arch","availableRequests":[
                            "GetVersion", "GetSceneCollectionList", "GetInputList",
                            "GetInputSettings", "GetInputDefaultSettings", "GetInputVolume", "GetInputMute", "GetInputAudioTracks", "GetInputAudioBalance", "GetInputAudioSyncOffset", "GetInputAudioMonitorType", "GetInputPropertiesListPropertyItems",
                            "SetInputSettings", "SetInputVolume", "SetInputMute", "SetInputAudioTracks", "SetInputAudioBalance", "SetInputAudioSyncOffset", "SetInputAudioMonitorType"
                        ]})
                    }
                    "GetSceneCollectionList" => {
                        json!({"currentSceneCollectionName":collection,"sceneCollections":[{"sceneCollectionName":collection}]})
                    }
                    "GetInputList" => {
                        if let Some((ready, resume)) = pause.take() {
                            ready.send(()).unwrap();
                            resume.recv_timeout(Duration::from_secs(2)).unwrap();
                        }
                        json!({"inputs":[]})
                    }
                    _ => panic!("unexpected worker fixture request: {kind}"),
                };
                socket
                    .write(Message::Text(
                        json!({"op":7,"d":{
                            "requestId":request["d"]["requestId"],"requestType":kind,
                            "requestStatus":{"result":true,"code":100},"responseData":data
                        }})
                        .to_string()
                        .into(),
                    ))
                    .unwrap();
            }
        });
        Self {
            port,
            actions,
            subscriptions,
            requests,
            close_acknowledged,
            worker: Some(worker),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.actions.send(Action::Stop);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

fn options(port: u16, automatic_backups: bool) -> LaunchOptions {
    LaunchOptions {
        port,
        credentials: Credentials::Password("fixture-only".into()),
        remember: false,
        automatic_backups,
        mixes: Mixes::new(),
    }
}
fn environment(root: &std::path::Path) -> WorkerEnvironment {
    WorkerEnvironment {
        history_root: Some(root.join("history")),
        timing: Timing {
            poll: Duration::from_millis(5),
            debounce: Duration::from_millis(30),
            fallback: Duration::from_millis(180),
            reconnect: Duration::from_secs(5),
        },
    }
}
fn eventually(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !predicate() {
        assert!(Instant::now() < deadline, "worker fixture timed out");
        thread::sleep(Duration::from_millis(2));
    }
}
fn next(events: &async_channel::Receiver<Event>) -> Event {
    let mut event = None;
    eventually(|| {
        event = events.try_recv().ok();
        event.is_some()
    });
    event.unwrap()
}
fn next_history(events: &async_channel::Receiver<Event>) -> Vec<history::Entry> {
    loop {
        match next(events) {
            Event::History(entries) => return entries,
            Event::Failed(error)
            | Event::AutomaticFailed(error)
            | Event::OperationFailed(error) => panic!("unexpected OBS worker error: {error}"),
            Event::Disconnected => panic!("worker disconnected before its history update"),
            _ => {}
        }
    }
}
fn finish(handle: Handle, worker: JoinHandle<()>) {
    let started = Instant::now();
    drop(handle);
    worker.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn connected_changed_and_fallback_backups_dedupe_and_explicit_snapshots_complete_separately() {
    let fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let (handle, events, worker) =
        spawn(options(fixture.port, true), true, environment(root.path())).unwrap();
    assert!(matches!(next(&events), Event::Connected(_)));
    let initial = next_history(&events);
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].reason, history::Reason::Connected);
    assert_eq!(fixture.subscriptions.load(Ordering::Acquire), 14);
    handle
        .submit(Command::Snapshot {
            reason: history::Reason::Changed,
        })
        .unwrap();
    loop {
        if matches!(next(&events), Event::SnapshotSaved) {
            break;
        }
    }
    assert_eq!(next_history(&events).len(), 1);
    fixture
        .actions
        .send(Action::ChangeCollection("Changed collection".into()))
        .unwrap();
    let changed = loop {
        let entries = next_history(&events);
        if entries.len() == 2 {
            break entries;
        }
    };
    assert_eq!(changed[0].reason, history::Reason::Changed);
    assert_eq!(changed[0].scene_collection, "Changed collection");
    assert_eq!(next_history(&events), changed); // Thirty-second fallback, accelerated in this fixture.
    handle
        .submit(Command::Snapshot {
            reason: history::Reason::BeforeUpdate,
        })
        .unwrap();
    loop {
        if matches!(next(&events), Event::SnapshotSaved) {
            break;
        }
    }
    let before_update = next_history(&events);
    assert_eq!(before_update.len(), 3);
    assert_eq!(before_update[0].reason, history::Reason::BeforeUpdate);
    finish(handle, worker);
}

#[test]
fn disabling_automatic_backups_during_capture_suppresses_publication_and_keeps_manual_snapshot() {
    let fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let (handle, events, worker) =
        spawn(options(fixture.port, true), true, environment(root.path())).unwrap();
    let initial = next_history(&events);
    let (ready, paused) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    fixture
        .actions
        .send(Action::PauseNextCapture(ready, wait))
        .unwrap();
    fixture
        .actions
        .send(Action::ChangeCollection("Edited while capturing".into()))
        .unwrap();
    paused.recv_timeout(Duration::from_secs(3)).unwrap();
    handle.configure(false, Mixes::new()).unwrap();
    resume.send(()).unwrap();
    eventually(|| fixture.subscriptions.load(Ordering::Acquire) == 0);
    handle.submit(Command::History).unwrap();
    assert_eq!(next_history(&events), initial);
    let requests = fixture.requests.load(Ordering::Acquire);
    thread::sleep(Duration::from_millis(400));
    assert_eq!(fixture.requests.load(Ordering::Acquire), requests);
    handle
        .submit(Command::Snapshot {
            reason: history::Reason::Changed,
        })
        .unwrap();
    loop {
        if matches!(next(&events), Event::SnapshotSaved) {
            break;
        }
    }
    let entries = next_history(&events);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].scene_collection, "Edited while capturing");
    finish(handle, worker);
}

#[test]
fn idle_close_is_acknowledged_and_legacy_launch_never_opens_history() {
    let fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let (handle, events, worker) = spawn(
        options(fixture.port, false),
        false,
        environment(root.path()),
    )
    .unwrap();
    assert!(matches!(next(&events), Event::Connected(_)));
    assert!(!root.path().join("history").exists());
    fixture.actions.send(Action::Close).unwrap();
    assert!(matches!(next(&events), Event::Failed(error) if error.code == ErrorCode::Unavailable));
    assert!(matches!(next(&events), Event::Disconnected));
    worker.join().unwrap();
    eventually(|| fixture.close_acknowledged.load(Ordering::Acquire));
    assert!(handle.configure(true, Mixes::new()).is_err());
    assert!(!root.path().join("history").exists());
}

#[test]
fn local_operation_failure_keeps_session_usable_and_drop_joins_idle_worker() {
    let fixture = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let (handle, events, worker) =
        spawn(options(fixture.port, false), true, environment(root.path())).unwrap();
    assert!(next_history(&events).is_empty());
    handle
        .submit(Command::Inspect {
            archive: root.path().join("missing.json"),
            mixes: Mixes::new(),
        })
        .unwrap();
    assert!(matches!(next(&events), Event::OperationFailed(_)));
    handle
        .submit(Command::Snapshot {
            reason: history::Reason::Changed,
        })
        .unwrap();
    assert!(matches!(next(&events), Event::SnapshotSaved));
    let entries = next_history(&events);
    assert_eq!(entries.len(), 1);
    handle
        .submit(Command::InspectAutomatic {
            id: entries[0].id.clone(),
            mixes: Mixes::new(),
        })
        .unwrap();
    assert!(matches!(next(&events), Event::Preview(_)));
    finish(handle, worker);
    assert!(matches!(next(&events), Event::Disconnected));
}

#[test]
fn retry_wait_is_cancellable_never_replays_commands_and_rejects_authentication_retry() {
    let root = tempfile::tempdir().unwrap();
    let mut history = HistoryOwner {
        port: 4455,
        root: Some(root.path().join("history")),
        state: StoreState::Unopened,
    };
    let (commands, receive) = mpsc::sync_channel(1);
    let (events, updates) = async_channel::unbounded();
    let stopping = Arc::new(AtomicBool::new(false));
    let flag = stopping.clone();
    assert!(retryable(
        true,
        &OperationError::unavailable("not running"),
        &stopping
    ));
    assert!(!retryable(
        false,
        &OperationError::unavailable("not running"),
        &stopping
    ));
    assert!(!retryable(
        true,
        &OperationError::new(ErrorCode::Identity, "authentication failed"),
        &stopping
    ));
    let waiter = thread::spawn(move || {
        wait_retry(
            &receive,
            &events,
            &flag,
            &mut history,
            Timing {
                poll: Duration::from_millis(5),
                ..Timing::default()
            },
        )
    });
    commands
        .send(Command::Restore {
            devices: BTreeMap::new(),
            beforeimage: root.path().join("never-written.json"),
        })
        .unwrap();
    assert!(matches!(next(&updates), Event::OperationFailed(_)));
    let started = Instant::now();
    stopping.store(true, Ordering::Release);
    assert!(!waiter.join().unwrap());
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(!root.path().join("history").exists());
    assert!(!root.path().join("never-written.json").exists());
}
