mod area;
mod capture;
mod clipboard;
mod editor;
mod history;
mod record;
mod settings;
mod shortcuts;
mod tray;
mod trim;
mod upload;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use adw::prelude::*;
use gtk::{gio, glib};

const APP_ID: &str = "com.digitalku.shotter";
/// Widget names that tell the panel (main window) and documents (editor and
/// trimmer windows) apart among the application's windows.
const PANEL: &str = "shotter-panel";
const DOCUMENT: &str = "shotter-document";

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|app| {
        // A program run from the host has no app ID the portals can see;
        // without one GNOME keeps no global shortcuts for it. This has to
        // come before any other portal call.
        let app_c = app.clone();
        glib::spawn_future_local(async move {
            match ashpd::AppID::try_from(APP_ID) {
                Ok(id) => {
                    if let Err(e) = ashpd::register_host_app(id).await {
                        eprintln!("shotter: could not register with the portals ({e})");
                    }
                }
                Err(e) => eprintln!("shotter: bad app ID ({e})"),
            }
            shortcuts::start(&app_c);
        });
        setup_icons();
        tray::start(app);
        history::prune();
    });
    app.connect_activate(build_window);
    // `shotter video.mp4` opens the trimmer, `shotter image.png` the editor.
    app.connect_open(|app, files, _| {
        for path in files.iter().filter_map(|f| f.path()) {
            let (mime, _) = gio::content_type_guess(Some(&path), None);
            if mime.starts_with("image/") {
                match capture::load(&path) {
                    Ok(texture) => editor::open(app, path, &texture, None),
                    Err(e) => eprintln!("shotter: {e}"),
                }
            } else {
                trim::open(app, path);
            }
        }
    });
    app.connect_shutdown(|_| eprintln!("shotter: shutting down"));
    app.run()
}

/// Our icon comes from the installed hicolor theme; a `cargo run` build
/// finds it in the source tree instead.
fn setup_icons() {
    let dev = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/icons");
    if let (true, Some(display)) = (dev.is_dir(), gtk::gdk::Display::default()) {
        gtk::IconTheme::for_display(&display).add_search_path(dev);
    }
    gtk::Window::set_default_icon_name(APP_ID);
}

thread_local! {
    /// Whether the panel comes back when the last editor or trimmer closes.
    static PANEL_RETURNS: Cell<bool> = const { Cell::new(false) };
}

/// One window at a time: the panel steps aside while an editor or trimmer is
/// open. It comes back when the last of them closes only if it was in use
/// when the first one opened, as with Trim Video…. A capture or a recording
/// has put it away already, and it stays away: hidden with the top-bar icon,
/// minimized without one.
pub(crate) fn add_document(app: &adw::Application, window: &impl IsA<gtk::Window>) {
    let window = window.as_ref();
    let first = !app.windows().iter().any(|w| w != window && w.widget_name() == DOCUMENT);
    window.set_widget_name(DOCUMENT);
    if let Some(panel) = panel(app) {
        if first {
            PANEL_RETURNS.set(panel.is_visible());
        }
        panel.set_visible(false);
    }
}

/// The other half of `add_document`, connected once for the panel.
fn return_after_documents(app: &adw::Application) {
    app.connect_window_removed(|app, closed| {
        let others = app.windows().iter().any(|w| w != closed && w.widget_name() == DOCUMENT);
        if closed.widget_name() != DOCUMENT || others {
            return;
        }
        let Some(panel) = panel(app) else { return };
        if PANEL_RETURNS.get() {
            panel.present();
        } else if !tray::active() {
            // Without the top-bar icon, a hidden panel would leave Shotter
            // running with nothing on screen.
            panel.minimize();
            panel.set_visible(true);
        }
    });
}

/// Run `f` once `window` has closed for good, to let go of what the window
/// owns. Not on `destroy`: GTK 4 emits it only once nothing references the
/// window any more, and the editor, trimmer and History each hold their
/// window while their window holds them, so it would never come. A closed
/// window is unrealized after leaving the application; a hidden one keeps
/// its application.
pub(crate) fn on_closed(window: &impl IsA<gtk::Window>, f: impl FnOnce() + 'static) {
    let f = RefCell::new(Some(f));
    window.as_ref().connect_unrealize(move |w| {
        if w.application().is_none()
            && let Some(f) = f.take()
        {
            f();
        }
    });
}

