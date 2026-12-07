use gio::prelude::*;
use glib::{
    Variant,
    variant::{ObjectPath, StaticVariantType, ToVariant},
};
use gtk::prelude::{GtkApplicationExt, GtkWindowExt};
use openwave_core::{
    model::{AppSnapshot, Lifecycle},
    soundboard::library::{Library, Sound},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    id: String,
    description: String,
    preferred_trigger: Option<String>,
}

type Bindings = Vec<Binding>;

struct Session {
    connection: gio::DBusConnection,
    handle: ObjectPath,
    activated: gio::SignalSubscriptionId,
}

pub(crate) struct BackgroundShortcuts {
    app: adw::Application,
    status: gio::SimpleAction,
    desired: RefCell<Option<Bindings>>,
    session: RefCell<Option<Session>>,
    generation: Cell<u64>,
}

impl BackgroundShortcuts {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let status =
            gio::SimpleAction::new_stateful("background-shortcuts-status", None, &"".to_variant());
        status.connect_change_state(|_, _| {});
        app.add_action(&status);
        Rc::new(Self {
            app: app.clone(),
            status,
            desired: RefCell::new(None),
            session: RefCell::new(None),
            generation: Cell::new(0),
        })
    }

    pub fn refresh(self: &Rc<Self>, snapshot: &AppSnapshot) {
        let bindings = snapshot
            .soundboard
            .known()
            .filter(|library| {
                library.background_shortcuts
                    && matches!(snapshot.lifecycle, Lifecycle::Running)
                    && snapshot.soundboard_output.is_some()
                    && snapshot.soundboard_loading.is_none()
            })
            .map(|library| prepare(library));
        if *self.desired.borrow() == bindings {
            return;
        }
        *self.desired.borrow_mut() = bindings.clone();
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.close_current();
        let Some(bindings) = bindings else {
            self.set_status("");
            return;
        };
        if bindings.is_empty() {
            self.set_status("Assign a shortcut to at least one sound to use background shortcuts.");
            return;
        }

        self.set_status("Waiting for desktop shortcut permission…");
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let Some(this) = weak.upgrade() else { return };
            let result = create_session(&this.app, bindings).await;
            let Some(this) = weak.upgrade() else {
                if let Ok(session) = result {
                    close_session(session);
                }
                return;
            };
            if this.generation.get() != generation {
                if let Ok(session) = result {
                    close_session(session);
                }
                return;
            }
            match result {
                Ok(session) => {
                    this.session.replace(Some(session));
                    this.set_status("Background shortcuts are active.");
                }
                Err(error) => {
                    log::warn!("Desktop global shortcuts: {error}");
                    this.set_status(&format!(
                        "Desktop background shortcuts unavailable: {error}. Assigned shortcuts still work while OpenWave is focused."
                    ));
                }
            }
        });
    }

    fn set_status(&self, status: &str) {
        self.status.set_state(&status.to_variant());
    }

    fn close_current(&self) {
        if let Some(session) = self.session.borrow_mut().take() {
            close_session(session);
        }
    }
}

impl Drop for BackgroundShortcuts {
    fn drop(&mut self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(session) = self.session.get_mut().take() {
            close_session(session);
        }
    }
}

fn prepare(library: &Library) -> Bindings {
    let mut candidates = BTreeMap::<String, Vec<&Sound>>::new();
    for sound in &library.sounds {
        if let Some(shortcut) = sound.shortcut.as_deref() {
            if let Ok(Some(shortcut)) = crate::sound_shortcuts::normalize(shortcut) {
                candidates.entry(shortcut).or_default().push(sound);
            }
        }
    }
    candidates
        .into_values()
        .filter_map(|sounds| {
            let [sound] = sounds.as_slice() else {
                return None;
            };
            Some(Binding {
                id: sound.id.clone(),
                description: format!("Play {}", sound.name),
                preferred_trigger: sound.shortcut.as_deref().and_then(xdg_trigger),
            })
        })
        .collect()
}

