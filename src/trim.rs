//! Trim a video: play it, choose the part to keep with two handles on a
//! timeline, and save that part as a new MP4 next to the original.
//!
//! Playback is GTK's own media stream (GStreamer underneath). Saving
//! re-encodes with ffmpeg, so the cut lands on the exact frame instead of the
//! nearest keyframe, and the result is usually smaller than the recording,
//! which was encoded for speed.

use std::{
    cell::RefCell,
    ffi::OsString,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::record;

/// Media timestamps are in microseconds.
const SECOND: i64 = 1_000_000;
/// The kept part never gets shorter than this.
const MIN_LENGTH: i64 = SECOND / 10;
/// Horizontal room at both ends of the timeline for the handles.
const PAD: f64 = 14.0;
const HANDLE_W: f64 = 10.0;
/// How close (in pixels) a press must be to a handle to grab it.
const GRAB_DISTANCE: f64 = 12.0;
/// GNOME's default accent blue.
const ACCENT: (f64, f64, f64) = (0.208, 0.518, 0.894);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    Start,
    End,
    Playhead,
}

#[derive(Default)]
struct State {
    duration: i64,
    start: i64,
    end: i64,
    grab: Option<Grab>,
    /// Distance from the press to the edge it moves, so a handle does not
    /// jump when grabbed off-centre.
    grab_offset: f64,
    export: Option<gio::Subprocess>,
    uploading: bool,
    closing: bool,
    test: Option<String>,
}

impl State {
    fn is_cut(&self) -> bool {
        self.duration > 0 && (self.start > 0 || self.end < self.duration)
    }
}

/// What comes after the kept part is saved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    Stop,
    Upload,
    Copy,
}

struct Trim {
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    media: gtk::MediaFile,
    timeline: gtk::DrawingArea,
    play_btn: gtk::Button,
    position: gtk::Label,
    selection: gtk::Label,
    progress: gtk::ProgressBar,
    save: gio::SimpleAction,
    save_as: gio::SimpleAction,
    upload: gio::SimpleAction,
    copy: gio::SimpleAction,
    source: PathBuf,
    state: RefCell<State>,
}