fn panel(app: &adw::Application) -> Option<gtk::Window> {
    app.windows().into_iter().find(|w| w.widget_name() == PANEL)
}

/// Development aid for the test hooks: draw a window as GTK renders it into
/// a PNG in the temp folder, without the screenshot portal.
pub(crate) fn render_window_png(window: &gtk::Window, name: &str) -> Option<std::path::PathBuf> {
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
    let node = snapshot.to_node()?;
    let texture = window.renderer()?.render_texture(&node, None);
    let path = glib::tmp_dir().join(name);
    texture.save_to_png(&path).ok()?;
    Some(path)
}

#[derive(Clone)]
struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    preview: gtk::Picture,
    status: adw::StatusPage,
    record_btn: gtk::Button,
    record_time: gtk::Label,
    audio: gtk::DropDown,
    recording: Rc<RefCell<Option<Rc<record::Recording>>>>,
    /// Ticks the recording time while recording.
    record_timer: Rc<RefCell<Option<glib::SourceId>>>,
}

fn build_window(app: &adw::Application) {
    if let Some(win) = panel(app) {
        win.present();
        return;
    }

    let toasts = adw::ToastOverlay::new();
    let preview = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Contain)
        .can_shrink(true)
        .vexpand(true)
        .visible(false)
        .build();
    let status = adw::StatusPage::builder()
        .icon_name(APP_ID)
        .title("Shotter")
        .description("Screenshots and screen recordings for GNOME\nby Digitalku")
        .vexpand(true)
        .build();

    // GNOME's own screenshot UI is the main path: adjustable area with
    // handles, window and screen modes, pointer toggle. Our frozen-screen
    // overlay stays available as a quicker drag-and-go alternative.
    let pick_btn = gtk::Button::builder()
        .label("Take Screenshot…")
        .tooltip_text("Area, window or screen with GNOME's screenshot tool")
        .action_name("app.capture-pick")
        .css_classes(["suggested-action", "pill"])
        .build();
    let full_btn = gtk::Button::builder()
        .label("Full Screen")
        .tooltip_text("The whole monitor the pointer is on")
        .action_name("app.capture-full")
        .css_classes(["pill"])
        .build();
    let area_btn = gtk::Button::builder()
        .label("Quick Area")
        .tooltip_text("Freeze the screen and drag a rectangle")
        .action_name("app.capture-area")
        .css_classes(["pill"])
        .build();
    let buttons = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::Center)
        .margin_top(12)
        .margin_bottom(18)
        .build();
    buttons.append(&pick_btn);
    buttons.append(&full_btn);
    buttons.append(&area_btn);

    let record_btn = gtk::Button::builder()
        .label("Record Screen…")
        .tooltip_text("Record a monitor or window")
        .action_name("app.record")
        .css_classes(["pill"])
        .build();
    let record_time = gtk::Label::builder().css_classes(["numeric", "error"]).visible(false).build();
    let record_row = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::Center)
        .margin_bottom(18)
        .build();
    let record_area_btn = gtk::Button::builder()
        .label("Record Area…")
        .tooltip_text("Select an area, then record only that part of the screen")
        .action_name("app.record-area")
        .css_classes(["pill"])
        .build();
    let labels: Vec<&str> = record::Audio::ALL.iter().map(|a| a.label()).collect();
    let audio = gtk::DropDown::from_strings(&labels);
    audio.set_tooltip_text(Some("Sound to record with the video"));
    audio.set_valign(gtk::Align::Center);
    let saved = record::Audio::from_key(&settings::get("audio").unwrap_or_default());
    audio.set_selected(record::Audio::ALL.iter().position(|a| *a == saved).unwrap_or(0) as u32);
    audio.connect_selected_notify(|d| {
        if let Some(a) = record::Audio::ALL.get(d.selected() as usize) {
            settings::set("audio", a.key());
        }
    });
    record_row.append(&record_btn);
    record_row.append(&record_area_btn);
    record_row.append(&audio);
    record_row.append(&record_time);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&status);
    content.append(&preview);
    content.append(&buttons);
    content.append(&record_row);
    toasts.set_child(Some(&content));

    let header = adw::HeaderBar::new();
    header.pack_start(
        &gtk::Button::builder()
            .label("Trim Video…")
            .tooltip_text("Cut the start or end off a video")
            .action_name("app.trim")
            .build(),
    );
    let menu = gio::Menu::new();
    menu.append(Some("Keyboard Shortcuts"), Some("app.shortcuts"));
    header.pack_end(
        &gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text("Main Menu")
            .menu_model(&menu)
            .primary(true)
            .build(),
    );
    header.pack_end(
        &gtk::Button::builder()
            .icon_name("document-open-recent-symbolic")
            .tooltip_text("History: screenshots of the last 7 days, still editable")
            .action_name("app.history")
            .build(),
    );
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Shotter")
        .default_width(720)
        .default_height(520)
        .content(&view)
        .build();

    let ui = Ui {
        window: window.clone(),
        toasts,
        preview,
        status,
        record_btn,
        record_time,
        audio,
        recording: Rc::new(RefCell::new(None)),
        record_timer: Rc::new(RefCell::new(None)),
    };
    let record = gio::SimpleAction::new("record", None);
    let ui_c = ui.clone();
    record.connect_activate(move |action, _| {
        let (ui, action) = (ui_c.clone(), action.clone());
        glib::spawn_future_local(async move {
            if ui.recording.borrow().is_some() {
                stop_recording(&ui).await;
            } else {
                // Disabled while GNOME's dialog is up so it can't open twice.
                action.set_enabled(false);
                start_recording(&ui, None).await;
                action.set_enabled(true);
            }
        });
    });
    app.add_action(&record);

    let record_area = gio::SimpleAction::new("record-area", None);
    let (ui_c, app_c) = (ui.clone(), app.clone());
    record_area.connect_activate(move |action, _| {
        let (ui, app, action) = (ui_c.clone(), app_c.clone(), action.clone());
        glib::spawn_future_local(async move {
            if ui.recording.borrow().is_some() {
                stop_recording(&ui).await;
                return;
            }
            action.set_enabled(false);
            record_area_flow(&app, &ui).await;
            action.set_enabled(true);
        });
    });
    app.add_action(&record_area);

    let history_action = gio::SimpleAction::new("history", None);
    let app_c = app.clone();
    history_action.connect_activate(move |_, _| history::show(&app_c));
    app.add_action(&history_action);

    let shortcuts_action = gio::SimpleAction::new("shortcuts", None);
    let (app_c, window_c) = (app.clone(), window.clone());
    shortcuts_action.connect_activate(move |_, _| {
        window_c.present();
        shortcuts::show_dialog(&app_c, &window_c);
    });
    app.add_action(&shortcuts_action);

    let trim_action = gio::SimpleAction::new("trim", None);
    let (window_c, app_c) = (window.clone(), app.clone());
    trim_action.connect_activate(move |_, _| {
        let (window, app) = (window_c.clone(), app_c.clone());
        glib::spawn_future_local(async move {
            if let Some(path) = pick_video(&window).await {
                trim::open(&app, path);
            }
        });
    });
    app.add_action(&trim_action);
    let modes = [
        ("capture-area", capture::Mode::Area),
        ("capture-full", capture::Mode::Fullscreen),
        ("capture-pick", capture::Mode::Interactive),
    ];
    let actions: Vec<gio::SimpleAction> = modes.iter().map(|(name, _)| gio::SimpleAction::new(name, None)).collect();
    for (action, (_, mode)) in actions.iter().zip(modes) {
        let (ui_c, app_c, all_c) = (ui.clone(), app.clone(), actions.clone());
        action.connect_activate(move |_, _| {
            let (ui, app, all) = (ui_c.clone(), app_c.clone(), all_c.clone());
            // One capture at a time: grey out every capture button meanwhile.
            glib::spawn_future_local(async move {
                all.iter().for_each(|a| a.set_enabled(false));
                run_capture(mode, &app, &ui).await;
                all.iter().for_each(|a| a.set_enabled(true));
            });
        });
        app.add_action(action);
    }

    window.set_widget_name(PANEL);
    window.set_hide_on_close(tray::active());
    return_after_documents(app);
    window.present();
    if let Some(spec) = std::env::var("SHOTTER_TEST_HISTORY").ok().filter(|s| !s.is_empty()) {
        history::test_hook(app, &spec);
    }
    if std::env::var("SHOTTER_TEST_SHORTCUTS").is_ok_and(|s| s.contains("snapshot")) {
        shortcuts::test_hook(app, &window);
    }
}

