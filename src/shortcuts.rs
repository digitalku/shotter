//! Global keyboard shortcuts through the GlobalShortcuts portal.
//!
//! Wayland lets no app read keys meant for other windows, so the desktop
//! owns the shortcuts: Shotter names its actions with the keys it would
//! like, GNOME asks the user to confirm or change them, and the portal
//! signals when one is pressed. They work while Shotter runs, also with
//! only the top-bar icon left.
//!
//! They are off until turned on in Keyboard Shortcuts (the panel's menu),
//! which `settings.ini` remembers as `shortcuts=on`. At start-up they are
//! bound again, and GNOME, which kept the keys, asks nothing.

use std::{cell::RefCell, rc::Rc, time::Instant};

use adw::prelude::*;
use ashpd::{
    WindowIdentifier,
    desktop::{
        Session,
        global_shortcuts::{GlobalShortcuts, NewShortcut},
    },
};
use futures_util::StreamExt;
use gtk::{gio, glib};

use crate::{capture::Failure, settings};

/// App action, what it does, and the keys asked for. They follow DyskShot's
/// Ctrl+Shift+number; GNOME's own Print Screen keys stay GNOME's.
pub const SHORTCUTS: [(&str, &str, &str); 5] = [
    ("capture-full", "Screenshot of the monitor under the pointer", "CTRL+SHIFT+3"),
    ("capture-area", "Quick Area: drag a rectangle on the frozen screen", "CTRL+SHIFT+4"),
    ("capture-pick", "Take a screenshot with GNOME's tool", "CTRL+SHIFT+5"),
    ("record", "Record a monitor or window, or stop recording", "CTRL+SHIFT+6"),
    ("record-area", "Record an area, or stop recording", "CTRL+SHIFT+7"),
];

/// A live binding: the portal session and the keys GNOME gave each action.
struct Bound {
    proxy: GlobalShortcuts,
    session: Session<GlobalShortcuts>,
    /// Action name → keys as GNOME describes them ("Press <Shift><Control>3").
    triggers: RefCell<Vec<(String, String)>>,
    listener: glib::JoinHandle<()>,
}

thread_local! {
    static BOUND: RefCell<Option<Rc<Bound>>> = const { RefCell::new(None) };
    /// The activation token of the last shortcut pressed, which lets the
    /// window it opens take the keyboard (GNOME would refuse it otherwise).
    static TOKEN: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
}

pub fn enabled() -> bool {
    settings::get("shortcuts").as_deref() == Some("on")
}

/// The keys bound to each action, or nothing while the shortcuts are off.
pub fn triggers() -> Vec<(String, String)> {
    BOUND.with(|b| b.borrow().as_ref().map(|b| b.triggers.borrow().clone()).unwrap_or_default())
}

/// The token of a shortcut pressed in the last few seconds, once.
pub fn take_token() -> Option<String> {
    TOKEN.with(|t| t.borrow_mut().take()).filter(|(_, at)| at.elapsed().as_secs() < 10).map(|(t, _)| t)
}

/// At start-up: bind the shortcuts again if they are on.
pub fn start(app: &adw::Application) {
    if !enabled() {
        return;
    }
    let app = app.clone();
    glib::spawn_future_local(async move {
        if let Err(e) = enable(&app, None::<&gtk::Window>).await {
            eprintln!("shotter: global shortcuts not bound ({e})");
        }
    });
}

