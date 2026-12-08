use crate::i18n::{tr, tr_args};
use adw::prelude::*;
use openwave_runtime::backup::history;
use std::{
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) enum Selection {
    Export,
    OpenFile,
    Preview(PathBuf),
}

#[derive(Clone, Copy)]
enum Kind {
    Automatic { sequence: u64, created: u64 },
    BeforeUpdate,
    BeforeVersion,
}

impl Kind {
    fn from_name(name: &str, automatic: bool) -> Option<Self> {
        let name = name.strip_suffix(".json")?;
        if automatic {
            let (sequence, rest) = name.strip_prefix("openwave-auto-")?.split_once('-')?;
            let (created, hash) = rest.split_once('-')?;
            if sequence.len() == 20
                && hash.len() == 64
                && hash.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Some(Self::Automatic {
                    sequence: sequence.parse().ok()?,
                    created: created.parse().ok()?,
                });
            }
        } else {
            for (prefix, kind) in [
                ("openwave-before-update-", Self::BeforeUpdate),
                ("openwave-before-version-", Self::BeforeVersion),
            ] {
                if let Some(id) = name.strip_prefix(prefix)
                    && id.len() == 32
                    && id.bytes().all(|c| c.is_ascii_hexdigit())
                {
                    return Some(kind);
                }
            }
        }
        None
    }
}

struct Archive {
    path: PathBuf,
    kind: Kind,
    bytes: u64,
    modified: Option<SystemTime>,
}

fn usable_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a backup directory",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn archives(root: &Path, automatic: bool) -> io::Result<Vec<Archive>> {
    let mut archives = Vec::new();
    if !usable_directory(root)? {
        return Ok(archives);
    }
    let folder = if automatic {
        let folder = history::directory(root);
        if !usable_directory(folder.parent().expect("history parent"))?
            || !usable_directory(&folder)?
        {
            return Ok(archives);
        }
        folder
    } else {
        root.to_owned()
    };
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let Some(kind) = entry
            .file_name()
            .to_str()
            .and_then(|name| Kind::from_name(name, automatic))
        else {
            continue;
        };
        // DirEntry::metadata does not follow symlinks. An automatic archive may
        // also disappear when the controller rotates its history.
        let metadata = match entry.metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.len() > 0 && metadata.len() <= openwave_core::backup::MAX_ARCHIVE_BYTES as u64 {
            archives.push(Archive {
                path: entry.path(),
                kind,
                bytes: metadata.len(),
                modified: metadata.modified().ok(),
            });
        }
    }
    archives.sort_unstable_by(|a, b| {
        match (a.kind, b.kind) {
            (Kind::Automatic { sequence: a, .. }, Kind::Automatic { sequence: b, .. }) => b.cmp(&a),
            _ => b.modified.cmp(&a.modified),
        }
        .then_with(|| a.path.cmp(&b.path))
    });
    Ok(archives)
}

fn display_date(archive: &Archive) -> String {
    let seconds = match archive.kind {
        Kind::Automatic { created, .. } => Some(created),
        _ => archive
            .modified
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs()),
    };
    seconds
        .and_then(|value| i64::try_from(value).ok())
        .and_then(|value| glib::DateTime::from_unix_local(value).ok())
        .and_then(|value| value.format("%x %X").ok())
        .map_or_else(
            || tr("backup-history-unknown-date"),
            |date| date.to_string(),
        )
}

fn fill_group(
    group: &adw::PreferencesGroup,
    result: io::Result<Vec<Archive>>,
    empty: &str,
    selected: &Rc<dyn Fn(Selection)>,
) {
    let entries = match result {
        Ok(entries) if !entries.is_empty() => entries,
        Ok(_) => {
            group.set_description(Some(&tr(empty)));
            return;
        }
        Err(error) => {
            log::warn!("Cannot list configuration backups: {error}");
            group.set_description(Some(&tr("backup-history-list-unavailable")));
            return;
        }
    };
    group.set_description(None);
    for archive in entries {
        let date = display_date(&archive);
        let size = glib::format_size(archive.bytes);
        let detail = match archive.kind {
            Kind::Automatic { .. } => tr_args("backup-history-size", &[("size", &size)]),
            Kind::BeforeUpdate => tr_args("backup-history-update-detail", &[("size", &size)]),
            Kind::BeforeVersion => tr_args("backup-history-version-detail", &[("size", &size)]),
        };
        let row = adw::ActionRow::builder()
            .title(&date)
            .subtitle(detail)
            .use_markup(false)
            .build();
        let preview = gtk::Button::with_label(&tr("backup-history-preview"));
        preview.set_valign(gtk::Align::Center);
        let label = tr_args("backup-history-preview-accessible", &[("date", &date)]);
        preview.update_property(&[gtk::accessible::Property::Description(&label)]);
        row.add_suffix(&preview);
        let selected = selected.clone();
        preview.connect_clicked(move |_| selected(Selection::Preview(archive.path.clone())));
        group.add(&row);
    }
}

pub(crate) fn dialog(root: PathBuf, selected: Rc<dyn Fn(Selection)>) -> adw::Dialog {
    let title = tr("backup-history-title");
    let dialog = adw::Dialog::builder()
        .title(&title)
        .content_width(560)
        .content_height(500)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());

    let list = gtk::Box::new(gtk::Orientation::Vertical, 24);
    list.set_margin_top(18);
    list.set_margin_bottom(24);
    list.set_margin_start(18);
    list.set_margin_end(18);
    let actions = adw::PreferencesGroup::new();
    for (label, selection) in [
        ("backup-history-export", false),
        ("backup-history-open-file", true),
    ] {
        let row = adw::ActionRow::builder()
            .title(tr(label))
            .activatable(true)
            .build();
        let arrow = gtk::Image::from_icon_name("go-next-symbolic");
        row.add_suffix(&arrow);
        let selected = selected.clone();
        row.connect_activated(move |_| {
            selected(if selection {
                Selection::OpenFile
            } else {
                Selection::Export
            });
        });
        actions.add(&row);
    }
    list.append(&actions);
    let mut groups = Vec::new();
    for name in ["backup-history-automatic", "backup-history-updates"] {
        let group = adw::PreferencesGroup::builder()
            .title(tr(name))
            .description(tr("backup-history-loading"))
            .build();
        list.append(&group);
        groups.push(group.downgrade());
    }
    let clamp = adw::Clamp::builder().maximum_size(560).child(&list).build();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&clamp)
        .build();
    view.set_content(Some(&scroll));
    dialog.set_child(Some(&view));

    glib::spawn_future_local(async move {
        let entries =
            gio::spawn_blocking(move || [archives(&root, true), archives(&root, false)]).await;
        let entries = entries.unwrap_or_else(|_| {
            std::array::from_fn(|_| Err(io::Error::other("Backup listing failed")))
        });
        for ((group, entries), empty) in groups.into_iter().zip(entries).zip([
            "backup-history-automatic-empty",
            "backup-history-updates-empty",
        ]) {
            if let Some(group) = group.upgrade() {
                fill_group(&group, entries, empty, &selected);
            }
        }
    });
    dialog
}