async fn run_capture(mode: capture::Mode, app: &adw::Application, ui: &Ui) {
    let window = &ui.window;
    // Started from the top-bar icon, the window may already be hidden; a
    // cancelled capture leaves it as it was.
    let was_visible = window.is_visible();
    // Keep our own window out of the shot. It has to be hidden: at opacity 0
    // GNOME still showed it in the capture, as an empty dark frame.
    // This applies to GNOME's picker too, where "Screen" would include us.
    window.set_visible(false);
    glib::timeout_future(Duration::from_millis(350)).await;
    let grab = || async move {
        match mode {
            capture::Mode::Area => capture_area(app, window).await,
            capture::Mode::Fullscreen => capture_full(app, window).await,
            capture::Mode::Interactive => capture::take_interactive(None::<&gtk::Window>).await,
        }
    };
    let mut result = grab().await;
    // GNOME asks for permission to take screenshots only while Shotter is in
    // front, which it is not after a shortcut pressed in another app. Come
    // forward, have GNOME ask, and on a yes take the capture after all.
    if matches!(result, Err(capture::Failure::NotAllowed)) {
        if let Some(token) = shortcuts::take_token() {
            window.set_startup_id(&token);
        }
        window.present();
        glib::timeout_future(Duration::from_millis(300)).await;
        if capture::ask_permission(window).await.is_ok() {
            eprintln!("shotter: screenshots allowed, capturing again");
            window.set_visible(false);
            glib::timeout_future(Duration::from_millis(350)).await;
            result = grab().await;
        }
    }
    // A capture goes straight into the editor, which takes the panel's place;
    // an error is shown in the panel.
    match &result {
        Ok(_) => {}
        Err(capture::Failure::Cancelled) if !was_visible => {}
        Err(_) => {
            // Brought up by a shortcut, the panel takes the keyboard on its token.
            if let Some(token) = shortcuts::take_token() {
                window.set_startup_id(&token);
            }
            window.present();
        }
    }

    let result = match result {
        Ok(shot) => Ok(shot),
        Err(capture::Failure::Cancelled) => {
            eprintln!("shotter: capture cancelled");
            return;
        }
        Err(capture::Failure::NotAllowed) => {
            offer_permission(ui);
            return;
        }
        Err(capture::Failure::Error(e)) => Err(e),
    };

    match result {
        Ok(shot) => {
            clipboard::copy_texture(window, &shot.texture);
            ui.preview.set_paintable(Some(&shot.texture));
            ui.preview.set_visible(true);
            ui.status.set_visible(false);
            let name = shot.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            eprintln!("shotter: saved {}", shot.path.display());
            let toast = adw::Toast::builder()
                .title(format!("Copied & saved: {name}"))
                .button_label("Open Folder")
                .use_markup(false)
                .build();
            let dir = shot.path.parent().map(|p| gio::File::for_path(p).uri());
            toast.connect_button_clicked(move |_| {
                if let Some(uri) = &dir {
                    let _ = gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>);
                }
            });
            ui.toasts.add_toast(toast);
            // Straight into the editor; the original is already saved and copied.
            // Kept in History too, where its annotations stay editable.
            let entry = history::add(&shot.path, &shot.texture).map_err(|e| eprintln!("shotter: {e}")).ok();
            editor::open(app, shot.path, &shot.texture, entry);
        }
        Err(msg) => {
            eprintln!("shotter: {msg}");
            ui.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
        }
    }
}

