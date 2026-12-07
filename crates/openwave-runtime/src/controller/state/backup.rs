//! Owned backup work. Media IO, hashing, encoding and publication never run on
//! the controller actor. A snapshot is accepted at its witness/commit grant.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const PREPARATION_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone)]
struct Witness {
    stores: [Arc<()>; 5],
    soundboard: Option<Arc<()>>,
}
impl Witness {
    fn capture(controller: &Controller) -> Self {
        Self {
            stores: [
                controller.store.sources.backup_witness(),
                controller.store.mixes.backup_witness(),
                controller.store.matrix.backup_witness(),
                controller.store.preferences.backup_witness(),
                controller.store.scenes.backup_witness(),
            ],
            soundboard: controller
                .soundboard
                .as_ref()
                .map(|store| store.backup_witness()),
        }
    }
    fn matches(&self, controller: &Controller) -> bool {
        let current = Self::capture(controller);
        self.stores
            .iter()
            .zip(&current.stores)
            .all(|(left, right)| Arc::ptr_eq(left, right))
            && match (&self.soundboard, &current.soundboard) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Cancellation and commit have a single linearisation point. Once commit has
/// started, its real publication result must be drained, never called Cancelled.
pub(super) struct Control {
    cancelled: AtomicBool,
    committing: Mutex<bool>,
    deadline: Instant,
}
impl Control {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            committing: Mutex::new(false),
            deadline: Instant::now() + PREPARATION_TIMEOUT,
        }
    }
    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(cancelled());
        }
        if Instant::now() >= self.deadline {
            return Err(OperationError::unavailable(
                "Backup preparation exceeded its time budget",
            ));
        }
        Ok(())
    }
    fn cancel(&self) {
        let _guard = self
            .committing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.cancelled.store(true, Ordering::Release);
    }
    fn begin_commit(&self) -> Result<()> {
        let mut committing = self
            .committing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.check()?;
        *committing = true;
        Ok(())
    }
    fn check_preparing(&self) -> Result<()> {
        let committing = self
            .committing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if *committing { Ok(()) } else { self.check() }
    }
    fn committing(&self) -> bool {
        *self
            .committing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}
fn cancelled() -> OperationError {
    OperationError::new(ErrorCode::Cancelled, "Backup operation cancelled")
}
fn stale() -> OperationError {
    OperationError::new(
        ErrorCode::Busy,
        "Configuration changed during backup; finish edits and try again",
    )
}