/// Bind the shortcuts; GNOME asks the user to confirm them the first time.
pub async fn enable(app: &adw::Application, parent: Option<&impl IsA<gtk::Native>>) -> Result<(), Failure> {
    disable().await;
    let err = |e: ashpd::Error| match e {
        ashpd::Error::Response(_) => Failure::Cancelled,
        e => Failure::Error(format!("Global shortcuts are unavailable: {e}")),
    };
    let proxy = GlobalShortcuts::new().await.map_err(err)?;
    let session = proxy.create_session(Default::default()).await.map_err(err)?;
    let wanted: Vec<NewShortcut> = SHORTCUTS
        .iter()
        .map(|(id, description, keys)| NewShortcut::new(*id, *description).preferred_trigger(*keys))
        .collect();
    let identifier = match parent {
        Some(p) => WindowIdentifier::from_native(p).await,
        None => None,
    };
    let bound = match proxy.bind_shortcuts(&session, &wanted, identifier.as_ref(), Default::default()).await {
        Ok(request) => request.response().map_err(err),
        Err(e) => Err(err(e)),
    };
    let bound = match bound {
        Ok(b) => b,
        Err(e) => {
            let _ = session.close().await;
            return Err(e);
        }
    };
    let triggers = bound
        .shortcuts()
        .iter()
        .map(|s| (s.id().to_owned(), s.trigger_description().to_owned()))
        .collect::<Vec<_>>();
    eprintln!("shotter: global shortcuts bound {triggers:?}");

    enum Event {
        Activated(ashpd::desktop::global_shortcuts::Activated),
        Changed(Vec<(String, String)>),
    }
    let activated = proxy.receive_activated().await.map_err(err)?.map(Event::Activated);
    let changed = proxy
        .receive_shortcuts_changed()
        .await
        .map_err(err)?
        .map(|c| Event::Changed(c.shortcuts().iter().map(|s| (s.id().to_owned(), s.trigger_description().to_owned())).collect()));
    let app_c = app.clone();
    let listener = glib::spawn_future_local(async move {
        let mut events = std::pin::pin!(futures_util::stream::select(activated, changed));
        while let Some(event) = events.next().await {
            match event {
                Event::Activated(a) => {
                    let id = a.shortcut_id();
                    let token = a.options().get("activation_token").and_then(|v| v.downcast_ref::<String>().ok());
                    eprintln!("shotter: shortcut {id}{}", if token.is_some() { "" } else { " (no activation token)" });
                    TOKEN.with(|t| *t.borrow_mut() = token.map(|t| (t, Instant::now())));
                    if SHORTCUTS.iter().any(|(name, _, _)| *name == id) {
                        app_c.activate_action(id, None);
                    }
                }
                Event::Changed(triggers) => {
                    eprintln!("shotter: global shortcuts changed {triggers:?}");
                    BOUND.with(|b| {
                        if let Some(b) = b.borrow().as_ref() {
                            *b.triggers.borrow_mut() = triggers;
                        }
                    });
                }
            }
        }
    });
    BOUND.with(|b| *b.borrow_mut() = Some(Rc::new(Bound { proxy, session, triggers: RefCell::new(triggers), listener })));
    Ok(())
}

/// Let go of the shortcuts; GNOME stops passing their keys to Shotter.
pub async fn disable() {
    let Some(bound) = BOUND.with(|b| b.borrow_mut().take()) else { return };
    bound.listener.abort();
    let _ = bound.session.close().await;
    drop(bound);
}

/// Somewhere to change the keys: the portal's own dialog (version 2 and up),
/// or else GNOME Settings, whose page for Shotter lists its global shortcuts.
async fn configure(parent: &impl IsA<gtk::Native>) -> Result<(), String> {
    let Some(bound) = BOUND.with(|b| b.borrow().clone()) else {
        return Err("Turn the shortcuts on first".into());
    };
    if bound.proxy.version() >= 2 {
        let identifier = WindowIdentifier::from_native(parent).await;
        return bound
            .proxy
            .configure_shortcuts(&bound.session, identifier.as_ref(), Default::default())
            .await
            .map_err(|e| format!("Could not open the shortcut settings: {e}"));
    }
    const WHERE: &str = "Change the keys in Settings, under Apps, Shotter, Global Shortcuts";
    // A Flatpak can't start Settings; a build run from the host can.
    if ashpd::is_sandboxed() {
        return Err(WHERE.into());
    }
    gio::Subprocess::newv(
        &["gnome-control-center".as_ref(), "applications".as_ref(), crate::APP_ID.as_ref()],
        gio::SubprocessFlags::NONE,
    )
    .map(|_| ())
    .map_err(|_| WHERE.into())
}

