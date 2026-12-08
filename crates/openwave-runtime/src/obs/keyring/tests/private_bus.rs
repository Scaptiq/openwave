use super::*;
use glib::variant::{ObjectPath, ToVariant};
use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    rc::Rc,
};

const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const ITEM_PATH: &str = "/org/freedesktop/secrets/collection/mock/item1";
const ITEM2_PATH: &str = "/org/freedesktop/secrets/collection/mock/item2";
const SESSION_PATH: &str = "/org/freedesktop/secrets/session/mock";
const CASE_ENV: &str = "OPENWAVE_PRIVATE_KEYRING_TEST_CASE";
const ROOT_ENV: &str = "OPENWAVE_PRIVATE_KEYRING_TEST_ROOT";
const CHILD: &str = "obs::keyring::tests::private_bus::private_bus_child";
const XML: &str = r#"<node>
<interface name="org.freedesktop.Secret.Service">
 <method name="OpenSession"><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="v" direction="out"/><arg type="o" direction="out"/></method>
 <method name="SearchItems"><arg type="a{ss}" direction="in"/><arg type="ao" direction="out"/><arg type="ao" direction="out"/></method>
 <method name="Unlock"><arg type="ao" direction="in"/><arg type="ao" direction="out"/><arg type="o" direction="out"/></method>
 <method name="GetSecrets"><arg type="ao" direction="in"/><arg type="o" direction="in"/><arg type="a{o(oayays)}" direction="out"/></method>
 <method name="ReadAlias"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
 <property name="Collections" type="ao" access="read"/>
</interface>
<interface name="org.freedesktop.Secret.Item">
 <method name="GetSecret"><arg type="o" direction="in"/><arg type="(oayays)" direction="out"/></method>
 <method name="SetSecret"><arg type="(oayays)" direction="in"/></method>
 <method name="Delete"><arg type="o" direction="out"/></method>
 <property name="Locked" type="b" access="read"/>
 <property name="Attributes" type="a{ss}" access="read"/>
 <property name="Label" type="s" access="read"/>
 <property name="Created" type="t" access="read"/>
 <property name="Modified" type="t" access="read"/>
</interface>
<interface name="org.freedesktop.Secret.Session"><method name="Close"/></interface>
</node>"#;

struct Bus(Child);
impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn isolated_secret_service_guards() {
    if std::env::var_os(CASE_ENV).is_some() {
        return;
    }
    run_private_cases(&[
        "missing",
        "empty",
        "locked",
        "duplicate",
        "foreign",
        "plain-lookup",
        "plain-store",
        "cancel",
        "deadline",
    ]);
}

/// Optional integration dependency: an executable gnome-keyring-daemon. No
/// installation/service registration is required; extracted signed packages work.
/// Run with OPENWAVE_TEST_KEYRING_DAEMON=/absolute/path/to/gnome-keyring-daemon,
/// and LD_LIBRARY_PATH if its libraries were extracted outside the system paths.
#[test]
#[ignore = "requires an explicitly supplied private gnome-keyring-daemon fixture"]
fn isolated_real_keyring_roundtrip() {
    let daemon = std::env::var_os("OPENWAVE_TEST_KEYRING_DAEMON")
        .expect("supply the private fixture daemon path explicitly");
    assert!(std::path::Path::new(&daemon).is_absolute());
    assert!(std::path::Path::new(&daemon).is_file());
    run_private_cases(&["real"]);
}

