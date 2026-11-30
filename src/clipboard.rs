//! Copying images to the clipboard.
//!
//! GNOME ignores a Wayland `set_selection` that does not carry the serial of
//! a recent key or button press in our window. GTK sends serial 0 when the
//! capture was not started by a click inside Shotter (D-Bus action, global
//! shortcut), so the copy is silently dropped. `wl-copy` (wl-clipboard) gets
//! focus on its own and keeps serving the image after Shotter quits, so it is
//! the primary path; GTK's clipboard is the fallback when it is missing.

use std::path::Path;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

pub fn copy_image(window: &adw::ApplicationWindow, path: &Path, texture: &gdk::Texture) {
    if glib::find_program_in_path("wl-copy").is_some() {
        match spawn_wl_copy(path) {
            Ok(proc) => {
                let (window, texture) = (window.clone(), texture.clone());
                proc.wait_check_async(None::<&gio::Cancellable>, move |res| match res {
                    Ok(()) => eprintln!("shotter: copied to clipboard (wl-copy)"),
                    Err(e) => {
                        eprintln!("shotter: wl-copy failed ({e}), using GTK clipboard");
                        copy_with_gtk(&window, &texture);
                    }
                });
                return;
            }
            Err(e) => eprintln!("shotter: could not start wl-copy ({e}), using GTK clipboard"),
        }
    }
    copy_with_gtk(window, texture);
}

fn spawn_wl_copy(path: &Path) -> Result<gio::Subprocess, glib::Error> {
    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_stdin_file_path(Some(path));
    launcher.spawn(&["wl-copy".as_ref(), "--type".as_ref(), "image/png".as_ref()])
}

/// Works when the user just clicked inside our window. If the window is not
/// active, defer the copy until it is.
fn copy_with_gtk(window: &adw::ApplicationWindow, texture: &gdk::Texture) {
    if window.is_active() {
        window.clipboard().set_texture(texture);
        eprintln!("shotter: copied to clipboard (GTK)");
        return;
    }
    eprintln!("shotter: window inactive, GTK clipboard copy deferred");
    let texture = texture.clone();
    let handler = std::rc::Rc::new(std::cell::Cell::new(None::<glib::SignalHandlerId>));
    let handler_in = handler.clone();
    let id = window.connect_is_active_notify(move |w| {
        if w.is_active() {
            w.clipboard().set_texture(&texture);
            eprintln!("shotter: copied to clipboard (GTK, deferred)");
            if let Some(id) = handler_in.take() {
                w.disconnect(id);
            }
        }
    });
    handler.set(Some(id));
}
