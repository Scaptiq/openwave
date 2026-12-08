//! Request and confirm mixer edits over a paired Wave Cast connection.
use super::{
    transport::{MAX_MIXER_BYTES, Peer},
    transport_error,
};
use crate::controller::RuntimeHandle;
use openwave_core::model::{
    AppSnapshot, CommandOutcome, ErrorCode, Lifecycle, MixId, OperationError, Result, SourceId,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const VERSION: u8 = 1;
const STREAM_TIMEOUT: Duration = Duration::from_secs(5);
const SERVER_TIMEOUT: Duration = Duration::from_secs(4);
const REQUEST_SPACING: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum MixerRequest {
    Snapshot,
    SetSendLevel {
        source: SourceId,
        mix: MixId,
        level: f64,
    },
    SetSendMute {
        source: SourceId,
        mix: MixId,
        muted: bool,
    },
    SetMasterLevel {
        mix: MixId,
        level: f64,
    },
    SetMasterMute {
        mix: MixId,
        muted: bool,
    },
    CreateSource {
        name: String,
        application: Option<String>,
    },
    CreateMix {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixerSnapshot {
    pub revision: u64,
    pub mixes: Vec<MixerMix>,
    pub sources: Vec<MixerSource>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixerMix {
    pub id: MixId,
    pub name: String,
    pub level: f64,
    pub muted: bool,
    pub cells: Vec<MixerCell>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixerCell {
    pub source: SourceId,
    pub level: f64,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixerSource {
    pub id: SourceId,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct WaveCastLoopProtection {
    pub sends: Vec<MixId>,
    pub receives: Vec<SourceId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    mixer: MixerRequest,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    mixer: Result<MixerSnapshot>,
}

pub(super) struct Job {
    pub request: MixerRequest,
    pub response: oneshot::Sender<Result<MixerSnapshot>>,
}

impl MixerSnapshot {
    fn project(snapshot: &AppSnapshot) -> Self {
        let state = &snapshot.desired;
        let mut cells = HashMap::<&str, Vec<MixerCell>>::new();
        for (key, level) in &state.matrix.cells {
            let Some((source, mix)) = key.split_once('.') else {
                continue;
            };
            let Ok(source) = SourceId::new(source) else {
                continue;
            };
            if state.sources.contains_key(&source) {
                cells.entry(mix).or_default().push(MixerCell {
                    source,
                    level: level.volume,
                    muted: level.muted,
                });
            }
        }
        let mixes = state
            .mixes
            .iter()
            .map(|(id, mix)| {
                let master = state.matrix.volumes.get(id);
                MixerMix {
                    id: id.clone(),
                    name: mix.name.clone(),
                    level: master.map_or(1.0, |level| level.volume),
                    muted: master.is_some_and(|level| level.muted),
                    cells: cells.remove(id.as_str()).unwrap_or_default(),
                }
            })
            .collect();
        let sources = state
            .sources
            .iter()
            .map(|(id, source)| MixerSource {
                id: id.clone(),
                name: source.name.clone(),
            })
            .collect();
        Self {
            revision: snapshot.revision,
            mixes,
            sources,
        }
    }
}

fn bounded_json(value: &impl Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_MIXER_BYTES {
        return Err(OperationError::invalid(
            "The Wave Cast mixer message is too large",
        ));
    }
    Ok(bytes)
}

fn stream_error(error: impl std::fmt::Display) -> OperationError {
    OperationError::unavailable(format!("Wave Cast mixer connection: {error}"))
}

/// Send one request on the paired peer's dedicated, reliable mixer stream.
/// A lost reply leaves the result unconfirmed, so callers should reload the
/// mixer before repeating an edit.
pub async fn request(peer: &Peer, request: &MixerRequest) -> Result<MixerSnapshot> {
    let payload = bounded_json(&Request {
        version: VERSION,
        mixer: request.clone(),
    })?;
    timeout(STREAM_TIMEOUT, async {
        let (mut send, mut receive) = peer.open_mixer_stream().await.map_err(transport_error)?;
        send.write_all(&payload).await.map_err(stream_error)?;
        send.finish().map_err(stream_error)?;
        let bytes = receive
            .read_to_end(MAX_MIXER_BYTES)
            .await
            .map_err(stream_error)?;
        let reply: Reply = serde_json::from_slice(&bytes)?;
        if reply.version != VERSION {
            return Err(OperationError::new(
                ErrorCode::Unsupported,
                "Unsupported Wave Cast mixer protocol",
            ));
        }
        reply.mixer
    })
    .await
    .map_err(|_| OperationError::unavailable("The peer did not confirm the remote mixer request"))?
}

async fn respond(
    request: MixerRequest,
    handle: Option<&RuntimeHandle>,
    allowed: bool,
    protected: &Arc<WaveCastLoopProtection>,
) -> Result<MixerSnapshot> {
    if !allowed {
        return Err(OperationError::new(
            ErrorCode::Unsupported,
            "The peer has not allowed remote mixer control for this session",
        ));
    }
    let handle =
        handle.ok_or_else(|| OperationError::unavailable("The peer mixer is unavailable"))?;
    if handle.snapshot().lifecycle != Lifecycle::Running {
        return Err(OperationError::new(
            ErrorCode::Frozen,
            "The peer mixer is stopping",
        ));
    }
    if matches!(request, MixerRequest::Snapshot) {
        return Ok(MixerSnapshot::project(&handle.snapshot()));
    }
    let receipt = handle.submit_wavecast_mixer(request, protected.clone())?;
    match receipt.await {
        Ok(CommandOutcome::Applied { .. }) => Ok(MixerSnapshot::project(&handle.snapshot())),
        Ok(CommandOutcome::Rejected(error))
            if matches!(error.code, ErrorCode::Io | ErrorCode::CorruptStore) =>
        {
            Err(OperationError::new(
                error.code,
                "The peer could not save the mixer change",
            ))
        }
        Ok(CommandOutcome::Rejected(error)) => Err(error),
        _ => Err(OperationError::unavailable(
            "The peer did not apply the mixer change",
        )),
    }
}

async fn serve_request(
    mut send: quinn::SendStream,
    mut receive: quinn::RecvStream,
    handle: Option<&RuntimeHandle>,
    allowed: &impl Fn() -> bool,
    protected: &Arc<WaveCastLoopProtection>,
) -> Result<()> {
    let bytes = receive
        .read_to_end(MAX_MIXER_BYTES)
        .await
        .map_err(stream_error)?;
    let mixer = match serde_json::from_slice::<Request>(&bytes) {
        Ok(request) if request.version == VERSION => {
            respond(request.mixer, handle, allowed(), protected).await
        }
        Ok(_) => Err(OperationError::new(
            ErrorCode::Unsupported,
            "Unsupported Wave Cast mixer protocol",
        )),
        Err(_) => Err(OperationError::invalid("Invalid Wave Cast mixer request")),
    };
    let mut reply = Reply {
        version: VERSION,
        mixer,
    };
    let payload = match bounded_json(&reply) {
        Ok(payload) => payload,
        Err(error) => {
            reply.mixer = Err(error);
            bounded_json(&reply)?
        }
    };
    send.write_all(&payload).await.map_err(stream_error)?;
    send.finish().map_err(stream_error)?;
    Ok(())
}

pub(super) async fn serve(
    peer: &Peer,
    handle: Option<&RuntimeHandle>,
    allowed: impl Fn() -> bool,
    protected: &Arc<WaveCastLoopProtection>,
) {
    while let Ok((send, receive)) = peer.accept_mixer_stream().await {
        let _ = timeout(
            SERVER_TIMEOUT,
            serve_request(send, receive, handle, &allowed, protected),
        )
        .await;
        tokio::time::sleep(REQUEST_SPACING).await;
    }
}

pub(super) async fn dispatch(peer: &Peer, mut pending: mpsc::Receiver<Job>) {
    while let Some(job) = pending.recv().await {
        if !job.response.is_closed() {
            let result = request(peer, &job.request).await;
            let _ = job.response.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wavecast::transport::{Endpoint, Identity};

    #[test]
    fn a_paired_peer_still_needs_mixer_permission() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let local = Identity::generate().unwrap();
                let remote = Identity::generate().unwrap();
                let bind = "127.0.0.1:0".parse().unwrap();
                let receiver = Endpoint::bind(bind, &local, remote.certificate_der()).unwrap();
                let sender = Endpoint::bind(bind, &remote, local.certificate_der()).unwrap();
                let (server, client) = tokio::join!(
                    receiver.accept(),
                    sender.connect(receiver.local_addr().unwrap())
                );
                let (server, client) = (server.unwrap(), client.unwrap());
                let protected = Arc::new(WaveCastLoopProtection::default());
                let checks = async {
                    for query in [MixerRequest::Snapshot, MixerRequest::CreateMix { name: "Music".into() }] {
                        let error = request(&client, &query).await.unwrap_err();
                        assert_eq!(error.code, ErrorCode::Unsupported);
                        assert!(error.message.contains("not allowed"));
                    }
                    let (mut send, mut receive) = client.open_mixer_stream().await.unwrap();
                    send.write_all(br#"{"version":1,"mixer":{"action":"unknown"}}"#).await.unwrap();
                    send.finish().unwrap();
                    let bytes = receive.read_to_end(MAX_MIXER_BYTES).await.unwrap();
                    let reply: Reply = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(reply.mixer.unwrap_err().code, ErrorCode::Invalid);
                };
                tokio::select! {
                    _ = checks => {}
                    _ = serve(&server, None, || false, &protected) => panic!("the paired mixer exited during the checks"),
                }
            });
    }
}
