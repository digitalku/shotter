//! Screen capture through the xdg-desktop-portal Screenshot interface.
//!
//! On Wayland an app may not read the screen itself, so the portal takes the
//! picture and hands back a file URI. We then move that file to our own
//! location and load it as a texture.

use std::path::{Path, PathBuf};

use ashpd::{WindowIdentifier, desktop::screenshot::Screenshot};
use gtk::{gdk, gio, glib, prelude::*};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Whole screen, no dialog (GNOME may ask for permission the first time).
    Fullscreen,
    /// GNOME's own screenshot UI (area, window or screen).
    Interactive,
}

pub struct Shot {
    pub path: PathBuf,
    pub texture: gdk::Texture,
}

pub async fn take(mode: Mode, parent: Option<&impl IsA<gtk::Native>>) -> Result<Shot, String> {
    let identifier = match parent {
        Some(p) => WindowIdentifier::from_native(p).await,
        None => None,
    };
    let response = Screenshot::request()
        .identifier(identifier)
        .interactive(mode == Mode::Interactive)
        .modal(true)
        .send()
        .await
        .map_err(|e| format!("Screenshot portal failed: {e}"))?
        .response()
        .map_err(|e| format!("Screenshot cancelled or denied: {e}"))?;

    let source = gio::File::for_uri(response.uri().as_str())
        .path()
        .ok_or("The portal returned a URI that is not a local file")?;
    let path = move_to_screenshots_dir(&source)?;
    let texture = gdk::Texture::from_filename(&path).map_err(|e| format!("Could not load the image: {e}"))?;
    Ok(Shot { path, texture })
}

/// `~/Pictures/Screenshots/Shotter <date>.png`
fn target_path() -> Result<PathBuf, String> {
    let pictures = glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir);
    let dir = pictures.join("Screenshots");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let stamp = glib::DateTime::now_local()
        .and_then(|d| d.format("%Y-%m-%d %H.%M.%S"))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "capture".into());
    let mut path = dir.join(format!("Shotter {stamp}.png"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("Shotter {stamp} ({n}).png"));
        n += 1;
    }
    Ok(path)
}

/// The portal wrote a file just for this request; give it our name.
/// Falls back to copying (keeping the original) when a rename is impossible,
/// e.g. across filesystems.
fn move_to_screenshots_dir(source: &Path) -> Result<PathBuf, String> {
    let target = target_path()?;
    if std::fs::rename(source, &target).is_err() {
        std::fs::copy(source, &target).map_err(|e| format!("Could not save to {}: {e}", target.display()))?;
    }
    Ok(target)
}
