mod area;
mod capture;
mod clipboard;

use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

const APP_ID: &str = "io.github.digitalku.Shotter";

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_window);
    app.connect_shutdown(|_| eprintln!("shotter: shutting down"));
    app.run()
}

#[derive(Clone)]
struct Ui {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    preview: gtk::Picture,
    status: adw::StatusPage,
}

fn build_window(app: &adw::Application) {
    if let Some(win) = app.active_window() {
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
        .icon_name("camera-photo-symbolic")
        .title("Shotter")
        .description("Take screenshots through the desktop portal")
        .vexpand(true)
        .build();

    let area_btn = gtk::Button::builder()
        .label("Capture Area")
        .action_name("app.capture-area")
        .css_classes(["suggested-action", "pill"])
        .build();
    let full_btn = gtk::Button::builder()
        .label("Full Screen")
        .action_name("app.capture-full")
        .css_classes(["pill"])
        .build();
    let pick_btn = gtk::Button::builder()
        .label("GNOME Picker…")
        .action_name("app.capture-pick")
        .css_classes(["pill"])
        .build();
    let buttons = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::Center)
        .margin_top(12)
        .margin_bottom(18)
        .build();
    buttons.append(&area_btn);
    buttons.append(&full_btn);
    buttons.append(&pick_btn);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&status);
    content.append(&preview);
    content.append(&buttons);
    toasts.set_child(Some(&content));

    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&toasts));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Shotter")
        .default_width(720)
        .default_height(520)
        .content(&view)
        .build();

    let ui = Ui { window: window.clone(), toasts, preview, status };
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

    window.present();
}

async fn run_capture(mode: capture::Mode, app: &adw::Application, ui: &Ui) {
    let window = &ui.window;
    // Keep our own window out of the shot. It has to be hidden: at opacity 0
    // GNOME still showed it in the capture, as an empty dark frame.
    if mode != capture::Mode::Interactive {
        window.set_visible(false);
        glib::timeout_future(Duration::from_millis(350)).await;
    }
    let result = match mode {
        capture::Mode::Area => capture_area(app, window).await,
        _ => capture::take(mode, (mode == capture::Mode::Interactive).then_some(window)).await.map(Some),
    };
    window.present();

    let result = match result {
        Ok(Some(shot)) => Ok(shot),
        Ok(None) => {
            eprintln!("shotter: capture cancelled");
            return;
        }
        Err(e) => Err(e),
    };

    match result {
        Ok(shot) => {
            clipboard::copy_image(window, &shot.path, &shot.texture);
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
        }
        Err(msg) => {
            eprintln!("shotter: {msg}");
            ui.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
        }
    }
}

/// Freeze the desktop, let the user select, then crop and save.
/// `Ok(None)` means the user cancelled.
async fn capture_area(app: &adw::Application, window: &adw::ApplicationWindow) -> Result<Option<capture::Shot>, String> {
    let desktop = capture::frozen_desktop().await?;
    match area::select(app.upcast_ref(), &desktop, Some(window)).await {
        area::Outcome::Area(rect) => capture::save_texture(&capture::crop(&desktop, rect)).map(Some),
        area::Outcome::Cancelled => Ok(None),
    }
}