fn xdg_trigger(accelerator: &str) -> Option<String> {
    let (key, modifiers) = gtk::accelerator_parse(accelerator)?;
    let key = key.name()?;
    if key.is_empty()
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let modifiers = [
        (gtk::gdk::ModifierType::CONTROL_MASK, "CTRL"),
        (gtk::gdk::ModifierType::ALT_MASK, "ALT"),
        (gtk::gdk::ModifierType::SHIFT_MASK, "SHIFT"),
        (gtk::gdk::ModifierType::SUPER_MASK, "LOGO"),
    ]
    .into_iter()
    .filter_map(|(mask, name)| modifiers.contains(mask).then_some(name));
    Some(
        modifiers
            .chain(std::iter::once(key.as_str()))
            .collect::<Vec<_>>()
            .join("+"),
    )
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token() -> String {
    format!(
        "openwave_{}_{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    )
}

fn request_path(connection: &gio::DBusConnection, token: &str) -> Result<String, String> {
    let sender = connection
        .unique_name()
        .ok_or_else(|| "the session bus did not assign a unique name".to_owned())?;
    let sender = sender.trim_start_matches(':').replace('.', "_");
    Ok(format!("{PORTAL_PATH}/request/{sender}/{token}"))
}

async fn request(
    connection: &gio::DBusConnection,
    method: &str,
    handle_token: &str,
    parameters: &Variant,
) -> Result<HashMap<String, Variant>, String> {
    request_with_timeout(
        connection,
        method,
        handle_token,
        parameters,
        std::time::Duration::from_secs(20),
    )
    .await
}

async fn request_with_timeout(
    connection: &gio::DBusConnection,
    method: &str,
    handle_token: &str,
    parameters: &Variant,
    response_timeout: std::time::Duration,
) -> Result<HashMap<String, Variant>, String> {
    let path = request_path(connection, handle_token)?;
    let (sender, receiver) = async_channel::bounded::<Result<_, String>>(1);
    let timeout_sender = sender.clone();
    let subscription = connection.signal_subscribe(
        Some(PORTAL),
        Some(REQUEST_INTERFACE),
        Some("Response"),
        Some(&path),
        None,
        gio::DBusSignalFlags::NONE,
        move |_, _, _, _, _, parameters| {
            let response = parameters
                .get::<(u32, HashMap<String, Variant>)>()
                .ok_or_else(|| "portal returned a malformed request response".to_owned())
                .and_then(|(code, results)| {
                    if code == 0 {
                        Ok(results)
                    } else {
                        Err(format!("portal request was rejected (response {code})"))
                    }
                });
            let _ = sender.try_send(response);
        },
    );
    let timeout_pending = Rc::new(Cell::new(true));
    let pending = timeout_pending.clone();
    let timeout = glib::timeout_add_local_once(response_timeout, move || {
        pending.set(false);
        let _ = timeout_sender.try_send(Err("desktop portal response timed out".into()));
    });
    let reply_type = <(ObjectPath,)>::static_variant_type();
    let call = connection
        .call_future(
            Some(PORTAL),
            PORTAL_PATH,
            PORTAL_INTERFACE,
            method,
            Some(parameters),
            Some(&reply_type),
            gio::DBusCallFlags::NONE,
            5_000,
        )
        .await;
    let mut returned_path = None;
    let result = match call {
        Ok(reply) => match reply.get::<(ObjectPath,)>() {
            None => Err("portal returned a malformed request handle".to_owned()),
            Some((returned,)) => {
                returned_path = Some(returned.as_str().to_owned());
                if returned.as_str() != path {
                    Err("portal request handle did not match its token".into())
                } else {
                    receiver
                        .recv()
                        .await
                        .map_err(|_| "portal response channel closed".to_owned())
                        .and_then(|response| response)
                }
            }
        },
        Err(error) => Err(format!("{method} failed: {error}")),
    };
    if timeout_pending.replace(false) {
        timeout.remove();
    }
    connection.signal_unsubscribe(subscription);
    if result.is_err() {
        // Stop an outstanding interaction, especially CreateSession where a
        // late success would otherwise leave a session we never learned about.
        let _ = connection
            .call_future(
                Some(PORTAL),
                returned_path.as_deref().unwrap_or(&path),
                REQUEST_INTERFACE,
                "Close",
                None,
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                2_000,
            )
            .await;
    }
    result
}

async fn create_session(app: &adw::Application, bindings: Bindings) -> Result<Session, String> {
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| format!("cannot connect to the session bus: {error}"))?;

    let mut create_options = HashMap::<String, Variant>::new();
    let create_token = token();
    create_options.insert("handle_token".into(), create_token.to_variant());
    create_options.insert("session_handle_token".into(), token().to_variant());
    let create_parameters = (create_options,).to_variant();
    let create = request(
        &connection,
        "CreateSession",
        &create_token,
        &create_parameters,
    )
    .await?;
    let handle_text = create
        .get("session_handle")
        // The portal spec retains type s for this historical object-path field.
        .and_then(Variant::get::<String>)
        .ok_or_else(|| "portal response omitted its session handle".to_owned())?;
    let handle = ObjectPath::try_from(handle_text)
        .map_err(|_| "portal returned an invalid session handle".to_owned())?;

    let mut by_id = HashMap::new();
    for binding in &bindings {
        by_id.insert(binding.id.clone(), binding.id.clone());
    }
    let activated_app = app.clone();
    let activated_ids = Rc::new(RefCell::new(HashSet::<String>::new()));
    let signal_ids = activated_ids.clone();
    let handle_filter = handle.to_string();
    let activated = connection.signal_subscribe(
        Some(PORTAL),
        Some(PORTAL_INTERFACE),
        Some("Activated"),
        Some(PORTAL_PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |_, _, _, _, _, parameters| {
            let Some((session_handle, shortcut_id, _, _)) =
                parameters.get::<(ObjectPath, String, u64, HashMap<String, Variant>)>()
            else {
                log::warn!("Desktop global shortcut activation had an invalid payload");
                return;
            };
            // GDBus arg0 equality filtering only matches a string. This portal
            // sends an object path, so check the session after decoding instead.
            if session_handle.as_str() != handle_filter {
                return;
            }
            // GTK accelerators handle the focused case. This avoids firing a
            // sound twice when a portal backend also reports focused presses.
            if activated_app
                .active_window()
                .is_some_and(|window| window.is_active())
            {
                return;
            }
            if signal_ids.borrow().contains(&shortcut_id)
                && let Some(sound_id) = by_id.get(&shortcut_id)
            {
                activated_app.activate_action("play-sound", Some(&sound_id.to_variant()));
            }
        },
    );

    let shortcuts: Vec<(String, HashMap<String, Variant>)> = bindings
        .iter()
        .map(|binding| {
            let mut properties = HashMap::new();
            properties.insert("description".into(), binding.description.to_variant());
            if let Some(trigger) = &binding.preferred_trigger {
                properties.insert("preferred_trigger".into(), trigger.to_variant());
            }
            (binding.id.clone(), properties)
        })
        .collect();
    let mut bind_options = HashMap::<String, Variant>::new();
    let bind_token = token();
    bind_options.insert("handle_token".into(), bind_token.to_variant());
    let bind_parameters = (handle.clone(), shortcuts, String::new(), bind_options).to_variant();
    match request(&connection, "BindShortcuts", &bind_token, &bind_parameters).await {
        Ok(response) => {
            let bound = response
                .get("shortcuts")
                .and_then(|value| value.get::<Vec<(String, HashMap<String, Variant>)>>());
            let Some(bound) = bound else {
                connection.signal_unsubscribe(activated);
                let _ = close_handle(&connection, &handle).await;
                return Err("portal response omitted the bound shortcuts".into());
            };
            let bound_ids: std::collections::HashSet<_> =
                bound.into_iter().map(|(id, _)| id).collect();
            if bound_ids.is_empty() {
                connection.signal_unsubscribe(activated);
                let _ = close_handle(&connection, &handle).await;
                return Err("the desktop did not bind any requested shortcuts".into());
            }
            let rejected: Vec<_> = bindings
                .iter()
                .filter(|binding| !bound_ids.contains(&binding.id))
                .map(|binding| binding.id.as_str())
                .collect();
            if !rejected.is_empty() {
                log::warn!(
                    "Desktop did not bind {} soundboard shortcuts",
                    rejected.len()
                );
            }
            *activated_ids.borrow_mut() = bound_ids;
            Ok(Session {
                connection,
                handle,
                activated,
            })
        }
        Err(error) => {
            connection.signal_unsubscribe(activated);
            let _ = close_handle(&connection, &handle).await;
            Err(error)
        }
    }
}

fn close_session(session: Session) {
    session.connection.signal_unsubscribe(session.activated);
    let connection = session.connection;
    let handle = session.handle;
    glib::MainContext::default().spawn_local(async move {
        if let Err(error) = close_handle(&connection, &handle).await {
            log::debug!("Closing desktop shortcut session: {error}");
        }
    });
}

async fn close_handle(connection: &gio::DBusConnection, handle: &ObjectPath) -> Result<(), String> {
    connection
        .call_future(
            Some(PORTAL),
            handle.as_str(),
            SESSION_INTERFACE,
            "Close",
            None,
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            2_000,
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::prelude::WidgetExt;
    use openwave_core::soundboard::{
        Playback, PlaybackMode,
        library::{Library, Sound},
    };

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn portal_roundtrip_binds_and_activates_only_registered_sound() {
        let context = glib::MainContext::default();
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
        // Never replace a real portal: this fixture needs an otherwise private bus.
        let owned = bus
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "RequestName",
                Some(&(PORTAL, 4u32).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                2_000,
                gio::Cancellable::NONE,
            )
            .unwrap();
        assert_eq!(
            owned.get::<(u32,)>(),
            Some((1,)),
            "requires a private portal-free bus"
        );
        let xml = gio::DBusNodeInfo::for_xml(r#"<node>
            <interface name="org.freedesktop.portal.GlobalShortcuts">
                <method name="CreateSession"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
                <method name="WaitRequest"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
                <method name="BindShortcuts"><arg type="o" direction="in"/><arg type="a(sa{sv})" direction="in"/><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
            </interface>
            <interface name="org.freedesktop.portal.Session"><method name="Close"/></interface>
            <interface name="org.freedesktop.portal.Request"><method name="Close"/></interface>
        </node>"#).unwrap();
        let handle =
            ObjectPath::try_from("/org/freedesktop/portal/desktop/session/fixture/soundboard")
                .unwrap();
        let expected_handle = handle.clone();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let captured = calls.clone();
        let registration = bus
            .register_object(
                PORTAL_PATH,
                &xml.lookup_interface(PORTAL_INTERFACE).unwrap(),
            )
            .method_call(
                move |connection, sender, _, _, method, parameters, invocation| {
                    captured.borrow_mut().push(method.to_owned());
                    let mut results = HashMap::<String, Variant>::new();
                    let options = match method {
                        "CreateSession" => {
                            // Deliberately use the spec's historical string type, not o.
                            results.insert(
                                "session_handle".into(),
                                expected_handle.as_str().to_variant(),
                            );
                            parameters.get::<(HashMap<String, Variant>,)>().unwrap().0
                        }
                        "WaitRequest" => parameters.get::<(HashMap<String, Variant>,)>().unwrap().0,
                        "BindShortcuts" => {
                            let (session, shortcuts, parent, options) = parameters
                                .get::<(
                                    ObjectPath,
                                    Vec<(String, HashMap<String, Variant>)>,
                                    String,
                                    HashMap<String, Variant>,
                                )>()
                                .unwrap();
                            assert_eq!(session, expected_handle);
                            assert!(parent.is_empty());
                            assert_eq!(shortcuts.len(), 1);
                            let bound = if shortcuts[0].0 == "rejected" {
                                vec![]
                            } else {
                                shortcuts
                            };
                            results.insert("shortcuts".into(), bound.to_variant());
                            options
                        }
                        _ => unreachable!(),
                    };
                    let token = options["handle_token"].get::<String>().unwrap();
                    let sender = sender.unwrap();
                    let sender_path = sender.trim_start_matches(':').replace('.', "_");
                    let path = ObjectPath::try_from(format!(
                        "{PORTAL_PATH}/request/{sender_path}/{token}"
                    ))
                    .unwrap();
                    invocation.return_value(Some(&(path.clone(),).to_variant()));
                    if method == "WaitRequest" {
                        return;
                    }
                    // Respond immediately: clients must subscribe before making the call.
                    connection
                        .emit_signal(
                            Some(sender),
                            path.as_str(),
                            REQUEST_INTERFACE,
                            "Response",
                            Some(&(0u32, results).to_variant()),
                        )
                        .unwrap();
                },
            )
            .build()
            .unwrap();
        let closed = Rc::new(Cell::new(false));
        let closed_signal = closed.clone();
        let session_registration = bus
            .register_object(
                handle.as_str(),
                &xml.lookup_interface(SESSION_INTERFACE).unwrap(),
            )
            .method_call(move |_, _, _, _, method, _, invocation| {
                assert_eq!(method, "Close");
                closed_signal.set(true);
                invocation.return_value(None);
            })
            .build()
            .unwrap();
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.github.openwave.PortalFixture")
            .build();
        app.register(gio::Cancellable::NONE).unwrap();
        let played = Rc::new(RefCell::new(Vec::<String>::new()));
        let activated = played.clone();
        let action = gio::SimpleAction::new("play-sound", Some(glib::VariantTy::STRING));
        action.connect_activate(move |_, value| {
            activated
                .borrow_mut()
                .push(value.unwrap().get::<String>().unwrap())
        });
        app.add_action(&action);
        let session = context
            .block_on(create_session(
                &app,
                vec![Binding {
                    id: "sound0".into(),
                    description: "Fixture sound".into(),
                    preferred_trigger: Some("F8".into()),
                }],
            ))
            .unwrap();
        assert_eq!(&*calls.borrow(), &["CreateSession", "BindShortcuts"]);
        // A window can remain the application's "active_window" after losing
        // keyboard focus. Such a background app must still handle the portal.
        let window = adw::ApplicationWindow::builder().application(&app).build();
        window.present();
        while context.pending() {
            context.iteration(false);
        }
        window.set_visible(false);
        while context.pending() {
            context.iteration(false);
        }
        assert!(app.active_window().is_some());
        assert!(!window.is_active());
        for (signal_handle, id) in [
            (
                ObjectPath::try_from("/unrelated/session").unwrap(),
                "sound0",
            ),
            (handle.clone(), "unregistered"),
            (handle.clone(), "sound0"),
        ] {
            bus.emit_signal(
                bus.unique_name().as_deref(),
                PORTAL_PATH,
                PORTAL_INTERFACE,
                "Activated",
                Some(&(signal_handle, id, 1u64, HashMap::<String, Variant>::new()).to_variant()),
            )
            .unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while played.borrow().is_empty() && std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(&*played.borrow(), &["sound0"]);
        window.destroy();
        session.connection.signal_unsubscribe(session.activated);
        context
            .block_on(close_handle(&session.connection, &session.handle))
            .unwrap();
        assert!(closed.get());
        closed.set(false);
        let failed = context.block_on(create_session(
            &app,
            vec![Binding {
                id: "rejected".into(),
                description: "Unbound sound".into(),
                preferred_trigger: None,
            }],
        ));
        assert!(failed.err().unwrap().contains("did not bind"));
        assert!(
            closed.get(),
            "binding failure must close the known session before completing"
        );

        let wait_token = token();
        let wait_path = request_path(&bus, &wait_token).unwrap();
        let request_closed = Rc::new(Cell::new(false));
        let observed_close = request_closed.clone();
        let request_registration = bus
            .register_object(
                &wait_path,
                &xml.lookup_interface(REQUEST_INTERFACE).unwrap(),
            )
            .method_call(move |_, _, _, _, method, _, invocation| {
                assert_eq!(method, "Close");
                observed_close.set(true);
                invocation.return_value(None);
            })
            .build()
            .unwrap();
        let options: HashMap<String, Variant> =
            [("handle_token".into(), wait_token.to_variant())].into();
        let timed_out = context.block_on(request_with_timeout(
            &bus,
            "WaitRequest",
            &wait_token,
            &(options,).to_variant(),
            std::time::Duration::from_millis(20),
        ));
        assert!(timed_out.err().unwrap().contains("timed out"));
        assert!(
            request_closed.get(),
            "timeout must abort the outstanding portal interaction"
        );
        bus.unregister_object(request_registration).unwrap();
        bus.unregister_object(session_registration).unwrap();
        bus.unregister_object(registration).unwrap();
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn preferred_trigger_uses_xkb_modifiers_and_key_names() {
        gtk::init().expect("GTK test display");
        assert_eq!(
            xdg_trigger("<Control><Alt>F8").as_deref(),
            Some("CTRL+ALT+F8")
        );
        assert_eq!(xdg_trigger("<Shift>a").as_deref(), Some("SHIFT+a"));
        assert_eq!(xdg_trigger("F8").as_deref(), Some("F8"));
    }

    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn duplicate_shortcuts_are_not_registered_for_multiple_sounds() {
        gtk::init().expect("GTK test display");
        let mut library = Library::default();
        for id in ["one", "two"] {
            let mut sound = Sound {
                id: id.into(),
                name: id.into(),
                category: None,
                asset: "a".repeat(64),
                image: None,
                frames: 48000,
                playback: Playback {
                    mode: PlaybackMode::PlayStop,
                    start: 0,
                    end: 48000,
                    fade_in: 0,
                    fade_out: 0,
                    gain: 1.0,
                },
                shortcut: None,
            };
            sound.shortcut = Some("F8".into());
            library.sounds.push(sound);
        }
        assert!(prepare(&library).is_empty());
    }
}
