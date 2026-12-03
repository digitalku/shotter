//! History: the screenshots of the last seven days, kept editable.
//!
//! Each capture gets a folder in `~/.local/share/shotter/history` (inside the
//! Flatpak, `~/.var/app/com.digitalku.shotter/data/shotter/history`) holding
//!
//! - `original.png`, the capture as it was taken, without annotations;
//! - `item.json`, when it was taken, the file it was saved as, and its
//!   annotations as objects (`editor::Doc`), so reopening it in the editor
//!   lets them be selected, moved, restyled or deleted again;
//! - `preview.png`, a small rendering for the History window.
//!
//! Folders older than `KEEP_DAYS` are deleted when Shotter starts and
//! whenever History is listed.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, gio, glib};
use serde::{Deserialize, Serialize};

use crate::editor::Doc;

pub const KEEP_DAYS: i64 = 7;
const PREVIEW_SIZE: i32 = 480;
const WINDOW_NAME: &str = "shotter-history";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Item {
    version: u32,
    /// Unix time, in seconds.
    taken: i64,
    /// The PNG the editor saves to, normally in `~/Pictures/Screenshots`.
    file: PathBuf,
    doc: Doc,
}

/// One capture in History.
#[derive(Debug, Clone)]
pub struct Entry {
    dir: PathBuf,
}

fn root() -> PathBuf {
    glib::user_data_dir().join("shotter").join("history")
}

fn now() -> i64 {
    glib::real_time() / 1_000_000
}

impl Entry {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn original(&self) -> PathBuf {
        self.dir.join("original.png")
    }

    fn preview(&self) -> PathBuf {
        self.dir.join("preview.png")
    }

    fn item(&self) -> Option<Item> {
        let text = std::fs::read_to_string(self.dir.join("item.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn write_item(&self, item: &Item) -> Result<(), String> {
        let text = serde_json::to_string(item).map_err(|e| e.to_string())?;
        // Written whole, then renamed, so a crash never leaves half a file.
        let part = self.dir.join(".item.json.part");
        std::fs::write(&part, text).map_err(|e| e.to_string())?;
        std::fs::rename(&part, self.dir.join("item.json")).map_err(|e| e.to_string())
    }

    /// The saved file and the annotations, to open it in the editor again.
    pub fn load(&self) -> Option<(PathBuf, Doc)> {
        self.item().map(|i| (i.file, i.doc))
    }

    /// Keep `doc` as the annotations and `file` as where the editor saves.
    pub fn save_doc(&self, file: &Path, doc: &Doc) {
        let Some(mut item) = self.item() else { return };
        if item.file == file && item.doc == *doc {
            return;
        }
        item.file = file.to_path_buf();
        item.doc = doc.clone();
        if let Err(e) = self.write_item(&item) {
            eprintln!("shotter: could not update history {}: {e}", self.dir.display());
        }
    }

    /// Redraw the preview from the picture as it now looks.
    pub fn save_preview(&self, rendered: &gdk::Texture) {
        if let Err(e) = write_preview(rendered, &self.preview()) {
            eprintln!("shotter: could not write the history preview: {e}");
        }
    }
}

/// Add a new capture, already saved at `file`, to History.
pub fn add(file: &Path, texture: &gdk::Texture) -> Result<Entry, String> {
    add_in(&root(), file, texture, now())
}

fn add_in(root: &Path, file: &Path, texture: &gdk::Texture, taken: i64) -> Result<Entry, String> {
    let stamp = glib::DateTime::now_local()
        .and_then(|d| d.format("%Y-%m-%d %H.%M.%S"))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| now().to_string());
    let mut dir = root.join(&stamp);
    let mut n = 2;
    while dir.exists() {
        dir = root.join(format!("{stamp} ({n})"));
        n += 1;
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let entry = Entry { dir };
    let result = texture
        .save_to_png(entry.original())
        .map_err(|e| e.to_string())
        .and_then(|()| entry.write_item(&Item { version: 1, taken, file: file.to_path_buf(), doc: Doc::default() }));
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&entry.dir);
        return Err(format!("Could not add to History: {e}"));
    }
    entry.save_preview(texture);
    Ok(entry)
}

