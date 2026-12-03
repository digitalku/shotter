//! Screen capture through the xdg-desktop-portal Screenshot interface.
//!
//! On Wayland an app may not read the screen itself, so the portal takes the
//! picture and hands back a file URI. We then move that file to our own
//! location (or load it, crop it and save the result).

use std::path::{Path, PathBuf};

use ashpd::{WindowIdentifier, desktop::screenshot::Screenshot};
use gtk::{gdk, gio, glib, prelude::*};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Freeze the screen and let the user drag a rectangle in our overlay.
    Area,
    /// The monitor under the pointer, no dialog (GNOME may ask for
    /// permission the first time).
    Fullscreen,
    /// GNOME's own screenshot UI (area, window or screen).
    Interactive,
}

pub struct Shot {
    pub path: PathBuf,
    pub texture: gdk::Texture,
}

/// Why a capture produced no image.
#[derive(Debug)]
pub enum Failure {
    /// The user backed out (Esc in GNOME's screenshot UI, etc.). Not an error.
    Cancelled,
    /// GNOME would not take a screenshot without asking, and asks only while
    /// a Shotter window is in front: a shortcut pressed in another app.
    NotAllowed,
    Error(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Cancelled => f.write_str("cancelled"),
            Failure::NotAllowed => f.write_str("Shotter may not take screenshots without asking yet"),
            Failure::Error(msg) => f.write_str(msg),
        }
    }
}

impl From<String> for Failure {
    fn from(msg: String) -> Self {
        Failure::Error(msg)
    }
}

/// A rectangle in texture pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Ask the portal for a screenshot and return the file it wrote.
pub async fn portal_file(interactive: bool, parent: Option<&impl IsA<gtk::Native>>) -> Result<PathBuf, Failure> {
    let identifier = match parent {
        Some(p) => WindowIdentifier::from_native(p).await,
        None => None,
    };
    let response = Screenshot::request()
        .identifier(identifier)
        .interactive(interactive)
        .modal(true)
        .send()
        .await
        .map_err(|e| Failure::Error(format!("Screenshot portal failed: {e}")))?
        .response()
        // GNOME answers Esc in its screenshot UI with "other" rather than
        // "cancelled", so any non-success response counts as backing out.
        .map_err(|e| match e {
            ashpd::Error::Response(r) => {
                eprintln!("shotter: the screenshot portal answered {r:?}");
                // Nobody is asked anything without `interactive` but the
                // permission, so a refusal there is that.
                if interactive || r == ashpd::desktop::ResponseError::Cancelled {
                    Failure::Cancelled
                } else {
                    Failure::NotAllowed
                }
            }
            e => Failure::Error(format!("Screenshot portal failed: {e}")),
        })?;

    gio::File::for_uri(response.uri().as_str())
        .path()
        .ok_or_else(|| Failure::Error("The portal returned a URI that is not a local file".into()))
}

/// GNOME's picker: keep the portal's file under our name.
pub async fn take_interactive(parent: Option<&impl IsA<gtk::Native>>) -> Result<Shot, Failure> {
    let source = portal_file(true, parent).await?;
    let path = move_to_screenshots_dir(&source)?;
    let texture = load(&path)?;
    Ok(Shot { path, texture })
}

/// Grab the whole desktop to show it frozen; the portal's file is only an
/// intermediate, so it is removed once loaded.
pub async fn frozen_desktop() -> Result<gdk::Texture, Failure> {
    let source = portal_file(false, None::<&gtk::Window>).await?;
    let texture = load(&source);
    let _ = std::fs::remove_file(&source);
    Ok(texture?)
}

/// Take a screenshot only so that GNOME, while `parent` is in front, asks
/// whether Shotter may take screenshots without asking, as Full Screen,
/// Quick Area and the shortcuts do. The picture is thrown away.
pub async fn ask_permission(parent: &impl IsA<gtk::Native>) -> Result<(), Failure> {
    let file = portal_file(false, Some(parent)).await?;
    let _ = std::fs::remove_file(file);
    Ok(())
}

pub fn load(path: &Path) -> Result<gdk::Texture, String> {
    gdk::Texture::from_filename(path).map_err(|e| format!("Could not load the image: {e}"))
}

/// Copy a sub-rectangle of `texture` into a new texture.
pub fn crop(texture: &gdk::Texture, rect: PixelRect) -> gdk::Texture {
    let x = rect.x.clamp(0, texture.width() - 1);
    let y = rect.y.clamp(0, texture.height() - 1);
    let w = rect.width.clamp(1, texture.width() - x);
    let h = rect.height.clamp(1, texture.height() - y);

    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8);
    let (bytes, stride) = downloader.download_bytes();

    let row_len = w as usize * 4;
    let mut out = Vec::with_capacity(row_len * h as usize);
    for row in y..y + h {
        let start = row as usize * stride + x as usize * 4;
        out.extend_from_slice(&bytes[start..start + row_len]);
    }
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(out), row_len).upcast()
}

/// Write `texture` as a PNG in the screenshots folder.
pub fn save_texture(texture: &gdk::Texture) -> Result<Shot, String> {
    let path = target_path()?;
    texture
        .save_to_png(&path)
        .map_err(|e| format!("Could not save to {}: {e}", path.display()))?;
    Ok(Shot { path, texture: texture.clone() })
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
