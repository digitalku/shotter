//! Area selection on a frozen copy of the screen.
//!
//! The whole desktop is captured first, then each monitor shows its part of
//! that still image in a fullscreen window of its own, so the user drags a
//! rectangle on whichever monitor holds what they want. A selection stays
//! on the monitor where the drag began, as a recording covers one monitor.
//! Wayland gives no list of other windows, so there is no window-picking
//! mode here.
//!
//! - drag: select (Shift keeps it square)
//! - click without dragging, or Enter with nothing selected: whole monitor
//! - Esc or right click: cancel

use std::{cell::RefCell, rc::Rc};

use futures_channel::oneshot;
use gtk::{cairo, gdk, glib, prelude::*};

use crate::capture::{self, PixelRect};

/// Smallest drag, in logical pixels, that counts as a selection.
const MIN_SIZE: f64 = 3.0;

/// (x, y, width, height) in a monitor's logical pixels.
type Rect = (f64, f64, f64, f64);

#[derive(Default)]
struct State {
    /// The monitor (index) the pointer is over, and where on it.
    pointer: Option<(usize, f64, f64)>,
    /// The monitor the selection is dragged on; `start` and `end` are on it.
    screen: Option<usize>,
    start: Option<(f64, f64)>,
    end: Option<(f64, f64)>,
    square: bool,
}

impl State {
    /// Selection in its monitor's coordinates as (x, y, width, height).
    fn selection(&self) -> Option<Rect> {
        let (sx, sy) = self.start?;
        let (mut ex, mut ey) = self.end?;
        if self.square {
            let d = (ex - sx).abs().max((ey - sy).abs());
            ex = sx + d.copysign(ex - sx);
            ey = sy + d.copysign(ey - sy);
        }
        Some((sx.min(ex), sy.min(ey), (ex - sx).abs(), (ey - sy).abs()))
    }

    fn has_selection(&self) -> bool {
        self.selection().is_some_and(|(_, _, w, h)| w >= MIN_SIZE && h >= MIN_SIZE)
    }
}

/// What the user picked, in texture pixels of the whole-desktop capture.
pub enum Outcome {
    Area(Selection),
    Cancelled,
}