pub fn open(app: &adw::Application, path: PathBuf) {
    install_css();
    app.set_accels_for_action("win.save", &["<Control>s"]);
    app.set_accels_for_action("win.save-as", &["<Control><Shift>s"]);
    app.set_accels_for_action("win.upload", &["<Control>u"]);
    app.set_accels_for_action("win.copy", &["<Control>c"]);

    let media = gtk::MediaFile::for_filename(&path);
    let video = gtk::Picture::builder()
        .paintable(&media)
        .content_fit(gtk::ContentFit::Contain)
        .hexpand(true)
        .vexpand(true)
        .css_classes(["trim-video"])
        .build();

    let timeline = gtk::DrawingArea::builder().content_height(56).hexpand(true).build();
    let play_btn = gtk::Button::builder()
        .icon_name("media-playback-start-symbolic")
        .tooltip_text("Play the kept part (Space)")
        .action_name("win.play")
        .css_classes(["circular"])
        .valign(gtk::Align::Center)
        .build();
    let position = gtk::Label::builder().css_classes(["numeric"]).build();
    let selection = gtk::Label::builder()
        .css_classes(["dim-label", "numeric"])
        .hexpand(true)
        .xalign(1.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    let start_btn = gtk::Button::builder()
        .label("Set Start")
        .tooltip_text("Keep from the current position (I)")
        .action_name("win.set-start")
        .build();
    let end_btn = gtk::Button::builder()
        .label("Set End")
        .tooltip_text("Keep up to the current position (O)")
        .action_name("win.set-end")
        .build();
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    controls.append(&play_btn);
    controls.append(&position);
    controls.append(&selection);
    controls.append(&start_btn);
    controls.append(&end_btn);
    let progress = gtk::ProgressBar::builder().show_text(true).visible(false).build();

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_start(12)
        .margin_end(12)
        .margin_top(8)
        .margin_bottom(12)
        .build();
    body.append(&timeline);
    body.append(&controls);
    body.append(&progress);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&video);
    content.append(&body);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&content));

    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Trim Video", &name)));
    let save_btn = gtk::Button::builder()
        .label("Save")
        .tooltip_text("Save the kept part as a new video next to this one (Ctrl+S)")
        .action_name("win.save")
        .css_classes(["suggested-action"])
        .build();
    let save_as_btn = gtk::Button::builder()
        .icon_name("com.digitalku.shotter.save-as-symbolic")
        .tooltip_text("Save As… (Ctrl+Shift+S)")
        .action_name("win.save-as")
        .build();
    let upload_btn = gtk::Button::builder()
        .icon_name("com.digitalku.shotter.upload-symbolic")
        .tooltip_text("Upload and copy the link (Ctrl+U)")
        .action_name("win.upload")
        .build();
    let copy_btn = gtk::Button::builder()
        .label("Copy")
        .tooltip_text("Copy the video, to paste into Files or a chat (Ctrl+C)")
        .action_name("win.copy")
        .build();
    header.pack_end(&save_btn);
    header.pack_end(&save_as_btn);
    header.pack_end(&copy_btn);
    header.pack_end(&upload_btn);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&toasts));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(format!("Trim {name}"))
        .default_width(960)
        .default_height(680)
        .content(&view)
        .build();

    let trim = Rc::new(Trim {
        window: window.clone(),
        toasts,
        media,
        timeline,
        play_btn,
        position,
        selection,
        progress,
        save: gio::SimpleAction::new("save", None),
        save_as: gio::SimpleAction::new("save-as", None),
        upload: gio::SimpleAction::new("upload", None),
        copy: gio::SimpleAction::new("copy", None),
        source: path,
        state: RefCell::new(State {
            test: std::env::var("SHOTTER_TEST_TRIM").ok().filter(|s| !s.is_empty()),
            ..State::default()
        }),
    });

    // The window owns the trimmer; everything else holds a weak reference.
    let keep = RefCell::new(Some(trim.clone()));
    window.connect_destroy(move |_| drop(keep.take()));

    trim.connect_actions();
    trim.connect_media();
    trim.connect_timeline();
    trim.connect_keys();
    trim.connect_close();
    trim.refresh();

    crate::add_document(app, &window);
    window.present();
}

impl Trim {
    // ----- setup -------------------------------------------------------

