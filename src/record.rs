//! Screen recording through the xdg-desktop-portal ScreenCast interface.
//!
//! GNOME's portal dialog picks a monitor or window and hands back a PipeWire
//! node plus a connection to it. A separate `gst-launch-1.0` process encodes
//! that stream (the PipeWire fd is passed to it as fd 3), so no GStreamer
//! development packages are needed and an encoder crash cannot take Shotter
//! down with it.
//!
//! Recording goes to Matroska first: it stays playable even if the stream
//! ends abruptly. When it ends, ffmpeg remuxes it to MP4 without
//! re-encoding.
//!
//! When GNOME's "stop sharing" closes the session first, the PipeWire node
//! vanishes and pipewiresrc never delivers the end-of-stream that a SIGINT
//! asks for: gst-launch hangs and has to be killed. So every frame is
//! written to disk as soon as it is encoded (x264 zerolatency, unbuffered
//! filesink, streamable Matroska) and a kill loses next to nothing.

use std::{
    cell::Cell,
    os::fd::{BorrowedFd, OwnedFd},
    path::PathBuf,
    pin::pin,
    time::{Duration, Instant},
};

use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use futures_util::{StreamExt, future};
use gtk::{gio, glib, prelude::*};

use crate::{area::LogicalRect, capture::Failure};

const FPS: u32 = 30;
/// x264 constant-quality level; lower is better quality and bigger files.
const QUALITY: u32 = 20;

pub struct Recording {
    _proxy: Screencast,
    session: Session<Screencast>,
    proc: gio::Subprocess,
    mkv: PathBuf,
    log: PathBuf,
    stamp: String,
    started: Instant,
    finishing: Cell<bool>,
}

fn portal_err(e: ashpd::Error) -> Failure {
    match e {
        // Cancel in GNOME's dialog comes back as a non-success response.
        ashpd::Error::Response(_) => Failure::Cancelled,
        e => Failure::Error(format!("Screen cast portal failed: {e}")),
    }
}

/// Which sound to record alongside the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Audio {
    #[default]
    None,
    /// Whatever plays on the default output (its monitor).
    System,
    /// The default input device.
    Microphone,
    /// Both, mixed into one track.
    Both,
}

impl Audio {
    pub const ALL: [Audio; 4] = [Audio::None, Audio::System, Audio::Microphone, Audio::Both];

    pub fn label(self) -> &'static str {
        match self {
            Audio::None => "No audio",
            Audio::System => "System audio",
            Audio::Microphone => "Microphone",
            Audio::Both => "System + microphone",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Audio::None => "none",
            Audio::System => "system",
            Audio::Microphone => "microphone",
            Audio::Both => "both",
        }
    }

    pub fn from_key(key: &str) -> Audio {
        Audio::ALL.into_iter().find(|a| a.key() == key).unwrap_or_default()
    }

    /// gst-launch fragment feeding the mixer and encoding to AAC into
    /// `mux`, or nothing for `None`.
    fn pipeline(self) -> String {
        const CAPS: &str = "audio/x-raw,rate=48000,channels=2";
        // PipeWire's pulse server understands the special device names.
        let source = |device: &str| {
            format!(
                "pulsesrc device={device} provide-clock=false do-timestamp=true \
                 ! audioconvert ! audioresample ! {CAPS} ! queue ! amix. "
            )
        };
        let sources = match self {
            Audio::None => return String::new(),
            Audio::System => source("@DEFAULT_MONITOR@"),
            Audio::Microphone => source("@DEFAULT_SOURCE@"),
            Audio::Both => source("@DEFAULT_MONITOR@") + &source("@DEFAULT_SOURCE@"),
        };
        // A silent live input keeps the mixer producing audio even while
        // the real sources deliver nothing (an idle output's monitor), so
        // the muxer never sits waiting for audio and holds the video back.
        format!(
            "audiotestsrc is-live=true wave=silence ! {CAPS} ! queue ! amix. {sources}\
             audiomixer name=amix ! audioconvert ! avenc_aac bitrate=160000 ! {QUEUE} ! mux. "
        )
    }
}

/// Generous queue in front of the muxer, so short stalls in one stream
/// never block the other.
const QUEUE: &str = "queue max-size-time=3000000000 max-size-bytes=0 max-size-buffers=0";