/// GNOME refused a screenshot it would have asked about, had Shotter been in
/// front. The panel is now: offer to ask from here.
fn offer_permission(ui: &Ui) {
    eprintln!("shotter: screenshots not allowed yet, offering to ask");
    let toast = adw::Toast::builder()
        .title("Allow Shotter to take screenshots, so the shortcuts work from any app")
        .button_label("Allow…")
        .use_markup(false)
        .timeout(0)
        .build();
    let ui_c = ui.clone();
    toast.connect_button_clicked(move |_| {
        let ui = ui_c.clone();
        glib::spawn_future_local(async move {
            let title = match capture::ask_permission(&ui.window).await {
                Ok(()) => "Allowed. Captures work from any app now.".to_owned(),
                Err(capture::Failure::Error(e)) => e,
                Err(_) => "Not allowed. Turn on screenshots for Shotter in Settings, under Apps.".to_owned(),
            };
            eprintln!("shotter: {title}");
            ui.toasts.add_toast(adw::Toast::builder().title(title).use_markup(false).build());
        });
    });
    ui.toasts.add_toast(toast);
}

/// The monitor under the pointer, cut out of a capture of the desktop.
async fn capture_full(app: &adw::Application, window: &adw::ApplicationWindow) -> Result<capture::Shot, capture::Failure> {
    let desktop = capture::frozen_desktop().await?;
    let shot = match area::pointer_monitor(app.upcast_ref(), &desktop, Some(window)).await {
        Some(region) => capture::crop(&desktop, region),
        None => desktop,
    };
    Ok(capture::save_texture(&shot)?)
}

