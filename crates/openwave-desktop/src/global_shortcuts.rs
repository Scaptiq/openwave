use gio::prelude::*;
use glib::{
    Variant,
    variant::{FromVariant, ObjectPath, StaticVariantType, ToVariant},
};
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
            .map(prepare);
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
    parameters: &Variant,
) -> Result<HashMap<String, Variant>, String> {
    let handle_token = token();
    let path = request_path(connection, &handle_token)?;
    let (sender, receiver) = async_channel::bounded::<Result<_, String>>(1);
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
    let timeout_sender = sender.clone();
    let timeout = glib::timeout_add_seconds_local_once(20, move || {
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
            gio::DBusCallFlags::NO_AUTO_START,
            5_000,
        )
        .await;
    let result = match call {
        Ok(reply) => match reply.get::<(ObjectPath,)>() {
            None => Err("portal returned a malformed request handle".to_owned()),
            Some((returned,)) if returned.as_str() != path => {
                Err("portal request handle did not match its token".into())
            }
            Some(_) => receiver
                .recv()
                .await
                .map_err(|_| "portal response channel closed".to_owned())?,
        },
        Err(error) => Err(format!("{method} failed: {error}")),
    };
    let _ = timeout;
    connection.signal_unsubscribe(subscription);
    result
}

async fn create_session(app: &adw::Application, bindings: Bindings) -> Result<Session, String> {
    let connection = gio::bus_get_future(gio::BusType::Session)
        .await
        .map_err(|error| format!("cannot connect to the session bus: {error}"))?;

    let mut create_options = HashMap::new();
    create_options.insert("handle_token".into(), token().to_variant());
    create_options.insert("session_handle_token".into(), token().to_variant());
    let create_parameters = (create_options,).to_variant();
    let create = request(&connection, "CreateSession", &create_parameters).await?;
    let handle_text = create
        .get("session_handle")
        .and_then(Variant::get::<ObjectPath>)
        .ok_or_else(|| "portal response omitted its session handle".to_owned())?;
    let handle = handle_text;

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
        Some(&handle_filter),
        gio::DBusSignalFlags::NONE,
        move |_, _, _, _, _, parameters| {
            let Some((_, shortcut_id, _, _)) =
                parameters.get::<(ObjectPath, String, u64, HashMap<String, Variant>)>()
            else {
                log::warn!("Desktop global shortcut activation had an invalid payload");
                return;
            };
            // GTK accelerators handle the focused case. This avoids firing a
            // sound twice when a portal backend also reports focused presses.
            if activated_app.active_window().is_some() {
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
    let mut bind_options = HashMap::new();
    bind_options.insert("handle_token".into(), token().to_variant());
    let bind_parameters = (handle.clone(), shortcuts, String::new(), bind_options).to_variant();
    match request(&connection, "BindShortcuts", &bind_parameters).await {
        Ok(response) => {
            let bound = response
                .get("shortcuts")
                .and_then(|value| value.get::<Vec<(String, HashMap<String, Variant>)>>());
            let Some(bound) = bound else {
                connection.signal_unsubscribe(activated);
                let _ = close_handle(&connection, &handle);
                return Err("portal response omitted the bound shortcuts".into());
            };
            let bound_ids: std::collections::HashSet<_> =
                bound.into_iter().map(|(id, _)| id).collect();
            if bound_ids.is_empty() {
                connection.signal_unsubscribe(activated);
                let _ = close_handle(&connection, &handle);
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
            let _ = close_handle(&connection, &handle);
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
    use openwave_core::soundboard::{
        Playback, PlaybackMode,
        library::{Library, Sound},
    };

    #[test]
    fn preferred_trigger_uses_xkb_modifiers_and_key_names() {
        assert_eq!(
            xdg_trigger("<Control><Alt>F8").as_deref(),
            Some("CTRL+ALT+F8")
        );
        assert_eq!(xdg_trigger("<Shift>a").as_deref(), Some("SHIFT+a"));
        assert_eq!(xdg_trigger("F8").as_deref(), Some("F8"));
    }

    #[test]
    fn duplicate_shortcuts_are_not_registered_for_multiple_sounds() {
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
