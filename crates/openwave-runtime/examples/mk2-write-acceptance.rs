//! Engineer-only Wave XLR MK.2 write acceptance through the production Linux
//! device worker. Each step changes one reversible setting, checks the
//! worker's readback and restores the original value before the next step.
//! Phantom power and the headphone output mode are deliberately excluded.
//!
//! Close OpenWave (including its tray) and other vendor clients first, then run
//! `cargo run -p openwave-runtime --example mk2-write-acceptance -- --confirm-writes`.
use openwave_core::{
    model::{DeviceSetting, UnitId},
    profiles::ProfileId,
    protocol::DeviceState,
};
use openwave_runtime::{
    device::{DeviceEvent, DeviceManager},
    paths::{Lease, RuntimePaths},
};
use std::{
    error::Error,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;
const DEADLINE: Duration = Duration::from_secs(10);

struct Step {
    name: &'static str,
    change: fn(&DeviceState) -> Option<DeviceSetting>,
    restore: fn(&DeviceState) -> Option<DeviceSetting>,
    differs: fn(&DeviceState, &DeviceState) -> bool,
}

fn steps() -> Vec<Step> {
    vec![
        Step {
            name: "mute",
            change: |s| Some(DeviceSetting::Mute(!s.muted)),
            restore: |s| Some(DeviceSetting::Mute(s.muted)),
            differs: |a, b| a.muted != b.muted,
        },
        Step {
            name: "hardware clipguard",
            change: |s| {
                s.hardware_clipguard
                    .map(|v| DeviceSetting::HardwareClipGuard(!v))
            },
            restore: |s| s.hardware_clipguard.map(DeviceSetting::HardwareClipGuard),
            differs: |a, b| a.hardware_clipguard != b.hardware_clipguard,
        },
        Step {
            name: "hardware gain lock",
            change: |s| {
                s.hardware_gain_lock
                    .map(|v| DeviceSetting::HardwareGainLock(!v))
            },
            restore: |s| s.hardware_gain_lock.map(DeviceSetting::HardwareGainLock),
            differs: |a, b| a.hardware_gain_lock != b.hardware_gain_lock,
        },
        Step {
            name: "low cut",
            change: |s| s.low_cut.map(|v| DeviceSetting::LowCut(!v)),
            restore: |s| s.low_cut.map(DeviceSetting::LowCut),
            differs: |a, b| a.low_cut != b.low_cut,
        },
        Step {
            name: "expander",
            change: |s| s.expander.map(|v| DeviceSetting::Expander(!v)),
            restore: |s| s.expander.map(DeviceSetting::Expander),
            differs: |a, b| a.expander != b.expander,
        },
        Step {
            name: "compressor",
            change: |s| s.compressor.map(|v| DeviceSetting::Compressor(!v)),
            restore: |s| s.compressor.map(DeviceSetting::Compressor),
            differs: |a, b| a.compressor != b.compressor,
        },
        Step {
            name: "voice tune",
            change: |s| s.voice_tune.map(|v| DeviceSetting::VoiceTune(!v)),
            restore: |s| s.voice_tune.map(DeviceSetting::VoiceTune),
            differs: |a, b| a.voice_tune != b.voice_tune,
        },
        Step {
            name: "microphone gain -1 dB",
            change: |s| {
                (s.hardware_gain_lock == Some(false) && s.gain_raw > 0)
                    .then_some(DeviceSetting::AdjustGainIfUnlocked(-1))
            },
            restore: |s| Some(DeviceSetting::GainRaw(s.gain_raw)),
            differs: |a, b| a.gain_raw != b.gain_raw,
        },
        Step {
            name: "headphone level -1 dB",
            change: |s| Some(DeviceSetting::HeadphoneDb(s.hp_volume_db - 1.0)),
            restore: |s| Some(DeviceSetting::HeadphoneDb(s.hp_volume_db)),
            differs: |a, b| (a.hp_volume_db - b.hp_volume_db).abs() > 0.01,
        },
        Step {
            name: "monitor mix",
            change: |s| {
                s.monitor_mix
                    .map(|v| DeviceSetting::MonitorMix(if v >= 2 { v - 2 } else { v + 2 }))
            },
            restore: |s| s.monitor_mix.map(DeviceSetting::MonitorMix),
            differs: |a, b| a.monitor_mix != b.monitor_mix,
        },
    ]
}

fn connected(events: &Receiver<DeviceEvent>) -> Result<(UnitId, DeviceState)> {
    let start = Instant::now();
    while start.elapsed() < DEADLINE {
        match events.recv_timeout(DEADLINE)? {
            DeviceEvent::Connected(unit) | DeviceEvent::Observed(unit)
                if unit.id.profile == ProfileId::WaveXlrMk2 =>
            {
                if let Some(state) = unit.state.known() {
                    return Ok((unit.id, state.clone()));
                }
            }
            DeviceEvent::Error { error, .. } => eprintln!("device error: {error}"),
            _ => {}
        }
    }
    Err("no readable Wave XLR MK.2 appeared".into())
}

fn run_job(
    manager: &DeviceManager,
    events: &Receiver<DeviceEvent>,
    unit: UnitId,
    job: u64,
    setting: DeviceSetting,
) -> Result<DeviceState> {
    manager.submit(unit, job, vec![setting])?;
    let start = Instant::now();
    while start.elapsed() < DEADLINE {
        match events.recv_timeout(DEADLINE)? {
            DeviceEvent::Completed {
                job: done,
                unit: owner,
                result,
            } if done == job => {
                if owner != unit {
                    return Err("completion changed unit".into());
                }
                return Ok(result?);
            }
            DeviceEvent::Retired(id) if id == unit => return Err("device retired".into()),
            _ => {}
        }
    }
    Err(format!("job {job} did not complete").into())
}

fn main() -> Result {
    if !std::env::args().any(|arg| arg == "--confirm-writes") {
        return Err("Pass --confirm-writes to change and restore MK.2 settings".into());
    }
    // Examples live in target/<profile>/examples; anchor the source identity to
    // the sibling probe binary so the same leases as openwave-probe apply.
    let exe = std::env::current_exe()?;
    let profile = exe
        .parent()
        .and_then(|dir| dir.parent())
        .ok_or("bad example path")?;
    let paths = RuntimePaths::for_executable(&profile.join("openwave-probe"))?;
    let _installation = Lease::installation_shared(&paths.identity)?;
    let _vendor = Lease::vendor_control(None)?;
    let (mut manager, events) = DeviceManager::start()?;
    let (unit, original) = connected(&events)?;
    // `--set-gain-lock on|off` writes only the device gain lock and exits, so a
    // person can check whether the physical dial honours it.
    let args: Vec<String> = std::env::args().collect();
    if let Some(position) = args.iter().position(|arg| arg == "--set-gain-lock") {
        let locked = match args.get(position + 1).map(String::as_str) {
            Some("on") => true,
            Some("off") => false,
            _ => return Err("--set-gain-lock takes on or off".into()),
        };
        let state = run_job(
            &manager,
            &events,
            unit,
            1,
            DeviceSetting::HardwareGainLock(locked),
        )?;
        println!(
            "gain lock {:?}, gain {} dB",
            state.hardware_gain_lock, state.gain_raw
        );
        manager.stop()?;
        return Ok(());
    }
    println!(
        "unit {:03}/{:03} incarnation {}",
        unit.bus, unit.address, unit.incarnation
    );
    let mut job = 0;
    let mut failures = 0;
    for step in steps() {
        let Some(change) = (step.change)(&original) else {
            println!(
                "SKIP {}: not reported, or gain lock is {:?}",
                step.name, original.hardware_gain_lock
            );
            continue;
        };
        job += 1;
        let changed = run_job(&manager, &events, unit, job, change.clone());
        job += 1;
        let restore = (step.restore)(&original).expect("restore exists when change exists");
        let restored = run_job(&manager, &events, unit, job, restore);
        match (changed, restored) {
            (Ok(changed), Ok(restored))
                if (step.differs)(&original, &changed) && !(step.differs)(&original, &restored) =>
            {
                println!("PASS {}: {change:?} read back and restored", step.name)
            }
            (changed, restored) => {
                failures += 1;
                println!(
                    "FAIL {}: change {:?}, restore {:?}",
                    step.name,
                    changed.map(|_| "completed").map_err(|e| e.to_string()),
                    restored.map(|_| "completed").map_err(|e| e.to_string()),
                );
            }
        }
    }
    // With the physical gain lock engaged, a remote gain turn must not move
    // the preamp: the worker either rejects it or reads back the same gain.
    if original.hardware_gain_lock == Some(true) {
        job += 1;
        match run_job(
            &manager,
            &events,
            unit,
            job,
            DeviceSetting::AdjustGainIfUnlocked(-1),
        ) {
            Ok(state) if state.gain_raw != original.gain_raw => {
                failures += 1;
                println!("FAIL gain lock: gain moved to {}", state.gain_raw);
                job += 1;
                run_job(
                    &manager,
                    &events,
                    unit,
                    job,
                    DeviceSetting::GainRaw(original.gain_raw),
                )?;
            }
            Ok(_) => println!("PASS gain lock: locked gain read back unchanged"),
            Err(error) => println!("PASS gain lock: rejected ({error})"),
        }
    }

    // A fresh poll must report every tested field at its original value.
    let deadline = Instant::now() + DEADLINE;
    let polled = loop {
        if Instant::now() > deadline {
            return Err("no fresh poll after the write sequence".into());
        }
        if let DeviceEvent::Observed(snapshot) = events.recv_timeout(DEADLINE)?
            && snapshot.id == unit
            && let Some(state) = snapshot.state.known()
        {
            break state.clone();
        }
    };
    for step in steps() {
        if (step.differs)(&original, &polled) {
            failures += 1;
            println!("FAIL final poll: {} differs from the original", step.name);
        }
    }
    manager.stop()?;
    if failures > 0 {
        return Err(format!("{failures} step(s) failed").into());
    }
    Ok(())
}