/// A selected area, both in the desktop capture and on screen.
#[derive(Debug, Clone, Copy)]
pub struct Selection {
    /// Texture pixels of the whole-desktop capture (for cropping it).
    pub pixels: PixelRect,
    /// Global logical (compositor) coordinates (for cropping a recording).
    pub logical: LogicalRect,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A monitor's logical geometry: x, y, width, height.
type Geometry = (i32, i32, i32, i32);

/// Show `desktop` frozen on every monitor and wait for a selection on one
/// of them. The window on the monitor under `near` (or the first monitor)
/// gets the keyboard.
pub async fn select(app: &gtk::Application, desktop: &gdk::Texture, near: Option<&impl IsA<gtk::Native>>) -> Outcome {
    let Some(display) = gdk::Display::default() else {
        return Outcome::Cancelled;
    };
    let monitors: Vec<gdk::Monitor> = display.monitors().iter::<gdk::Monitor>().filter_map(Result::ok).collect();
    if monitors.is_empty() {
        return Outcome::Cancelled;
    }
    let geos: Vec<Geometry> = monitors
        .iter()
        .map(|m| {
            let g = m.geometry();
            (g.x(), g.y(), g.width(), g.height())
        })
        .collect();
    let regions = monitor_regions((desktop.width(), desktop.height()), &geos);
    let focus = near
        .and_then(|n| n.surface())
        .and_then(|s| display.monitor_at_surface(&s))
        .and_then(|m| monitors.iter().position(|x| *x == m))
        .unwrap_or(0);

    let state = Rc::new(RefCell::new(State::default()));
    let (tx, rx) = oneshot::channel::<Option<(usize, Rect)>>();
    let tx = Rc::new(RefCell::new(Some(tx)));
    // Taken when the selection ends, which also lets the windows go: their
    // handlers hold `finish`, and `finish` holds them.
    let windows: Rc<RefCell<Vec<gtk::Window>>> = Rc::default();

    // `finish(None)` cancels; `finish(Some((monitor, rect)))` selects.
    let finish: Rc<dyn Fn(Option<(usize, Rect)>)> = {
        let (tx, windows) = (tx.clone(), windows.clone());
        Rc::new(move |result| {
            let Some(tx) = tx.borrow_mut().take() else { return };
            if result.is_none() {
                eprintln!("shotter: selection ended without an area");
            }
            let _ = tx.send(result);
            for w in windows.take() {
                w.close();
            }
        })
    };

    let canvases: Vec<gtk::DrawingArea> = monitors
        .iter()
        .map(|_| {
            let c = gtk::DrawingArea::builder().hexpand(true).vexpand(true).build();
            c.set_cursor_from_name(Some("crosshair"));
            c
        })
        .collect();
    let weak: Rc<Vec<glib::WeakRef<gtk::DrawingArea>>> = Rc::new(canvases.iter().map(|c| c.downgrade()).collect());
    let redraw_all = {
        let weak = weak.clone();
        move || weak.iter().filter_map(|w| w.upgrade()).for_each(|c| c.queue_draw())
    };
    let whole = |i: usize| (0.0, 0.0, geos[i].2 as f64, geos[i].3 as f64);

    for (i, (monitor, canvas)) in monitors.iter().zip(&canvases).enumerate() {
        let region = regions[i];
        // Texture pixels per logical pixel on this monitor.
        let scale = (region.width as f64 / geos[i].2 as f64, region.height as f64 / geos[i].3 as f64);

        let picture = gtk::Picture::builder()
            .paintable(&capture::crop(desktop, region))
            .content_fit(gtk::ContentFit::Fill)
            .can_shrink(true)
            .build();
        let overlay = gtk::Overlay::builder().child(&picture).build();
        overlay.add_overlay(canvas);

        {
            let state = state.clone();
            canvas.set_draw_func(move |_, cr, w, h| draw(cr, w as f64, h as f64, &state.borrow(), i, scale));
        }

        let motion = gtk::EventControllerMotion::new();
        {
            let (state, redraw_all) = (state.clone(), redraw_all.clone());
            motion.connect_motion(move |_, x, y| {
                state.borrow_mut().pointer = Some((i, x, y));
                redraw_all();
            });
        }
        canvas.add_controller(motion);

        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        {
            let (state, redraw_all) = (state.clone(), redraw_all.clone());
            drag.connect_drag_begin(move |_, x, y| {
                {
                    let mut s = state.borrow_mut();
                    s.screen = Some(i);
                    s.start = Some((x, y));
                    s.end = Some((x, y));
                }
                redraw_all();
            });
        }
        {
            let (state, weak, redraw_all) = (state.clone(), weak.clone(), redraw_all.clone());
            drag.connect_drag_update(move |g, dx, dy| {
                let Some(canvas) = weak[i].upgrade() else { return };
                {
                    let mut s = state.borrow_mut();
                    if let Some((sx, sy)) = s.start {
                        // The pointer may wander onto another monitor; the
                        // selection stops at this one's edge.
                        let (w, h) = (canvas.width() as f64, canvas.height() as f64);
                        let end = ((sx + dx).clamp(0.0, w), (sy + dy).clamp(0.0, h));
                        s.end = Some(end);
                        s.pointer = Some((i, end.0, end.1));
                        s.square = g.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
                    }
                }
                redraw_all();
            });
        }
        {
            let (state, finish) = (state.clone(), finish.clone());
            let all = whole(i);
            drag.connect_drag_end(move |_, _, _| {
                let s = state.borrow();
                let sel = if s.has_selection() { s.selection() } else { Some(all) };
                drop(s);
                finish(sel.map(|r| (i, r)));
            });
        }
        canvas.add_controller(drag);

        let right = gtk::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        {
            let finish = finish.clone();
            right.connect_pressed(move |_, _, _, _| {
            eprintln!("shotter: selection cancelled (right click)");
            finish(None)
        });
        }
        canvas.add_controller(right);

        let window = gtk::Window::builder()
            .application(app)
            .title("Shotter selection")
            .decorated(false)
            .child(&overlay)
            .build();

        let keys = gtk::EventControllerKey::new();
        {
            let (state, finish) = (state.clone(), finish.clone());
            let wholes: Vec<Rect> = (0..geos.len()).map(whole).collect();
            keys.connect_key_pressed(move |_, key, _, _| match key {
                gdk::Key::Escape => {
                    eprintln!("shotter: selection cancelled (Esc)");
                    finish(None);
                    glib::Propagation::Stop
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    let s = state.borrow();
                    // Nothing selected: the monitor under the pointer, or
                    // this window's if the pointer was never seen.
                    let sel = match (s.screen, s.selection()) {
                        (Some(m), Some(r)) if s.has_selection() => (m, r),
                        _ => {
                            let m = s.pointer.map_or(i, |(m, _, _)| m);
                            (m, wholes[m])
                        }
                    };
                    drop(s);
                    finish(Some(sel));
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            });
        }
        window.add_controller(keys);

        {
            let finish = finish.clone();
            window.connect_close_request(move |_| {
                // After a selection `finish` closes the windows itself and
                // this does nothing; before one, the desktop closed one.
                finish(None);
                glib::Propagation::Proceed
            });
        }

        window.fullscreen_on_monitor(monitor);
        windows.borrow_mut().push(window);
    }

    if let Some(spec) = std::env::var("SHOTTER_TEST_AREA").ok().filter(|s| !s.is_empty()) {
        test_hook(&spec, &geos, state.clone(), redraw_all.clone(), finish.clone());
    }

    // The focused monitor's window last, so it takes the keyboard.
    let shown = windows.borrow().clone();
    for (i, w) in shown.iter().enumerate() {
        if i != focus {
            w.present();
        }
    }
    // Started by a global shortcut, GNOME gives the keyboard on its token.
    if let Some(token) = crate::shortcuts::take_token() {
        shown[focus].set_startup_id(&token);
    }
    shown[focus].present();
    drop(shown);

    match rx.await.ok().flatten() {
        Some((i, rect)) => Outcome::Area(selection_on(geos[i], regions[i], rect)),
        None => Outcome::Cancelled,
    }
}

/// The part of `desktop` on the monitor under the pointer, or `None` with
/// a single monitor, where that is all of it.
///
/// Wayland tells a window where the pointer is only once the pointer is
/// over it, so every monitor is covered for a moment by its own part of
/// the frozen desktop, which looks just like the screen, and the first
/// window the pointer enters names the monitor. If none hears from the
/// pointer in time, the monitor under `near`, or the first one, is taken.
pub async fn pointer_monitor(
    app: &gtk::Application,
    desktop: &gdk::Texture,
    near: Option<&impl IsA<gtk::Native>>,
) -> Option<PixelRect> {
    let display = gdk::Display::default()?;
    let monitors: Vec<gdk::Monitor> = display.monitors().iter::<gdk::Monitor>().filter_map(Result::ok).collect();
    if monitors.len() < 2 {
        return None;
    }
    let geos: Vec<Geometry> = monitors
        .iter()
        .map(|m| {
            let g = m.geometry();
            (g.x(), g.y(), g.width(), g.height())
        })
        .collect();
    let regions = monitor_regions((desktop.width(), desktop.height()), &geos);
    let fallback = near
        .and_then(|n| n.surface())
        .and_then(|s| display.monitor_at_surface(&s))
        .and_then(|m| monitors.iter().position(|x| *x == m))
        .unwrap_or(0);

    let (tx, rx) = oneshot::channel::<usize>();
    let tx = Rc::new(RefCell::new(Some(tx)));
    let windows: Vec<gtk::Window> = monitors
        .iter()
        .zip(&regions)
        .enumerate()
        .map(|(i, (monitor, region))| {
            let picture = gtk::Picture::builder()
                .paintable(&capture::crop(desktop, *region))
                .content_fit(gtk::ContentFit::Fill)
                .can_shrink(true)
                .build();
            let window = gtk::Window::builder()
                .application(app)
                .title("Shotter")
                .decorated(false)
                .child(&picture)
                .build();
            let motion = gtk::EventControllerMotion::new();
            let seen = {
                let tx = tx.clone();
                move || {
                    if let Some(tx) = tx.borrow_mut().take() {
                        let _ = tx.send(i);
                    }
                }
            };
            let seen2 = seen.clone();
            motion.connect_enter(move |_, _, _| seen());
            motion.connect_motion(move |_, _, _| seen2());
            window.add_controller(motion);
            window.fullscreen_on_monitor(monitor);
            window
        })
        .collect();
    windows.iter().for_each(|w| w.present());

    let wait = std::pin::pin!(glib::timeout_future(std::time::Duration::from_millis(600)));
    let found = match futures_util::future::select(rx, wait).await {
        futures_util::future::Either::Left((Ok(i), _)) => Some(i),
        _ => None,
    };
    windows.iter().for_each(|w| w.close());
    let i = found.unwrap_or(fallback);
    eprintln!("shotter: full screen on monitor {i}{}", if found.is_some() { "" } else { " (pointer not seen)" });
    Some(regions[i])
}

/// `rect` on the monitor at `geo`, whose part of the desktop texture is
/// `region`, as a selection of the whole desktop.
fn selection_on(geo: Geometry, region: PixelRect, (x, y, w, h): Rect) -> Selection {
    let scale = (region.width as f64 / geo.2 as f64, region.height as f64 / geo.3 as f64);
    Selection {
        pixels: PixelRect {
            x: region.x + (x * scale.0).round() as i32,
            y: region.y + (y * scale.1).round() as i32,
            width: ((w * scale.0).round() as i32).max(1),
            height: ((h * scale.1).round() as i32).max(1),
        },
        logical: LogicalRect { x: geo.0 as f64 + x, y: geo.1 as f64 + y, w, h },
    }
}

/// Each monitor's rectangle inside the desktop texture (`size`, in pixels).
/// The portal captures every monitor as one image laid out like the logical
/// monitor geometry, at one scale throughout, so the texture is mapped onto
/// the monitors' bounding box.
fn monitor_regions(size: (i32, i32), geos: &[Geometry]) -> Vec<PixelRect> {
    let x0 = geos.iter().map(|g| g.0).min().unwrap_or(0);
    let y0 = geos.iter().map(|g| g.1).min().unwrap_or(0);
    let x1 = geos.iter().map(|g| g.0 + g.2).max().unwrap_or(1);
    let y1 = geos.iter().map(|g| g.1 + g.3).max().unwrap_or(1);
    let sx = size.0 as f64 / (x1 - x0).max(1) as f64;
    let sy = size.1 as f64 / (y1 - y0).max(1) as f64;
    geos.iter()
        .map(|&(x, y, w, h)| PixelRect {
            x: ((x - x0) as f64 * sx).round() as i32,
            y: ((y - y0) as f64 * sy).round() as i32,
            width: (w as f64 * sx).round() as i32,
            height: (h as f64 * sy).round() as i32,
        })
        .collect()
}

fn draw(cr: &cairo::Context, w: f64, h: f64, s: &State, screen: usize, scale: (f64, f64)) {
    let sel = s.selection().filter(|_| s.has_selection() && s.screen == Some(screen));

    // Dim everything outside the selection.
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.4);
    cr.rectangle(0.0, 0.0, w, h);
    if let Some((x, y, sw, sh)) = sel {
        cr.rectangle(x, y, sw, sh);
        cr.set_fill_rule(cairo::FillRule::EvenOdd);
    }
    let _ = cr.fill();

    // Crosshair through the pointer while nothing is being dragged.
    if s.start.is_none()
        && let Some((on, px, py)) = s.pointer
        && on == screen
    {
        cr.set_line_width(1.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.6);
        cr.move_to(px.floor() + 0.5, 0.0);
        cr.line_to(px.floor() + 0.5, h);
        cr.move_to(0.0, py.floor() + 0.5);
        cr.line_to(w, py.floor() + 0.5);
        let _ = cr.stroke();
    }

    let Some((x, y, sw, sh)) = sel else { return };

    // Border: dark outline under a light line, visible on any background.
    cr.set_line_width(3.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    cr.rectangle(x - 0.5, y - 0.5, sw + 1.0, sh + 1.0);
    let _ = cr.stroke();
    cr.set_line_width(1.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
    cr.rectangle(x - 0.5, y - 0.5, sw + 1.0, sh + 1.0);
    let _ = cr.stroke();

    // Size label in real (texture) pixels, below the selection if it fits.
    let text = format!("{} × {}", (sw * scale.0).round(), (sh * scale.1).round());
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(12.0);
    let Ok(ext) = cr.text_extents(&text) else { return };
    let (pad_x, pad_y) = (8.0, 5.0);
    let (bw, bh) = (ext.width() + pad_x * 2.0, ext.height() + pad_y * 2.0);
    let bx = x.clamp(4.0, (w - bw - 4.0).max(4.0));
    let mut by = y + sh + 8.0;
    if by + bh > h - 4.0 {
        by = (y - bh - 8.0).max(4.0);
    }
    rounded_rect(cr, bx, by, bw, bh, 6.0);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.75);
    let _ = cr.fill();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.move_to(bx + pad_x - ext.x_bearing(), by + pad_y - ext.y_bearing());
    let _ = cr.show_text(&text);
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}

/// Development hook: `SHOTTER_TEST_AREA="x,y,w,h"` (global logical
/// pixels, on one monitor) draws that selection after 1.5 s and completes it
/// 1.5 s later, so the overlay and the crop can be checked without a mouse.
fn test_hook(
    spec: &str,
    geos: &[Geometry],
    state: Rc<RefCell<State>>,
    redraw_all: impl Fn() + 'static,
    finish: Rc<dyn Fn(Option<(usize, Rect)>)>,
) {
    let v: Vec<f64> = spec.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    let [x, y, w, h] = v[..] else {
        eprintln!("shotter: SHOTTER_TEST_AREA must be x,y,w,h");
        return;
    };
    let on = |&(gx, gy, gw, gh): &Geometry| {
        x >= gx as f64 && y >= gy as f64 && x < (gx + gw) as f64 && y < (gy + gh) as f64
    };
    let Some(screen) = geos.iter().position(on) else {
        eprintln!("shotter: SHOTTER_TEST_AREA starts on no monitor");
        return;
    };
    let (x, y) = (x - geos[screen].0 as f64, y - geos[screen].1 as f64);
    glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
        {
            let mut s = state.borrow_mut();
            s.screen = Some(screen);
            s.start = Some((x, y));
            s.end = Some((x + w, y + h));
        }
        redraw_all();
        eprintln!("shotter: test selection drawn on monitor {screen}");
        if std::env::var_os("SHOTTER_TEST_SNAPSHOT").is_some() {
            // Photograph the overlay itself; the portal file is kept.
            glib::spawn_future_local(async {
                match capture::portal_file(false, None::<&gtk::Window>).await {
                    Ok(p) => eprintln!("shotter: overlay snapshot {}", p.display()),
                    Err(e) => eprintln!("shotter: overlay snapshot failed: {e}"),
                }
            });
        }
        glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
            let sel = state.borrow().selection();
            finish(sel.map(|r| (screen, r)));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::{LogicalRect, PixelRect, monitor_regions, selection_on};

    #[test]
    fn regions_follow_the_monitor_layout() {
        // 1920x1080 on the left, 1280x1024 to its right, lower down, in a
        // capture at scale 2 (the larger scale of the two).
        let geos = [(0, 0, 1920, 1080), (1920, 200, 1280, 1024)];
        let r = monitor_regions((6400, 2448), &geos);
        assert_eq!(r[0], PixelRect { x: 0, y: 0, width: 3840, height: 2160 });
        assert_eq!(r[1], PixelRect { x: 3840, y: 400, width: 2560, height: 2048 });
    }

    #[test]
    fn regions_start_at_the_top_left_monitor() {
        // A monitor left of and above the primary one has negative coordinates.
        let geos = [(0, 0, 1000, 800), (-1000, -100, 1000, 800)];
        let r = monitor_regions((2000, 900), &geos);
        assert_eq!(r[0], PixelRect { x: 1000, y: 100, width: 1000, height: 800 });
        assert_eq!(r[1], PixelRect { x: 0, y: 0, width: 1000, height: 800 });
    }

    #[test]
    fn selection_maps_to_the_desktop_and_global_coordinates() {
        let geo = (1920, 200, 1280, 1024);
        let region = PixelRect { x: 3840, y: 400, width: 2560, height: 2048 };
        let s = selection_on(geo, region, (10.0, 20.0, 100.0, 50.0));
        assert_eq!(s.pixels, PixelRect { x: 3860, y: 440, width: 200, height: 100 });
        assert_eq!(s.logical, LogicalRect { x: 1930.0, y: 220.0, w: 100.0, h: 50.0 });
    }
}