/// Entries of the last `KEEP_DAYS`, newest first, after deleting older ones.
fn list() -> Vec<(Entry, Item)> {
    list_in(&root(), now())
}

fn list_in(root: &Path, now: i64) -> Vec<(Entry, Item)> {
    prune_in(root, now);
    let Ok(dirs) = std::fs::read_dir(root) else { return Vec::new() };
    let mut entries: Vec<(Entry, Item)> = dirs
        .filter_map(Result::ok)
        .map(|d| Entry { dir: d.path() })
        .filter(|e| e.original().is_file())
        .filter_map(|e| e.item().map(|i| (e, i)))
        .collect();
    entries.sort_by(|a, b| b.1.taken.cmp(&a.1.taken).then_with(|| b.0.dir.cmp(&a.0.dir)));
    entries
}

/// Delete entries taken more than `KEEP_DAYS` ago. An entry whose
/// `item.json` cannot be read goes by its folder's modification time.
pub fn prune() {
    prune_in(&root(), now());
}

fn prune_in(root: &Path, now: i64) {
    let Ok(dirs) = std::fs::read_dir(root) else { return };
    let cutoff = now - KEEP_DAYS * 24 * 3600;
    for dir in dirs.filter_map(Result::ok).map(|d| d.path()).filter(|p| p.is_dir()) {
        let entry = Entry { dir };
        let taken = entry.item().map(|i| i.taken).or_else(|| {
            let modified = std::fs::metadata(&entry.dir).and_then(|m| m.modified()).ok()?;
            Some(modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
        });
        if taken.is_some_and(|t| t < cutoff) {
            match std::fs::remove_dir_all(&entry.dir) {
                Ok(()) => eprintln!("shotter: history item expired {}", entry.dir.display()),
                Err(e) => eprintln!("shotter: could not remove {}: {e}", entry.dir.display()),
            }
        }
    }
}

fn write_preview(texture: &gdk::Texture, path: &Path) -> Result<(), String> {
    let stream = gio::MemoryInputStream::from_bytes(&texture.save_to_png_bytes());
    let pixbuf = gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>).map_err(|e| e.to_string())?;
    let (w, h) = (pixbuf.width(), pixbuf.height());
    let scale = (PREVIEW_SIZE as f64 / w.max(h) as f64).min(1.0);
    let (pw, ph) = (((w as f64 * scale).round() as i32).max(1), ((h as f64 * scale).round() as i32).max(1));
    let small = pixbuf.scale_simple(pw, ph, gdk_pixbuf::InterpType::Bilinear).ok_or("could not scale")?;
    small.savev(path, "png", &[]).map_err(|e| e.to_string())
}

/// "Today 14:05", "Yesterday 09:12", or "Mon 2 Dec 18:40".
fn when(taken: i64) -> String {
    let (Ok(then), Ok(today)) = (glib::DateTime::from_unix_local(taken), glib::DateTime::now_local()) else {
        return String::new();
    };
    let days = today.day_of_year() - then.day_of_year() + 365 * (today.year() - then.year());
    let time = then.format("%H:%M").map(|s| s.to_string()).unwrap_or_default();
    match days {
        0 => format!("Today {time}"),
        1 => format!("Yesterday {time}"),
        _ => then.format("%a %-d %b %H:%M").map(|s| s.to_string()).unwrap_or_default(),
    }
}

// ----- window ------------------------------------------------------------

const THUMB_WIDTH: i32 = 176;
const THUMB_HEIGHT: i32 = 110;

/// The History window: a grid of cards, one per screenshot.
struct Gallery {
    app: adw::Application,
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    grid: gtk::FlowBox,
    stack: gtk::Stack,
    entries: RefCell<Vec<Entry>>,
    /// The cards' pictures, in the order of `entries`.
    pictures: RefCell<Vec<gtk::Picture>>,
}

