mod capture;
mod clipboard;

use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

const APP_ID: &str = "io.github.digitalku.Shotter";

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_window);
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

    let full_btn = gtk::Button::builder()
        .label("Full Screen")
        .action_name("app.capture-full")
        .css_classes(["suggested-action", "pill"])
        .build();
    let pick_btn = gtk::Button::builder()
        .label("Area or Window…")
        .action_name("app.capture-pick")
        .css_classes(["pill"])
        .build();
    let buttons = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::Center)
        .margin_top(12)
        .margin_bottom(18)
        .build();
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
    for (name, mode) in [("capture-full", capture::Mode::Fullscreen), ("capture-pick", capture::Mode::Interactive)] {
        let action = gio::SimpleAction::new(name, None);
        let ui = ui.clone();
        action.connect_activate(move |action, _| {
            let (action, ui) = (action.clone(), ui.clone());
            glib::spawn_future_local(async move {
                action.set_enabled(false);
                run_capture(mode, &ui).await;
                action.set_enabled(true);
            });
        });
        app.add_action(&action);
    }

    window.present();
}

async fn run_capture(mode: capture::Mode, ui: &Ui) {
    let window = &ui.window;
    // Keep our own window out of a fullscreen shot. Making it transparent
    // instead of hiding it keeps focus, so the window does not jump around.
    if mode == capture::Mode::Fullscreen {
        window.set_opacity(0.0);
        glib::timeout_future(Duration::from_millis(350)).await;
    }
    let result = capture::take(mode, (mode == capture::Mode::Interactive).then_some(window)).await;
    window.set_opacity(1.0);
    window.present();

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