/// Freeze the desktop, let the user select, then crop and save.
async fn capture_area(app: &adw::Application, window: &adw::ApplicationWindow) -> Result<capture::Shot, capture::Failure> {
    let desktop = capture::frozen_desktop().await?;
    match area::select(app.upcast_ref(), &desktop, Some(window)).await {
        area::Outcome::Area(sel) => Ok(capture::save_texture(&capture::crop(&desktop, sel.pixels))?),
        area::Outcome::Cancelled => Err(capture::Failure::Cancelled),
    }
}

async fn start_recording(ui: &Ui, area: Option<area::LogicalRect>) {
    let audio = record::Audio::ALL.get(ui.audio.selected() as usize).copied().unwrap_or_default();
    let rec = match record::start(area, audio).await {
        Ok(rec) => Rc::new(rec),
        // The screen cast portal asks in its own dialog, never `NotAllowed`.
        Err(capture::Failure::Cancelled | capture::Failure::NotAllowed) => {
            eprintln!("shotter: recording cancelled");
            return;
        }
        Err(capture::Failure::Error(msg)) => {
            eprintln!("shotter: {msg}");
            ui.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
            return;
        }
    };
    *ui.recording.borrow_mut() = Some(rec.clone());

    ui.record_btn.set_label("Stop Recording");
    ui.record_btn.add_css_class("destructive-action");
    ui.record_time.set_label("● 0:00");
    ui.record_time.set_visible(true);
    tray::set_recording(tray::Recording::On(0));
    let (label, weak) = (ui.record_time.clone(), Rc::downgrade(&rec));
    let timer = glib::timeout_add_seconds_local(1, move || match weak.upgrade() {
        Some(rec) => {
            let secs = rec.elapsed().as_secs();
            label.set_label(&format!("● {}:{:02}", secs / 60, secs % 60));
            tray::set_recording(tray::Recording::On(secs));
            glib::ControlFlow::Continue
        }
        None => glib::ControlFlow::Break,
    });
    // Not removed when replaced: an old timer ends by itself with its
    // recording, and removing an ended source panics.
    ui.record_timer.replace(Some(timer));
    // Out of the way while recording; GNOME's top-bar indicator, our own
    // icon, or this window's Stop button ends it. Without our icon the window
    // stays in reach, minimized; minimizing before showing also works for a
    // window hidden during area selection: it never appears on screen.
    if tray::active() {
        ui.window.set_visible(false);
    } else {
        ui.window.minimize();
        ui.window.set_visible(true);
    }

    // GNOME's "stop sharing" (or an encoder exit) ends it from outside.
    let ui = ui.clone();
    glib::spawn_future_local(async move {
        rec.ended().await;
        if ui.recording.borrow().as_ref().is_some_and(|r| Rc::ptr_eq(r, &rec)) {
            stop_recording(&ui).await;
        }
    });
}

