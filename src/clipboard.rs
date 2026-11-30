//! Copying images to the clipboard.
//!
//! GNOME ignores a Wayland `set_selection` that does not carry the serial of
//! a recent key or button press in our window. GTK sends serial 0 when the
//! capture was not started by a click inside Shotter (D-Bus action, global
//! shortcut), so the copy is silently dropped. `wl-copy` (wl-clipboard) gets
//! focus on its own and keeps serving the image after Shotter quits, so it is
//! the primary path; GTK's clipboard is the fallback when it is missing.

use gtk::{gdk, gio, glib, prelude::*};

pub fn copy_texture(window: &impl IsA<gtk::Window>, texture: &gdk::Texture) {
    let window = window.as_ref().clone();
    if glib::find_program_in_path("wl-copy").is_none() {
        copy_with_gtk(&window, texture);
        return;
    }
    let png = texture.save_to_png_bytes();
    let texture = texture.clone();
    glib::spawn_future_local(async move {
        match wl_copy(&png).await {
            Ok(()) => eprintln!("shotter: copied to clipboard (wl-copy)"),
            Err(e) => {
                eprintln!("shotter: wl-copy failed ({e}), using GTK clipboard");
                copy_with_gtk(&window, &texture);
            }
        }
    });
}

/// Pipe PNG bytes into `wl-copy`. It forks a background server and the
/// foreground process exits once the clipboard is set.
async fn wl_copy(png: &glib::Bytes) -> Result<(), glib::Error> {
    let proc = gio::Subprocess::newv(
        &["wl-copy".as_ref(), "--type".as_ref(), "image/png".as_ref()],
        gio::SubprocessFlags::STDIN_PIPE,
    )?;
    proc.communicate_future(Some(png)).await?;
    proc.wait_check_future().await
}

/// Works when the user just clicked inside our window. If the window is not
/// active, defer the copy until it is.
fn copy_with_gtk(window: &gtk::Window, texture: &gdk::Texture) {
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