/// Pixels trimmed from each side of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Crop {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// Ask GNOME what to record, then start encoding it. With `area` (global
/// logical coordinates) only monitors are offered and the video is cropped
/// to that area; GNOME's choice is remembered so the dialog shows only once.
pub async fn start(area: Option<LogicalRect>, audio: Audio) -> Result<Recording, Failure> {
    let proxy = Screencast::new().await.map_err(portal_err)?;
    let session = proxy.create_session(Default::default()).await.map_err(portal_err)?;

    let modes = proxy.available_cursor_modes().await.unwrap_or(CursorMode::HIDDEN);
    // Seen after GNOME's portal backend crashed and restarted: the portal
    // stays up but offers nothing until it is restarted too.
    if modes.is_empty() {
        return Err(Failure::Error(
            "Screen recording is unavailable: GNOME's screen sharing portal offers nothing. \
             Run “systemctl --user restart xdg-desktop-portal”, or log out and back in."
                .into(),
        ));
    }
    let cursor = if modes.contains(CursorMode::EMBEDDED) { CursorMode::EMBEDDED } else { CursorMode::HIDDEN };
    // GNOME remembers one monitor per restore token, so each monitor keeps
    // its own: an area on another monitor must not reuse the last one's.
    let area_monitor = area.and_then(monitor_of);
    let token = area_monitor.as_ref().and_then(|m| std::fs::read_to_string(token_path(m)).ok());
    let options = SelectSourcesOptions::default()
        .set_cursor_mode(cursor)
        .set_multiple(false);
    let options = if area.is_some() {
        options
            .set_sources(SourceType::MONITOR)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref().map(str::trim))
    } else {
        options.set_sources(SourceType::MONITOR | SourceType::WINDOW).set_persist_mode(PersistMode::DoNot)
    };
    proxy
        .select_sources(&session, options)
        .await
        .map_err(portal_err)?
        .response()
        .map_err(portal_err)?;

    let streams = proxy
        .start(&session, None, Default::default())
        .await
        .map_err(portal_err)?
        .response()
        .map_err(portal_err)?;
    let Some(stream) = streams.streams().first() else {
        let _ = session.close().await;
        return Err(Failure::Error("The portal returned no stream to record".into()));
    };
    let node = stream.pipe_wire_node_id();
    let size = stream.size();
    // The token is for whichever monitor was picked, which may not be the
    // area's; it is kept for that monitor all the same.
    if let Some(t) = streams.restore_token()
        && let Some(m) = stream.position().and_then(|(x, y)| monitor_at(x, y)).or_else(|| area_monitor.clone())
    {
        save_token(&m, t);
    }
    let crop = match area {
        Some(a) => match area_crop(a, stream.position(), size) {
            Some(c) => Some(c),
            None => {
                let _ = session.close().await;
                // A token stored for the area's monitor that brought up
                // another one is no good: the next try asks again.
                let chosen = stream.position().and_then(|(x, y)| monitor_at(x, y));
                if let Some(m) = &area_monitor
                    && chosen.as_ref() != Some(m)
                {
                    let _ = std::fs::remove_file(token_path(m));
                }
                let name = area_monitor.as_ref().map(monitor_name).unwrap_or_else(|| "that monitor".into());
                return Err(Failure::Error(format!(
                    "The area is on {name}, but another monitor was chosen for recording. Try again and pick {name}."
                )));
            }
        },
        None => odd_size_crop(size),
    };
    let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await.map_err(portal_err)?;

    let stamp = timestamp();
    let dir = glib::user_cache_dir().join("shotter");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let mkv = dir.join(format!("recording {stamp}.mkv"));
    let log = dir.join(format!("recording {stamp}.log"));

    match spawn_encoder(fd, node, crop, audio, &mkv, &log) {
        Ok(proc) => {
            eprintln!("shotter: recording node {node} size {size:?} crop {crop:?} audio {audio:?} to {}", mkv.display());
            Ok(Recording {
                _proxy: proxy,
                session,
                proc,
                mkv,
                log,
                stamp,
                started: Instant::now(),
                finishing: Cell::new(false),
            })
        }
        Err(e) => {
            let _ = session.close().await;
            Err(Failure::Error(format!("Could not start the encoder: {e}")))
        }
    }
}

