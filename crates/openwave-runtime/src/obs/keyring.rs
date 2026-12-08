//! Desktop Secret Service credentials for the local OBS connection.
//!
//! Call these blocking operations only on an owned worker. Each call uses a
//! private GLib context, a new libsecret proxy and a bounded GCancellable. Native
//! libsecret owns session encryption, secure secret buffers and prompt dismissal.
//! We reject its optional plaintext session fallback before transferring secrets.
//! No credentials or provider error strings are logged here: D-Bus errors may
//! contain data controlled by the service. Returned passwords must not be logged.

use gio::prelude::*;
use libsecret::{
    Item, Schema, SchemaAttributeType, SchemaFlags, SearchFlags, Service, ServiceFlags, Value,
    prelude::*,
};
use openwave_core::model::{ErrorCode, OperationError, Result};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const SCHEMA: &str = "com.github.openwave.OBS";
const APPLICATION: &str = "com.github.openwave";
const ENCRYPTED_SESSION: &str = "dh-ietf1024-sha256-aes128-cbc-pkcs7";
const MAX_PASSWORD_BYTES: usize = 4096;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
const INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(120);
static OPERATIONS: Mutex<()> = Mutex::new(());

/// Save this application's localhost OBS credential. Unlock/create prompts are
/// allowed only during this explicit action and expire after two minutes.
/// A failed/cancelled write can have reached the service; it is never retried.
pub fn store(port: u16, password: &str, cancel: Arc<AtomicBool>) -> Result<()> {
    validate_password(password)?;
    run(port, cancel, INTERACTIVE_TIMEOUT, |op, service, account| {
        let item = find(op, service, account)?;
        encrypted_session(op, service)?;
        // libsecret recognizes password text specifically as text/plain.
        let value = Value::new(password, "text/plain");
        if let Some(item) = item {
            unlock(op, service, &item)?;
            // Update only the item whose complete identity was verified above.
            op.check()?;
            op.call(item.set_secret_sync(&value, Some(&op.cancellable)), true)?;
        } else {
            op.check()?;
            let (send, receive) = async_channel::bounded(1);
            service.store(
                Some(&account.schema),
                account.query(),
                Some(libsecret::COLLECTION_DEFAULT.as_str()),
                &format!("OpenWave — OBS localhost:{}", account.port),
                &value,
                Some(&op.cancellable),
                move |result| {
                    let _ = send.try_send(result);
                },
            );
            op.call(op.receive(receive)?, true)?;
        }
        Ok(())
    })
}

/// Read without unlocking or showing a prompt. A locked item returns Unavailable
/// so startup can continue and the user can connect explicitly later.
pub fn lookup(port: u16, cancel: Arc<AtomicBool>) -> Result<Option<String>> {
    run(port, cancel, LOOKUP_TIMEOUT, |op, service, account| {
        let Some(item) = find(op, service, account)? else {
            return Ok(None);
        };
        if item.is_locked() {
            return Err(OperationError::unavailable(
                "The OBS credential is locked. Unlock the desktop keyring before connecting automatically.",
            ));
        }
        encrypted_session(op, service)?;
        op.check()?;
        op.call(item.load_secret_sync(Some(&op.cancellable)), false)?;
        let value = item.secret().ok_or_else(|| {
            OperationError::unavailable(
                "The desktop keyring did not make the OBS credential available.",
            )
        })?;
        if value.content_type().as_str() != "text/plain" {
            return Err(OperationError::new(
                ErrorCode::CorruptStore,
                "The stored OBS credential is not valid password text.",
            ));
        }
        // Validate the full byte length before making a String. The native text
        // accessor assumes UTF-8 and could hide an embedded NUL terminator.
        let password = String::from_utf8(value.get()).map_err(|_| {
            OperationError::new(
                ErrorCode::CorruptStore,
                "The stored OBS credential is not valid UTF-8 text.",
            )
        })?;
        validate_password(&password).map_err(|_| {
            OperationError::new(
                ErrorCode::CorruptStore,
                "The stored OBS credential has an invalid format.",
            )
        })?;
        Ok(Some(password))
    })
}