async fn stop_recording(ui: &Ui) {
    let Some(rec) = ui.recording.borrow().clone() else { return };
    ui.record_btn.set_sensitive(false);
    if let Some(timer) = ui.record_timer.take() {
        timer.remove();
    }
    ui.record_time.set_label("Saving…");
    tray::set_recording(tray::Recording::Saving);
    let Some(result) = rec.finish().await else { return };
    *ui.recording.borrow_mut() = None;
    tray::set_recording(tray::Recording::Off);

    ui.record_btn.set_label("Record Screen…");
    ui.record_btn.remove_css_class("destructive-action");
    ui.record_btn.set_sensitive(true);
    ui.record_time.set_visible(false);
    // A recording goes straight into the trimmer, which takes the panel's place.
    if result.is_err() {
        ui.window.present();
    }

    match result {
        Ok(path) => {
            eprintln!("shotter: recording saved {}", path.display());
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let toast = adw::Toast::builder()
                .title(format!("Saved {name}"))
                .button_label("Open Folder")
                .use_markup(false)
                .timeout(8)
                .build();
            let dir = path.parent().map(|p| gio::File::for_path(p).uri());
            toast.connect_button_clicked(move |_| {
                if let Some(uri) = &dir {
                    let _ = gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>);
                }
            });
            ui.toasts.add_toast(toast);
            // Straight into the trimmer, as screenshots go into the editor.
            // Without the top-bar icon the panel waited minimized; hidden
            // first, it counts as put away and stays so after the trimmer.
            ui.window.set_visible(false);
            if let Some(app) = ui.window.application().and_downcast::<adw::Application>() {
                trim::open(&app, path);
            }
        }
        Err(msg) => {
            eprintln!("shotter: {msg}");
            ui.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
        }
    }
}

/// Select an area on a frozen screen, then record just that area.
async fn record_area_flow(app: &adw::Application, ui: &Ui) {
    let window = &ui.window;
    let was_visible = window.is_visible();
    window.set_visible(false);
    glib::timeout_future(Duration::from_millis(350)).await;
    let selection = match capture::frozen_desktop().await {
        Ok(desktop) => area::select(app.upcast_ref(), &desktop, None::<&gtk::Window>).await,
        Err(e) => {
            if let Some(token) = shortcuts::take_token() {
                window.set_startup_id(&token);
            }
            window.present();
            match e {
                capture::Failure::Error(msg) => {
                    ui.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build())
                }
                capture::Failure::NotAllowed => offer_permission(ui),
                capture::Failure::Cancelled => {}
            }
            return;
        }
    };
    match selection {
        area::Outcome::Area(sel) => {
            eprintln!("shotter: record area {:?}", sel.logical);
            start_recording(ui, Some(sel.logical)).await;
            if ui.recording.borrow().is_none() {
                window.present();
            }
        }
        area::Outcome::Cancelled if was_visible => window.present(),
        area::Outcome::Cancelled => {}
    }
}

/// Ask for a video to trim, starting in the recordings folder.
async fn pick_video(window: &adw::ApplicationWindow) -> Option<std::path::PathBuf> {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Videos"));
    filter.add_mime_type("video/*");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let videos = glib::user_special_dir(glib::UserDirectory::Videos).unwrap_or_else(glib::home_dir);
    let screencasts = videos.join("Screencasts");
    let folder = if screencasts.is_dir() { screencasts } else { videos };
    let dialog = gtk::FileDialog::builder()
        .title("Trim Video")
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .initial_folder(&gio::File::for_path(folder))
        .build();
    dialog.open_future(Some(window)).await.ok()?.path()
}