pub(super) enum Operation {
    Export {
        destination: PathBuf,
        created: u64,
    },
    Inspect {
        archive: PathBuf,
    },
    Restore {
        inspection: Arc<crate::backup::RestoreInspection>,
    },
}
enum Completed {
    Exported,
    Inspected(Arc<crate::backup::RestoreInspection>),
    RestoreValidated(Arc<crate::backup::RestoreInspection>),
}
pub(super) struct BackupJob {
    id: CommandId,
    witness: Witness,
    control: Arc<Control>,
    ready: mpsc::Receiver<()>,
    approve: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<Result<Completed>>>,
    rejected: Option<OperationError>,
}
impl BackupJob {
    fn spawn(root: PathBuf, id: CommandId, witness: Witness, operation: Operation) -> Result<Self> {
        Self::spawn_with(root, id, witness, operation, |_, _| Ok(()))
    }
    fn spawn_with(
        root: PathBuf,
        id: CommandId,
        witness: Witness,
        operation: Operation,
        hook: impl Fn(Phase, &Control) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let control = Arc::new(Control::new());
        let stopping = control.clone();
        let (ready_send, ready) = mpsc::channel();
        let (approve, approval) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("openwave-backup".into())
            .spawn(move || {
                let check = || stopping.check();
                hook(Phase::Preparing, &stopping)?;
                check()?;
                match operation {
                    Operation::Export {
                        destination,
                        created,
                    } => {
                        let prepared =
                            crate::backup::prepare_export(&root, &destination, created, &check)?;
                        hook(Phase::Prepared, &stopping)?;
                        ready_send.send(()).map_err(|_| cancelled())?;
                        loop {
                            // The actor grants this coherent snapshot before
                            // signalling us. Cancellation after that grant must
                            // not retract it while its worker is being drained.
                            stopping.check_preparing()?;
                            match approval.recv_timeout(Duration::from_millis(10)) {
                                Ok(()) => break,
                                Err(mpsc::RecvTimeoutError::Timeout) => {}
                                Err(mpsc::RecvTimeoutError::Disconnected) => {
                                    return Err(cancelled());
                                }
                            }
                        }
                        hook(Phase::Approved, &stopping)?;
                        prepared.publish()?;
                        hook(Phase::Published, &stopping)?;
                        Ok(Completed::Exported)
                    }
                    Operation::Inspect { archive } => {
                        let inspection = Arc::new(crate::backup::inspect_restore_with(
                            &root, &archive, &check,
                        )?);
                        hook(Phase::Prepared, &stopping)?;
                        check()?;
                        Ok(Completed::Inspected(inspection))
                    }
                    Operation::Restore { inspection } => {
                        inspection.target.encode()?;
                        check()?;
                        inspection.current.validate()?;
                        check()?;
                        let current = crate::backup::capture_configuration_with(&root, 0, &check)?;
                        if current.files != inspection.current.files
                            || current.soundboard != inspection.current.soundboard
                        {
                            return Err(stale());
                        }
                        hook(Phase::Prepared, &stopping)?;
                        check()?;
                        Ok(Completed::RestoreValidated(inspection))
                    }
                }
            })?;
        Ok(Self {
            id,
            witness,
            control,
            ready,
            approve: Some(approve),
            thread: Some(thread),
            rejected: None,
        })
    }
}
// Hooks are a local deterministic test seam; production's hook is a no-op.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Preparing,
    Prepared,
    Approved,
    Published,
}
#[cfg(test)]
pub(super) type Hook = Arc<dyn Fn(Phase, &Control) -> Result<()> + Send + Sync>;
impl Drop for BackupJob {
    fn drop(&mut self) {
        // Normal paths retain the job and poll until finished. This fallback
        // preserves ownership even if the actor unwinds unexpectedly.
        self.control.cancel();
        self.approve.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) struct PendingShutdown {
    pub id: CommandId,
    pub removal: Option<(Arc<UninstallPlan>, bool)>,
    pub restore: Option<Arc<crate::backup::RestoreInspection>>,
}

impl Controller {
    pub(super) fn start_backup(&mut self, id: CommandId, operation: Operation) -> Result<()> {
        if self.backup_job.is_some() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "A backup operation is already running",
            ));
        }
        if !self.pending.is_empty() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "Finish pending control edits before working with a backup",
            ));
        }
        let root = self
            .store
            .matrix
            .path()
            .parent()
            .ok_or_else(|| OperationError::invalid("Configuration directory is unavailable"))?
            .to_owned();
        #[cfg(test)]
        let job = if let Some(hook) = self.backup_hook.clone() {
            BackupJob::spawn_with(
                root,
                id,
                Witness::capture(self),
                operation,
                move |phase, control| hook(phase, control),
            )?
        } else {
            BackupJob::spawn(root, id, Witness::capture(self), operation)?
        };
        #[cfg(not(test))]
        let job = BackupJob::spawn(root, id, Witness::capture(self), operation)?;
        self.backup_job = Some(job);
        self.requests.get_mut(&id).expect("accepted backup").waiting = true;
        Ok(())
    }
    pub(super) fn cancel_backup(&mut self) {
        if let Some(job) = &self.backup_job {
            job.control.cancel();
        }
    }
    pub(super) fn poll_backup(&mut self) {
        let Some(mut job) = self.backup_job.take() else {
            return;
        };
        if !job.control.committing() {
            if self.frozen {
                job.control.cancel();
            } else if job.rejected.is_none()
                && (!self.pending.is_empty() || !job.witness.matches(self))
            {
                job.rejected = Some(stale());
                job.control.cancel();
            }
        }
        // A worker may signal ready after it was rejected during preparation.
        // Keep that first rejection even if a pending no-op has since cleared;
        // attempting another grant would replace Busy with Cancelled.
        if job.ready.try_recv().is_ok() && job.rejected.is_none() {
            if self.frozen {
                job.control.cancel();
            } else if !self.pending.is_empty() || !job.witness.matches(self) {
                job.rejected = Some(stale());
                job.control.cancel();
            } else if let Some(approve) = job.approve.take() {
                // Linearise commit on the actor, with the witness check. A
                // queued edit or shutdown after this point is newer than the
                // accepted snapshot, even if the worker has not run yet.
                match job.control.begin_commit() {
                    Ok(()) => {
                        if approve.send(()).is_err() {
                            job.control.cancel();
                        }
                    }
                    Err(error) => {
                        job.rejected = Some(error);
                        job.control.cancel();
                    }
                }
            }
        }
        if !job
            .thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
        {
            self.backup_job = Some(job);
            return;
        }
        let result = job
            .thread
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(OperationError::unavailable("Backup worker panicked")));
        if !job.control.committing() {
            if self.frozen
                || job.control.cancelled.load(Ordering::Acquire) && job.rejected.is_none()
            {
                self.finish(job.id, CommandOutcome::Cancelled);
                return;
            }
            if let Some(error) = job.rejected.take() {
                self.finish_backup_failure(job.id, error);
                return;
            }
            if !self.pending.is_empty() || !job.witness.matches(self) {
                self.finish_backup_failure(job.id, stale());
                return;
            }
        }
        match result {
            Ok(Completed::Exported) => self.finish(
                job.id,
                CommandOutcome::Applied {
                    revision: self.view.revision,
                },
            ),
            Ok(Completed::Inspected(inspection)) => {
                let _ = self
                    .events
                    .completions
                    .try_send(RuntimeEvent::BackupInspected {
                        id: job.id,
                        inspection,
                    });
                self.finish(
                    job.id,
                    CommandOutcome::Applied {
                        revision: self.view.revision,
                    },
                );
            }
            Ok(Completed::RestoreValidated(inspection)) => {
                self.shutdown(job.id, None, Some(inspection))
            }
            Err(error) => self.finish_backup_failure(job.id, error),
        }
    }
    fn finish_backup_failure(&mut self, id: CommandId, error: OperationError) {
        if error.code == ErrorCode::Cancelled {
            self.finish(id, CommandOutcome::Cancelled);
        } else {
            self.issue("backup", &error);
            self.finish(id, CommandOutcome::Rejected(error));
        }
    }
    pub(super) fn advance_backup_shutdown(&mut self) {
        if self.backup_job.is_none() {
            if let Some(pending) = self.pending_backup_shutdown.take() {
                self.shutdown(pending.id, pending.removal, pending.restore);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{mixer::MixerObservation, store::ConfigStore};
    use std::{fs, path::Path, sync::RwLock};

    struct FixtureBackend {
        root: PathBuf,
        incoming: mpsc::Receiver<BackendEvent>,
        shutdown: Arc<AtomicBool>,
        rescan: Arc<AtomicBool>,
    }
    impl Backend for FixtureBackend {
        fn identity(&self) -> &Path {
            &self.root
        }
        fn dispatch(&mut self, command: BackendCommand) -> Result<()> {
            if matches!(command, BackendCommand::Rescan) {
                self.rescan.store(true, Ordering::Release);
            }
            Ok(())
        }
        fn next_event(&mut self) -> Option<BackendEvent> {
            self.incoming.try_recv().ok()
        }
        fn shutdown(&mut self) -> std::result::Result<(), ShutdownError> {
            self.shutdown.store(true, Ordering::Release);
            Ok(())
        }
        fn prepare_removal(&mut self, _: &UninstallPlan, _: bool) -> Result<()> {
            Ok(())
        }
        fn remove(&mut self, _: &UninstallPlan, _: bool) -> Result<UninstallResult> {
            Err(OperationError::unavailable("not a removal fixture"))
        }
    }
    struct Fixture {
        root: tempfile::TempDir,
        handle: RuntimeHandle,
        events: mpsc::Sender<BackendEvent>,
        completions: async_channel::Receiver<RuntimeEvent>,
        observed: Vec<RuntimeEvent>,
        entered: Arc<AtomicBool>,
        released: Arc<AtomicBool>,
        shutdown: Arc<AtomicBool>,
        rescan: Arc<AtomicBool>,
    }
    impl Fixture {
        fn new(phase: Phase) -> Self {
            let root = tempfile::tempdir().unwrap();
            let lease = crate::backup::restore::ConfigurationLease::acquire(root.path()).unwrap();
            let store = ConfigStore::load(root.path());
            let (commands, receive) = mpsc::channel();
            let shared = Arc::new(HandleState {
                commands,
                snapshot: RwLock::new(Arc::new(AppSnapshot::default())),
                admission: Mutex::new(Admission {
                    next_command: 1,
                    accepting: true,
                    stopped: false,
                }),
                worker: Mutex::new(None),
            });
            let (snapshots, _) = async_channel::bounded(1);
            let (send, completions) = async_channel::unbounded();
            let (events, incoming) = mpsc::channel();
            let shutdown = Arc::new(AtomicBool::new(false));
            let rescan = Arc::new(AtomicBool::new(false));
            let entered = Arc::new(AtomicBool::new(false));
            let released = Arc::new(AtomicBool::new(false));
            let mut controller = Controller::new(
                store,
                Box::new(FixtureBackend {
                    root: root.path().into(),
                    incoming,
                    shutdown: shutdown.clone(),
                    rescan: rescan.clone(),
                }),
                shared.clone(),
                EventPublisher {
                    snapshots,
                    completions: send,
                },
            );
            let holding = released.clone();
            let reached = entered.clone();
            controller.backup_hook = Some(Arc::new(move |at, _| {
                if at == phase {
                    reached.store(true, Ordering::Release);
                    // Deliberately retain ownership even after cancellation:
                    // shutdown must wait for actual exit, not the cancel flag.
                    while !holding.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                Ok(())
            }));
            let actor = std::thread::spawn(move || {
                let _lease = lease;
                controller.run(receive);
            });
            *shared.worker.lock().unwrap() = Some(actor);
            let fixture = Self {
                root,
                handle: RuntimeHandle { inner: shared },
                events,
                completions,
                observed: Vec::new(),
                entered,
                released,
                shutdown,
                rescan,
            };
            fixture.wait_snapshot(|snapshot| snapshot.lifecycle == Lifecycle::Running);
            fixture
        }
        fn wait_snapshot(&self, predicate: impl Fn(&AppSnapshot) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !predicate(&self.handle.snapshot()) {
                assert!(Instant::now() < deadline, "snapshot deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        fn wait_held(&self) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !self.entered.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline, "backup hook deadline");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        fn collect(&mut self) {
            while let Ok(event) = self.completions.try_recv() {
                self.observed.push(event);
            }
        }
        fn outcome(&mut self, id: CommandId) -> CommandOutcome {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                self.collect();
                if let Some(result) = self.observed.iter().find_map(|event| match event {
                    RuntimeEvent::CommandFinished {
                        id: completed,
                        result,
                    } if *completed == id => Some(result.clone()),
                    _ => None,
                }) {
                    return result;
                }
                assert!(Instant::now() < deadline, "completion deadline for {id:?}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        fn unfinished(&mut self, id: CommandId) {
            self.collect();
            assert!(!self.observed.iter().any(|event| matches!(event,
                RuntimeEvent::CommandFinished { id: completed, .. } if *completed == id)));
        }
        fn exactly_once(&mut self, id: CommandId) {
            self.collect();
            assert_eq!(
                self.observed
                    .iter()
                    .filter(|event| matches!(event,
                RuntimeEvent::CommandFinished { id: completed, .. } if *completed == id))
                    .count(),
                1
            );
        }
        fn submit(&self, command: AppCommand) -> CommandId {
            self.handle.submit(command).unwrap()
        }
        fn command(&self, kind: usize) -> AppCommand {
            let archive = self.root.path().join("selected-backup.json");
            let current = crate::backup::capture_configuration(self.root.path(), 0).unwrap();
            match kind {
                0 => AppCommand::ExportBackup {
                    destination: self.root.path().join("exported.json"),
                },
                1 => {
                    fs::write(&archive, current.encode().unwrap()).unwrap();
                    AppCommand::InspectBackup { archive }
                }
                _ => {
                    let preview = current.preview_against(&current).unwrap();
                    AppCommand::RestoreBackup {
                        inspection: Arc::new(crate::backup::RestoreInspection {
                            current: current.clone(),
                            target: current,
                            preview,
                        }),
                    }
                }
            }
        }
        fn release(&self) {
            self.released.store(true, Ordering::Release);
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            self.release(); // Panic cleanup must unblock the deliberately held worker.
            let _ = self.handle.submit(AppCommand::Shutdown);
            let _ = self.handle.wait_stopped();
        }
    }

    #[test]
    fn slow_backup_keeps_actor_responsive_and_ignores_graph_revisions() {
        let mut f = Fixture::new(Phase::Preparing);
        let backup = f.submit(f.command(0));
        f.wait_held();
        let started = Instant::now();
        let mut number = 0;
        while started.elapsed() < Duration::from_millis(3200) {
            number += 1;
            let marker = format!("output-{number}");
            f.events
                .send(BackendEvent::Graph(MixerObservation {
                    observation: Observation::Known(()),
                    revision: f.handle.snapshot().revision,
                    default_sink: Some(marker.clone()),
                    ..Default::default()
                }))
                .unwrap();
            f.wait_snapshot(|snapshot| snapshot.default_output.as_deref() == Some(marker.as_str()));
            f.unfinished(backup);
            std::thread::sleep(Duration::from_millis(50));
        }
        let reconnect = f.submit(AppCommand::Reconnect);
        let before = Instant::now();
        assert!(matches!(
            f.outcome(reconnect),
            CommandOutcome::Applied { .. }
        ));
        assert!(before.elapsed() < Duration::from_millis(500));
        assert!(f.rescan.load(Ordering::Acquire));
        f.release();
        assert!(matches!(f.outcome(backup), CommandOutcome::Applied { .. }));
        assert!(crate::backup::read_archive(&f.root.path().join("exported.json")).is_ok());
        f.exactly_once(backup);
    }

    #[test]
    fn changed_matrix_or_library_rejects_prepare_before_publication_or_freeze() {
        for kind in 0..3 {
            for library in [false, true] {
                let mut f = Fixture::new(Phase::Prepared);
                let backup = f.submit(f.command(kind));
                f.wait_held();
                for alternate in [true, false] {
                    let command = if library {
                        let expected = f.handle.snapshot().soundboard.known().unwrap().clone();
                        let mut changed = (*expected).clone();
                        changed.gain = if alternate { 0.4 } else { 1.0 };
                        AppCommand::UpdateSoundboard {
                            expected,
                            library: Arc::new(changed),
                        }
                    } else {
                        AppCommand::SetOutput {
                            mix: MixId::new("personal").unwrap(),
                            choice: if alternate { "speakers" } else { "none" }.into(),
                        }
                    };
                    let edit = f.submit(command);
                    assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
                }
                f.release();
                assert!(matches!(f.outcome(backup), CommandOutcome::Rejected(_)));
                assert_eq!(f.handle.snapshot().lifecycle, Lifecycle::Running);
                assert!(!f.shutdown.load(Ordering::Acquire));
                assert!(!f.root.path().join("exported.json").exists());
                assert!(
                    !f.root
                        .path()
                        .join(".openwave-restore-pending.json")
                        .exists()
                );
                assert!(
                    !f.observed
                        .iter()
                        .any(|event| matches!(event, RuntimeEvent::BackupInspected { .. }))
                );
                f.exactly_once(backup);
            }
        }
    }

    #[test]
    fn pending_noop_edit_invalidates_preparation_without_a_store_write() {
        for kind in 0..3 {
            let mut f = Fixture::new(Phase::Prepared);
            let backup = f.submit(f.command(kind));
            f.wait_held();
            let before = crate::backup::capture_configuration(f.root.path(), 0).unwrap();
            let gain = f.handle.snapshot().soundboard.known().unwrap().gain;
            // This edit is pending for one actor turn, then becomes a no-op.
            // Its unchanged persisted bytes and witness cannot cause rejection;
            // only observing the unfinished intent can invalidate the backup.
            let edit = f.submit(AppCommand::SetSoundboardGain {
                gain,
                timing: EditTiming::Debounced,
            });
            assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
            let after = crate::backup::capture_configuration(f.root.path(), 0).unwrap();
            assert_eq!(before, after);
            f.release();
            let outcome = f.outcome(backup);
            assert!(
                matches!(outcome, CommandOutcome::Rejected(ref error) if error.code == ErrorCode::Busy),
                "backup operation {kind} should retain its pending-intent rejection: {outcome:?}"
            );
            assert_eq!(f.handle.snapshot().lifecycle, Lifecycle::Running);
            assert!(!f.shutdown.load(Ordering::Acquire));
            assert!(!f.root.path().join("exported.json").exists());
            assert!(
                !f.root
                    .path()
                    .join(".openwave-restore-pending.json")
                    .exists()
            );
            f.exactly_once(backup);
        }
    }

    #[test]
    fn accepted_export_keeps_its_snapshot_when_later_edits_or_shutdown_arrive() {
        for shutdown in [false, true] {
            let mut f = Fixture::new(Phase::Approved);
            let expected = crate::backup::capture_configuration(f.root.path(), 0).unwrap();
            let backup = f.submit(f.command(0));
            f.wait_held();
            assert!(!f.root.path().join("exported.json").exists());
            let edit = f.submit(AppCommand::SetOutput {
                mix: MixId::new("personal").unwrap(),
                choice: "speakers".into(),
            });
            assert!(matches!(f.outcome(edit), CommandOutcome::Applied { .. }));
            let shutdown_id = shutdown.then(|| f.submit(AppCommand::Shutdown));
            if shutdown_id.is_some() {
                f.wait_snapshot(|snapshot| snapshot.lifecycle == Lifecycle::Draining);
                assert!(!f.shutdown.load(Ordering::Acquire));
            }
            f.unfinished(backup);
            f.release();
            assert!(matches!(f.outcome(backup), CommandOutcome::Applied { .. }));
            let archive =
                crate::backup::read_archive(&f.root.path().join("exported.json")).unwrap();
            assert_eq!(archive.files, expected.files);
            assert_eq!(archive.soundboard, expected.soundboard);
            if let Some(id) = shutdown_id {
                assert!(matches!(f.outcome(id), CommandOutcome::Applied { .. }));
                f.handle.wait_stopped().unwrap();
                f.exactly_once(id);
            }
            f.exactly_once(backup);
        }
    }

    #[test]
    fn shutdown_retains_preparing_worker_and_lease_until_actual_join() {
        for kind in 0..3 {
            let mut f = Fixture::new(Phase::Preparing);
            let backup = f.submit(f.command(kind));
            f.wait_held();
            let shutdown = f.submit(AppCommand::Shutdown);
            f.wait_snapshot(|snapshot| snapshot.lifecycle == Lifecycle::Draining);
            f.unfinished(backup);
            f.unfinished(shutdown);
            assert!(!f.shutdown.load(Ordering::Acquire));
            assert!(crate::backup::restore::ConfigurationLease::acquire(f.root.path()).is_err());
            assert!(matches!(
                f.handle.submit(AppCommand::Reconnect),
                Err(SubmitError::Frozen)
            ));
            f.release();
            assert!(matches!(f.outcome(backup), CommandOutcome::Cancelled));
            assert!(matches!(
                f.outcome(shutdown),
                CommandOutcome::Applied { .. }
            ));
            f.handle.wait_stopped().unwrap();
            assert!(crate::backup::restore::ConfigurationLease::acquire(f.root.path()).is_ok());
            assert!(!f.root.path().join("exported.json").exists());
            f.exactly_once(backup);
            f.exactly_once(shutdown);
        }
    }

    #[test]
    fn published_export_remains_applied_when_shutdown_arrives_before_worker_exit() {
        let mut f = Fixture::new(Phase::Published);
        let backup = f.submit(f.command(0));
        f.wait_held();
        assert!(crate::backup::read_archive(&f.root.path().join("exported.json")).is_ok());
        let shutdown = f.submit(AppCommand::Shutdown);
        f.wait_snapshot(|snapshot| snapshot.lifecycle == Lifecycle::Draining);
        f.unfinished(backup);
        f.unfinished(shutdown);
        assert!(!f.shutdown.load(Ordering::Acquire));
        f.release();
        assert!(matches!(f.outcome(backup), CommandOutcome::Applied { .. }));
        assert!(matches!(
            f.outcome(shutdown),
            CommandOutcome::Applied { .. }
        ));
        f.handle.wait_stopped().unwrap();
        f.exactly_once(backup);
        f.exactly_once(shutdown);
    }
}
