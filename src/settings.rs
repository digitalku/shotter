//! Small persistent preferences in `~/.config/shotter/settings.ini`.
//!
//! A key file rather than GSettings: GSettings needs a compiled schema
//! installed system-wide, which a `cargo run` build does not have.

use std::path::PathBuf;

use gtk::glib;

const GROUP: &str = "shotter";

fn path() -> PathBuf {
    glib::user_config_dir().join("shotter").join("settings.ini")
}

fn load() -> glib::KeyFile {
    let file = glib::KeyFile::new();
    let _ = file.load_from_file(path(), glib::KeyFileFlags::KEEP_COMMENTS);
    file
}

pub fn get(key: &str) -> Option<String> {
    load().string(GROUP, key).ok().map(|s| s.to_string())
}

pub fn set(key: &str, value: &str) {
    let file = load();
    file.set_string(GROUP, key, value);
    let path = path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = file.save_to_file(&path) {
        eprintln!("shotter: could not save settings: {e}");
    }
}
