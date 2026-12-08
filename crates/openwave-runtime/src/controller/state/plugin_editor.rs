use super::*;
use crate::mixer::LivePluginSession;
use openwave_core::plugins::{
    PluginEntry, PluginState,
    live::{Command, Reply},
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const WINDOW_POLL: Duration = Duration::from_millis(150);
const SAVE_WAIT: Duration = Duration::from_secs(3);

pub(super) struct Job {
    id: CommandId,
    before: Source,
    entry: String,
    session: Arc<LivePluginSession>,
    close: Arc<AtomicBool>,
    thread: JoinHandle<Result<PluginState>>,
}

impl Job {
    pub(super) fn accepts_sources(&self, sources: &Sources) -> bool {
        sources.get(&self.before.id).is_some_and(|source| {
            source.kind == self.before.kind
                && source.node_name == self.before.node_name
                && source.fx == self.before.fx
                && source.plugins == self.before.plugins
        })
    }
}

impl Controller {
    pub(super) fn start_plugin_editor(
        &mut self,
        id: CommandId,
        source: SourceId,
        expected: Vec<PluginEntry>,
        entry: String,
    ) -> Result<()> {
        if self.plugin_editor.is_some() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "Close the current plugin editor first",
            ));
        }
        if self.user_backup_pending() {
            return Err(OperationError::new(
                ErrorCode::Busy,
                "Wait for the configuration backup to finish",
            ));
        }
        let before = self.store.sources.value()[&source].clone();
        if before.plugins != expected
            || !before
                .plugins
                .iter()
                .any(|effect| effect.id == entry && !effect.bypassed)
        {
            return Err(OperationError::invalid(
                "The enabled plugin must match the applied chain. Reopen Plugins to use the current settings.",
            ));
        }
        let session = Arc::new(self.backend.live_plugin_session(&source, &expected)?);
        let close = Arc::new(AtomicBool::new(false));
        let thread = {
            let session = Arc::clone(&session);
            let close = Arc::clone(&close);
            let entry = entry.clone();
            thread::Builder::new()
                .name("openwave-live-plugin-editor".into())
                .spawn(move || edit(&session, &entry, &close))?
        };
        self.clear_issue("plugin-editor");
        self.plugin_editor = Some(Job {
            id,
            before,
            entry,
            session,
            close,
            thread,
        });
        self.requests
            .get_mut(&id)
            .expect("accepted plugin editor")
            .waiting = true;
        Ok(())
    }

    pub(super) fn close_plugin_editor(&self) {
        if let Some(job) = &self.plugin_editor {
            job.close.store(true, Ordering::Release);
            job.thread.thread().unpark();
        }
    }

    pub(super) fn poll_plugin_editor(&mut self) {
        if !self
            .plugin_editor
            .as_ref()
            .is_some_and(|job| job.thread.is_finished())
        {
            return;
        }
        let job = self.plugin_editor.take().unwrap();
        let result = job
            .thread
            .join()
            .unwrap_or_else(|_| {
                Err(OperationError::unavailable(
                    "Plugin editor connection panicked",
                ))
            })
            .and_then(|state| {
                if !job.session.is_current() {
                    return Err(OperationError::unavailable(
                        "The live audio worker changed before its plugin state could be saved",
                    ));
                }
                let mut sources = self.store.sources.value().clone();
                let source = sources
                    .get_mut(&job.before.id)
                    .filter(|source| source.plugins == job.before.plugins)
                    .ok_or_else(|| {
                        OperationError::invalid("The plugin chain changed before the editor closed")
                    })?;
                let entry = source
                    .plugins
                    .iter_mut()
                    .find(|entry| entry.id == job.entry)
                    .ok_or_else(|| {
                        OperationError::invalid("The edited plugin is no longer in the chain")
                    })?;
                if entry.state.as_ref() == Some(&state) && entry.parameters.is_empty() {
                    return Ok(());
                }
                entry.state = Some(state);
                entry.parameters.clear();
                entry.validate()?;
                crate::plugins::write_live_request(
                    std::io::sink(),
                    &source.plugins,
                    source.kind == SourceKind::Device,
                )?;
                self.commit_sources(sources)
            });
        let outcome = match result {
            Ok(()) => CommandOutcome::Applied {
                revision: self.view.revision,
            },
            Err(error) if error.code == ErrorCode::Cancelled => CommandOutcome::Cancelled,
            Err(error) => {
                self.issue("plugin-editor", &error);
                CommandOutcome::Rejected(error)
            }
        };
        self.finish(job.id, outcome);
    }
}

fn edit(session: &LivePluginSession, entry: &str, close: &AtomicBool) -> Result<PluginState> {
    if close.load(Ordering::Acquire) {
        return Err(OperationError::new(
            ErrorCode::Cancelled,
            "Plugin editor cancelled",
        ));
    }
    expect_done(exchange(
        session,
        Command::Open {
            entry: entry.into(),
        },
    )?)?;
    loop {
        if close.load(Ordering::Acquire) {
            expect_done(exchange(
                session,
                Command::Close {
                    entry: entry.into(),
                },
            )?)?;
            break;
        }
        match exchange(session, Command::Status)? {
            Reply::Status { entry: None } => break,
            Reply::Status { entry: Some(open) } if open == entry => {
                thread::park_timeout(WINDOW_POLL)
            }
            _ => return Err(unexpected_reply()),
        }
    }
    let deadline = Instant::now() + SAVE_WAIT;
    loop {
        match exchange(
            session,
            Command::Capture {
                entry: entry.into(),
            },
        )? {
            Reply::State { state } => return Ok(state),
            Reply::StatePending if Instant::now() < deadline => thread::sleep(WINDOW_POLL),
            Reply::StatePending => {
                return Err(OperationError::unavailable(
                    "The plugin state was still pending after the editor closed.",
                ));
            }
            _ => return Err(unexpected_reply()),
        }
    }
}

fn exchange(session: &LivePluginSession, command: Command) -> Result<Reply> {
    match session.request(&command)? {
        Reply::Error { message } => Err(OperationError::unavailable(message)),
        reply => Ok(reply),
    }
}

fn expect_done(reply: Reply) -> Result<()> {
    match reply {
        Reply::Done => Ok(()),
        _ => Err(unexpected_reply()),
    }
}

fn unexpected_reply() -> OperationError {
    OperationError::unavailable("The live plugin worker returned an unexpected reply")
}
