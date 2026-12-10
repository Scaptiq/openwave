use openwave_core::model::{OperationError, Result};
use openwave_runtime::paths::RuntimePaths;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
};

/// Rendering choices never replace the icon name stored in a source or preference.
#[derive(Clone)]
pub struct Icons {
    supplied: Rc<HashMap<String, Result<PathBuf>>>,
    resolved: Rc<RefCell<HashMap<String, String>>>,
    watched: Rc<Cell<bool>>,
    apps: Rc<RefCell<HashMap<String, Option<gio::Icon>>>>,
}

impl Icons {
    pub fn new(paths: RuntimePaths) -> Self {
        let supplied = [
            "openwave",
            "openwave-white",
            "openwave-black",
            "openwave-red",
        ]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                paths.data_file(&format!("icons/{name}.svg")),
            )
        })
        .collect();
        let resolved = Rc::new(RefCell::new(HashMap::new()));
        Self {
            supplied: Rc::new(supplied),
            resolved,
            watched: Rc::new(Cell::new(false)),
            apps: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    pub fn supplied_path(&self, name: &str) -> Result<PathBuf> {
        self.supplied
            .get(name.strip_suffix(".svg").unwrap_or(name))
            .cloned()
            .unwrap_or_else(|| Err(OperationError::invalid("Not supplied OpenWave artwork")))
    }

    pub fn image(&self, name: &str, size: i32) -> gtk::Image {
        let image = if let Ok(path) = self.supplied_path(name) {
            gtk::Image::from_file(path)
        } else {
            gtk::Image::from_icon_name(&self.resolve(name))
        };
        image.set_pixel_size(size);
        image
    }

    /// The image for a mixer source: the installed application's own icon
    /// when an app source still shows a generic symbolic placeholder.
    pub fn source_image(&self, source: &openwave_core::model::Source, size: i32) -> gtk::Image {
        if source.kind == openwave_core::model::SourceKind::App
            && source.icon_name.ends_with("-symbolic")
            && !source.icon_chosen()
            && let Some(icon) = source
                .match_app_names
                .iter()
                .find_map(|name| self.application_icon(name))
        {
            let image = gtk::Image::from_gicon(&icon);
            image.set_pixel_size(size);
            return image;
        }
        self.image(&source.icon_name, size)
    }

    /// Finds an installed desktop application by id, executable or name.
    pub(crate) fn application_icon(&self, matcher: &str) -> Option<gio::Icon> {
        let key = matcher.trim().to_lowercase();
        if key.is_empty() {
            return None;
        }
        if let Some(found) = self.apps.borrow().get(&key) {
            return found.clone();
        }
        let found = application_icon_uncached(&key);
        self.apps.borrow_mut().insert(key, found.clone());
        found
    }

    pub(crate) fn theme_path(&self, name: &str) -> String {
        self.supplied_path(name)
            .ok()
            .and_then(|path| path.parent().map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }

    pub(crate) fn resolve(&self, name: &str) -> String {
        if let Some(chosen) = self.resolved.borrow().get(name) {
            return chosen.clone();
        }
        let Some(display) = gtk::gdk::Display::default() else {
            return name.to_owned();
        };
        let theme = gtk::IconTheme::for_display(&display);
        if !self.watched.replace(true) {
            let cache = Rc::downgrade(&self.resolved);
            theme.connect_changed(move |_| {
                if let Some(cache) = cache.upgrade() {
                    cache.borrow_mut().clear();
                }
            });
        }
        let alternatives: &[&str] = match name {
            "web-browser-symbolic" => &[
                "internet-web-browser-symbolic",
                "applications-internet-symbolic",
                "globe-symbolic",
            ],
            "input-gaming-symbolic" => &["applications-games-symbolic", "input-gamepad-symbolic"],
            "audio-x-generic-symbolic" => {
                &["multimedia-player-symbolic", "media-optical-audio-symbolic"]
            }
            "list-drag-handle-symbolic" => &["view-list-symbolic", "open-menu-symbolic"],
            "network-transmit-symbolic" => &["network-wired-symbolic", "network-connect-symbolic"],
            "preferences-desktop-multimedia-symbolic" => &[
                "multimedia-player-symbolic",
                "applications-multimedia-symbolic",
            ],
            "video-display-symbolic" => {
                &["computer-symbolic", "preferences-desktop-display-symbolic"]
            }
            _ => &[],
        };
        let chosen = if theme.has_icon(name) {
            name
        } else {
            alternatives
                .iter()
                .copied()
                .find(|candidate| theme.has_icon(candidate))
                .unwrap_or(name)
        }
        .to_owned();
        self.resolved
            .borrow_mut()
            .insert(name.to_owned(), chosen.clone());
        chosen
    }
}

fn application_icon_uncached(key: &str) -> Option<gio::Icon> {
    use gio::prelude::*;
    let apps = gio::AppInfo::all();
    let score = |app: &gio::AppInfo| -> Option<u8> {
        let id = app
            .id()
            .map(|id| id.trim_end_matches(".desktop").to_lowercase())
            .unwrap_or_default();
        let executable = app
            .executable()
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let name = app.name().to_lowercase();
        if id == key || id.rsplit('.').next() == Some(key) {
            Some(0)
        } else if executable == key {
            Some(1)
        } else if name == key {
            Some(2)
        } else {
            None
        }
    };
    apps.iter()
        .filter(|app| app.should_show())
        .filter_map(|app| Some((score(app)?, app)))
        .min_by_key(|(score, _)| *score)
        .and_then(|(_, app)| app.icon())
}
