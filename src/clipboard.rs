//! Copying images and links to the clipboard.
//!
//! GNOME ignores a Wayland `set_selection` that does not carry the serial of
//! a recent key or button press in our window. GTK sends serial 0 when the
//! capture was not started by a click inside Shotter (D-Bus action, global
//! shortcut), so the copy is silently dropped. `wl-copy` (wl-clipboard) gets
//! focus on its own and keeps serving the image after Shotter quits, so it is
//! the primary path; GTK's clipboard is the fallback when it is missing.

use gtk::{gdk, gio, glib, prelude::*};

pub fn copy_texture(window: &impl IsA<gtk::Window>, texture: &gdk::Texture) {
    let texture = texture.clone();
    copy(window, texture.save_to_png_bytes(), Some("image/png"), move |c| c.set_texture(&texture));
}

pub fn copy_text(window: &impl IsA<gtk::Window>, text: &str) {
    let owned = text.to_string();
    copy(window, glib::Bytes::from(text.as_bytes()), None, move |c| c.set_text(&owned));
}

/// Copy a file, as Files does: pasted into Files it is copied there, and
/// pasted into a chat or a browser it is attached. GTK offers it as
/// `text/uri-list` and through the file transfer portal, for sandboxed apps;
/// `x-special/gnome-copied-files` is what Files itself looks for.
///
/// Only GTK's clipboard serves several types at once, so `wl-copy` is not
/// used. That takes a click or key press in `window` just before, which the
/// trimmer's Copy is, and the clipboard is served for as long as Shotter runs.
pub fn copy_file(window: &impl IsA<gtk::Window>, path: &std::path::Path) {
    let file = gio::File::for_path(path);
    let files = format!("copy\n{}", file.uri());
    let provider = gdk::ContentProvider::new_union(&[
        gdk::ContentProvider::for_value(&gdk::FileList::from_array(&[file]).to_value()),
        gdk::ContentProvider::for_bytes("x-special/gnome-copied-files", &glib::Bytes::from_owned(files.into_bytes())),
    ]);
    copy_with_gtk(window.as_ref(), move |c| {
        if let Err(e) = c.set_content(Some(&provider)) {
            eprintln!("shotter: could not copy the file: {e}");
        }
    });
}

/// `wl-copy` first, `set` on GTK's clipboard when it is missing or fails.
fn copy(
    window: &impl IsA<gtk::Window>,
    data: glib::Bytes,
    mime: Option<&'static str>,
    set: impl Fn(&gdk::Clipboard) + 'static,
) {
    let window = window.as_ref().clone();
    if glib::find_program_in_path("wl-copy").is_none() {
        copy_with_gtk(&window, set);
        return;
    }
    glib::spawn_future_local(async move {
        match wl_copy(&data, mime).await {
            Ok(()) => eprintln!("shotter: copied to clipboard (wl-copy)"),
            Err(e) => {
                eprintln!("shotter: wl-copy failed ({e}), using GTK clipboard");
                copy_with_gtk(&window, set);
            }
        }
    });
}

/// Pipe bytes into `wl-copy`, which works out the type of text by itself.
/// It forks a background server and the foreground process exits once the
/// clipboard is set.
async fn wl_copy(data: &glib::Bytes, mime: Option<&str>) -> Result<(), glib::Error> {
    let mut args: Vec<&std::ffi::OsStr> = vec!["wl-copy".as_ref()];
    if let Some(mime) = mime {
        args.push("--type".as_ref());
        args.push(mime.as_ref());
    }
    let proc = gio::Subprocess::newv(&args, gio::SubprocessFlags::STDIN_PIPE)?;
    proc.communicate_future(Some(data)).await?;
    proc.wait_check_future().await
}

/// Works when the user just clicked inside our window. If the window is not
/// active, defer the copy until it is.
fn copy_with_gtk(window: &gtk::Window, set: impl Fn(&gdk::Clipboard) + 'static) {
    if window.is_active() {
        set(&window.clipboard());
        eprintln!("shotter: copied to clipboard (GTK)");
        return;
    }
    eprintln!("shotter: window inactive, GTK clipboard copy deferred");
    let handler = std::rc::Rc::new(std::cell::Cell::new(None::<glib::SignalHandlerId>));
    let handler_in = handler.clone();
    let id = window.connect_is_active_notify(move |w| {
        if w.is_active() {
            set(&w.clipboard());
            eprintln!("shotter: copied to clipboard (GTK, deferred)");
            if let Some(id) = handler_in.take() {
                w.disconnect(id);
            }
        }
    });
    handler.set(Some(id));
}
