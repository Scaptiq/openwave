//! Best-effort scheduling for the Wave Cast engine thread and its pw-cat helpers.
//!
//! The engine paces PCM between pw-cat pipes and QUIC datagrams. pw-cat runs
//! its stream and pipe I/O on a single ordinary thread. Under CPU contention
//! either side can stall long enough to underrun a PipeWire quantum or
//! overflow the receive window. Like PipeWire clients without rtkit, this uses only the limits the
//! session already grants (`RLIMIT_RTPRIO`, then `RLIMIT_NICE`) and never asks
//! for privileges.

/// Below PipeWire's data loops (83–88 by default), so the graph always wins.
const REALTIME_PRIORITY: i32 = 10;
/// The niceness PipeWire uses for its own main threads.
const NICE: i32 = -11;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Promotion {
    Realtime(i32),
    Nice(i32),
    Unchanged(String),
}

pub(super) fn promote_current_thread() -> Promotion {
    promote(0)
}

/// Apply the same policy to a freshly spawned helper. `exec-child` and stdbuf
/// replace their image in place, so the spawned PID is pw-cat's only thread.
pub(super) fn promote_helper(pid: u32) -> Promotion {
    match i32::try_from(pid) {
        Ok(pid) if pid > 0 => promote(pid),
        _ => Promotion::Unchanged("invalid helper PID".into()),
    }
}

/// `tid` 0 selects the calling thread.
#[cfg(target_os = "linux")]
fn promote(tid: i32) -> Promotion {
    if rlimit(libc::RLIMIT_RTPRIO).is_some_and(|limit| limit >= REALTIME_PRIORITY as u64) {
        let param = libc::sched_param {
            sched_priority: REALTIME_PRIORITY,
        };
        // SAFETY: `param` outlives the call. SCHED_RESET_ON_FORK keeps any
        // later fork of the target at normal policy unless promoted explicitly.
        let result = unsafe {
            libc::sched_setscheduler(tid, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, &param)
        };
        if result == 0 {
            return Promotion::Realtime(REALTIME_PRIORITY);
        }
    }
    let Some(limit) = rlimit(libc::RLIMIT_NICE) else {
        return Promotion::Unchanged("RLIMIT_NICE is unreadable".into());
    };
    // RLIMIT_NICE n allows lowering niceness to 20 - n.
    let target = NICE.max(20 - limit.min(40) as i32);
    // SAFETY: plain syscalls on the calling thread; errno is reset first so a
    // legitimate -1 niceness can be told apart from failure.
    let current = unsafe {
        *libc::__errno_location() = 0;
        let value = libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t);
        (*libc::__errno_location() == 0).then_some(value)
    };
    let Some(current) = current else {
        return Promotion::Unchanged("current niceness is unreadable".into());
    };
    if target >= current {
        return Promotion::Unchanged(format!(
            "niceness {current} is already at or below {target}"
        ));
    }
    // SAFETY: on Linux, PRIO_PROCESS with a TID affects only that thread.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, target) } == 0 {
        Promotion::Nice(target)
    } else {
        Promotion::Unchanged(std::io::Error::last_os_error().to_string())
    }
}

#[cfg(not(target_os = "linux"))]
fn promote(_: i32) -> Promotion {
    Promotion::Unchanged("unsupported platform".into())
}

#[cfg(target_os = "linux")]
fn rlimit(resource: libc::__rlimit_resource_t) -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid out pointer for the duration of the call.
    (unsafe { libc::getrlimit(resource, &mut limit) } == 0).then_some(limit.rlim_cur as u64)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn promotion_applies_to_the_calling_thread_only() {
        let before = unsafe { libc::sched_getscheduler(0) };
        let promoted = std::thread::spawn(|| {
            let result = promote_current_thread();
            let policy = unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK;
            (result, policy)
        })
        .join()
        .unwrap();
        if let (Promotion::Realtime(level), policy) = &promoted {
            assert_eq!(*level, REALTIME_PRIORITY);
            assert_eq!(*policy, libc::SCHED_FIFO);
        }
        assert_eq!(unsafe { libc::sched_getscheduler(0) }, before);
    }
}
