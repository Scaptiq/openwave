//! Wave Link's "lock default device": keep the system default output and
//! input on a chosen device. When an application or the session changes the
//! default, the worker restores the locked device, as Wave Link does on
//! Windows. Nothing runs while no lock is set.
use std::{
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

/// How often the worker compares the defaults while a lock is set.
const INTERVAL: Duration = Duration::from_millis(700);

/// Locked device node names; `None` leaves that direction unlocked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DefaultLocks {
    pub output: Option<String>,
    pub input: Option<String>,
}

impl DefaultLocks {
    pub fn is_empty(&self) -> bool {
        self.output.is_none() && self.input.is_none()
    }
}

#[derive(Default)]
pub struct DefaultDeviceLock {
    locks: Arc<Mutex<DefaultLocks>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl DefaultDeviceLock {
    pub fn set(&mut self, locks: DefaultLocks) {
        let empty = locks.is_empty();
        if let Ok(mut current) = self.locks.lock() {
            *current = locks;
        }
        if empty
            || self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
        {
            return;
        }
        self.stop.store(false, Ordering::Relaxed);
        let (locks, stop) = (Arc::clone(&self.locks), Arc::clone(&self.stop));
        self.worker = thread::Builder::new()
            .name("openwave-default-lock".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let current = locks.lock().map(|l| l.clone()).unwrap_or_default();
                    if current.is_empty() {
                        break;
                    }
                    if let Some(name) = &current.output {
                        enforce(Kind::Sink, name);
                    }
                    if let Some(name) = &current.input {
                        enforce(Kind::Source, name);
                    }
                    thread::sleep(INTERVAL);
                }
            })
            .map_err(|error| log::warn!("Default device lock worker failed: {error}"))
            .ok();
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for DefaultDeviceLock {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Sink,
    Source,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Self::Sink => "sink",
            Self::Source => "source",
        }
    }
}

fn pactl(args: &[&str]) -> Option<String> {
    let output = Command::new("pactl")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Restores `locked` as the default when it is present and not the default.
fn enforce(kind: Kind, locked: &str) {
    let noun = kind.noun();
    let Some(current) = pactl(&[&format!("get-default-{noun}")]) else {
        return;
    };
    let current = current.trim();
    if current == locked || !present(kind, locked) {
        return;
    }
    if pactl(&[&format!("set-default-{noun}"), locked]).is_some() {
        log::info!("Default {noun} changed to {current}; restored locked device {locked}");
    }
}

fn present(kind: Kind, name: &str) -> bool {
    pactl(&["list", "short", &format!("{}s", kind.noun())]).is_some_and(|list| {
        list.lines()
            .any(|line| line.split('\t').nth(1) == Some(name))
    })
}
