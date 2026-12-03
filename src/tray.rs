//! Shotter's icon in the top bar.
//!
//! A StatusNotifierItem, which GNOME shows through an AppIndicator extension
//! (Ubuntu turns one on by default). Without one there is no icon, and
//! Shotter works from its window as before.
//!
//! While the icon is there, closing the main window only hides it and
//! Shotter keeps running; Quit in the icon's menu ends it. The tray service
//! runs on its own thread and sends menu choices back over a channel.

use std::cell::RefCell;

use adw::prelude::*;
use futures_channel::mpsc;
use futures_util::StreamExt;
use gtk::{gio, glib};
use ksni::TrayMethods;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recording {
    Off,
    /// Seconds recorded so far.
    On(u64),
    Saving,
}

#[derive(Debug)]
enum Command {
    /// Activate this `app.` action.
    Action(&'static str),
    Show,
    Quit,
    Online,
    Offline,
}

struct Tray {
    tx: mpsc::UnboundedSender<Command>,
    recording: Recording,
    /// The logo, drawn white for the dark top bar. Sent as pixels: the
    /// AppIndicator extension does not look icons up in an app's own icon
    /// folder, and a Flatpak's icon folder is out of its reach anyway.
    logo: Vec<ksni::Icon>,
}

impl Tray {
    fn send(&self, command: Command) {
        let _ = self.tx.unbounded_send(command);
    }
}

// Ubuntu's AppIndicator extension opens the menu on a click and calls
// `activate` only on a double-click; with an empty menu a click does nothing.
// So while recording the menu holds just Stop, and a double-click stops
// straight away.
impl ksni::Tray for Tray {
    fn activate(&mut self, _x: i32, _y: i32) {
        match self.recording {
            Recording::On(_) => self.send(Command::Action("record")),
            Recording::Off => self.send(Command::Show),
            Recording::Saving => {}
        }
    }

    fn id(&self) -> String {
        "shotter".into()
    }

    fn title(&self) -> String {
        "Shotter".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        match self.recording {
            Recording::Off => self.logo.clone(),
            _ => SIZES.into_iter().map(red_dot).collect(),
        }
    }

    fn x_ayatana_label(&self) -> String {
        match self.recording {
            Recording::Off => String::new(),
            Recording::On(secs) => duration(secs),
            Recording::Saving => "Saving…".into(),
        }
    }

    fn x_ayatana_label_guide(&self) -> String {
        "Saving…".into()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let description = match self.recording {
            Recording::Off => String::new(),
            Recording::On(secs) => format!("Recording, {}", duration(secs)),
            Recording::Saving => "Saving the recording".into(),
        };
        ksni::ToolTip { title: "Shotter".into(), description, ..Default::default() }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        let item = |label: &str, enabled: bool, command: fn() -> Command| -> MenuItem<Self> {
            StandardItem {
                label: label.into(),
                enabled,
                activate: Box::new(move |t: &mut Self| t.send(command())),
                ..Default::default()
            }
            .into()
        };
        match self.recording {
            Recording::On(secs) => {
                let label = format!("Stop Recording ({})", duration(secs));
                return vec![item(&label, true, || Command::Action("record"))];
            }
            Recording::Saving => return vec![item("Saving the Recording…", false, || Command::Show)],
            Recording::Off => {}
        }
        vec![
            item("Take Screenshot…", true, || Command::Action("capture-pick")),
            item("Full Screen", true, || Command::Action("capture-full")),
            item("Quick Area", true, || Command::Action("capture-area")),
            MenuItem::Separator,
            item("Record Screen…", true, || Command::Action("record")),
            item("Record Area…", true, || Command::Action("record-area")),
            item("Trim Video…", true, || Command::Action("trim")),
            item("History", true, || Command::Action("history")),
            MenuItem::Separator,
            item("Show Shotter", true, || Command::Show),
            item("Quit", true, || Command::Quit),
        ]
    }

    fn watcher_online(&self) {
        self.send(Command::Online);
    }

    /// Keep the service waiting: the extension may come back.
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.send(Command::Offline);
        true
    }
}

