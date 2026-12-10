use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_core::model::{AppSnapshot, Lifecycle};
use openwave_runtime::controller::AppCommand;
use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

type Key = (String, String);
struct Row {
    key: Key,
    row: glib::WeakRef<adw::ActionRow>,
    image: glib::WeakRef<gtk::Image>,
    button: glib::WeakRef<gtk::Button>,
}
struct State {
    rows: Vec<Row>,
    cursor: usize,
    pending: Option<(String, Key)>,
    pending_since: Option<Instant>,
    cache: VecDeque<(Key, Result<gtk::gdk::Texture, String>)>,
    displayed: VecDeque<glib::WeakRef<gtk::Image>>,
    submit: crate::Submit,
}
pub(super) struct Images(Rc<RefCell<State>>);
impl Images {
    pub fn new(submit: crate::Submit) -> Self {
        Self(Rc::new(RefCell::new(State {
            rows: vec![],
            cursor: 0,
            pending: None,
            pending_since: None,
            cache: VecDeque::new(),
            displayed: VecDeque::new(),
            submit,
        })))
    }
    pub fn clear_rows(&self) {
        let mut state = self.0.borrow_mut();
        state.cancel();
        state.rows.clear();
        state.displayed.clear();
        state.cursor = 0;
    }
    pub fn add(&self, row: &adw::ActionRow, sound: &openwave_core::soundboard::library::Sound) {
        let Some(hash) = &sound.image else {
            return;
        };
        let image = gtk::Image::from_icon_name("image-x-generic-symbolic");
        image.set_pixel_size(40);
        let button = gtk::Button::builder()
            .child(&image)
            .valign(gtk::Align::Center)
            .tooltip_text(tr("soundboard-image-load"))
            .build();
        button.add_css_class("flat");
        button.set_widget_name(&format!("soundboard-image-{}", sound.id));
        button.update_property(&[gtk::accessible::Property::Label(&tr_args(
            "soundboard-image-reload-for",
            &[("name", &sound.name)],
        ))]);
        let key = (sound.id.clone(), hash.clone());
        let weak = Rc::downgrade(&self.0);
        let retry_key = key.clone();
        let retry_image = image.downgrade();
        button.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                let mut state = state.borrow_mut();
                if state
                    .pending
                    .as_ref()
                    .is_some_and(|(_, key)| key == &retry_key)
                {
                    state.cancel();
                }
                state.cache.retain(|(key, _)| key != &retry_key);
                if let Some(image) = retry_image.upgrade() {
                    image.set_icon_name(Some("image-x-generic-symbolic"));
                }
            }
        });
        row.add_prefix(&button);
        self.0.borrow_mut().rows.push(Row {
            key,
            row: row.downgrade(),
            image: image.downgrade(),
            button: button.downgrade(),
        });
    }
    pub fn start(
        &self,
        viewport: &gtk::ScrolledWindow,
        snapshots: Rc<dyn Fn() -> Option<Arc<AppSnapshot>>>,
    ) {
        let weak = Rc::downgrade(&self.0);
        let viewport = viewport.downgrade();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(state) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let Some(viewport) = viewport.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let Some(snapshot) = snapshots() else {
                return glib::ControlFlow::Break;
            };
            let mut state = state.borrow_mut();
            if snapshot.lifecycle != Lifecycle::Running
                || snapshot.soundboard.known().is_none()
                || !viewport.is_mapped()
            {
                state.cancel();
                return glib::ControlFlow::Continue;
            }
            state.tick(&viewport, &snapshot);
            glib::ControlFlow::Continue
        });
    }
}
impl State {
    fn cancel(&mut self) {
        self.pending_since = None;
        if let Some((request, _)) = self.pending.take() {
            (self.submit)(AppCommand::CancelSoundArtworkPreview { request });
        }
    }
    fn tick(&mut self, viewport: &gtk::ScrolledWindow, snapshot: &AppSnapshot) {
        if self
            .pending_since
            .is_some_and(|started| started.elapsed() > Duration::from_secs(30))
        {
            if let Some((_, key)) = &self.pending {
                let key = key.clone();
                self.cache.retain(|(cached, _)| cached != &key);
                self.cache
                    .push_back((key, Err(tr("soundboard-image-timeout").into())));
                while self.cache.len() > 64 {
                    self.cache.pop_front();
                }
            }
            self.cancel();
        }
        if let (Some((request, key)), Some(preview)) = (&self.pending, &snapshot.soundboard_artwork)
        {
            if preview.request == *request && preview.sound == key.0 && preview.image == key.1 {
                if let Some(result) = &preview.result {
                    let decoded = result
                        .as_ref()
                        .map_err(|error| error.message.clone())
                        .and_then(|bytes| {
                            gtk::gdk::Texture::from_bytes(&glib::Bytes::from(bytes.as_slice()))
                                .map_err(|error| error.to_string())
                        });
                    let key = key.clone();
                    self.cache.retain(|(cached, _)| cached != &key);
                    self.cache.push_back((key, decoded));
                    while self.cache.len() > 64 {
                        self.cache.pop_front();
                    }
                    self.cancel();
                }
            }
        }
        // Bound GTK geometry work even for libraries with thousands of sounds.
        // Only rows intersecting the scroll viewport request image decoding.
        for _ in 0..self.rows.len().min(128) {
            let index = self.cursor % self.rows.len();
            self.cursor = (index + 1) % self.rows.len();
            let entry = &self.rows[index];
            let (Some(row), Some(image), Some(button)) = (
                entry.row.upgrade(),
                entry.image.upgrade(),
                entry.button.upgrade(),
            ) else {
                continue;
            };
            let visible = row.compute_bounds(viewport).is_some_and(|bounds| {
                bounds.y() + bounds.height() > 0.0 && bounds.y() < viewport.height() as f32
            });
            if !visible {
                if image.storage_type() == gtk::ImageType::Paintable {
                    image.set_icon_name(Some("image-x-generic-symbolic"));
                }
                continue;
            }
            if image.storage_type() == gtk::ImageType::Paintable {
                continue;
            }
            if let Some(position) = self.cache.iter().position(|(key, _)| key == &entry.key) {
                let cached = self.cache.remove(position).unwrap();
                match &cached.1 {
                    Ok(texture) => {
                        image.set_paintable(Some(texture));
                        button.set_tooltip_text(Some(&tr("soundboard-image-reload")));
                        self.displayed
                            .retain(|weak| weak.upgrade().is_some_and(|old| old != image));
                        self.displayed.push_back(image.downgrade());
                        while self.displayed.len() > 64 {
                            if let Some(old) =
                                self.displayed.pop_front().and_then(|weak| weak.upgrade())
                            {
                                old.set_icon_name(Some("image-x-generic-symbolic"));
                            }
                        }
                    }
                    Err(error) => {
                        image.set_icon_name(Some("image-missing-symbolic"));
                        button.set_tooltip_text(Some(&tr_args(
                            "soundboard-image-unavailable",
                            &[("error", &error.to_string())],
                        )));
                    }
                }
                self.cache.push_back(cached);
            } else if self.pending.is_none() {
                let key = entry.key.clone();
                let request = glib::uuid_string_random().to_string();
                button.set_tooltip_text(Some(&tr("soundboard-image-loading")));
                self.pending = Some((request.clone(), key.clone()));
                self.pending_since = Some(Instant::now());
                (self.submit)(AppCommand::RequestSoundArtwork {
                    request,
                    sound: key.0,
                    image: key.1,
                });
            }
        }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwave_core::{
        model::{OperationError, SoundArtworkPreview},
        soundboard::{Playback, PlaybackMode, library::Sound},
    };
    fn pump() {
        let until = std::time::Instant::now() + Duration::from_millis(300);
        while std::time::Instant::now() < until {
            while glib::MainContext::default().pending() {
                glib::MainContext::default().iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    #[test]
    #[ignore = "requires the isolated installed GTK test runner"]
    fn artwork_rows_load_retry_ignore_stale_results_and_release_offscreen_textures() {
        adw::init().unwrap();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let captured = commands.clone();
        let images = Images::new(Rc::new(move |command| captured.borrow_mut().push(command)));
        let row = adw::ActionRow::builder().title("Reaction image").build();
        let sound = Sound {
            id: "reaction".into(),
            name: "Reaction".into(),
            category: None,
            asset: "a".repeat(64),
            image: Some("b".repeat(64)),
            frames: 48000,
            shortcut: None,
            playback: Playback {
                mode: PlaybackMode::PlayStop,
                start: 0,
                end: 48000,
                fade_in: 0,
                fade_out: 0,
                gain: 1.0,
            },
        };
        images.add(&row, &sound);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::None);
        list.add_css_class("boxed-list");
        list.append(&row);
        body.append(&list);
        let filler = gtk::Box::new(gtk::Orientation::Vertical, 0);
        filler.set_height_request(1000);
        body.append(&filler);
        let scroll = gtk::ScrolledWindow::builder().child(&body).build();
        let window = adw::Window::builder()
            .default_width(420)
            .default_height(240)
            .content(&scroll)
            .build();
        let current = Rc::new(RefCell::new(Arc::new(AppSnapshot {
            lifecycle: Lifecycle::Running,
            soundboard: openwave_core::model::Observation::Known(Arc::new(
                openwave_core::soundboard::library::Library {
                    sounds: vec![sound.clone()],
                    ..Default::default()
                },
            )),
            ..AppSnapshot::default()
        })));
        let latest = current.clone();
        images.start(&scroll, Rc::new(move || Some(latest.borrow().clone())));
        window.present();
        pump();
        let request = match commands.borrow_mut().remove(0) {
            AppCommand::RequestSoundArtwork {
                request,
                sound,
                image,
            } => {
                assert_eq!(sound, "reaction");
                assert_eq!(image, "b".repeat(64));
                request
            }
            _ => panic!("expected image request"),
        };
        let image = images.0.borrow().rows[0].image.upgrade().unwrap();
        let button = images.0.borrow().rows[0].button.upgrade().unwrap();
        let publish = |token, result| {
            let mut snapshot = (**current.borrow()).clone();
            snapshot.soundboard_artwork = Some(Arc::new(SoundArtworkPreview {
                request: token,
                sound: "reaction".into(),
                image: "b".repeat(64),
                result: Some(result),
            }));
            *current.borrow_mut() = Arc::new(snapshot);
            pump();
        };
        publish(
            "obsolete".into(),
            Err(OperationError::unavailable("old error")),
        );
        assert!(commands.borrow().is_empty());
        assert_ne!(image.storage_type(), gtk::ImageType::Paintable);
        publish(
            request.clone(),
            Err(OperationError::unavailable("damaged image")),
        );
        assert!(button.tooltip_text().unwrap().contains("damaged image"));
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::CancelSoundArtworkPreview { request: token } if token == request)
        );
        button.emit_clicked();
        pump();
        let retry = match commands.borrow_mut().remove(0) {
            AppCommand::RequestSoundArtwork { request, .. } => request,
            _ => panic!("expected retry"),
        };
        let pixels: Vec<u8> = (0..512 * 256)
            .flat_map(|pixel| {
                if pixel % 512 < 256 {
                    [30u8, 120, 200, 255]
                } else {
                    [200u8, 80, 40, 255]
                }
            })
            .collect();
        let texture = gtk::gdk::MemoryTexture::new(
            512,
            256,
            gtk::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(pixels),
            512 * 4,
        );
        let png = Arc::new(texture.save_to_png_bytes().as_ref().to_vec());
        publish(request, Ok(png.clone()));
        assert_ne!(image.storage_type(), gtk::ImageType::Paintable);
        publish(retry.clone(), Ok(png));
        assert_eq!(image.storage_type(), gtk::ImageType::Paintable);
        for orientation in [gtk::Orientation::Horizontal, gtk::Orientation::Vertical] {
            let (minimum, natural, _, _) = image.measure(orientation, -1);
            assert_eq!(
                (minimum, natural),
                (40, 40),
                "large source textures must not enlarge the thumbnail slot"
            );
        }
        assert!(
            matches!(commands.borrow_mut().remove(0), AppCommand::CancelSoundArtworkPreview { request } if request == retry)
        );
        scroll.vadjustment().set_value(500.0);
        pump();
        assert_ne!(image.storage_type(), gtk::ImageType::Paintable);
        scroll.vadjustment().set_value(0.0);
        pump();
        assert_eq!(image.storage_type(), gtk::ImageType::Paintable);
        assert!(
            commands.borrow().is_empty(),
            "scrolling back uses the cached texture"
        );
        if std::path::Path::new("/work/evidence").is_dir() {
            assert!(
                std::process::Command::new("timeout")
                    .args([
                        "5",
                        "import",
                        "-window",
                        "root",
                        "/work/evidence/soundboard-artwork.png"
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        button.emit_clicked();
        pump();
        let pending = match commands.borrow_mut().remove(0) {
            AppCommand::RequestSoundArtwork { request, .. } => request,
            _ => panic!("expected a fresh image request"),
        };
        images.0.borrow_mut().pending_since = Some(Instant::now() - Duration::from_secs(31));
        pump();
        assert!(matches!(commands.borrow_mut().remove(0),
            AppCommand::CancelSoundArtworkPreview { request } if request == pending));
        assert!(button.tooltip_text().unwrap().contains("timed out"));
        pump();
        assert!(
            commands.borrow().is_empty(),
            "a timeout waits for an explicit retry"
        );
        button.emit_clicked();
        pump();
        let pending = match commands.borrow_mut().remove(0) {
            AppCommand::RequestSoundArtwork { request, .. } => request,
            _ => panic!("expected retry after timeout"),
        };
        let mut unavailable = (**current.borrow()).clone();
        unavailable.soundboard = openwave_core::model::Observation::Unknown(
            OperationError::unavailable("library could not be reloaded"),
        );
        *current.borrow_mut() = Arc::new(unavailable);
        pump();
        assert!(matches!(commands.borrow_mut().remove(0),
            AppCommand::CancelSoundArtworkPreview { request } if request == pending));
        pump();
        assert!(
            commands.borrow().is_empty(),
            "unavailable libraries must not schedule image reads"
        );
        window.destroy();
    }
}
