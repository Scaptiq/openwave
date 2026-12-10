//! Bounded PCM pipes to one PipeWire node incarnation. Only the local
//! mixer/test harness supplies node identities; they never come from the peer.
use crate::{
    paths::RuntimePaths,
    process::{CommandRunner, OwnedChild},
};
use openwave_core::{
    model::{NodeIdentity, OperationError, Result},
    wavecast::{FRAMES_PER_PACKET, SAMPLE_RATE, StereoBlock},
};
use std::{
    io::{ErrorKind, Read, Write},
    os::fd::AsFd,
    process::{ChildStdin, ChildStdout, Stdio},
    time::Duration,
};

const PCM_BYTES: usize = FRAMES_PER_PACKET * 2 * size_of::<f32>();
pub(super) const PLAYBACK_LEAD_BLOCKS: usize = 6;
const PLAYBACK_LEAD_BYTES: u64 = (PLAYBACK_LEAD_BLOCKS * PCM_BYTES) as u64;

#[derive(Clone, Copy)]
enum Direction {
    Capture,
    Playback,
}

fn arguments(direction: Direction, target: &NodeIdentity, raw: bool) -> Result<Vec<String>> {
    let serial = target
        .object_serial
        .parse::<u64>()
        .ok()
        .filter(|serial| *serial != 0)
        .ok_or_else(|| OperationError::invalid("Wave Cast requires a PipeWire node serial"))?;
    let (mode, suffix) = match direction {
        Direction::Capture => ("--record", "capture"),
        Direction::Playback => ("--playback", "receive"),
    };
    let properties = serde_json::json!({
        "node.name": format!("openwave_wavecast_{suffix}_{}", uuid::Uuid::new_v4().simple()),
        "node.description": "OpenWave Wave Cast",
        "node.dont-fallback": true,
        "node.dont-move": true,
        "node.dont-reconnect": true,
        "application.name": "OpenWave",
    });
    let mut args = vec![
        mode.into(),
        "--target".into(),
        serial.to_string(),
        "--rate".into(),
        SAMPLE_RATE.to_string(),
        "--channels".into(),
        "2".into(),
        "--format".into(),
        "f32".into(),
        "--latency".into(),
        "10ms".into(),
        "--properties".into(),
        properties.to_string(),
        "-".into(),
    ];
    if raw {
        args.insert(1, "--raw".into());
    }
    Ok(args)
}

