//! Sharing a capture as a link.
//!
//! Catbox (catbox.moe) keeps an anonymous upload until it goes two years
//! without a view, and takes files up to 200 MB. Litterbox, from the same
//! people, takes up to 1 GB but deletes after three days, so it is offered
//! only for files too big for Catbox. Both answer with the plain URL of the
//! file. Anyone with a link can open it, and anonymous uploads cannot be
//! deleted, which the README says.
//!
//! The upload runs on a thread with a blocking HTTP client; progress comes
//! back to the main loop over a channel.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use adw::prelude::*;
use futures_channel::mpsc;
use futures_util::StreamExt;
use gtk::{gio, glib};

use crate::clipboard;

const MB: u64 = 1000 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    Catbox,
    Litterbox,
}

impl Host {
    /// The host that takes a file of `size` bytes, preferring Catbox.
    fn for_size(size: u64) -> Option<Host> {
        [Host::Catbox, Host::Litterbox].into_iter().find(|h| size <= h.limit())
    }

    fn limit(self) -> u64 {
        match self {
            Host::Catbox => 200 * MB,
            Host::Litterbox => 1000 * MB,
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Host::Catbox => "https://catbox.moe/user/api.php",
            Host::Litterbox => "https://litterbox.catbox.moe/resources/internals/api.php",
        }
    }

    /// Form fields sent before the file.
    fn fields(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Host::Catbox => &[("reqtype", "fileupload")],
            Host::Litterbox => &[("reqtype", "fileupload"), ("time", "72h")],
        }
    }

    fn name(self) -> &'static str {
        match self {
            Host::Catbox => "Catbox",
            Host::Litterbox => "Litterbox",
        }
    }
}

enum Failure {
    Cancelled,
    Error(String),
}

enum Event {
    Sent(f64),
    Done(Result<String, Failure>),
}

/// Upload `path`, copy the link, and report through toasts on `toasts`.
/// Returns once the upload is over, whatever the outcome.
pub async fn share(window: &gtk::Window, toasts: &adw::ToastOverlay, path: &Path) {
    let toast = |msg: String| toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) => return toast(format!("Could not read {}: {e}", path.display())),
    };
    let host = match Host::for_size(size) {
        Some(Host::Catbox) => Host::Catbox,
        Some(Host::Litterbox) => {
            if !confirm_short_lived(window, size).await {
                return;
            }
            Host::Litterbox
        }
        None => {
            return toast(format!(
                "Too big to upload: {} (the limit is {})",
                glib::format_size(size),
                glib::format_size(Host::Litterbox.limit())
            ));
        }
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::unbounded();
    {
        let path = path.to_owned();
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let result = send(host, &path, &cancel, &tx);
            let _ = tx.unbounded_send(Event::Done(result));
        });
    }

    let progress = adw::Toast::builder()
        .title(format!("Uploading to {}…", host.name()))
        .button_label("Cancel")
        .use_markup(false)
        .timeout(0)
        .build();
    {
        let cancel = cancel.clone();
        progress.connect_button_clicked(move |_| cancel.store(true, Ordering::Relaxed));
    }
    toasts.add_toast(progress.clone());

    let mut result = Err(Failure::Error("the upload stopped".into()));
    while let Some(event) = rx.next().await {
        match event {
            Event::Sent(frac) => progress.set_title(&format!("Uploading to {}… {:.0}%", host.name(), frac * 100.0)),
            Event::Done(r) => {
                result = r;
                break;
            }
        }
    }
    progress.dismiss();

    match result {
        Ok(link) => {
            eprintln!("shotter: uploaded {} to {link}", path.display());
            clipboard::copy_text(window, &link);
            let title = match host {
                Host::Catbox => "Link copied".to_string(),
                Host::Litterbox => "Link copied. It works for three days".to_string(),
            };
            let done = adw::Toast::builder()
                .title(title)
                .button_label("Open")
                .use_markup(false)
                .timeout(8)
                .build();
            done.connect_button_clicked(move |_| {
                let _ = gio::AppInfo::launch_default_for_uri(&link, None::<&gio::AppLaunchContext>);
            });
            toasts.add_toast(done);
        }
        Err(Failure::Cancelled) => toast("Upload cancelled".into()),
        Err(Failure::Error(e)) => {
            eprintln!("shotter: upload failed: {e}");
            toast(format!("Could not upload: {e}"));
        }
    }
}

async fn confirm_short_lived(window: &gtk::Window, size: u64) -> bool {
    let dialog = adw::AlertDialog::new(
        Some("Upload for Three Days?"),
        Some(&format!(
            "This file is {}, more than Catbox takes ({}). Litterbox takes it, but deletes it after three days.",
            glib::format_size(size),
            glib::format_size(Host::Catbox.limit())
        )),
    );
    dialog.add_responses(&[("cancel", "Cancel"), ("upload", "Upload")]);
    dialog.set_response_appearance("upload", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("upload"));
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(window)).await == "upload"
}