struct Active {
    handle: ksni::Handle<Tray>,
    _hold: Option<gio::ApplicationHoldGuard>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

/// Whether the icon is in the top bar right now.
pub fn active() -> bool {
    ACTIVE.with(|a| a.borrow().as_ref().is_some_and(|a| a._hold.is_some()))
}

/// Put the icon in the top bar, if the desktop has a place for it.
pub fn start(app: &adw::Application) {
    let app = app.clone();
    glib::spawn_future_local(async move {
        let (tx, mut rx) = mpsc::unbounded();
        // Shotter's own D-Bus name is enough; a Flatpak may not own another.
        let logo = SIZES.into_iter().filter_map(logo).collect();
        let spawned = Tray { tx, recording: Recording::Off, logo }.disable_dbus_name(true).spawn().await;
        let handle = match spawned {
            Ok(handle) => handle,
            Err(e) => {
                eprintln!("shotter: no top-bar icon ({e})");
                return;
            }
        };
        eprintln!("shotter: top-bar icon added");
        ACTIVE.with(|a| *a.borrow_mut() = Some(Active { handle, _hold: None }));
        set_online(&app, true);
        while let Some(command) = rx.next().await {
            match command {
                Command::Action(name) => app.activate_action(name, None),
                Command::Show => app.activate(),
                Command::Quit => app.quit(),
                Command::Online => set_online(&app, true),
                Command::Offline => set_online(&app, false),
            }
        }
    });
}

/// With the icon there, Shotter outlives its windows and the main window
/// hides when closed; without it, closing the last window quits as usual.
fn set_online(app: &adw::Application, online: bool) {
    ACTIVE.with(|a| {
        if let Some(a) = a.borrow_mut().as_mut() {
            a._hold = online.then(|| app.hold());
        }
    });
    if let Some(panel) = crate::panel(app) {
        panel.set_hide_on_close(online);
    }
}

pub fn set_recording(state: Recording) {
    let Some(handle) = ACTIVE.with(|a| a.borrow().as_ref().map(|a| a.handle.clone())) else { return };
    glib::spawn_future_local(async move {
        handle.update(|t| t.recording = state).await;
    });
}

const SIZES: [i32; 4] = [16, 22, 32, 48];

/// The symbolic logo, white, `size` pixels square.
fn logo(size: i32) -> Option<ksni::Icon> {
    let svg = include_str!("../data/icons/hicolor/symbolic/apps/com.digitalku.shotter-symbolic.svg")
        .replace("#2e3436", "#ffffff");
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(svg.into_bytes()));
    let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_stream_at_scale(&stream, size, size, true, None::<&gio::Cancellable>)
        .map_err(|e| eprintln!("shotter: could not draw the top-bar icon: {e}"))
        .ok()?
        .add_alpha(false, 0, 0, 0)
        .ok()?;
    Some(to_argb(pixbuf.width(), pixbuf.height(), pixbuf.rowstride() as usize, &pixbuf.read_pixel_bytes()))
}

/// RGBA rows, as a pixbuf holds them, to ARGB32 in network order.
fn to_argb(width: i32, height: i32, rowstride: usize, rgba: &[u8]) -> ksni::Icon {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for row in rgba.chunks(rowstride).take(height as usize) {
        for px in row[..width as usize * 4].chunks_exact(4) {
            data.extend([px[3], px[0], px[1], px[2]]);
        }
    }
    ksni::Icon { width, height, data }
}

fn duration(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// A red recording dot, `size` pixels square, as ARGB32 in network order.
fn red_dot(size: i32) -> ksni::Icon {
    let (r, g, b) = (0xe0, 0x1b, 0x24);
    let centre = size as f64 / 2.0;
    let radius = size as f64 * 0.34;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f64 + 0.5 - centre).powi(2) + (y as f64 + 0.5 - centre).powi(2)).sqrt();
            let alpha = (radius + 0.5 - d).clamp(0.0, 1.0);
            data.extend([(alpha * 255.0).round() as u8, r, g, b]);
        }
    }
    ksni::Icon { width: size, height: size, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_dot_is_solid_in_the_middle_and_clear_at_the_corner() {
        let icon = red_dot(22);
        assert_eq!(icon.data.len(), 22 * 22 * 4);
        let middle = ((11 * 22 + 11) * 4) as usize;
        assert_eq!(&icon.data[middle..middle + 4], &[255, 0xe0, 0x1b, 0x24]);
        assert_eq!(icon.data[0], 0);
    }

    #[test]
    fn rgba_rows_become_argb_without_padding() {
        // Two pixels per row, padded to 12 bytes.
        let rgba = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0];
        let icon = to_argb(2, 2, 12, &rgba);
        assert_eq!(icon.data, vec![4, 1, 2, 3, 8, 5, 6, 7, 12, 9, 10, 11, 16, 13, 14, 15]);
    }

    #[test]
    fn logo_renders_white() {
        let icon = logo(22).expect("SVG loader");
        assert_eq!((icon.width, icon.height), (22, 22));
        let opaque: Vec<_> = icon.data.chunks_exact(4).filter(|p| p[0] == 255).collect();
        assert!(!opaque.is_empty());
        assert!(opaque.iter().all(|p| p[1..] == [255, 255, 255]));
    }

    #[test]
    fn recording_menu_holds_only_stop() {
        use ksni::Tray as _;
        let (tx, _rx) = mpsc::unbounded();
        let mut tray = Tray { tx, recording: Recording::Off, logo: Vec::new() };
        assert!(tray.menu().len() > 5);
        tray.recording = Recording::On(42);
        let menu = tray.menu();
        assert_eq!(menu.len(), 1);
        assert!(matches!(&menu[0], ksni::MenuItem::Standard(i) if i.label == "Stop Recording (0:42)"));
    }

    #[test]
    fn double_click_stops_a_recording() {
        use ksni::Tray as _;
        let (tx, mut rx) = mpsc::unbounded();
        let mut tray = Tray { tx, recording: Recording::On(3), logo: Vec::new() };
        tray.activate(0, 0);
        assert!(matches!(rx.try_next(), Ok(Some(Command::Action("record")))));
    }

    #[test]
    fn durations_read_as_minutes_and_seconds() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(75), "1:15");
        assert_eq!(duration(3600), "60:00");
    }
}