/// The keys in GNOME's description of a trigger ("Press <Shift><Control>3"),
/// as an accelerator: "<Shift><Control>3".
fn accel_of(description: &str) -> &str {
    match description.find('<') {
        Some(i) => description[i..].trim(),
        None => description.split_whitespace().last().unwrap_or(""),
    }
}

/// "CTRL+SHIFT+3", as the portal is asked, as an accelerator: "<Control><Shift>3".
fn accel_from_trigger(trigger: &str) -> String {
    let mut parts: Vec<&str> = trigger.split('+').collect();
    let key = parts.pop().unwrap_or("");
    let mods: String = parts
        .iter()
        .map(|m| match *m {
            "CTRL" => "<Control>",
            "SHIFT" => "<Shift>",
            "ALT" => "<Alt>",
            "LOGO" => "<Super>",
            _ => "",
        })
        .collect();
    format!("{mods}{key}")
}

/// An accelerator as GTK shows keys ("Shift+Ctrl+3"), or as it came.
fn label_for(accel: &str) -> String {
    match gtk::accelerator_parse(accel) {
        Some((key, mods)) => gtk::accelerator_get_label(key, mods).to_string(),
        None => accel.to_owned(),
    }
}

/// The Keyboard Shortcuts dialog: a switch for the global shortcuts, the
/// keys each action has, and a way to change them.
pub fn show_dialog(app: &adw::Application, parent: &impl IsA<gtk::Widget>) {
    let dialog = adw::PreferencesDialog::builder().title("Keyboard Shortcuts").search_enabled(false).build();
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::builder()
        .title("Global Shortcuts")
        .description(
            "Capture and record from any app while Shotter runs, even with only its top-bar icon \
             left. GNOME asks you to confirm or change the keys when they are turned on, and \
             Settings changes them later, under Apps.",
        )
        .build();
    let switch = adw::SwitchRow::builder().title("Use Global Shortcuts").active(enabled()).build();
    group.add(&switch);

    let keys = adw::PreferencesGroup::builder().title("Keys").build();
    let change = gtk::Button::builder()
        .label("Change…")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .tooltip_text("Choose other keys in GNOME's settings")
        .build();
    keys.set_header_suffix(Some(&change));
    let rows: Vec<(&str, &str, gtk::Label)> = SHORTCUTS
        .iter()
        .map(|(id, description, wanted)| {
            let label = gtk::Label::builder().css_classes(["dim-label"]).build();
            let row = adw::ActionRow::builder().title(*description).build();
            row.add_suffix(&label);
            keys.add(&row);
            (*id, *wanted, label)
        })
        .collect();
    let rows = Rc::new(rows);
    let refresh = {
        let (rows, keys, change) = (rows.clone(), keys.clone(), change.clone());
        move || {
            let triggers = triggers();
            let on = !triggers.is_empty();
            for (id, wanted, label) in rows.iter() {
                // While off, the keys GNOME will be asked for.
                let keys = match triggers.iter().find(|(t, _)| t == id) {
                    Some((_, k)) if !k.is_empty() => label_for(accel_of(k)),
                    Some(_) => "Not set".into(),
                    None if on => "Not set".into(),
                    None => label_for(&accel_from_trigger(wanted)),
                };
                label.set_label(&keys);
            }
            keys.set_sensitive(on);
            change.set_sensitive(on);
        }
    };
    refresh();

    page.add(&group);
    page.add(&keys);
    dialog.add(&page);

    {
        let (app, dialog_c, refresh) = (app.clone(), dialog.clone(), refresh.clone());
        // Set back by hand when binding fails; that change is not a request.
        let busy = Rc::new(std::cell::Cell::new(false));
        switch.connect_active_notify(move |switch| {
            if busy.get() {
                return;
            }
            let on = switch.is_active();
            let (app, dialog, refresh, switch, busy) =
                (app.clone(), dialog_c.clone(), refresh.clone(), switch.clone(), busy.clone());
            glib::spawn_future_local(async move {
                switch.set_sensitive(false);
                let result = if on {
                    let parent = dialog.root().and_downcast::<gtk::Window>();
                    enable(&app, parent.as_ref()).await
                } else {
                    disable().await;
                    Ok(())
                };
                match result {
                    Ok(()) => {
                        settings::set("shortcuts", if on { "on" } else { "off" });
                        // A shortcut pressed in another app can't have GNOME
                        // ask for permission to take screenshots; ask now,
                        // while this dialog is in front.
                        if on && let Some(parent) = dialog.root().and_downcast::<gtk::Window>() {
                            match crate::capture::ask_permission(&parent).await {
                                Ok(()) => eprintln!("shotter: screenshots allowed"),
                                Err(e) => {
                                    eprintln!("shotter: screenshots not allowed ({e})");
                                    dialog.add_toast(
                                        adw::Toast::builder()
                                            .title("Without permission to take screenshots, only the recording shortcuts work. Turn it on in Settings, under Apps.")
                                            .use_markup(false)
                                            .build(),
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        busy.set(true);
                        switch.set_active(false);
                        busy.set(false);
                        settings::set("shortcuts", "off");
                        if let Failure::Error(msg) = e {
                            eprintln!("shotter: {msg}");
                            dialog.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
                        }
                    }
                }
                switch.set_sensitive(true);
                refresh();
            });
        });
    }
    {
        let (dialog_c, refresh) = (dialog.clone(), refresh.clone());
        change.connect_clicked(move |_| {
            let (dialog, refresh) = (dialog_c.clone(), refresh.clone());
            glib::spawn_future_local(async move {
                let Some(parent) = dialog.root().and_downcast::<gtk::Window>() else { return };
                if let Err(msg) = configure(&parent).await {
                    eprintln!("shotter: {msg}");
                    dialog.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
                }
                refresh();
            });
        });
    }
    // GNOME's dialog may change the keys while this one is open.
    {
        let refresh = refresh.clone();
        let timer = glib::timeout_add_seconds_local(1, move || {
            refresh();
            glib::ControlFlow::Continue
        });
        let timer = RefCell::new(Some(timer));
        dialog.connect_closed(move |_| {
            if let Some(t) = timer.take() {
                t.remove();
            }
        });
    }
    dialog.present(Some(parent));
}

/// Development hook: `SHOTTER_TEST_SHORTCUTS=snapshot` opens Keyboard
/// Shortcuts over the panel after a second and renders the panel to a PNG.
pub fn test_hook(app: &adw::Application, window: &adw::ApplicationWindow) {
    let (app, window) = (app.clone(), window.clone());
    glib::timeout_add_local_once(std::time::Duration::from_millis(1000), move || {
        show_dialog(&app, &window);
        glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
            match crate::render_window_png(window.upcast_ref(), "shotter-shortcuts.png") {
                Some(p) => eprintln!("shotter: shortcuts snapshot {}", p.display()),
                None => eprintln!("shotter: shortcuts snapshot failed"),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{SHORTCUTS, accel_from_trigger, accel_of};

    #[test]
    fn keys_come_out_of_gnomes_description() {
        assert_eq!(accel_of("Press <Shift><Control>3"), "<Shift><Control>3");
        assert_eq!(accel_of("F9"), "F9");
    }

    #[test]
    fn asked_keys_become_accelerators() {
        assert_eq!(accel_from_trigger("CTRL+SHIFT+3"), "<Control><Shift>3");
        assert_eq!(accel_from_trigger("LOGO+ALT+s"), "<Super><Alt>s");
    }

    #[test]
    fn every_shortcut_has_its_own_keys() {
        let mut keys: Vec<&str> = SHORTCUTS.iter().map(|(_, _, k)| *k).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), SHORTCUTS.len());
    }
}