/// Explicitly delete only this application's exact account. Missing is success;
/// ambiguous matches and mismatched ownership are errors, never bulk deletion.
pub fn delete(port: u16, cancel: Arc<AtomicBool>) -> Result<()> {
    run(port, cancel, INTERACTIVE_TIMEOUT, |op, service, account| {
        if let Some(item) = find(op, service, account)? {
            unlock(op, service, &item)?;
            op.check()?;
            op.call(item.delete_sync(Some(&op.cancellable)), true)?;
        }
        Ok(())
    })
}

struct Account {
    port: u16,
    decimal_port: String,
    schema: Schema,
}

impl Account {
    fn new(port: u16) -> Result<Self> {
        if port == 0 {
            return Err(OperationError::invalid(
                "The OBS port must be between 1 and 65535.",
            ));
        }
        Ok(Self {
            port,
            decimal_port: port.to_string(),
            schema: Schema::new(
                SCHEMA,
                SchemaFlags::NONE,
                HashMap::from([
                    ("application", SchemaAttributeType::String),
                    ("service", SchemaAttributeType::String),
                    ("host", SchemaAttributeType::String),
                    ("port", SchemaAttributeType::String),
                ]),
            ),
        })
    }

    fn query(&self) -> HashMap<&str, &str> {
        HashMap::from([
            ("application", APPLICATION),
            ("service", "obs-websocket"),
            ("host", "127.0.0.1"),
            ("port", self.decimal_port.as_str()),
        ])
    }

    fn owns(&self, attributes: &HashMap<String, String>) -> bool {
        attributes.len() == 5
            && attributes.get("xdg:schema").map(String::as_str) == Some(SCHEMA)
            && self
                .query()
                .iter()
                .all(|(key, value)| attributes.get(*key).map(String::as_str) == Some(*value))
    }
}

fn validate_password(password: &str) -> Result<()> {
    if password.len() > MAX_PASSWORD_BYTES || password.contains('\0') {
        Err(OperationError::invalid(
            "An OBS password must contain at most 4096 bytes and no NUL characters.",
        ))
    } else {
        Ok(())
    }
}

fn run<T>(
    port: u16,
    cancel: Arc<AtomicBool>,
    timeout: Duration,
    action: impl FnOnce(&Operation, &Service, &Account) -> Result<T>,
) -> Result<T> {
    let account = Account::new(port)?;
    let op = Operation::new(cancel, timeout)?;
    // Serialize this process's search/mutation pairs. Waiting is cancellable too.
    let _guard = loop {
        op.check()?;
        match OPERATIONS.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(10)),
            Err(TryLockError::Poisoned(_)) => {
                return Err(OperationError::unavailable(
                    "The desktop keyring worker is unavailable. Restart OpenWave before trying again.",
                ));
            }
        }
    };
    op.context
        .with_thread_default(|| {
            op.check()?;
            // A separate proxy prevents borrowing a cached plaintext session.
            let service = op.call(
                Service::open_sync(
                    Service::static_type(),
                    None,
                    ServiceFlags::NONE,
                    Some(&op.cancellable),
                ),
                false,
            )?;
            action(&op, &service, &account)
        })
        .map_err(|_| {
            OperationError::unavailable("Could not acquire the desktop keyring worker context.")
        })?
}

fn find(op: &Operation, service: &Service, account: &Account) -> Result<Option<Item>> {
    op.check()?;
    let (send, receive) = async_channel::bounded(1);
    // ALL includes locked matches for ambiguity checks. Never use UNLOCK or
    // LOAD_SECRETS here, particularly during automatic startup lookup.
    service.search(
        Some(&account.schema),
        account.query(),
        SearchFlags::ALL,
        Some(&op.cancellable),
        move |result| {
            let _ = send.try_send(result);
        },
    );
    let mut items = op.call(op.receive(receive)?, false)?;
    check_matches(
        items.len(),
        items.iter().all(|item| account.owns(&item.attributes())),
    )?;
    Ok(items.pop())
}

fn check_matches(count: usize, owned: bool) -> Result<()> {
    if count > 1 {
        Err(OperationError::new(
            ErrorCode::Identity,
            "The desktop keyring contains multiple OBS credentials for this port. Resolve the duplicates in the keyring manager before continuing.",
        ))
    } else if !owned {
        Err(OperationError::new(
            ErrorCode::Identity,
            "The desktop keyring returned an OBS credential with an unexpected identity.",
        ))
    } else {
        Ok(())
    }
}