fn nonblocking(fd: impl AsFd) -> Result<()> {
    let flags = rustix::fs::fcntl_getfl(&fd).map_err(std::io::Error::from)?;
    rustix::fs::fcntl_setfl(&fd, flags | rustix::fs::OFlags::NONBLOCK)
        .map_err(std::io::Error::from)?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum CaptureMode {
    Legacy,
    Raw,
    UnbufferedRaw,
}

impl CaptureMode {
    pub(super) fn detect(raw: bool) -> Self {
        if !raw {
            return Self::Legacy;
        }
        // Raw pw-cat writes with fwrite. When stdout is a pipe, the C library
        // can hold a graph quantum in userspace before Wave Cast sees it.
        // Probe the same wrapper and pw-cat together, once per sending session.
        let probe = CommandRunner::default().run(
            "stdbuf",
            &["-o0".into(), "pw-cat".into(), "--help".into()],
            Duration::from_secs(2),
        );
        if probe.is_ok_and(|output| {
            output.stderr.is_empty()
                && String::from_utf8_lossy(&output.stdout)
                    .split_whitespace()
                    .any(|word| word == "--raw")
        }) {
            Self::UnbufferedRaw
        } else {
            Self::Raw
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Raw => "raw_buffered",
            Self::UnbufferedRaw => "raw_unbuffered",
        }
    }

    fn command(self, target: &NodeIdentity) -> Result<(&'static str, Vec<String>)> {
        let args = arguments(Direction::Capture, target, !matches!(self, Self::Legacy))?;
        if matches!(self, Self::UnbufferedRaw) {
            let args = ["-o0".into(), "pw-cat".into()]
                .into_iter()
                .chain(args)
                .collect();
            Ok(("stdbuf", args))
        } else {
            Ok(("pw-cat", args))
        }
    }
}

fn log_helper_promotion(role: &str, promotion: super::priority::Promotion) {
    use super::priority::Promotion;
    match promotion {
        Promotion::Realtime(level) => {
            log::debug!("Wave Cast {role} helper uses SCHED_FIFO priority {level}")
        }
        Promotion::Nice(level) => log::debug!("Wave Cast {role} helper uses nice {level}"),
        Promotion::Unchanged(reason) => {
            log::debug!("Wave Cast {role} helper keeps its scheduling: {reason}")
        }
    }
}

pub(super) struct Capture {
    child: OwnedChild,
    output: ChildStdout,
    bytes: [u8; PCM_BYTES],
    offset: usize,
}

impl Capture {
    pub(super) fn spawn(
        paths: &RuntimePaths,
        target: &NodeIdentity,
        mode: CaptureMode,
    ) -> Result<Self> {
        let (program, args) = mode.command(target)?;
        let mut child = OwnedChild::spawn_in(paths, program, &args, Stdio::piped())?;
        log_helper_promotion("capture", super::priority::promote_helper(child.id()));
        let output = child
            .take_stdout()
            .ok_or_else(|| OperationError::unavailable("Wave Cast capture pipe unavailable"))?;
        nonblocking(&output)?;
        Ok(Self {
            child,
            output,
            bytes: [0; PCM_BYTES],
            offset: 0,
        })
    }

    /// Short reads retain their exact byte position until a complete stereo block.
    pub(super) fn next(&mut self) -> Result<Option<StereoBlock>> {
        while self.offset < PCM_BYTES {
            match self.output.read(&mut self.bytes[self.offset..]) {
                Ok(0) => {
                    let status = self.child.try_wait()?;
                    return Err(OperationError::unavailable(format!(
                        "Wave Cast capture closed: {status:?}"
                    )));
                }
                Ok(read) => self.offset += read,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(None),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        let mut samples = [[0.0; 2]; FRAMES_PER_PACKET];
        for (sample, bytes) in samples.iter_mut().flatten().zip(self.bytes.chunks_exact(4)) {
            *sample = f32::from_ne_bytes(bytes.try_into().expect("float width"));
        }
        self.offset = 0;
        Ok(Some(samples))
    }

    pub(super) fn partial_bytes(&self) -> usize {
        self.offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbuffered_capture_wraps_only_raw_capture_with_the_same_verified_target() {
        let target = NodeIdentity {
            server_cookie: 12,
            object_serial: "2009".into(),
        };
        let (legacy, legacy_args) = CaptureMode::Legacy.command(&target).unwrap();
        let (raw, raw_args) = CaptureMode::Raw.command(&target).unwrap();
        let (unbuffered, unbuffered_args) = CaptureMode::UnbufferedRaw.command(&target).unwrap();

        assert_eq!(legacy, "pw-cat");
        assert_eq!(raw, "pw-cat");
        assert_eq!(unbuffered, "stdbuf");
        assert_eq!(legacy_args[..3], ["--record", "--target", "2009"]);
        assert_eq!(raw_args[..4], ["--record", "--raw", "--target", "2009"]);
        assert_eq!(
            unbuffered_args[..6],
            ["-o0", "pw-cat", "--record", "--raw", "--target", "2009"]
        );
        assert_eq!(unbuffered_args.last(), raw_args.last());
    }
}

pub(super) struct Playback {
    child: OwnedChild,
    input: ChildStdin,
    bytes: [u8; PCM_BYTES],
    offset: usize,
}

impl Playback {
    pub(super) fn spawn(paths: &RuntimePaths, target: &NodeIdentity, raw: bool) -> Result<Self> {
        let args = arguments(Direction::Playback, target, raw)?;
        let mut child = OwnedChild::spawn_with_stdin_in(paths, "pw-cat", &args, Stdio::null())?;
        log_helper_promotion("playback", super::priority::promote_helper(child.id()));
        let input = child
            .take_stdin()
            .ok_or_else(|| OperationError::unavailable("Wave Cast playback pipe unavailable"))?;
        nonblocking(&input)?;
        Ok(Self {
            child,
            input,
            bytes: [0; PCM_BYTES],
            offset: PCM_BYTES,
        })
    }

    /// Pace against the bytes PipeWire actually consumes. A skipped timer
    /// wakeup must not permanently shrink the local playback lead.
    pub(super) fn needs_block(&mut self) -> Result<(bool, Option<u64>)> {
        self.flush_pending()?;
        if self.offset != PCM_BYTES {
            return Ok((false, None));
        }
        let queued_bytes = rustix::io::ioctl_fionread(&self.input).map_err(std::io::Error::from)?;
        Ok((
            queued_bytes + PCM_BYTES as u64 <= PLAYBACK_LEAD_BYTES,
            Some(queued_bytes),
        ))
    }

    /// Return false if the final write is still pending. Its exact position is
    /// retained before the next block can be accepted.
    pub(super) fn write(&mut self, samples: &StereoBlock) -> Result<bool> {
        debug_assert_eq!(self.offset, PCM_BYTES);
        for (sample, bytes) in samples.iter().flatten().zip(self.bytes.chunks_exact_mut(4)) {
            bytes.copy_from_slice(&sample.to_ne_bytes());
        }
        self.offset = 0;
        self.flush_pending()?;
        Ok(self.offset == PCM_BYTES)
    }

    pub(super) fn pending_bytes(&self) -> usize {
        PCM_BYTES - self.offset
    }

    fn flush_pending(&mut self) -> Result<()> {
        while self.offset < PCM_BYTES {
            match self.input.write(&self.bytes[self.offset..]) {
                Ok(0) => {
                    let status = self.child.try_wait()?;
                    return Err(OperationError::unavailable(format!(
                        "Wave Cast playback closed: {status:?}"
                    )));
                }
                Ok(written) => self.offset += written,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}