/// Runs on the upload thread.
fn send(host: Host, path: &Path, cancel: &Arc<AtomicBool>, tx: &mpsc::UnboundedSender<Event>) -> Result<String, Failure> {
    let error = |e: &dyn std::fmt::Display| Failure::Error(e.to_string());
    let file = File::open(path).map_err(|e| error(&e))?;
    let size = file.metadata().map_err(|e| error(&e))?.len();
    let boundary = boundary();
    let (head, tail) = envelope(host, &boundary, &upload_name(path));
    let total = head.len() as u64 + size + tail.len() as u64;
    let body = io::Cursor::new(head.into_bytes()).chain(file).chain(io::Cursor::new(tail.into_bytes()));
    let mut reader = Counted { inner: body, sent: 0, total, reported: 0, cancel: cancel.clone(), tx: tx.clone() };

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("Shotter/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .build()
        .into();
    let sent = agent
        .post(host.endpoint())
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .header("Content-Length", total.to_string())
        .send(ureq::SendBody::from_reader(&mut reader));
    if cancel.load(Ordering::Relaxed) {
        return Err(Failure::Cancelled);
    }
    let text = sent
        .map_err(|e| error(&format!("{}: {e}", host.name())))?
        .body_mut()
        .read_to_string()
        .map_err(|e| error(&e))?;
    link_from(&text).ok_or_else(|| {
        let reply: String = text.trim().chars().take(120).collect();
        Failure::Error(format!("{} answered “{reply}”", host.name()))
    })
}

/// The multipart body before and after the file's bytes.
fn envelope(host: Host, boundary: &str, filename: &str) -> (String, String) {
    let mut head = String::new();
    for (name, value) in host.fields() {
        head += &format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n");
    }
    head += &format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"fileToUpload\"; filename=\"{filename}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    );
    (head, format!("\r\n--{boundary}--\r\n"))
}

/// The hosts keep only the extension, so the file's own name, which says
/// when it was taken, is not sent.
fn upload_name(path: &Path) -> String {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".into());
    format!("shotter.{ext}")
}

fn boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("----shotter{:x}{:x}", nanos, std::process::id())
}

/// The reply is the link itself; anything else is an error message.
fn link_from(reply: &str) -> Option<String> {
    let link = reply.trim();
    (link.starts_with("https://") && !link.contains(char::is_whitespace)).then(|| link.to_string())
}

/// Reports progress in whole percents, and stops the upload when cancelled.
struct Counted<R> {
    inner: R,
    sent: u64,
    total: u64,
    reported: u64,
    cancel: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Event>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.sent += n as u64;
        let percent = self.sent * 100 / self.total.max(1);
        if percent > self.reported {
            self.reported = percent;
            let _ = self.tx.unbounded_send(Event::Sent(self.sent as f64 / self.total.max(1) as f64));
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_files_go_to_catbox_and_big_ones_to_litterbox() {
        assert_eq!(Host::for_size(5 * MB), Some(Host::Catbox));
        assert_eq!(Host::for_size(200 * MB), Some(Host::Catbox));
        assert_eq!(Host::for_size(200 * MB + 1), Some(Host::Litterbox));
        assert_eq!(Host::for_size(1000 * MB + 1), None);
    }

    #[test]
    fn only_the_extension_is_sent() {
        assert_eq!(upload_name(Path::new("/v/Screencast from 2026-12-02 (trimmed).MP4")), "shotter.mp4");
        assert_eq!(upload_name(Path::new("/p/shot.png")), "shotter.png");
        assert_eq!(upload_name(Path::new("/p/noext")), "shotter.bin");
    }

    #[test]
    fn envelope_wraps_the_file_part() {
        let (head, tail) = envelope(Host::Litterbox, "B", "shotter.mp4");
        assert!(head.starts_with("--B\r\nContent-Disposition: form-data; name=\"reqtype\"\r\n\r\nfileupload\r\n"));
        assert!(head.contains("name=\"time\"\r\n\r\n72h\r\n"));
        assert!(head.ends_with("filename=\"shotter.mp4\"\r\nContent-Type: application/octet-stream\r\n\r\n"));
        assert_eq!(tail, "\r\n--B--\r\n");
    }

    #[test]
    fn replies_are_told_from_links() {
        assert_eq!(link_from("https://files.catbox.moe/abc123.mp4\n").as_deref(), Some("https://files.catbox.moe/abc123.mp4"));
        assert_eq!(link_from("File too large."), None);
        assert_eq!(link_from(""), None);
    }
}