/// x264 needs even dimensions in 4:2:0; trim the odd row/column a window
/// cast can have.
fn odd_size_crop(size: Option<(i32, i32)>) -> Option<Crop> {
    match size {
        Some((w, h)) if w % 2 == 1 || h % 2 == 1 => Some(Crop { right: w % 2, bottom: h % 2, ..Crop::default() }),
        _ => None,
    }
}

/// Crop that keeps `area` out of a monitor stream at `position` with
/// logical `size`. The stream's buffers are in device pixels, so logical
/// values are multiplied by the monitor's (possibly fractional) scale.
/// `None` when the area is not on that monitor.
fn area_crop(area: LogicalRect, position: Option<(i32, i32)>, size: Option<(i32, i32)>) -> Option<Crop> {
    let (px, py) = position.unwrap_or((0, 0));
    let monitor = monitor_at(px, py);
    let (mw, mh) = size
        .or_else(|| monitor.as_ref().map(|m| (m.geometry().width(), m.geometry().height())))?;
    let scale = monitor.map(|m| m.scale()).unwrap_or(1.0);
    crop_for(area, (px as f64, py as f64), (mw as f64, mh as f64), scale)
}

fn monitors() -> Vec<gtk::gdk::Monitor> {
    let Some(display) = gtk::gdk::Display::default() else { return Vec::new() };
    let monitors = display.monitors();
    (0..monitors.n_items()).filter_map(|i| monitors.item(i).and_downcast::<gtk::gdk::Monitor>()).collect()
}

fn monitor_at(x: i32, y: i32) -> Option<gtk::gdk::Monitor> {
    monitors().into_iter().find(|m| m.geometry().x() == x && m.geometry().y() == y)
}

fn crop_for(area: LogicalRect, pos: (f64, f64), size: (f64, f64), scale: f64) -> Option<Crop> {
    let x0 = (area.x - pos.0).max(0.0);
    let y0 = (area.y - pos.1).max(0.0);
    let x1 = (area.x + area.w - pos.0).min(size.0);
    let y1 = (area.y + area.h - pos.1).min(size.1);
    if x1 - x0 < 2.0 || y1 - y0 < 2.0 {
        return None;
    }
    let (bw, bh) = ((size.0 * scale).round() as i32, (size.1 * scale).round() as i32);
    let even = |v: i32| v - v % 2;
    let left = even((x0 * scale).round() as i32);
    let top = even((y0 * scale).round() as i32);
    let w = even(((x1 * scale).round() as i32 - left).min(bw - left)).max(2);
    let h = even(((y1 * scale).round() as i32 - top).min(bh - top)).max(2);
    Some(Crop { left, top, right: bw - left - w, bottom: bh - top - h })
}

/// The monitor holding the middle of `area` (global logical coordinates).
fn monitor_of(area: LogicalRect) -> Option<gtk::gdk::Monitor> {
    let (cx, cy) = (area.x + area.w / 2.0, area.y + area.h / 2.0);
    monitors().into_iter().find(|m| {
        let g = m.geometry();
        cx >= g.x() as f64 && cy >= g.y() as f64 && cx < (g.x() + g.width()) as f64 && cy < (g.y() + g.height()) as f64
    })
}

/// The name GNOME's sharing dialog shows for a monitor, as far as GTK knows it.
fn monitor_name(m: &gtk::gdk::Monitor) -> String {
    m.description()
        .or_else(|| m.connector())
        .map(|n| format!("“{n}”"))
        .unwrap_or_else(|| "that monitor".into())
}

/// One restore token per monitor, named after its connector (`DP-1`), or its
/// position when GTK doesn't know the connector.
fn token_path(m: &gtk::gdk::Monitor) -> PathBuf {
    let g = m.geometry();
    let key = m
        .connector()
        .map(|c| c.replace(['/', '\\'], "_"))
        .filter(|c| !c.is_empty() && !c.starts_with('.'))
        .unwrap_or_else(|| format!("{}x{}", g.x(), g.y()));
    glib::user_config_dir().join("shotter").join("screencast-restore-tokens").join(key)
}