fn run_private_cases(cases: &[&str]) {
    let directory = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = directory.path().join("bus.conf");
    // No standard_session_servicedirs: external keyring activation is forbidden.
    std::fs::write(&config, format!(r#"<busconfig><type>session</type><listen>unix:tmpdir={}</listen><auth>EXTERNAL</auth><policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#, directory.path().display())).unwrap();
    let mut bus = Bus(Command::new("dbus-daemon")
        .arg("--nofork")
        .arg("--print-address=1")
        .arg("--config-file")
        .arg(&config)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("private keyring tests need dbus-daemon installed"));
    let mut address = String::new();
    BufReader::new(bus.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    assert!(address.starts_with("unix:"));
    for case in cases {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg(CHILD)
            .arg("--nocapture")
            .env(CASE_ENV, case)
            .env(ROOT_ENV, directory.path())
            .env("DBUS_SESSION_BUS_ADDRESS", address.trim())
            .env_remove("DBUS_STARTER_ADDRESS")
            .env_remove("DBUS_STARTER_BUS_TYPE")
            .env("HOME", directory.path())
            .env("XDG_DATA_HOME", directory.path().join("data"))
            .env("XDG_CONFIG_HOME", directory.path().join("config"))
            .env("XDG_CACHE_HOME", directory.path().join("cache"))
            .env("XDG_RUNTIME_DIR", directory.path())
            .env(
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}/no-system-bus", directory.path().display()),
            )
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("GNOME_KEYRING_CONTROL");
        if *case == "real" {
            // Exercise the raw native D-Bus diagnostic path. Test canaries are
            // checked in the captured memory buffer; no diagnostic file is made.
            command.env("G_DBUS_DEBUG", "message");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "private keyring case {case} failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed;"),
            "private keyring child must actually run its one isolated test"
        );
        if *case == "real" {
            for canary in [
                "OpenWave-private-keyring-fixture-first-Åß",
                "OpenWave-private-keyring-fixture-updated-🥁",
            ] {
                let ascii_prefix: String = canary.chars().take_while(char::is_ascii).collect();
                let hex_tail = canary.as_bytes()[1..]
                    .iter()
                    .map(|value| format!("0x{value:02x}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                for diagnostic in [&output.stdout, &output.stderr] {
                    let diagnostic = String::from_utf8_lossy(diagnostic);
                    assert!(
                        !diagnostic.contains(&ascii_prefix) && !diagnostic.contains(&hex_tail),
                        "native D-Bus diagnostics disclosed a test password"
                    );
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Calls {
    unlock: usize,
    secret: usize,
    open: usize,
}

struct Mock {
    done: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<Calls>>,
}
impl Mock {
    fn start(case: String) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let stopping = done.clone();
        let (ready, receive) = mpsc::channel();
        let worker = thread::spawn(move || {
            let context = glib::MainContext::new();
            context
                .with_thread_default(|| {
                    let connection = gio::DBusConnection::for_address_sync(
                        &std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
                        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                        None,
                        gio::Cancellable::NONE,
                    )
                    .unwrap();
                    connection.set_exit_on_close(false);
                    let node = gio::DBusNodeInfo::for_xml(XML).unwrap();
                    let calls = Rc::new(RefCell::new(Calls::default()));
                    let pending = Rc::new(RefCell::new(Vec::new()));
                    let service_calls = calls.clone();
                    let service_case = case.clone();
                    let pending_calls = pending.clone();
                    let service_registration = connection
                        .register_object(
                            SERVICE_PATH,
                            &node
                                .lookup_interface("org.freedesktop.Secret.Service")
                                .unwrap(),
                        )
                        .method_call(
                            move |_, _, _, _, method, parameters, invocation| match method {
                                "SearchItems" => {
                                    let mut unlocked: Vec<ObjectPath> = vec![];
                                    let mut locked: Vec<ObjectPath> = vec![];
                                    if service_case == "locked" {
                                        locked.push(path(ITEM_PATH));
                                    } else if service_case != "empty" {
                                        unlocked.push(path(ITEM_PATH));
                                        if service_case == "duplicate" {
                                            unlocked.push(path(ITEM2_PATH));
                                        }
                                    }
                                    invocation.return_value(Some(&(unlocked, locked).to_variant()));
                                }
                                "OpenSession" => {
                                    service_calls.borrow_mut().open += 1;
                                    if service_case == "cancel" || service_case == "deadline" {
                                        pending_calls.borrow_mut().push(invocation);
                                    } else if parameters.child_value(0).get::<String>().unwrap()
                                        == "plain"
                                    {
                                        invocation.return_value(Some(
                                            &("".to_variant(), path(SESSION_PATH)).to_variant(),
                                        ));
                                    } else {
                                        invocation.return_dbus_error(
                                            "org.freedesktop.DBus.Error.NotSupported",
                                            "Test provider only supports plaintext sessions",
                                        );
                                    }
                                }
                                "Unlock" => {
                                    service_calls.borrow_mut().unlock += 1;
                                    invocation.return_value(Some(
                                        &(Vec::<ObjectPath>::new(), path("/")).to_variant(),
                                    ));
                                }
                                _ => {
                                    service_calls.borrow_mut().secret += 1;
                                    invocation.return_dbus_error(
                                        "org.freedesktop.DBus.Error.Failed",
                                        "Unexpected secret transfer",
                                    );
                                }
                            },
                        )
                        .property(|_, _, _, _, name| match name {
                            "Collections" => Vec::<ObjectPath>::new().to_variant(),
                            _ => panic!("unexpected service property"),
                        })
                        .build()
                        .unwrap();
                    let item_info = node
                        .lookup_interface("org.freedesktop.Secret.Item")
                        .unwrap();
                    let mut registrations = Vec::new();
                    for item_path in [ITEM_PATH, ITEM2_PATH] {
                        let item_case = case.clone();
                        let item_calls = calls.clone();
                        registrations.push(
                            connection
                                .register_object(item_path, &item_info)
                                .method_call(move |_, _, _, _, _, _, invocation| {
                                    item_calls.borrow_mut().secret += 1;
                                    invocation.return_dbus_error(
                                        "org.freedesktop.DBus.Error.Failed",
                                        "Unexpected item operation",
                                    );
                                })
                                .property(move |_, _, _, _, name| match name {
                                    "Locked" => (item_case == "locked").to_variant(),
                                    "Attributes" => {
                                        let account = Account::new(4455).unwrap();
                                        let mut attributes: HashMap<String, String> = account
                                            .query()
                                            .into_iter()
                                            .map(|(key, value)| (key.to_owned(), value.to_owned()))
                                            .collect();
                                        attributes.insert("xdg:schema".into(), SCHEMA.into());
                                        if item_case == "foreign" {
                                            attributes
                                                .insert("foreign-owner".into(), "true".into());
                                        }
                                        attributes.to_variant()
                                    }
                                    "Label" => "Private OpenWave test item".to_variant(),
                                    "Created" | "Modified" => 1u64.to_variant(),
                                    _ => panic!("unexpected item property"),
                                })
                                .build()
                                .unwrap(),
                        );
                    }
                    connection
                        .call_sync(
                            Some("org.freedesktop.DBus"),
                            "/org/freedesktop/DBus",
                            "org.freedesktop.DBus",
                            "RequestName",
                            Some(&("org.freedesktop.secrets", 0u32).to_variant()),
                            None,
                            gio::DBusCallFlags::NONE,
                            1000,
                            gio::Cancellable::NONE,
                        )
                        .unwrap();
                    ready.send(()).unwrap();
                    while !stopping.load(Ordering::Acquire) {
                        while context.pending() {
                            context.iteration(false);
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    for invocation in pending.borrow_mut().drain(..) {
                        invocation.return_dbus_error(
                            "org.freedesktop.DBus.Error.Cancelled",
                            "Private test completed",
                        );
                    }
                    for registration in registrations {
                        connection.unregister_object(registration).unwrap();
                    }
                    connection.unregister_object(service_registration).unwrap();
                    connection.close_sync(gio::Cancellable::NONE).unwrap();
                    *calls.borrow()
                })
                .unwrap()
        });
        receive.recv_timeout(Duration::from_secs(3)).unwrap();
        Self {
            done,
            thread: Some(worker),
        }
    }

    fn finish(mut self) -> Calls {
        self.done.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap()
    }
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}
fn path(value: &str) -> ObjectPath {
    ObjectPath::try_from(value).unwrap()
}

struct Provider(Option<Child>);
impl Provider {
    fn start(password: &str) -> Self {
        let control = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
            .join("keyring-control");
        std::fs::create_dir_all(&control).unwrap();
        let mut child = Command::new(std::env::var_os("OPENWAVE_TEST_KEYRING_DAEMON").unwrap())
            .arg("--foreground")
            .arg("--components=secrets")
            .arg("--unlock")
            .arg("--control-directory")
            .arg(control)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        // Unlock material is generated in memory and sent only through stdin.
        child
            .stdin
            .take()
            .unwrap()
            .write_all(password.as_bytes())
            .unwrap();
        let mut provider = Self(Some(child));
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let reply = connection
                .call_sync(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "NameHasOwner",
                    Some(&("org.freedesktop.secrets",).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    500,
                    gio::Cancellable::NONE,
                )
                .unwrap();
            if reply.get::<(bool,)>().unwrap().0 {
                return provider;
            }
            assert!(
                provider.0.as_mut().unwrap().try_wait().unwrap().is_none(),
                "private keyring provider exited before becoming ready"
            );
            assert!(
                Instant::now() < deadline,
                "private keyring provider did not become ready"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn real_roundtrip() {
    let wallet_password = uuid::Uuid::new_v4().to_string();
    let cancel = || Arc::new(AtomicBool::new(false));
    let first = "OpenWave-private-keyring-fixture-first-Åß";
    let updated = "OpenWave-private-keyring-fixture-updated-🥁";
    let provider = Provider::start(&wallet_password);
    assert!(lookup(4455, cancel()).unwrap().is_none());
    store(4455, first, cancel()).unwrap();
    assert!(
        lookup(4455, cancel()).unwrap().as_deref() == Some(first),
        "first credential mismatch"
    );
    store(4455, updated, cancel()).unwrap();
    assert!(
        lookup(4455, cancel()).unwrap().as_deref() == Some(updated),
        "updated credential mismatch"
    );
    store(4456, "", cancel()).unwrap();
    assert!(
        lookup(4456, cancel()).unwrap().as_deref() == Some(""),
        "an empty password is a credential, distinct from no item"
    );
    drop(provider);
    let _provider = Provider::start(&wallet_password);
    assert!(
        lookup(4455, cancel()).unwrap().as_deref() == Some(updated),
        "credential must persist across daemon restart"
    );
    assert!(
        lookup(4456, cancel()).unwrap().as_deref() == Some(""),
        "empty credential must persist"
    );
    delete(4455, cancel()).unwrap();
    assert!(lookup(4455, cancel()).unwrap().is_none());
    assert!(
        lookup(4456, cancel()).unwrap().as_deref() == Some(""),
        "deleting one port must preserve another port"
    );
    delete(4455, cancel()).unwrap();
    delete(4456, cancel()).unwrap();
    assert!(lookup(4456, cancel()).unwrap().is_none());
}

#[test]
fn private_bus_child() {
    let Ok(case) = std::env::var(CASE_ENV) else {
        return;
    };
    // Fail before even constructing a GIO proxy if someone runs this child test
    // with an accidental fixture environment in their ordinary desktop session.
    let root = std::path::PathBuf::from(
        std::env::var_os(ROOT_ENV).expect("private test root is mandatory"),
    );
    assert!(root.is_absolute() && root.join("bus.conf").is_file());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::path::PathBuf::from(std::env::var_os("HOME").unwrap()),
        root
    );
    assert_eq!(
        std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()),
        root
    );
    for (name, suffix) in [
        ("XDG_DATA_HOME", "data"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        assert_eq!(
            std::path::PathBuf::from(std::env::var_os(name).unwrap()),
            root.join(suffix)
        );
    }
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
    assert!(
        address.starts_with(&format!("unix:path={}/", root.display()))
            || address.starts_with(&format!("unix:abstract={}/", root.display()))
    );
    assert_eq!(
        std::env::var("DBUS_SYSTEM_BUS_ADDRESS").unwrap(),
        format!("unix:path={}/no-system-bus", root.display())
    );
    assert!(std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none());
    if case == "real" {
        real_roundtrip();
        return;
    }
    let mock = if case == "missing" {
        None
    } else {
        Some(Mock::start(case.clone()))
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    match case.as_str() {
        "empty" => assert_eq!(lookup(4455, cancel).unwrap(), None),
        "locked" | "missing" | "plain-lookup" => {
            assert_eq!(
                lookup(4455, cancel).unwrap_err().code,
                ErrorCode::Unavailable
            );
        }
        "duplicate" | "foreign" => {
            assert_eq!(lookup(4455, cancel).unwrap_err().code, ErrorCode::Identity);
            assert_eq!(
                store(
                    4455,
                    "private-fixture-only",
                    Arc::new(AtomicBool::new(false))
                )
                .unwrap_err()
                .code,
                ErrorCode::Identity
            );
            assert_eq!(
                delete(4455, Arc::new(AtomicBool::new(false)))
                    .unwrap_err()
                    .code,
                ErrorCode::Identity
            );
        }
        "plain-store" => {
            assert_eq!(
                store(4455, "private-fixture-only", cancel)
                    .unwrap_err()
                    .code,
                ErrorCode::Unavailable
            );
        }
        "cancel" => {
            let stop = cancel.clone();
            let cancelling = thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                stop.store(true, Ordering::Release);
            });
            assert_eq!(lookup(4455, cancel).unwrap_err().code, ErrorCode::Cancelled);
            cancelling.join().unwrap();
        }
        "deadline" => {
            let result = run(
                4455,
                cancel,
                Duration::from_millis(100),
                |op, service, _| encrypted_session(op, service),
            );
            assert_eq!(result.unwrap_err().code, ErrorCode::Unavailable);
        }
        _ => panic!("unknown private keyring test case"),
    }
    assert!(started.elapsed() < Duration::from_secs(4));
    if let Some(mock) = mock {
        let calls = mock.finish();
        assert_eq!(calls.unlock, 0, "automatic lookup must never unlock");
        assert_eq!(
            calls.secret, 0,
            "refused sessions must never transfer or mutate secrets"
        );
        if ["locked", "duplicate", "foreign", "empty"].contains(&case.as_str()) {
            assert_eq!(
                calls.open, 0,
                "no secret session is needed for metadata-only refusal"
            );
        } else {
            assert!(calls.open > 0);
        }
    }
}
