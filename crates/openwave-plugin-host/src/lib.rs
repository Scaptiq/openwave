//! Supervised inspection; the caller never loads a plugin module itself.
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use vst3_host::discovery::DetailedPluginInfo;

pub mod chain;
pub mod discovery;
pub mod effect;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_REPORT: u64 = 16 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeReport {
    pub schema: u32,
    pub module: PathBuf,
    /// Factory classes plus the default audio class's bus information.
    /// Other classes must be inspected individually before admitting their buses.
    pub details: DetailedPluginInfo,
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Always reap the owned child, including malformed output and timeout.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_child(mut command: Command, timeout: Duration) -> Result<()> {
    if timeout.is_zero() || timeout > Duration::from_secs(60) {
        return Err("plugin inspection timeout must be greater than zero and at most 60s".into());
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = ChildGuard(command.spawn()?);
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.0.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("plugin inspection worker exited with {status}").into())
            };
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("plugin inspection timed out".into());
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

/// Inspect one explicit native module in the shipped probe executable.
/// This is blocking work for a background task, never the GTK/audio thread.
/// Child-process containment is crash isolation, not a security sandbox.
pub fn inspect(module: &Path, probe: &Path, timeout: Duration) -> Result<ProbeReport> {
    let module = module.canonicalize()?;
    let probe = probe.canonicalize()?;
    let directory = tempfile::tempdir()?;
    let report_path = directory.path().join("report.json");
    let mut command = Command::new(probe);
    command
        .arg("--module")
        .arg(&module)
        .arg("--report")
        .arg(&report_path);
    run_child(command, timeout)?;
    let mut bytes = Vec::new();
    File::open(report_path)?
        .take(MAX_REPORT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_REPORT {
        return Err("plugin inspection report too large".into());
    }
    let report: ProbeReport = serde_json::from_slice(&bytes)?;
    if report.schema != 1 || report.module != module {
        return Err("plugin inspection response does not match the request".into());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_reaps_hung_and_failed_children() {
        for (fixture, expected) in [
            ("tests::hanging_probe_fixture", "timed out"),
            ("tests::failed_probe_fixture", "exited with"),
        ] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args(["--ignored", "--exact", fixture]);
            let start = Instant::now();
            let error = run_child(command, Duration::from_millis(500))
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
            assert!(start.elapsed() < Duration::from_secs(5));
        }
    }

    #[test]
    #[ignore = "subprocess fixture: only the supervisor test may run this"]
    fn hanging_probe_fixture() {
        thread::sleep(Duration::from_secs(60));
    }

    #[test]
    #[ignore = "subprocess fixture: only the supervisor test may run this"]
    fn failed_probe_fixture() {
        std::process::exit(19);
    }
}