fn encrypted_session(op: &Operation, service: &Service) -> Result<()> {
    op.check()?;
    op.call(service.ensure_session_sync(Some(&op.cancellable)), false)?;
    if service.session_algorithms().as_deref() != Some(ENCRYPTED_SESSION) {
        return Err(OperationError::unavailable(
            "The desktop keyring does not support an encrypted Secret Service session. No OBS password was transferred.",
        ));
    }
    Ok(())
}

fn unlock(op: &Operation, service: &Service, item: &Item) -> Result<()> {
    op.check()?;
    if item.is_locked() {
        let path = item.object_path();
        let (_, unlocked) = op.call(
            service.unlock_dbus_paths_sync(&[path.as_str()], Some(&op.cancellable)),
            false,
        )?;
        if !unlocked.iter().any(|entry| entry == &path) {
            return Err(OperationError::unavailable(
                "The desktop keyring was not unlocked.",
            ));
        }
    }
    Ok(())
}

struct Operation {
    context: glib::MainContext,
    cancellable: gio::Cancellable,
    cancel: Arc<AtomicBool>,
    stopped: Arc<AtomicU8>,
    deadline: Instant,
    finish: Option<mpsc::Sender<()>>,
    watchdog: Option<thread::JoinHandle<()>>,
}

impl Operation {
    fn new(cancel: Arc<AtomicBool>, timeout: Duration) -> Result<Self> {
        if cancel.load(Ordering::Acquire) {
            return Err(OperationError::new(
                ErrorCode::Cancelled,
                "The desktop keyring operation was cancelled.",
            ));
        }
        let cancellable = gio::Cancellable::new();
        let stopped = Arc::new(AtomicU8::new(0));
        let deadline = Instant::now() + timeout;
        let (finish, receive) = mpsc::channel();
        let monitor_cancel = cancel.clone();
        let monitor_cancellable = cancellable.clone();
        let monitor_stopped = stopped.clone();
        let watchdog = thread::Builder::new()
            .name("obs-keyring-cancel".into())
            .spawn(move || {
                loop {
                    let reason = if monitor_cancel.load(Ordering::Acquire) {
                        1
                    } else if Instant::now() >= deadline {
                        2
                    } else {
                        0
                    };
                    if reason != 0 {
                        monitor_stopped.store(reason, Ordering::Release);
                        monitor_cancellable.cancel();
                        break;
                    }
                    match receive.recv_timeout(Duration::from_millis(20)) {
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        _ => break,
                    }
                }
            })
            .map_err(|_| {
                OperationError::unavailable(
                    "Could not start the desktop keyring cancellation worker.",
                )
            })?;
        Ok(Self {
            context: glib::MainContext::new(),
            cancellable,
            cancel,
            stopped,
            deadline,
            finish: Some(finish),
            watchdog: Some(watchdog),
        })
    }

    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire) == 1 {
            Err(OperationError::new(
                ErrorCode::Cancelled,
                "The desktop keyring operation was cancelled.",
            ))
        } else if Instant::now() >= self.deadline || self.stopped.load(Ordering::Acquire) == 2 {
            Err(OperationError::unavailable(
                "The desktop keyring operation timed out. Try again after checking the keyring manager.",
            ))
        } else {
            Ok(())
        }
    }

    fn receive<T>(&self, receive: async_channel::Receiver<T>) -> Result<T> {
        self.context.block_on(receive.recv()).map_err(|_| {
            OperationError::unavailable("The desktop keyring operation ended without a response.")
        })
    }

    fn call<T>(&self, result: std::result::Result<T, glib::Error>, mutation: bool) -> Result<T> {
        result.map_err(|_| {
            // Cancellation cannot roll back a write already accepted by the
            // service. Never report that such a mutation definitely did not run.
            if mutation { OperationError::unavailable(
                "The desktop keyring change failed or was cancelled and may already have completed. Check the keyring manager before retrying.",
            ) } else { self.check().err().unwrap_or_else(|| OperationError::unavailable(
                "The desktop Secret Service is unavailable or refused the operation. Check that the keyring service is running.",
            )) }
        })
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Some(finish) = self.finish.take() {
            let _ = finish.send(());
        }
        if let Some(watchdog) = self.watchdog.take() {
            let _ = watchdog.join();
        }
    }
}

#[cfg(test)]
mod tests;