/// Restore tokens are single-use; every session hands out the next one.
fn save_token(m: &gtk::gdk::Monitor, token: &str) {
    let path = token_path(m);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, token);
    // The single token of earlier versions, for whichever monitor it was.
    let _ = std::fs::remove_file(glib::user_config_dir().join("shotter").join("screencast-restore-token"));
}

/// The gst-launch description for one recording.
fn pipeline_text(node: u32, crop: Option<Crop>, audio: Audio, mkv: &std::path::Path) -> String {
    let crop = match crop {
        Some(Crop { left, top, right, bottom }) => {
            format!("videocrop left={left} top={top} right={right} bottom={bottom} ! ")
        }
        None => String::new(),
    };
    format!(
        // keepalive-time resends the last frame while the screen is still,
        // so videorate can produce a constant frame rate.
        "pipewiresrc fd=3 path={node} do-timestamp=true keepalive-time=1000 always-copy=true \
         ! videorate ! video/x-raw,framerate={FPS}/1 \
         ! videoconvert ! {crop}video/x-raw,format=I420 \
         ! x264enc speed-preset=veryfast tune=zerolatency pass=qual quantizer={QUALITY} key-int-max={} threads=0 \
         ! {QUEUE} ! mux. \
         {}matroskamux name=mux streamable=true ! filesink buffer-mode=unbuffered location=\"{}\"",
        FPS * 2,
        audio.pipeline(),
        mkv.display()
    )
}

fn spawn_encoder(
    fd: OwnedFd,
    node: u32,
    crop: Option<Crop>,
    audio: Audio,
    mkv: &std::path::Path,
    log: &std::path::Path,
) -> Result<gio::Subprocess, glib::Error> {
    let pipeline = pipeline_text(node, crop, audio, mkv);
    // -e turns SIGINT into an end-of-stream, so the file is closed properly.
    let mut argv: Vec<String> = vec!["gst-launch-1.0".into(), "-e".into()];
    argv.extend(shell_words(&pipeline));

    let launcher = gio::SubprocessLauncher::new(gio::SubprocessFlags::NONE);
    launcher.set_stdout_file_path(Some(log));
    launcher.set_stderr_file_path(Some(log));
    // SAFETY: fd 3 is only named as the target number in the child.
    launcher.take_fd(fd, unsafe { BorrowedFd::borrow_raw(3) });
    let argv: Vec<&std::ffi::OsStr> = argv.iter().map(|s| s.as_ref()).collect();
    launcher.spawn(&argv)
}

/// Split a gst-launch description into argv, keeping quoted paths whole.
fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn timestamp() -> String {
    glib::DateTime::now_local()
        .and_then(|d| d.format("%Y-%m-%d %H.%M.%S"))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "recording".into())
}

impl Recording {
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Resolves when the recording ends without us asking: GNOME's
    /// "stop sharing" closed the session, or the encoder exited.
    pub async fn ended(&self) {
        let closed = async {
            match self.session.receive_closed().await {
                Ok(mut signals) => {
                    signals.next().await;
                }
                Err(_) => future::pending::<()>().await,
            }
        };
        let exited = async {
            let _ = self.proc.wait_future().await;
        };
        future::select(pin!(closed), pin!(exited)).await;
    }

    /// Stop encoding, close the session and produce the final MP4.
    /// Returns `None` when another caller is already finishing.
    pub async fn finish(&self) -> Option<Result<PathBuf, String>> {
        if self.finishing.replace(true) {
            return None;
        }
        // SIGINT → end-of-stream (thanks to -e); does nothing if it exited.
        self.proc.send_signal(2);
        let exit = pin!(self.proc.wait_future());
        // A healthy stream drains in well under a second; a vanished one
        // never does (see the module docs), so don't wait long.
        let deadline = pin!(glib::timeout_future(Duration::from_secs(2)));
        let timed_out = matches!(future::select(exit, deadline).await, future::Either::Right(_));
        if timed_out {
            eprintln!("shotter: encoder did not stop (stream already gone), killing it");
            self.proc.force_exit();
        }
        let _ = self.session.close().await;
        Some(self.to_mp4().await)
    }