/// Show the History window, or bring it forward if it is open.
pub fn show(app: &adw::Application) {
    if let Some(win) = app.windows().into_iter().find(|w| w.widget_name() == WINDOW_NAME) {
        win.present();
        return;
    }

    let stack = gtk::Stack::new();
    let empty = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title("No Screenshots Yet")
        .description(format!(
            "Screenshots from the last {KEEP_DAYS} days show up here, with their annotations still editable."
        ))
        .build();
    let grid = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .homogeneous(true)
        .min_children_per_line(1)
        .max_children_per_line(12)
        .column_spacing(12)
        .row_spacing(18)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .valign(gtk::Align::Start)
        .activate_on_single_click(true)
        .build();
    let scroller = gtk::ScrolledWindow::builder().child(&grid).hscrollbar_policy(gtk::PolicyType::Never).build();
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&scroller, Some("grid"));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));

    let header = adw::HeaderBar::new();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("History")
        .default_width(860)
        .default_height(600)
        .content(&view)
        .build();
    window.set_widget_name(WINDOW_NAME);

    let gallery = Rc::new(Gallery {
        app: app.clone(),
        window: window.clone(),
        toasts,
        grid: grid.clone(),
        stack,
        entries: RefCell::default(),
        pictures: RefCell::default(),
    });
    let g = Rc::downgrade(&gallery);
    grid.connect_child_activated(move |_, child| {
        if let Some(g) = g.upgrade()
            && let Some(entry) = g.entry_at(child.index())
        {
            crate::editor::open_entry(&g.app, entry);
        }
    });
    // Edits made in an editor, and captures taken meanwhile, show up when
    // the window is looked at again.
    let g = Rc::downgrade(&gallery);
    window.connect_is_active_notify(move |w| {
        if w.is_active()
            && let Some(g) = g.upgrade()
        {
            g.fill();
        }
    });
    // The window owns the gallery.
    let keep = gallery.clone();
    crate::on_closed(&window, move || drop(keep));
    gallery.fill();
    window.present();
}

impl Gallery {
    fn entry_at(&self, index: i32) -> Option<Entry> {
        self.entries.borrow().get(usize::try_from(index).ok()?).cloned()
    }