    fn connect_actions(self: &Rc<Self>) {
        let add = |action: &gio::SimpleAction, f: fn(&Rc<Trim>)| {
            let w = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(t) = w.upgrade() {
                    f(&t);
                }
            });
            self.window.add_action(action);
        };
        add(&gio::SimpleAction::new("play", None), |t| t.toggle_play());
        add(&gio::SimpleAction::new("set-start", None), |t| t.set_start(t.media.timestamp()));
        add(&gio::SimpleAction::new("set-end", None), |t| t.set_end(t.media.timestamp()));
        add(&self.save, |t| {
            let out = record::unique(default_output(&t.source));
            t.export_to(out, Then::Stop);
        });
        add(&self.save_as, |t| t.save_as());
        // Upload and Copy take what is kept, after saving it like Save does,
        // or the whole video when nothing is cut.
        add(&self.upload, |t| t.kept_then(Then::Upload));
        add(&self.copy, |t| t.kept_then(Then::Copy));
    }

    fn connect_media(self: &Rc<Self>) {
        let media = &self.media;
        let w = weak(self);
        media.connect_duration_notify(move |m| {
            let Some(t) = w.upgrade() else { return };
            let duration = m.duration();
            if duration <= 0 {
                return;
            }
            let test = {
                let mut st = t.state.borrow_mut();
                let first = st.duration == 0;
                st.duration = duration;
                if first || st.end > duration {
                    st.end = duration;
                }
                st.start = st.start.min(st.end - MIN_LENGTH).max(0);
                st.test.take()
            };
            t.refresh();
            if let Some(spec) = test {
                t.test_hook(&spec);
            }
        });

        let w = weak(self);
        media.connect_timestamp_notify(move |m| {
            let Some(t) = w.upgrade() else { return };
            let (end, duration, dragging) = {
                let st = t.state.borrow();
                (st.end, st.duration, st.grab.is_some())
            };
            // Playback covers only the kept part.
            if m.is_playing() && !dragging && end < duration && m.timestamp() >= end {
                m.pause();
            }
            t.refresh_position();
        });

        let w = weak(self);
        media.connect_playing_notify(move |m| {
            if let Some(t) = w.upgrade() {
                let icon = if m.is_playing() { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" };
                t.play_btn.set_icon_name(icon);
            }
        });

        let w = weak(self);
        media.connect_error_notify(move |m| {
            if let (Some(t), Some(e)) = (w.upgrade(), m.error()) {
                eprintln!("shotter: cannot play {}: {e}", t.source.display());
                t.toast(&format!("Cannot play this video: {e}"));
            }
        });
    }

    fn connect_timeline(self: &Rc<Self>) {
        let w = weak(self);
        self.timeline.set_draw_func(move |area, cr, width, height| {
            if let Some(t) = w.upgrade() {
                t.draw(area, cr, width as f64, height as f64);
            }
        });

        let drag = gtk::GestureDrag::new();
        let w = weak(self);
        drag.connect_drag_begin(move |_, x, _| {
            if let Some(t) = w.upgrade() {
                t.drag_begin(x);
            }
        });
        let w = weak(self);
        drag.connect_drag_update(move |g, dx, _| {
            if let (Some(t), Some((x, _))) = (w.upgrade(), g.start_point()) {
                t.drag_to(x + dx);
            }
        });
        let w = weak(self);
        drag.connect_drag_end(move |g, dx, _| {
            if let (Some(t), Some((x, _))) = (w.upgrade(), g.start_point()) {
                t.drag_to(x + dx);
                t.state.borrow_mut().grab = None;
                t.refresh();
            }
        });
        self.timeline.add_controller(drag);

        let motion = gtk::EventControllerMotion::new();
        let w = weak(self);
        motion.connect_motion(move |_, x, _| {
            if let Some(t) = w.upgrade() {
                let over_handle = t.state.borrow().grab.is_some_and(|g| g != Grab::Playhead)
                    || matches!(t.target_at(x), (Grab::Start | Grab::End, _));
                t.timeline.set_cursor_from_name(Some(if over_handle { "ew-resize" } else { "default" }));
            }
        });
        self.timeline.add_controller(motion);
    }

    fn connect_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        // Capture phase: Space must not press whichever button has focus.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let w = weak(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(t) = w.upgrade() else { return glib::Propagation::Proceed };
            if mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK) {
                return glib::Propagation::Proceed;
            }
            let step = if mods.contains(gdk::ModifierType::SHIFT_MASK) { SECOND / 10 } else { SECOND };
            let now = t.media.timestamp();
            let (start, end) = {
                let st = t.state.borrow();
                (st.start, st.end)
            };
            match key {
                gdk::Key::space => t.toggle_play(),
                gdk::Key::i | gdk::Key::I | gdk::Key::bracketleft => t.set_start(now),
                gdk::Key::o | gdk::Key::O | gdk::Key::bracketright => t.set_end(now),
                gdk::Key::Left => t.seek(now - step),
                gdk::Key::Right => t.seek(now + step),
                gdk::Key::Home => t.seek(start),
                gdk::Key::End => t.seek(end),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.window.add_controller(keys);
    }

    fn connect_close(self: &Rc<Self>) {
        let w = weak(self);
        self.window.connect_close_request(move |_| {
            if let Some(t) = w.upgrade() {
                t.media.pause();
                let mut st = t.state.borrow_mut();
                st.closing = true;
                if let Some(p) = &st.export {
                    p.force_exit();
                }
            }
            glib::Propagation::Proceed
        });
    }

    // ----- playback ----------------------------------------------------

    fn seek(&self, t: i64) {
        let duration = self.state.borrow().duration;
        if duration <= 0 {
            return;
        }
        // The very end is past the last frame; stay one frame before it.
        self.media.seek(t.clamp(0, (duration - SECOND / 30).max(0)));
    }

    fn toggle_play(&self) {
        if self.media.is_playing() {
            self.media.pause();
            return;
        }
        let (start, end) = {
            let st = self.state.borrow();
            (st.start, st.end)
        };
        let now = self.media.timestamp();
        if now < start || now >= end - SECOND / 30 || self.media.is_ended() {
            self.seek(start);
        }
        self.media.play();
    }

    fn set_start(&self, t: i64) {
        {
            let mut st = self.state.borrow_mut();
            if st.duration == 0 {
                return;
            }
            if t > st.end - MIN_LENGTH {
                st.end = st.duration;
            }
            st.start = t.clamp(0, (st.end - MIN_LENGTH).max(0));
        }
        self.refresh();
    }

    fn set_end(&self, t: i64) {
        {
            let mut st = self.state.borrow_mut();
            if st.duration == 0 {
                return;
            }
            if t < st.start + MIN_LENGTH {
                st.start = 0;
            }
            st.end = t.clamp(st.start + MIN_LENGTH, st.duration);
        }
        self.refresh();
    }

    // ----- timeline ----------------------------------------------------

    fn x_of(&self, t: i64, duration: i64) -> f64 {
        let width = self.timeline.width() as f64;
        PAD + (width - 2.0 * PAD).max(1.0) * t as f64 / duration.max(1) as f64
    }

    fn t_of(&self, x: f64) -> i64 {
        let width = self.timeline.width() as f64;
        let duration = self.state.borrow().duration;
        let frac = ((x - PAD) / (width - 2.0 * PAD).max(1.0)).clamp(0.0, 1.0);
        (frac * duration as f64).round() as i64
    }

    /// What a press at `x` grabs, and the offset from `x` to the edge it moves.
    fn target_at(&self, x: f64) -> (Grab, f64) {
        let st = self.state.borrow();
        if st.duration == 0 {
            return (Grab::Playhead, 0.0);
        }
        let sx = self.x_of(st.start, st.duration);
        let ex = self.x_of(st.end, st.duration);
        // Handles sit just outside the kept part.
        let ds = (x - (sx - HANDLE_W / 2.0)).abs();
        let de = (x - (ex + HANDLE_W / 2.0)).abs();
        if ds.min(de) <= GRAB_DISTANCE {
            // When the handles touch, pick by side of the gap.
            if de < ds || (de == ds && x > ex) { (Grab::End, ex - x) } else { (Grab::Start, sx - x) }
        } else {
            (Grab::Playhead, 0.0)
        }
    }

    fn drag_begin(&self, x: f64) {
        let (grab, offset) = self.target_at(x);
        {
            let mut st = self.state.borrow_mut();
            st.grab = Some(grab);
            st.grab_offset = offset;
        }
        if grab != Grab::Playhead {
            self.media.pause();
        }
        self.drag_to(x);
    }

    fn drag_to(&self, x: f64) {
        let Some(grab) = self.state.borrow().grab else { return };
        let t = self.t_of(x + self.state.borrow().grab_offset);
        let shown = {
            let mut st = self.state.borrow_mut();
            match grab {
                Grab::Start => {
                    st.start = t.clamp(0, (st.end - MIN_LENGTH).max(0));
                    st.start
                }
                Grab::End => {
                    st.end = t.clamp(st.start + MIN_LENGTH, st.duration);
                    st.end
                }
                Grab::Playhead => t,
            }
        };
        // Show the frame under the handle while it moves.
        self.seek(shown);
        self.refresh();
    }

    fn draw(&self, area: &gtk::DrawingArea, cr: &gtk::cairo::Context, width: f64, height: f64) {
        let fg = area.color();
        let (r, g, b) = (fg.red() as f64, fg.green() as f64, fg.blue() as f64);
        let (top, bottom) = (10.0, height - 10.0);

        rounded_rect(cr, PAD, top, width - 2.0 * PAD, bottom - top, 6.0);
        cr.set_source_rgba(r, g, b, 0.12);
        let _ = cr.fill();

        let st = self.state.borrow();
        if st.duration == 0 {
            return;
        }
        let sx = self.x_of(st.start, st.duration);
        let ex = self.x_of(st.end, st.duration);
        let (ar, ag, ab) = ACCENT;

        // The kept part.
        cr.rectangle(sx, top, ex - sx, bottom - top);
        cr.set_source_rgba(ar, ag, ab, 0.28);
        let _ = cr.fill();
        cr.set_source_rgb(ar, ag, ab);
        cr.set_line_width(3.0);
        cr.move_to(sx, top + 1.5);
        cr.line_to(ex, top + 1.5);
        cr.move_to(sx, bottom - 1.5);
        cr.line_to(ex, bottom - 1.5);
        let _ = cr.stroke();

        // Handles, with a grip line.
        for hx in [sx - HANDLE_W, ex] {
            rounded_rect(cr, hx, top, HANDLE_W, bottom - top, 4.0);
            cr.set_source_rgb(ar, ag, ab);
            let _ = cr.fill();
            let mid = hx + HANDLE_W / 2.0;
            let half = ((bottom - top) / 2.0 - 8.0).max(4.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            cr.set_line_width(2.0);
            cr.move_to(mid, (top + bottom) / 2.0 - half);
            cr.line_to(mid, (top + bottom) / 2.0 + half);
            let _ = cr.stroke();
        }

        // Playhead.
        let px = self.x_of(self.media.timestamp().min(st.duration), st.duration);
        cr.set_source_rgb(r, g, b);
        cr.set_line_width(2.0);
        cr.set_line_cap(gtk::cairo::LineCap::Round);
        cr.move_to(px, 3.0);
        cr.line_to(px, height - 3.0);
        let _ = cr.stroke();
        cr.arc(px, 4.0, 4.0, 0.0, std::f64::consts::TAU);
        let _ = cr.fill();
    }

    // ----- status ------------------------------------------------------

    fn refresh_position(&self) {
        let duration = self.state.borrow().duration;
        self.position
            .set_label(&format!("{} / {}", format_time(self.media.timestamp()), format_time(duration)));
        self.timeline.queue_draw();
    }

    fn refresh(&self) {
        let st = self.state.borrow();
        let text = if st.is_cut() {
            format!(
                "Keep {} – {} ({})",
                format_time(st.start),
                format_time(st.end),
                format_time(st.end - st.start)
            )
        } else {
            "Drag the handles to choose the part to keep".into()
        };
        self.selection.set_label(&text);
        let can_save = st.is_cut() && st.export.is_none();
        self.save.set_enabled(can_save);
        self.save_as.set_enabled(can_save);
        self.upload.set_enabled(st.duration > 0 && st.export.is_none() && !st.uploading);
        self.copy.set_enabled(st.duration > 0 && st.export.is_none());
        drop(st);
        self.refresh_position();
    }

    fn toast(&self, msg: &str) {
        self.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).build());
    }

    // ----- saving ------------------------------------------------------

    fn save_as(self: &Rc<Self>) {
        let t = self.clone();
        glib::spawn_future_local(async move {
            let suggested = default_output(&t.source);
            let mut dialog = gtk::FileDialog::builder().title("Save Trimmed Video").modal(true);
            if let Some(name) = suggested.file_name() {
                dialog = dialog.initial_name(name.to_string_lossy().as_ref());
            }
            if let Some(dir) = suggested.parent() {
                dialog = dialog.initial_folder(&gio::File::for_path(dir));
            }
            let Ok(file) = dialog.build().save_future(Some(&t.window)).await else { return };
            let Some(mut path) = file.path() else {
                t.toast("Choose a local folder");
                return;
            };
            if path.extension().is_none() {
                path.set_extension("mp4");
            }
            t.export_to(path, Then::Stop);
        });
    }

    /// The kept part, saved first when something is cut, or the video itself.
    fn kept_then(self: &Rc<Self>, then: Then) {
        if self.state.borrow().is_cut() {
            let out = record::unique(default_output(&self.source));
            self.export_to(out, then);
        } else {
            self.after_export(self.source.clone(), then);
        }
    }

    fn after_export(self: &Rc<Self>, path: PathBuf, then: Then) {
        match then {
            Then::Stop => {}
            Then::Upload => self.upload_file(path),
            Then::Copy => {
                self.media.pause();
                crate::clipboard::copy_file(&self.window, &path);
                self.toast("Copied the video, ready to paste");
            }
        }
    }

    /// Save the kept part to `out`, then do `then` with it.
    fn export_to(self: &Rc<Self>, out: PathBuf, then: Then) {
        let (start, end) = {
            let st = self.state.borrow();
            if !st.is_cut() || st.export.is_some() {
                return;
            }
            (st.start, st.end)
        };
        self.media.pause();
        let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Written beside the target and renamed at the end, so a cancelled or
        // failed save never leaves a broken video under the real name.
        let part = out.with_file_name(format!(".{name}.part"));
        let args = ffmpeg_args(&self.source, &part, start, end);
        let refs: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_os_str()).collect();
        let proc = match gio::Subprocess::newv(&refs, gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_MERGE) {
            Ok(p) => p,
            Err(e) => {
                self.toast(&format!("Could not start ffmpeg: {e}"));
                return;
            }
        };
        self.state.borrow_mut().export = Some(proc.clone());
        self.progress.set_fraction(0.0);
        self.progress.set_text(Some("Saving…"));
        self.progress.set_visible(true);
        self.refresh();

        let t = self.clone();
        glib::spawn_future_local(async move {
            let length = (end - start).max(1);
            let mut errors = Vec::new();
            if let Some(stdout) = proc.stdout_pipe() {
                let lines = gio::DataInputStream::new(&stdout);
                while let Ok(Some(line)) = lines.read_line_utf8_future(glib::Priority::DEFAULT).await {
                    match progress_value(&line) {
                        Some(("out_time_us", v)) => {
                            if let Ok(us) = v.parse::<i64>() {
                                let frac = (us as f64 / length as f64).clamp(0.0, 1.0);
                                t.progress.set_fraction(frac);
                                t.progress.set_text(Some(&format!("Saving… {:.0}%", frac * 100.0)));
                            }
                        }
                        Some(_) => {}
                        None if !line.trim().is_empty() => errors.push(line.to_string()),
                        None => {}
                    }
                }
            }
            let ok = proc.wait_check_future().await.is_ok();
            let closing = {
                let mut st = t.state.borrow_mut();
                st.export = None;
                st.closing
            };
            t.progress.set_visible(false);
            t.refresh();

            if !ok || closing {
                let _ = std::fs::remove_file(&part);
                if !closing {
                    let detail = errors.last().cloned().unwrap_or_else(|| "ffmpeg failed".into());
                    eprintln!("shotter: trim failed: {}", errors.join("\n"));
                    t.toast(&format!("Could not save: {detail}"));
                }
                return;
            }
            if let Err(e) = std::fs::rename(&part, &out) {
                let _ = std::fs::remove_file(&part);
                t.toast(&format!("Could not save to {}: {e}", out.display()));
                return;
            }
            eprintln!("shotter: trimmed video saved {}", out.display());
            let toast = adw::Toast::builder()
                .title(format!("Saved {name}"))
                .button_label("Play")
                .use_markup(false)
                .timeout(8)
                .build();
            let uri = gio::File::for_path(&out).uri();
            toast.connect_button_clicked(move |_| {
                let _ = gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>);
            });
            t.toasts.add_toast(toast);
            if then == Then::Stop && std::env::var("SHOTTER_TEST_TRIM").is_ok_and(|s| s.contains("save")) {
                t.window.close();
            } else {
                t.after_export(out, then);
            }
        });
    }

    fn upload_file(self: &Rc<Self>, path: PathBuf) {
        if std::mem::replace(&mut self.state.borrow_mut().uploading, true) {
            return;
        }
        self.media.pause();
        self.refresh();
        let t = self.clone();
        glib::spawn_future_local(async move {
            crate::upload::share(t.window.upcast_ref(), &t.toasts, &path).await;
            t.state.borrow_mut().uploading = false;
            t.refresh();
        });
    }

    // ----- development -------------------------------------------------

    /// `SHOTTER_TEST_TRIM="start,end[,snapshot][,save|copy]"` (seconds) sets
    /// the kept part once the video is loaded. `snapshot` renders the window
    /// to a PNG in the temp folder; `save` saves and closes afterwards, and
    /// `copy` copies the kept part as Copy does.
    fn test_hook(self: &Rc<Self>, spec: &str) {
        let nums: Vec<f64> = spec.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        let [start, end] = nums[..] else {
            eprintln!("shotter: SHOTTER_TEST_TRIM must start with start,end");
            return;
        };
        let (snapshot, save, copy) = (spec.contains("snapshot"), spec.contains("save"), spec.contains("copy"));
        let w = weak(self);
        glib::timeout_add_local_once(Duration::from_millis(600), move || {
            let Some(t) = w.upgrade() else { return };
            t.set_end((end * SECOND as f64) as i64);
            t.set_start((start * SECOND as f64) as i64);
            t.seek((start * SECOND as f64) as i64);
            eprintln!("shotter: test trim {start}–{end}");
            let w = Rc::downgrade(&t);
            glib::timeout_add_local_once(Duration::from_millis(700), move || {
                let Some(t) = w.upgrade() else { return };
                if snapshot {
                    match crate::render_window_png(t.window.upcast_ref(), "shotter-trim-test.png") {
                        Some(p) => eprintln!("shotter: trim snapshot {}", p.display()),
                        None => eprintln!("shotter: trim snapshot failed"),
                    }
                }
                if save {
                    t.save.activate(None);
                } else if copy {
                    t.copy.activate(None);
                }
            });
        });
    }

}

