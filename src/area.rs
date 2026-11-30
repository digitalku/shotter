//! Area selection on a frozen copy of the screen.
//!
//! The whole desktop is captured first, then shown in a fullscreen window on
//! one monitor so the user drags a rectangle over a still image. Wayland
//! gives no list of other windows, so there is no window-picking mode here.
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

#[derive(Default)]
struct State {
    pointer: Option<(f64, f64)>,
    start: Option<(f64, f64)>,
    end: Option<(f64, f64)>,
    square: bool,
}

impl State {
    /// Selection in widget coordinates as (x, y, width, height).
    fn selection(&self) -> Option<(f64, f64, f64, f64)> {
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

/// Show `desktop` frozen on the monitor under `near` (or the first monitor)
/// and wait for a selection.
pub async fn select(app: &gtk::Application, desktop: &gdk::Texture, near: Option<&impl IsA<gtk::Native>>) -> Outcome {
    let Some((monitor, region)) = monitor_region(desktop, near) else {
        return Outcome::Cancelled;
    };
    let mon_geo = monitor.geometry();
    // Texture pixels per logical pixel on this monitor.
    let scale = (region.width as f64 / mon_geo.width() as f64, region.height as f64 / mon_geo.height() as f64);
    let frozen = capture::crop(desktop, region);

    let picture = gtk::Picture::builder()
        .paintable(&frozen)
        .content_fit(gtk::ContentFit::Fill)
        .can_shrink(true)
        .build();
    let canvas = gtk::DrawingArea::builder().hexpand(true).vexpand(true).build();
    canvas.set_cursor_from_name(Some("crosshair"));
    let overlay = gtk::Overlay::builder().child(&picture).build();
    overlay.add_overlay(&canvas);

    let window = gtk::Window::builder()
        .application(app)
        .title("Shotter selection")
        .decorated(false)
        .child(&overlay)
        .build();

    let state = Rc::new(RefCell::new(State::default()));
    let (tx, rx) = oneshot::channel::<Option<(f64, f64, f64, f64)>>();
    let tx = Rc::new(RefCell::new(Some(tx)));

    // `finish(None)` cancels; `finish(Some(rect))` selects (logical px).
    let finish = {
        let (tx, window) = (tx.clone(), window.clone());
        Rc::new(move |result: Option<(f64, f64, f64, f64)>| {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(result);
            }
            window.close();
        })
    };
    let whole_monitor = (0.0, 0.0, mon_geo.width() as f64, mon_geo.height() as f64);

    {
        let state = state.clone();
        canvas.set_draw_func(move |_, cr, w, h| draw(cr, w as f64, h as f64, &state.borrow(), scale));
    }

    let motion = gtk::EventControllerMotion::new();
    {
        let (state, canvas) = (state.clone(), canvas.clone());
        motion.connect_motion(move |_, x, y| {
            state.borrow_mut().pointer = Some((x, y));
            canvas.queue_draw();
        });
    }
    canvas.add_controller(motion);

    let drag = gtk::GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    {
        let (state, canvas) = (state.clone(), canvas.clone());
        drag.connect_drag_begin(move |_, x, y| {
            let mut s = state.borrow_mut();
            s.start = Some((x, y));
            s.end = Some((x, y));
            canvas.queue_draw();
        });
    }
    {
        let (state, canvas) = (state.clone(), canvas.clone());
        drag.connect_drag_update(move |g, dx, dy| {
            let mut s = state.borrow_mut();
            if let Some((sx, sy)) = s.start {
                let (w, h) = (canvas.width() as f64, canvas.height() as f64);
                let end = ((sx + dx).clamp(0.0, w), (sy + dy).clamp(0.0, h));
                s.end = Some(end);
                s.pointer = Some(end);
                s.square = g.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
            }
            canvas.queue_draw();
        });
    }
    {
        let (state, finish) = (state.clone(), finish.clone());
        drag.connect_drag_end(move |_, _, _| {
            let s = state.borrow();
            if s.has_selection() {
                let sel = s.selection();
                drop(s);
                finish(sel);
            } else {
                drop(s);
                finish(Some(whole_monitor));
            }
        });
    }
    canvas.add_controller(drag);

    let right = gtk::GestureClick::new();
    right.set_button(gdk::BUTTON_SECONDARY);
    {
        let finish = finish.clone();
        right.connect_pressed(move |_, _, _, _| finish(None));
    }
    canvas.add_controller(right);

    let keys = gtk::EventControllerKey::new();
    {
        let (state, finish) = (state.clone(), finish.clone());
        keys.connect_key_pressed(move |_, key, _, _| match key {
            gdk::Key::Escape => {
                finish(None);
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter => {
                let s = state.borrow();
                let sel = if s.has_selection() { s.selection() } else { Some(whole_monitor) };
                drop(s);
                finish(sel);
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
    window.add_controller(keys);

    {
        let tx = tx.clone();
        window.connect_close_request(move |_| {
            if let Some(tx) = tx.borrow_mut().take() {
                let _ = tx.send(None);
            }
            glib::Propagation::Proceed
        });
    }

    if let Some(spec) = std::env::var("SHOTTER_TEST_AREA").ok().filter(|s| !s.is_empty()) {
        test_hook(&spec, state.clone(), canvas.clone(), finish.clone());
    }

    window.fullscreen_on_monitor(&monitor);
    window.present();

    match rx.await.ok().flatten() {
        Some((x, y, w, h)) => Outcome::Area(Selection {
            pixels: PixelRect {
                x: region.x + (x * scale.0).round() as i32,
                y: region.y + (y * scale.1).round() as i32,
                width: ((w * scale.0).round() as i32).max(1),
                height: ((h * scale.1).round() as i32).max(1),
            },
            logical: LogicalRect { x: mon_geo.x() as f64 + x, y: mon_geo.y() as f64 + y, w, h },
        }),
        None => Outcome::Cancelled,
    }
}

/// The monitor to select on, and its rectangle inside the desktop texture.
/// The portal captures every monitor as one image laid out like the logical
/// monitor geometry, so the texture is mapped onto their bounding box.
fn monitor_region(desktop: &gdk::Texture, near: Option<&impl IsA<gtk::Native>>) -> Option<(gdk::Monitor, PixelRect)> {
    let display = gdk::Display::default()?;
    let monitors: Vec<gdk::Monitor> = display.monitors().iter::<gdk::Monitor>().filter_map(Result::ok).collect();
    let target = near
        .and_then(|n| n.surface())
        .and_then(|s| display.monitor_at_surface(&s))
        .or_else(|| monitors.first().cloned())?;

    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for g in monitors.iter().map(|m| m.geometry()) {
        x0 = x0.min(g.x());
        y0 = y0.min(g.y());
        x1 = x1.max(g.x() + g.width());
        y1 = y1.max(g.y() + g.height());
    }
    let sx = desktop.width() as f64 / (x1 - x0) as f64;
    let sy = desktop.height() as f64 / (y1 - y0) as f64;
    let g = target.geometry();
    let region = PixelRect {
        x: ((g.x() - x0) as f64 * sx).round() as i32,
        y: ((g.y() - y0) as f64 * sy).round() as i32,
        width: (g.width() as f64 * sx).round() as i32,
        height: (g.height() as f64 * sy).round() as i32,
    };
    Some((target, region))
}

fn draw(cr: &cairo::Context, w: f64, h: f64, s: &State, scale: (f64, f64)) {
    let sel = s.selection().filter(|_| s.has_selection());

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
        && let Some((px, py)) = s.pointer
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

/// Development hook: `SHOTTER_TEST_AREA="x,y,w,h"` (logical pixels) draws
/// that selection after 1.5 s and completes it 1.5 s later, so the overlay
/// and the crop can be checked without a mouse.
fn test_hook(
    spec: &str,
    state: Rc<RefCell<State>>,
    canvas: gtk::DrawingArea,
    finish: Rc<dyn Fn(Option<(f64, f64, f64, f64)>)>,
) {
    let v: Vec<f64> = spec.split(',').filter_map(|p| p.trim().parse().ok()).collect();
    let [x, y, w, h] = v[..] else {
        eprintln!("shotter: SHOTTER_TEST_AREA must be x,y,w,h");
        return;
    };
    glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
        {
            let mut s = state.borrow_mut();
            s.start = Some((x, y));
            s.end = Some((x + w, y + h));
        }
        canvas.queue_draw();
        eprintln!("shotter: test selection drawn");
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
            finish(sel);
        });
    });
}