    fn toast(&self, msg: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).timeout(3).build());
    }

    fn fill(self: &Rc<Self>) {
        let items = list();
        // Rebuilt only when the entries changed, so the scroll position stays.
        let same = {
            let old = self.entries.borrow();
            old.len() == items.len() && old.iter().zip(&items).all(|(a, (b, _))| a.dir == b.dir)
        };
        if same && self.grid.child_at_index(0).is_some() {
            // Previews may have changed after an edit.
            for (picture, entry) in self.pictures.borrow().iter().zip(self.entries.borrow().iter()) {
                picture.set_file(Some(&gio::File::for_path(entry.preview())));
            }
            return;
        }
        self.grid.remove_all();
        self.pictures.borrow_mut().clear();
        for (entry, item) in &items {
            self.grid.append(&self.card(entry, item));
        }
        let empty = items.is_empty();
        *self.entries.borrow_mut() = items.into_iter().map(|(e, _)| e).collect();
        self.stack.set_visible_child_name(if empty { "empty" } else { "grid" });
    }

    fn card(self: &Rc<Self>, entry: &Entry, item: &Item) -> gtk::Box {
        let picture = gtk::Picture::builder()
            .file(&gio::File::for_path(entry.preview()))
            .content_fit(gtk::ContentFit::Contain)
            .can_shrink(true)
            .build();
        self.pictures.borrow_mut().push(picture.clone());
        // The grid fits as many cards in a row as their natural width allows,
        // and a picture's natural width is its full size. A scrolled window
        // that never scrolls asks only for the thumbnail's size.
        let frame = gtk::ScrolledWindow::builder()
            .child(&picture)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .width_request(THUMB_WIDTH)
            .height_request(THUMB_HEIGHT)
            .css_classes(["card"])
            .build();
        let name = item.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let label = gtk::Label::builder()
            .label(when(item.taken))
            .tooltip_text(&name)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption"])
            .build();

        let buttons = gtk::Box::builder().spacing(2).halign(gtk::Align::Center).build();
        let button = |icon: &str, tooltip: &str, act: fn(&Rc<Gallery>, &Entry)| {
            let b = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .css_classes(["flat", "circular"])
                .build();
            let (g, entry) = (Rc::downgrade(self), entry.clone());
            b.connect_clicked(move |_| {
                if let Some(g) = g.upgrade() {
                    act(&g, &entry);
                }
            });
            buttons.append(&b);
        };
        button("document-edit-symbolic", "Edit", |g, e| crate::editor::open_entry(&g.app, e.clone()));
        button("edit-copy-symbolic", "Copy", |g, e| g.copy(e));
        button("com.digitalku.shotter.upload-symbolic", "Upload and copy the link", |g, e| g.upload(e));
        button("user-trash-symbolic", "Remove from History (the saved file stays)", |g, e| g.remove(e));

        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .halign(gtk::Align::Center)
            .width_request(THUMB_WIDTH)
            .build();
        card.append(&frame);
        card.append(&label);
        card.append(&buttons);
        card
    }

    /// The picture as it looks with its annotations, as the editor would
    /// save it now.
    fn rendered(&self, entry: &Entry) -> Option<gdk::Texture> {
        let texture = crate::editor::render_entry(entry);
        if texture.is_none() {
            self.toast("Could not read this screenshot");
        }
        texture
    }

    fn copy(&self, entry: &Entry) {
        if let Some(texture) = self.rendered(entry) {
            crate::clipboard::copy_texture(&self.window, &texture);
            self.toast("Copied to clipboard");
        }
    }

    fn upload(self: &Rc<Self>, entry: &Entry) {
        let Some(texture) = self.rendered(entry) else { return };
        let temp = glib::tmp_dir().join(format!("shotter-upload-{}-{}.png", std::process::id(), glib::real_time()));
        if let Err(e) = texture.save_to_png(&temp) {
            self.toast(&format!("Could not prepare the upload: {e}"));
            return;
        }
        let g = self.clone();
        glib::spawn_future_local(async move {
            crate::upload::share(g.window.upcast_ref(), &g.toasts, &temp).await;
            let _ = std::fs::remove_file(&temp);
        });
    }

    fn remove(self: &Rc<Self>, entry: &Entry) {
        // To the trash rather than gone, in case it was a slip.
        if let Err(e) = gio::File::for_path(&entry.dir).trash(None::<&gio::Cancellable>) {
            eprintln!("shotter: could not remove {} from history: {e}", entry.dir.display());
            self.toast("Could not remove it from History");
            return;
        }
        self.entries.borrow_mut().clear();
        self.fill();
    }
}

// ----- development -------------------------------------------------------

/// `SHOTTER_TEST_HISTORY="snapshot[,open|reopen]"` shows History when
/// Shotter starts. `snapshot` renders it to a PNG in the temp folder; `open`
/// opens the newest entry in the editor and, with `snapshot`, renders that
/// too; `reopen` opens it, closes it, opens it again and closes it again,
/// printing how many editors are on screen after each step.
pub fn test_hook(app: &adw::Application, spec: &str) {
    let (snapshot, open) = (spec.contains("snapshot"), spec.contains("open"));
    let reopen = spec.contains("reopen");
    show(app);
    let app = app.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
        let windows = app.clone();
        let find = move |name: &str| windows.windows().into_iter().find(|w| w.widget_name() == name);
        if snapshot && let Some(win) = find(WINDOW_NAME) {
            match crate::render_window_png(&win, "shotter-history-test.png") {
                Some(p) => eprintln!("shotter: history snapshot {}", p.display()),
                None => eprintln!("shotter: history snapshot failed"),
            }
        }
        if !open {
            return;
        }
        let Some((entry, _)) = list().into_iter().next() else {
            eprintln!("shotter: history is empty");
            return;
        };
        eprintln!("shotter: test opens history item {}", entry.dir.display());
        crate::editor::open_entry(&app, entry.clone());
        if reopen {
            reopen_steps(app.clone(), entry);
            return;
        }
        if snapshot {
            glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
                match find(crate::DOCUMENT).and_then(|w| crate::render_window_png(&w, "shotter-history-editor.png")) {
                    Some(p) => eprintln!("shotter: history editor snapshot {}", p.display()),
                    None => eprintln!("shotter: history editor snapshot failed"),
                }
            });
        }
    });
}

