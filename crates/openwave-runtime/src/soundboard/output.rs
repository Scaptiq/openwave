//! Cancelable PCM transport to one observed PipeWire target incarnation.
use super::worker::BLOCK_FRAMES;
use crate::process::OwnedChild;
use openwave_core::model::{ErrorCode, NodeIdentity, OperationError, Result};
use std::{
    io::{ErrorKind, Write},
    process::{ChildStdin, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub struct PlaybackOutput {
    child: OwnedChild,
    input: Option<ChildStdin>,
    target: NodeIdentity,
}
impl PlaybackOutput {
    /// Caller resolves the selected soundboard channel to a current target.
    /// This does not discover a device or choose the system default output.
    pub fn spawn(target: NodeIdentity) -> Result<Self> {
        Self::spawn_in(&crate::paths::RuntimePaths::discover()?, target)
    }
    pub fn spawn_in(paths: &crate::paths::RuntimePaths, target: NodeIdentity) -> Result<Self> {
        let serial = target
            .object_serial
            .parse::<u64>()
            .ok()
            .filter(|serial| *serial > 0)
            .ok_or_else(|| {
                OperationError::invalid("Soundboard output requires a concrete node serial")
            })?;
        let properties = serde_json::json!({
            "node.name": format!("openwave_soundboard_{}", uuid::Uuid::new_v4().simple()),
            "node.description": "OpenWave Soundboard",
            "application.name": "OpenWave",
            "media.name": "OpenWave Soundboard",
            "node.dont-fallback": true, "node.dont-move": true, "node.dont-reconnect": true
        });
        let mut args = vec![
            "--playback".into(),
            "--target".into(),
            serial.to_string(),
            "--rate".into(),
            "48000".into(),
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
        // Older pw-cat reads stdin as raw PCM implicitly and has no --raw
        // option. Newer versions auto-detect a file unless raw mode is selected.
        if crate::audio::pw_cat_raw_supported()? {
            args.insert(1, "--raw".into());
        }
        Self::from_child(
            OwnedChild::spawn_with_stdin_in(paths, "pw-cat", &args, Stdio::null())?,
            target,
        )
    }
    fn from_child(mut child: OwnedChild, target: NodeIdentity) -> Result<Self> {
        let input = child
            .take_stdin()
            .ok_or_else(|| OperationError::unavailable("Playback input pipe unavailable"))?;
        let flags = rustix::fs::fcntl_getfl(&input).map_err(std::io::Error::from)?;
        rustix::fs::fcntl_setfl(&input, flags | rustix::fs::OFlags::NONBLOCK)
            .map_err(std::io::Error::from)?;
        Ok(Self {
            child,
            input: Some(input),
            target,
        })
    }

    /// Only call from the audio transport worker. Refresh `observed` from the
    /// graph; absence, a server restart or a different node stops this output.
    /// A failed/partial write invalidates the pipe: never retry a partial block.
    pub fn write_block(
        &mut self,
        frames: &[[f32; 2]; BLOCK_FRAMES],
        observed: Option<&NodeIdentity>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<()> {
        let result = self.write_inner(frames, observed, cancel, timeout);
        if result.is_err() {
            // Keep the original write error, but report a failed cleanup too.
            if let Err(error) = self.stop() {
                log::warn!("Soundboard output cleanup pending: {error}");
            }
        }
        result
    }
    fn write_inner(
        &mut self,
        frames: &[[f32; 2]; BLOCK_FRAMES],
        observed: Option<&NodeIdentity>,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<()> {
        if observed != Some(&self.target) {
            return Err(OperationError::unavailable(
                "Soundboard output identity is no longer current",
            ));
        }
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| OperationError::unavailable("Soundboard output is stopped"))?;
        let mut bytes = [0u8; BLOCK_FRAMES * 8];
        for (sample, out) in frames.iter().flatten().zip(bytes.chunks_exact_mut(4)) {
            if !sample.is_finite() {
                return Err(OperationError::invalid("Invalid soundboard output sample"));
            }
            // pw-cat f32 is native-endian, unlike the little-endian disk cache.
            out.copy_from_slice(&sample.to_ne_bytes());
        }
        let started = Instant::now();
        let mut offset = 0;
        while offset < bytes.len() {
            if cancel.load(Ordering::Acquire) {
                return Err(OperationError::new(
                    ErrorCode::Cancelled,
                    "Soundboard playback cancelled",
                ));
            }
            if started.elapsed() >= timeout {
                return Err(OperationError::unavailable(
                    "Soundboard output stopped accepting audio",
                ));
            }
            if let Some(status) = self.child.try_wait()? {
                let diagnostics = self.child.terminate_with_diagnostics()?;
                let detail: String = String::from_utf8_lossy(&diagnostics)
                    .trim()
                    .chars()
                    .take(2048)
                    .collect();
                return Err(OperationError::unavailable(format!(
                    "Soundboard playback process exited ({status}): {detail}"
                )));
            }
            match input.write(&bytes[offset..]) {
                Ok(0) => {
                    return Err(OperationError::unavailable(
                        "Soundboard playback pipe closed",
                    ));
                }
                Ok(count) => offset += count,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2))
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        self.input.take();
        self.child.terminate()
    }
}
impl Drop for PlaybackOutput {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn identity() -> NodeIdentity {
        NodeIdentity {
            server_cookie: 17,
            object_serial: "123".into(),
        }
    }
    fn fixture(script: &str, extra: &[String]) -> PlaybackOutput {
        let mut args = vec!["-c".into(), script.into(), "soundboard-fixture".into()];
        args.extend_from_slice(extra);
        PlaybackOutput::from_child(
            OwnedChild::spawn_with_stdin("sh", &args, Stdio::null()).unwrap(),
            identity(),
        )
        .unwrap()
    }
    #[test]
    fn playback_pipe_preserves_stereo_float_bytes_and_rejects_retargeting() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("received.pcm");
        let mut output = fixture("cat > \"$1\"", &[path.to_str().unwrap().into()]);
        let frames = [[0.25, -0.5]; BLOCK_FRAMES];
        let active = AtomicBool::new(false);
        output
            .write_block(&frames, Some(&identity()), &active, Duration::from_secs(2))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) < (BLOCK_FRAMES * 8) as u64 {
            assert!(Instant::now() < deadline, "fixture did not receive PCM");
            thread::sleep(Duration::from_millis(5));
        }
        let expected: Vec<u8> = frames
            .iter()
            .flatten()
            .flat_map(|sample| sample.to_ne_bytes())
            .collect();
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        let changed = NodeIdentity {
            server_cookie: 18,
            ..identity()
        };
        assert!(
            output
                .write_block(&frames, Some(&changed), &active, Duration::from_secs(2))
                .is_err()
        );
        assert!(output.input.is_none());
        assert!(
            output
                .write_block(&frames, Some(&identity()), &active, Duration::from_secs(2))
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), expected);
    }
    #[test]
    fn stalled_playback_times_out_and_cancellation_closes_its_owned_process() {
        let mut output = fixture("exec sleep 30", &[]);
        let frames = [[0.25; 2]; BLOCK_FRAMES];
        let active = AtomicBool::new(false);
        let started = Instant::now();
        let mut failed = false;
        for _ in 0..1024 {
            if output
                .write_block(
                    &frames,
                    Some(&identity()),
                    &active,
                    Duration::from_millis(30),
                )
                .is_err()
            {
                failed = true;
                break;
            }
        }
        assert!(failed, "stalled reader never exhausted its pipe");
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(output.input.is_none());
        assert!(output.child.try_wait().unwrap().is_some());
        let mut cancelled = fixture("exec sleep 30", &[]);
        let error = cancelled
            .write_block(
                &frames,
                Some(&identity()),
                &AtomicBool::new(true),
                Duration::from_secs(2),
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(cancelled.child.try_wait().unwrap().is_some());
    }
    #[test]
    fn unknown_targets_and_nonfinite_blocks_stop_before_writing() {
        let active = AtomicBool::new(false);
        for unknown in [true, false] {
            let mut output = fixture("exec sleep 30", &[]);
            let frames = if unknown {
                [[0.25; 2]; BLOCK_FRAMES]
            } else {
                [[f32::NAN; 2]; BLOCK_FRAMES]
            };
            let target = identity();
            assert!(
                output
                    .write_block(
                        &frames,
                        if unknown { None } else { Some(&target) },
                        &active,
                        Duration::from_secs(1)
                    )
                    .is_err()
            );
            assert!(output.input.is_none());
            assert!(output.child.try_wait().unwrap().is_some());
        }
    }
}