fn weak(t: &Rc<Trim>) -> Weak<Trim> {
    Rc::downgrade(t)
}

/// `<name> (trimmed).mp4` next to the source, or in the screencasts folder
/// for a video the document portal handed over: its folder there holds that
/// one file, and a new one written beside it would never reach the real
/// folder.
fn default_output(source: &Path) -> PathBuf {
    let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Video".into());
    let name = format!("{stem} (trimmed).mp4");
    if from_document_portal(source) {
        record::screencasts_dir().join(name)
    } else {
        source.with_file_name(name)
    }
}

/// Inside a Flatpak the portal's files are under /run/user/<uid>/doc or
/// /run/flatpak/doc.
fn from_document_portal(path: &Path) -> bool {
    let parts: Vec<_> = path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    matches!(parts.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
        ["/", "run", "user", _, "doc", ..] | ["/", "run", "flatpak", "doc", ..])
}

fn ffmpeg_args(source: &Path, out: &Path, start: i64, end: i64) -> Vec<OsString> {
    let secs = |us: i64| format!("{:.3}", us as f64 / SECOND as f64);
    let mut args: Vec<OsString> = ["ffmpeg", "-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-ss"]
        .map(OsString::from)
        .into();
    args.push(secs(start).into());
    args.push("-i".into());
    args.push(source.into());
    args.push("-t".into());
    args.push(secs(end - start).into());
    args.extend(
        [
            "-map", "0:v:0", "-map", "0:a?",
            // x264 needs even dimensions; a no-op for our own recordings.
            "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v", "libx264", "-preset", "medium", "-crf", "20", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "160k",
            "-movflags", "+faststart",
            "-progress", "pipe:1", "-nostats",
            "-f", "mp4",
        ]
        .map(OsString::from),
    );
    args.push(out.into());
    args
}