/// The `reopen` steps of `test_hook`, half a second apart.
fn reopen_steps(app: adw::Application, entry: Entry) {
    let editors = |app: &adw::Application| {
        app.windows().iter().filter(|w| w.widget_name() == crate::DOCUMENT && w.is_visible()).count()
    };
    let close = |app: &adw::Application| {
        for w in app.windows().iter().filter(|w| w.widget_name() == crate::DOCUMENT) {
            w.close();
        }
    };
    let steps: Vec<Box<dyn Fn(&adw::Application)>> = vec![
        Box::new(move |app| {
            eprintln!("shotter: test reopen: {} editor open", editors(app));
            close(app);
        }),
        Box::new(move |app| {
            eprintln!("shotter: test reopen: {} editor after closing", editors(app));
            crate::editor::open_entry(app, entry.clone());
        }),
        Box::new(move |app| {
            eprintln!("shotter: test reopen: {} editor after opening again", editors(app));
            close(app);
        }),
        Box::new(move |app| eprintln!("shotter: test reopen: {} editor after closing again", editors(app))),
    ];
    for (i, step) in steps.into_iter().enumerate() {
        let app = app.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(600 * (i as u64 + 1)), move || step(&app));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texture() -> gdk::Texture {
        let pixels = glib::Bytes::from_owned(vec![200u8; 40 * 30 * 4]);
        gdk::MemoryTexture::new(40, 30, gdk::MemoryFormat::R8g8b8a8, &pixels, 40 * 4).upcast()
    }

    #[test]
    fn entries_are_listed_newest_first_and_expire_after_a_week() {
        let root = std::env::temp_dir().join(format!("shotter-history-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let day = 24 * 3600;
        let now = 1_764_720_000;
        let old = add_in(&root, Path::new("/tmp/old.png"), &texture(), now - 8 * day).unwrap();
        let a = add_in(&root, Path::new("/tmp/a.png"), &texture(), now - 6 * day).unwrap();
        let b = add_in(&root, Path::new("/tmp/b.png"), &texture(), now - 60).unwrap();
        assert!(b.preview().is_file() && b.original().is_file());

        let listed: Vec<PathBuf> = list_in(&root, now).into_iter().map(|(e, _)| e.dir).collect();
        assert_eq!(listed, vec![b.dir.clone(), a.dir.clone()]);
        assert!(!old.dir.exists(), "an entry older than a week is deleted");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn annotations_are_kept_and_loaded_again() {
        let root = std::env::temp_dir().join(format!("shotter-history-doc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let entry = add_in(&root, Path::new("/tmp/a.png"), &texture(), 1_764_720_000).unwrap();
        let doc: Doc = serde_json::from_str(
            r#"{"shapes":[{"shape":{"kind":"arrow","from":{"x":1.0,"y":2.0},"to":{"x":30.0,"y":20.0}},
                "color":{"r":1.0,"g":0.0,"b":0.0,"a":1.0},"width":4.0}],"crop":null}"#,
        )
        .unwrap();
        entry.save_doc(Path::new("/tmp/renamed.png"), &doc);
        assert_eq!(entry.load(), Some((PathBuf::from("/tmp/renamed.png"), doc)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn item_round_trips_through_json() {
        let item = Item { version: 1, taken: 1_764_720_000, file: "/tmp/a.png".into(), doc: Doc::default() };
        let text = serde_json::to_string(&item).unwrap();
        assert_eq!(serde_json::from_str::<Item>(&text).unwrap(), item);
    }
}