    async fn to_mp4(&self) -> Result<PathBuf, String> {
        let size = std::fs::metadata(&self.mkv).map(|m| m.len()).unwrap_or(0);
        if size == 0 {
            let log = std::fs::read_to_string(&self.log).unwrap_or_default();
            let tail: Vec<&str> = log.lines().rev().take(6).collect();
            eprintln!("shotter: encoder log:\n{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
            return Err("Recording failed: no video was written".into());
        }
        let dir = screencasts_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        let mp4 = unique(dir.join(format!("Shotter {}.mp4", self.stamp)));

        let remux = gio::Subprocess::newv(
            &[
                "ffmpeg".as_ref(),
                "-v".as_ref(),
                "error".as_ref(),
                "-i".as_ref(),
                self.mkv.as_os_str(),
                "-c".as_ref(),
                "copy".as_ref(),
                "-movflags".as_ref(),
                "+faststart".as_ref(),
                mp4.as_os_str(),
            ],
            gio::SubprocessFlags::STDERR_SILENCE,
        );
        let remuxed = match remux {
            Ok(p) => p.wait_check_future().await.is_ok(),
            Err(_) => false,
        };
        if remuxed {
            let _ = std::fs::remove_file(&self.mkv);
            let _ = std::fs::remove_file(&self.log);
            Ok(mp4)
        } else {
            // Keep the recording rather than lose it: hand over the MKV.
            let mkv = unique(dir.join(format!("Shotter {}.mkv", self.stamp)));
            if std::fs::rename(&self.mkv, &mkv).is_err() {
                std::fs::copy(&self.mkv, &mkv).map_err(|e| format!("Could not save the recording: {e}"))?;
            }
            eprintln!("shotter: MP4 conversion failed, kept {}", mkv.display());
            Ok(mkv)
        }
    }
}

/// `~/Videos/Screencasts`, where recordings are saved.
pub(crate) fn screencasts_dir() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Videos).unwrap_or_else(glib::home_dir).join("Screencasts")
}

pub(crate) fn unique(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    (2..).map(|n| path.with_file_name(format!("{stem} ({n}).{ext}"))).find(|p| !p.exists()).expect("a free name")
}

#[cfg(test)]
mod tests {
    use super::{Audio, Crop, LogicalRect, crop_for, shell_words};

    #[test]
    fn crop_scales_to_device_pixels_and_stays_even() {
        // 2x monitor at (0,0), 1440x900 logical → 2880x1800 buffer.
        let area = LogicalRect { x: 100.0, y: 50.0, w: 300.5, h: 200.0 };
        let c = crop_for(area, (0.0, 0.0), (1440.0, 900.0), 2.0).unwrap();
        assert_eq!(c, Crop { left: 200, top: 100, right: 2880 - 200 - 600, bottom: 1800 - 100 - 400 });
    }

    #[test]
    fn crop_is_relative_to_the_monitor_and_clipped() {
        // Second monitor to the right; the area hangs off its right edge.
        let area = LogicalRect { x: 2500.0, y: 10.0, w: 200.0, h: 101.0 };
        let c = crop_for(area, (1920.0, 0.0), (640.0, 480.0), 1.0).unwrap();
        assert_eq!(c, Crop { left: 580, top: 10, right: 0, bottom: 480 - 10 - 100 });
        let off = LogicalRect { x: 10.0, y: 10.0, w: 50.0, h: 50.0 };
        assert!(crop_for(off, (1920.0, 0.0), (640.0, 480.0), 1.0).is_none());
    }

    /// Print the description for a manual gst-launch check:
    /// `cargo test print_pipeline -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_pipeline() {
        let crop = Some(Crop { left: 2, top: 2, right: 0, bottom: 0 });
        println!("{}", super::pipeline_text(0, crop, Audio::Both, std::path::Path::new("/tmp/x y.mkv")));
    }

    #[test]
    fn audio_keys_round_trip() {
        for a in Audio::ALL {
            assert_eq!(Audio::from_key(a.key()), a);
        }
        assert_eq!(Audio::from_key("bogus"), Audio::None);
        assert!(Audio::None.pipeline().is_empty());
        assert_eq!(Audio::Both.pipeline().matches("pulsesrc").count(), 2);
    }

    #[test]
    fn shell_words_keeps_quoted_paths() {
        assert_eq!(
            shell_words("a ! filesink location=\"/x/rec 1.mkv\""),
            vec!["a", "!", "filesink", "location=/x/rec 1.mkv"]
        );
    }
}