/// `key=value` lines of ffmpeg's `-progress` output; anything else is a
/// message (an error, with `-loglevel error`).
fn progress_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.trim().split_once('=')?;
    let is_key = !key.is_empty() && key.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    is_key.then_some((key, value.trim()))
}

/// `m:ss.t`, to a tenth of a second.
fn format_time(us: i64) -> String {
    let tenths = (us.max(0) + 50_000) / 100_000;
    format!("{}:{:02}.{}", tenths / 600, (tenths / 10) % 60, tenths % 10)
}

fn rounded_rect(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::FRAC_PI_2;
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, 2.0 * FRAC_PI_2);
    cr.arc(x + r, y + r, r, 2.0 * FRAC_PI_2, 3.0 * FRAC_PI_2);
    cr.close_path();
}

fn install_css() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_string(".trim-video { background: black; }");
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_videos_are_trimmed_into_the_screencasts_folder() {
        assert!(from_document_portal(Path::new("/run/user/1000/doc/5a1b/clip.mp4")));
        assert!(from_document_portal(Path::new("/run/flatpak/doc/5a1b/clip.mp4")));
        assert!(!from_document_portal(Path::new("/home/me/Videos/clip.mp4")));
        assert!(!from_document_portal(Path::new("/run/user/1000/clip.mp4")));
        assert_eq!(default_output(Path::new("/home/me/Videos/clip.mp4")), Path::new("/home/me/Videos/clip (trimmed).mp4"));
        let portal = default_output(Path::new("/run/user/1000/doc/5a1b/clip.mp4"));
        assert_eq!(portal, record::screencasts_dir().join("clip (trimmed).mp4"));
    }

    #[test]
    fn times_round_to_tenths() {
        assert_eq!(format_time(0), "0:00.0");
        assert_eq!(format_time(1_949_999), "0:01.9");
        assert_eq!(format_time(1_950_000), "0:02.0");
        assert_eq!(format_time(61 * SECOND + 500_000), "1:01.5");
        assert_eq!(format_time(3_600 * SECOND), "60:00.0");
    }

    #[test]
    fn progress_lines_are_told_from_messages() {
        assert_eq!(progress_value("out_time_us=1500000"), Some(("out_time_us", "1500000")));
        assert_eq!(progress_value("stream_0_0_q=28.0"), Some(("stream_0_0_q", "28.0")));
        assert_eq!(progress_value("progress=end"), Some(("progress", "end")));
        assert_eq!(progress_value("Error opening input file x.mp4."), None);
        assert_eq!(progress_value("[libx264 @ 0x1] width not divisible by 2 (w=3)"), None);
    }

    #[test]
    fn output_sits_next_to_the_source() {
        let out = default_output(Path::new("/v/Shotter 2026-12-02 21.08.53.mp4"));
        assert_eq!(out, Path::new("/v/Shotter 2026-12-02 21.08.53 (trimmed).mp4"));
    }

    #[test]
    fn ffmpeg_cuts_the_kept_part() {
        let args = ffmpeg_args(Path::new("in.mp4"), Path::new("out.part"), 2_500_000, 7_000_000);
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let at = |flag: &str| args[args.iter().position(|a| a == flag).unwrap() + 1].clone();
        assert_eq!(at("-ss"), "2.500");
        assert_eq!(at("-t"), "4.500");
        assert_eq!(at("-i"), "in.mp4");
        assert_eq!(args.last().unwrap(), "out.part");
    }
}
