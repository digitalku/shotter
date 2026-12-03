//! Screenshot editor: annotate, crop, then copy or save.

mod doc;
mod render;

pub(crate) use doc::Doc;

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
};

use adw::prelude::*;
use gtk::{cairo, gdk, gio, glib};

use crate::{clipboard, history, settings};
use doc::{Annotation, History, Point, Rect, Rgba, Shape};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Crop,
    Arrow,
    Rect,
    Text,
    Pen,
    Highlighter,
    Pixelate,
}

impl Tool {
    const ALL: [Tool; 8] =
        [Tool::Select, Tool::Crop, Tool::Arrow, Tool::Rect, Tool::Text, Tool::Pen, Tool::Highlighter, Tool::Pixelate];

    fn label(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Crop => "Crop",
            Tool::Arrow => "Arrow",
            Tool::Rect => "Rectangle",
            Tool::Text => "Text",
            Tool::Pen => "Pen",
            Tool::Highlighter => "Highlighter",
            Tool::Pixelate => "Pixelate",
        }
    }

    /// Symbolic icon from `data/icons/hicolor/scalable/actions`.
    fn icon(self) -> String {
        let name = match self {
            Tool::Select => "select",
            Tool::Crop => "crop",
            Tool::Arrow => "arrow",
            Tool::Rect => "rect",
            Tool::Text => "text",
            Tool::Pen => "pen",
            Tool::Highlighter => "highlighter",
            Tool::Pixelate => "pixelate",
        };
        format!("com.digitalku.shotter.tool-{name}-symbolic")
    }

    /// Same single-letter shortcuts as the macOS app.
    fn key(self) -> char {
        match self {
            Tool::Select => 'v',
            Tool::Crop => 'c',
            Tool::Arrow => 'a',
            Tool::Rect => 'r',
            Tool::Text => 't',
            Tool::Pen => 'p',
            Tool::Highlighter => 'h',
            Tool::Pixelate => 'b',
        }
    }

    fn cursor(self) -> &'static str {
        match self {
            Tool::Select => "default",
            Tool::Text => "text",
            _ => "crosshair",
        }
    }
}

const COLORS: [(&str, Rgba); 7] = [
    ("Red", Rgba::hex(0xe01b24)),
    ("Orange", Rgba::hex(0xff7800)),
    ("Yellow", Rgba::hex(0xf6d32d)),
    ("Green", Rgba::hex(0x33d17a)),
    ("Blue", Rgba::hex(0x3584e4)),
    ("Black", Rgba::hex(0x000000)),
    ("White", Rgba::hex(0xffffff)),
];
/// Stroke and text size, in steps on the size slider.
const SIZES: (f64, f64) = (1.0, 12.0);
const DEFAULT_SIZE: f64 = 3.0;

/// Stroke width at slider step `size`, as a multiple of the picture's base
/// width: 1.5 at step 1, then a quarter more per step, up to 4.25 at 12.
fn size_factor(size: f64) -> f64 {
    (size + 5.0) / 4.0
}
/// Space around the image inside the canvas, in logical pixels.
const MARGIN: f64 = 16.0;

/// How the image sits in the canvas: widget = image * scale + offset.
#[derive(Clone, Copy)]
struct View {
    scale: f64,
    ox: f64,
    oy: f64,
}

impl View {
    fn to_image(self, x: f64, y: f64) -> Point {
        Point::new((x - self.ox) / self.scale, (y - self.oy) / self.scale)
    }
}

enum Gesture {
    None,
    Draw { before: Doc },
    Move { before: Doc, last: Point },
    Crop { start: Point, rect: Option<Rect> },
}

struct State {
    base: cairo::ImageSurface,
    full: Rect,
    doc: Doc,
    /// The document as last written to disk; differences mean unsaved edits.
    saved: Doc,
    history: History,
    tool: Tool,
    color: Rgba,
    size: f64,
    base_width: f64,
    draft: Option<Annotation>,
    gesture: Gesture,
    drag_origin: Point,
    selected: Option<usize>,
    /// Index of the text annotation being edited in the popover, if any.
    editing_text: Option<usize>,
    text_anchor: Point,
    view: View,
    path: PathBuf,
    force_close: bool,
    /// Show the image at 100% (scrolling if needed) instead of fitting it.
    actual_size: bool,
    /// Where this capture is kept in History, with the path and document
    /// last written there, and the document its preview shows.
    entry: Option<history::Entry>,
    kept: (PathBuf, Doc),
    previewed: Doc,
}

impl State {
    fn width(&self) -> f64 {
        self.base_width * size_factor(self.size)
    }

    fn text_size(&self) -> f64 {
        self.base_width * (3.0 + 3.0 * size_factor(self.size))
    }

    /// The part of the image the canvas shows: everything while cropping
    /// (so a crop can grow again), otherwise the current crop.
    fn shown_area(&self) -> Rect {
        if self.tool == Tool::Crop { self.full } else { self.doc.crop.unwrap_or(self.full) }
    }

    fn compute_view(&self, w: f64, h: f64, scale_factor: f64) -> View {
        let area = self.shown_area();
        // 1:1 device pixels is the sharpest the capture can look; fitting
        // never enlarges past it, and 100% mode always uses it.
        let actual = 1.0 / scale_factor;
        let fit = ((w - 2.0 * MARGIN) / area.w).min((h - 2.0 * MARGIN) / area.h);
        let scale = if self.actual_size { actual } else { fit.min(actual).max(0.01) };
        // Centre when it fits, otherwise start at the margin (the canvas
        // then scrolls). Snap to whole device pixels: a half-pixel offset
        // makes Cairo blend neighbouring pixels and the capture looks soft.
        let place = |avail: f64, len: f64, origin: f64| {
            let free = avail - len * scale;
            let start = if free >= 2.0 * MARGIN { free / 2.0 } else { MARGIN };
            ((start - origin * scale) * scale_factor).round() / scale_factor
        };
        View { scale, ox: place(w, area.w, area.x), oy: place(h, area.h, area.y) }
    }

    fn hit_test(&self, p: Point) -> Option<usize> {
        let slop = 6.0 / self.view.scale;
        self.doc.shapes.iter().rposition(|a| a.hit(p, slop, render::text_extent))
    }
}

struct Editor {
    state: RefCell<State>,
    window: adw::ApplicationWindow,
    canvas: gtk::DrawingArea,
    toasts: adw::ToastOverlay,
    tool_buttons: Vec<(Tool, gtk::ToggleButton)>,
    undo: gio::SimpleAction,
    redo: gio::SimpleAction,
    delete: gio::SimpleAction,
    popover: gtk::Popover,
    entry: gtk::Entry,
    size_scale: gtk::Scale,
}

/// Tool, colour and size, remembered from one editor to the next.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Style {
    tool: Tool,
    color: usize,
    size: f64,
}

impl Style {
    fn load() -> Style {
        Style::parse(
            settings::get("editor-tool").as_deref(),
            settings::get("editor-color").as_deref(),
            settings::get("editor-size").as_deref(),
        )
    }

    /// Anything missing or unknown falls back to the defaults. Crop is not
    /// restored: an editor should not open in the middle of a crop.
    fn parse(tool: Option<&str>, color: Option<&str>, size: Option<&str>) -> Style {
        let tool = tool
            .and_then(|s| s.chars().next())
            .and_then(|c| Tool::ALL.into_iter().find(|t| t.key() == c))
            .filter(|&t| t != Tool::Crop)
            .unwrap_or(Tool::Arrow);
        let color = color.and_then(|s| s.parse().ok()).filter(|&i| i < COLORS.len()).unwrap_or(0);
        let size = size
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| (SIZES.0..=SIZES.1).contains(v))
            .map(f64::round)
            .unwrap_or(DEFAULT_SIZE);
        Style { tool, color, size }
    }
}

thread_local! {
    /// Editors open on a History entry, so opening it again brings its
    /// editor forward instead of a second one. An editor leaves the list as
    /// its window closes: showing a closed window again would bring back one
    /// that cannot close.
    static OPEN_ENTRIES: RefCell<Vec<(PathBuf, glib::WeakRef<adw::ApplicationWindow>)>> = const { RefCell::new(Vec::new()) };
}

/// Open an editor for a capture that is already saved at `path`.
/// Save overwrites that file; Save As writes elsewhere. With `entry`, the
/// annotations are kept in History as they change.
pub fn open(app: &adw::Application, path: PathBuf, texture: &gdk::Texture, entry: Option<history::Entry>) {
    open_with(app, path, texture, Doc::default(), entry);
}

/// Open a History entry with its annotations editable again.
pub fn open_entry(app: &adw::Application, entry: history::Entry) {
    let open = OPEN_ENTRIES.with_borrow(|open| {
        open.iter()
            .find(|(dir, _)| dir == entry.dir())
            .and_then(|(_, w)| w.upgrade())
            .filter(|w| w.application().is_some())
    });
    if let Some(window) = open {
        window.present();
        return;
    }
    let Some((path, doc)) = entry.load() else { return };
    match crate::capture::load(&entry.original()) {
        Ok(texture) => open_with(app, path, &texture, doc, Some(entry)),
        Err(e) => eprintln!("shotter: {e}"),
    }
}

/// A History entry's picture with its annotations, as Save would write it.
pub fn render_entry(entry: &history::Entry) -> Option<gdk::Texture> {
    let (_, doc) = entry.load()?;
    let texture = crate::capture::load(&entry.original()).ok()?;
    Some(render::export(&render::texture_to_surface(&texture), &doc))
}

fn open_with(app: &adw::Application, path: PathBuf, texture: &gdk::Texture, doc: Doc, in_history: Option<history::Entry>) {
    install_css();
    set_accels(app);

    let base = render::texture_to_surface(texture);
    let full = Rect { x: 0.0, y: 0.0, w: base.width() as f64, h: base.height() as f64 };
    let base_width = (full.w.max(full.h) / 300.0).clamp(3.0, 10.0);

    let canvas = gtk::DrawingArea::builder().hexpand(true).vexpand(true).focusable(true).build();
    canvas.add_css_class("editor-canvas");
    let scroller = gtk::ScrolledWindow::builder().child(&canvas).hexpand(true).vexpand(true).build();
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&scroller));

    let entry = gtk::Entry::builder().placeholder_text("Type text, then Enter").width_chars(24).build();
    let popover = gtk::Popover::builder().child(&entry).autohide(true).build();
    popover.set_parent(&canvas);

    let style = Style::load();
    let (tool_bar, tool_buttons, size_scale) = tool_bar(&style);
    let header = adw::HeaderBar::new();
    let undo_btn = icon_button("edit-undo-symbolic", "Undo (Ctrl+Z)", "win.undo");
    let redo_btn = icon_button("edit-redo-symbolic", "Redo (Ctrl+Shift+Z)", "win.redo");
    header.pack_start(&undo_btn);
    header.pack_start(&redo_btn);
    // No Save button: closing saves (see `connect_close`), and Copy closes.
    let copy_btn = gtk::Button::builder()
        .label("Copy")
        .tooltip_text("Copy to the clipboard and close (Ctrl+C)")
        .action_name("win.copy")
        .css_classes(["suggested-action"])
        .build();
    let save_as_btn = icon_button("com.digitalku.shotter.save-as-symbolic", "Save As… (Ctrl+Shift+S)", "win.save-as");
    let upload_btn = icon_button("com.digitalku.shotter.upload-symbolic", "Upload and copy the link (Ctrl+U)", "win.upload");
    header.pack_end(&copy_btn);
    header.pack_end(&save_as_btn);
    header.pack_end(&upload_btn);
    let zoom_btn = gtk::ToggleButton::builder()
        .label("100%")
        .tooltip_text("Show at actual size (Ctrl+1)")
        .action_name("win.actual-size")
        .build();
    header.pack_start(&zoom_btn);

    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.add_bottom_bar(&tool_bar);
    view.set_content(Some(&toasts));

    // Open at the capture's size, within reason.
    let (dw, dh) = default_size(&full);
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(window_title(&path))
        .default_width(dw)
        .default_height(dh)
        .content(&view)
        .build();

    let undo = gio::SimpleAction::new("undo", None);
    let redo = gio::SimpleAction::new("redo", None);
    let delete = gio::SimpleAction::new("delete", None);

    let ed = Rc::new(Editor {
        state: RefCell::new(State {
            base,
            full,
            doc: doc.clone(),
            saved: doc.clone(),
            history: History::new(),
            tool: style.tool,
            color: COLORS[style.color].1,
            size: style.size,
            base_width,
            draft: None,
            gesture: Gesture::None,
            drag_origin: Point::new(0.0, 0.0),
            selected: None,
            editing_text: None,
            text_anchor: Point::new(0.0, 0.0),
            view: View { scale: 1.0, ox: 0.0, oy: 0.0 },
            kept: (path.clone(), doc.clone()),
            previewed: doc,
            path,
            force_close: false,
            actual_size: false,
            entry: in_history.clone(),
        }),
        window: window.clone(),
        canvas: canvas.clone(),
        toasts,
        tool_buttons,
        undo,
        redo,
        delete,
        popover,
        entry,
        size_scale,
    });

    // Callbacks only hold weak references, so the window owns the editor:
    // it lives until the window closes.
    let keep = ed.clone();
    crate::on_closed(&window, move || drop(keep));

    ed.connect_actions();
    ed.connect_toolbar(&tool_bar);
    ed.connect_canvas();
    ed.connect_text_entry();
    ed.connect_keys();
    ed.connect_close();
    ed.select_tool_button(style.tool);
    ed.set_tool(style.tool);
    ed.sync();

    if let Some(spec) = std::env::var("SHOTTER_TEST_EDITOR").ok().filter(|s| !s.is_empty()) {
        ed.test_hook(&spec);
    }

    if let Some(kept) = in_history {
        let dir = kept.dir().to_path_buf();
        OPEN_ENTRIES.with_borrow_mut(|open| open.push((dir.clone(), window.downgrade())));
        crate::on_closed(&window, move || OPEN_ENTRIES.with_borrow_mut(|open| open.retain(|(d, _)| *d != dir)));
    }
    crate::add_document(app, &window);
    // Opened by a global shortcut, the editor takes the keyboard on its token.
    if let Some(token) = crate::shortcuts::take_token() {
        window.set_startup_id(&token);
    }
    window.present();
    canvas.grab_focus();
}

fn weak(ed: &Rc<Editor>) -> Weak<Editor> {
    Rc::downgrade(ed)
}

impl Editor {
    // ----- setup -------------------------------------------------------

    fn connect_actions(self: &Rc<Self>) {
        let add = |action: &gio::SimpleAction, f: fn(&Rc<Editor>)| {
            let w = weak(self);
            action.connect_activate(move |_, _| {
                if let Some(ed) = w.upgrade() {
                    f(&ed);
                }
            });
            self.window.add_action(action);
        };
        add(&self.undo, |ed| ed.undo_redo(true));
        add(&self.redo, |ed| ed.undo_redo(false));
        add(&self.delete, |ed| ed.delete_selected());
        add(&gio::SimpleAction::new("copy", None), |ed| ed.copy());
        let zoom = gio::SimpleAction::new_stateful("actual-size", None, &false.to_variant());
        let w = weak(self);
        zoom.connect_change_state(move |action, value| {
            let (Some(ed), Some(on)) = (w.upgrade(), value.and_then(|v| v.get::<bool>())) else { return };
            action.set_state(&on.to_variant());
            ed.state.borrow_mut().actual_size = on;
            ed.sync();
            ed.canvas.queue_draw();
        });
        self.window.add_action(&zoom);
        add(&gio::SimpleAction::new("save", None), |ed| {
            ed.save();
        });
        add(&gio::SimpleAction::new("save-as", None), |ed| {
            let ed = ed.clone();
            glib::spawn_future_local(async move { ed.save_as().await });
        });
        let upload = gio::SimpleAction::new("upload", None);
        let w = weak(self);
        upload.connect_activate(move |action, _| {
            let Some(ed) = w.upgrade() else { return };
            let action = action.clone();
            action.set_enabled(false);
            glib::spawn_future_local(async move {
                ed.upload().await;
                action.set_enabled(true);
            });
        });
        self.window.add_action(&upload);
    }

    fn connect_toolbar(self: &Rc<Self>, bar: &gtk::Box) {
        for (tool, btn) in &self.tool_buttons {
            let (w, tool) = (weak(self), *tool);
            btn.connect_toggled(move |b| {
                if b.is_active()
                    && let Some(ed) = w.upgrade()
                {
                    ed.set_tool(tool);
                }
            });
        }
        let w = weak(self);
        self.size_scale.connect_value_changed(move |scale| {
            if let Some(ed) = w.upgrade() {
                ed.set_size(scale.value().round());
            }
        });
        // Colour toggles carry their index in the widget name.
        let mut child = bar.first_child();
        while let Some(c) = child {
            if let Some(b) = c.downcast_ref::<gtk::ToggleButton>() {
                let name = b.widget_name();
                let w = weak(self);
                if let Some(i) = name.strip_prefix("color-").and_then(|s| s.parse::<usize>().ok()) {
                    b.connect_toggled(move |b| {
                        if b.is_active()
                            && let Some(ed) = w.upgrade()
                        {
                            ed.set_color(COLORS[i].1);
                            settings::set("editor-color", &i.to_string());
                        }
                    });
                }
            }
            child = c.next_sibling();
        }
    }

    fn connect_canvas(self: &Rc<Self>) {
        let w = weak(self);
        self.canvas.set_draw_func(move |area, cr, width, height| {
            if let Some(ed) = w.upgrade() {
                ed.draw(cr, width as f64, height as f64, area.scale_factor() as f64);
            }
        });

        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        let w = weak(self);
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(ed) = w.upgrade() {
                ed.press(x, y);
            }
        });
        let w = weak(self);
        drag.connect_drag_update(move |g, dx, dy| {
            if let (Some(ed), Some((x, y))) = (w.upgrade(), g.start_point()) {
                ed.motion(x + dx, y + dy);
            }
        });
        let w = weak(self);
        drag.connect_drag_end(move |_, _, _| {
            if let Some(ed) = w.upgrade() {
                ed.release();
            }
        });
        self.canvas.add_controller(drag);
    }

    fn connect_text_entry(self: &Rc<Self>) {
        let w = weak(self);
        self.entry.connect_activate(move |entry| {
            if let Some(ed) = w.upgrade() {
                ed.commit_text(entry.text().to_string());
                ed.popover.popdown();
            }
        });
        let w = weak(self);
        self.popover.connect_closed(move |_| {
            if let Some(ed) = w.upgrade() {
                ed.state.borrow_mut().editing_text = None;
                ed.canvas.grab_focus();
            }
        });
        // The popover is parented to the canvas by hand, so it must be
        // released before the canvas goes away.
        let popover = self.popover.clone();
        self.canvas.connect_destroy(move |_| popover.unparent());
    }

    fn connect_keys(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        let w = weak(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(ed) = w.upgrade() else { return glib::Propagation::Proceed };
            if ed.popover.is_visible() {
                return glib::Propagation::Proceed;
            }
            let plain = !mods.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK);
            match key {
                gdk::Key::Delete | gdk::Key::BackSpace if plain => {
                    ed.delete_selected();
                    glib::Propagation::Stop
                }
                gdk::Key::Escape => {
                    ed.escape();
                    glib::Propagation::Stop
                }
                gdk::Key::bracketleft | gdk::Key::bracketright if plain => {
                    ed.step_size(if key == gdk::Key::bracketleft { -1.0 } else { 1.0 });
                    glib::Propagation::Stop
                }
                _ if plain => {
                    let ch = key.to_unicode().map(|c| c.to_ascii_lowercase());
                    match Tool::ALL.iter().find(|t| Some(t.key()) == ch) {
                        Some(&tool) => {
                            ed.select_tool_button(tool);
                            glib::Propagation::Stop
                        }
                        None => glib::Propagation::Proceed,
                    }
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.window.add_controller(keys);
    }

    /// A capture in History saves itself on closing: History keeps the
    /// original, so writing the annotations into the saved file loses nothing.
    /// A picture opened from a file has no such copy, so closing asks first.
    fn connect_close(self: &Rc<Self>) {
        let w = weak(self);
        self.window.connect_close_request(move |_| {
            let Some(ed) = w.upgrade() else { return glib::Propagation::Proceed };
            let st = ed.state.borrow();
            let (unsaved, in_history, forced) = (st.doc != st.saved, st.entry.is_some(), st.force_close);
            drop(st);
            if unsaved && !in_history && !forced {
                glib::spawn_future_local(async move { ed.confirm_close().await });
                return glib::Propagation::Stop;
            }
            if unsaved && in_history {
                // Kept in History even if the file can't be written.
                ed.save();
            }
            ed.remember(true);
            glib::Propagation::Proceed
        });
    }

    // ----- tools & style -----------------------------------------------

    fn select_tool_button(&self, tool: Tool) {
        if let Some((_, b)) = self.tool_buttons.iter().find(|(t, _)| *t == tool) {
            b.set_active(true); // toggled handler calls set_tool
        }
    }

    fn set_tool(&self, tool: Tool) {
        {
            let mut st = self.state.borrow_mut();
            st.tool = tool;
            st.draft = None;
            if tool != Tool::Crop {
                settings::set("editor-tool", &tool.key().to_string());
            }
            st.gesture = Gesture::None;
            if tool != Tool::Select {
                st.selected = None;
            }
        }
        self.canvas.set_cursor_from_name(Some(tool.cursor()));
        self.sync();
        self.canvas.queue_draw();
    }

    /// A new colour also recolours the selected annotation.
    fn set_color(&self, color: Rgba) {
        self.restyle(|st, i| {
            st.color = color;
            i.map(|i| st.doc.shapes[i].color != color).unwrap_or(false)
        });
    }

    fn set_size(&self, size: f64) {
        if self.state.borrow().size == size {
            return;
        }
        settings::set("editor-size", &size.to_string());
        self.restyle(|st, i| {
            st.size = size;
            i.is_some()
        });
    }

    /// `[` and `]` step the size slider, which calls `set_size`.
    fn step_size(&self, by: f64) {
        let v = (self.size_scale.value() + by).clamp(SIZES.0, SIZES.1);
        self.size_scale.set_value(v);
    }

    /// Apply a style change; when `f` reports that the selected annotation
    /// should follow it, update that annotation as one undoable step.
    fn restyle(&self, f: impl FnOnce(&mut State, Option<usize>) -> bool) {
        let mut st = self.state.borrow_mut();
        let sel = st.selected.filter(|&i| i < st.doc.shapes.len());
        if f(&mut st, sel)
            && let Some(i) = sel
        {
            let before = st.doc.clone();
            let (color, width, size) = (st.color, st.width(), st.text_size());
            let a = &mut st.doc.shapes[i];
            a.color = color;
            a.width = width;
            if let Shape::Text { size: s, .. } = &mut a.shape {
                *s = size;
            }
            if st.doc != before {
                st.history.record(before);
            }
        }
        drop(st);
        self.sync();
        self.canvas.queue_draw();
    }

    // ----- pointer -----------------------------------------------------

    fn press(&self, x: f64, y: f64) {
        self.canvas.grab_focus();
        let mut st = self.state.borrow_mut();
        let p = st.view.to_image(x, y);
        st.drag_origin = p;
        let (color, width) = (st.color, st.width());
        let mk = |shape| Some(Annotation { shape, color, width });
        match st.tool {
            Tool::Select => {
                st.selected = st.hit_test(p);
                if st.selected.is_some() {
                    st.gesture = Gesture::Move { before: st.doc.clone(), last: p };
                }
            }
            Tool::Crop => st.gesture = Gesture::Crop { start: p, rect: None },
            Tool::Text => {
                // Clicking existing text edits it; elsewhere starts new text.
                let hit = st.hit_test(p).filter(|&i| matches!(st.doc.shapes[i].shape, Shape::Text { .. }));
                let current = hit.and_then(|i| match &st.doc.shapes[i].shape {
                    Shape::Text { text, at, .. } => Some((text.clone(), *at)),
                    _ => None,
                });
                st.editing_text = hit;
                st.text_anchor = current.as_ref().map(|(_, at)| *at).unwrap_or(Point::new(p.x, p.y + st.text_size() * 0.35));
                drop(st);
                self.entry.set_text(current.map(|(t, _)| t).as_deref().unwrap_or(""));
                self.popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                self.popover.popup();
                self.entry.grab_focus();
                return;
            }
            Tool::Arrow => st.draft = mk(Shape::Arrow { from: p, to: p }),
            Tool::Rect => st.draft = mk(Shape::Rect { rect: Rect::from_points(p, p) }),
            Tool::Pixelate => st.draft = mk(Shape::Pixelate { rect: Rect::from_points(p, p) }),
            Tool::Pen => st.draft = mk(Shape::Pen { points: vec![p] }),
            Tool::Highlighter => st.draft = mk(Shape::Highlighter { points: vec![p] }),
        }
        if st.draft.is_some() {
            st.gesture = Gesture::Draw { before: st.doc.clone() };
        }
        drop(st);
        self.sync();
        self.canvas.queue_draw();
    }

    fn motion(&self, x: f64, y: f64) {
        let mut st = self.state.borrow_mut();
        let p = st.view.to_image(x, y);
        let origin = st.drag_origin;
        let full = st.full;
        let sel = st.selected;
        let st = &mut *st;
        match &mut st.gesture {
            Gesture::Move { last, .. } => {
                let (dx, dy) = (p.x - last.x, p.y - last.y);
                *last = p;
                if let Some(i) = sel {
                    st.doc.shapes[i].translate(dx, dy);
                }
            }
            Gesture::Crop { start, rect } => {
                *rect = Rect::from_points(*start, p).intersect(&full);
            }
            Gesture::Draw { .. } => {
                if let Some(a) = &mut st.draft {
                    match &mut a.shape {
                        Shape::Arrow { to, .. } => *to = p,
                        Shape::Rect { rect } | Shape::Pixelate { rect } => *rect = Rect::from_points(origin, p),
                        Shape::Pen { points } | Shape::Highlighter { points } => {
                            // Skip sub-pixel jitter to keep strokes light.
                            if points.last().is_none_or(|q| (q.x - p.x).hypot(q.y - p.y) >= 1.0) {
                                points.push(p);
                            }
                        }
                        Shape::Text { .. } => {}
                    }
                }
            }
            Gesture::None => {}
        }
        self.canvas.queue_draw();
    }

    fn release(&self) {
        let mut st = self.state.borrow_mut();
        let gesture = std::mem::replace(&mut st.gesture, Gesture::None);
        let mut switch_to_select = false;
        match gesture {
            Gesture::Move { before, .. } => {
                if st.doc != before {
                    st.history.record(before);
                }
            }
            Gesture::Crop { rect, .. } => {
                if let Some(r) = rect.filter(|r| r.w >= 4.0 && r.h >= 4.0) {
                    let before = st.doc.clone();
                    // Whole pixels, so the export matches what was shown.
                    let r = Rect { x: r.x.round(), y: r.y.round(), w: r.w.round(), h: r.h.round() };
                    st.doc.crop = if r == st.full { None } else { Some(r) };
                    if st.doc != before {
                        st.history.record(before);
                    }
                    switch_to_select = true;
                }
            }
            Gesture::Draw { before } => {
                if let Some(a) = st.draft.take().filter(meaningful) {
                    st.history.record(before);
                    st.doc.shapes.push(a);
                }
            }
            Gesture::None => {}
        }
        drop(st);
        if switch_to_select {
            self.select_tool_button(Tool::Select);
        }
        self.sync();
        self.canvas.queue_draw();
    }

    fn commit_text(&self, text: String) {
        let mut st = self.state.borrow_mut();
        let before = st.doc.clone();
        let text = text.trim_end().to_string();
        match st.editing_text.take() {
            Some(i) if text.is_empty() => {
                st.doc.shapes.remove(i);
            }
            Some(i) => {
                if let Shape::Text { text: t, .. } = &mut st.doc.shapes[i].shape {
                    *t = text;
                }
            }
            None if !text.is_empty() => {
                let a = Annotation {
                    shape: Shape::Text { at: st.text_anchor, text, size: st.text_size() },
                    color: st.color,
                    width: st.width(),
                };
                st.doc.shapes.push(a);
            }
            None => {}
        }
        if st.doc != before {
            st.history.record(before);
            st.selected = None;
        }
        drop(st);
        self.sync();
        self.canvas.queue_draw();
    }

    // ----- edits -------------------------------------------------------

    fn undo_redo(&self, undo: bool) {
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        let changed = if undo { st.history.undo(&mut st.doc) } else { st.history.redo(&mut st.doc) };
        if changed {
            st.selected = None;
        }
        self.sync_with(st);
        self.canvas.queue_draw();
    }

    fn delete_selected(&self) {
        let mut st = self.state.borrow_mut();
        if let Some(i) = st.selected.take().filter(|&i| i < st.doc.shapes.len()) {
            let before = st.doc.clone();
            st.doc.shapes.remove(i);
            st.history.record(before);
        }
        self.sync_with(&st);
        self.canvas.queue_draw();
    }

    fn escape(&self) {
        let mut st = self.state.borrow_mut();
        st.selected = None;
        st.draft = None;
        st.gesture = Gesture::None;
        let leave_crop = st.tool == Tool::Crop;
        drop(st);
        if leave_crop {
            self.select_tool_button(Tool::Select);
        }
        self.sync();
        self.canvas.queue_draw();
    }

    fn sync(&self) {
        self.sync_with(&self.state.borrow());
        self.remember(false);
    }

    /// Keep the annotations in History as they are now, and redraw its
    /// preview too if `preview` (on closing).
    fn remember(&self, preview: bool) {
        let mut st = self.state.borrow_mut();
        let Some(entry) = st.entry.clone() else { return };
        if st.kept.0 != st.path || st.kept.1 != st.doc {
            entry.save_doc(&st.path, &st.doc);
            st.kept = (st.path.clone(), st.doc.clone());
        }
        if preview && st.previewed != st.doc {
            entry.save_preview(&render::export(&st.base, &st.doc));
            st.previewed = st.doc.clone();
        }
    }

    fn sync_with(&self, st: &State) {
        self.undo.set_enabled(st.history.can_undo());
        self.redo.set_enabled(st.history.can_redo());
        self.delete.set_enabled(st.selected.is_some());
        // In 100% mode the canvas asks for the image's size so the scroller
        // can pan; when fitting it asks for nothing and takes the viewport.
        let (cw, ch) = if st.actual_size {
            let area = st.shown_area();
            let s = 1.0 / self.canvas.scale_factor() as f64;
            ((area.w * s + 2.0 * MARGIN).ceil() as i32, (area.h * s + 2.0 * MARGIN).ceil() as i32)
        } else {
            (0, 0)
        };
        self.canvas.set_content_width(cw);
        self.canvas.set_content_height(ch);
        let dirty = if st.doc != st.saved { "• " } else { "" };
        self.window.set_title(Some(&format!("{dirty}{}", window_title(&st.path))));
    }

    // ----- output ------------------------------------------------------

    fn rendered(&self) -> gdk::Texture {
        let st = self.state.borrow();
        render::export(&st.base, &st.doc)
    }

    /// Copy the picture as it looks now, then close, which saves it.
    fn copy(&self) {
        clipboard::copy_texture(&self.window, &self.rendered());
        self.window.close();
    }

    /// Upload the picture as it looks now, annotations included, without
    /// saving it: it is written to a temporary file that is removed after.
    async fn upload(&self) {
        static UPLOADS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = UPLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = glib::tmp_dir().join(format!("shotter-upload-{}-{n}.png", std::process::id()));
        if let Err(e) = self.rendered().save_to_png(&temp) {
            self.toast(format!("Could not prepare the upload: {e}"));
            return;
        }
        crate::upload::share(self.window.upcast_ref(), &self.toasts, &temp).await;
        let _ = std::fs::remove_file(&temp);
    }

    /// Overwrite the capture file. Returns whether it worked.
    fn save(&self) -> bool {
        let path = self.state.borrow().path.clone();
        self.write_to(&path)
    }

    async fn save_as(&self) {
        let path = self.state.borrow().path.clone();
        let dialog = gtk::FileDialog::builder().title("Save Screenshot As").modal(true).build();
        if let Some(name) = path.file_name() {
            dialog.set_initial_name(Some(&name.to_string_lossy()));
        }
        if let Some(dir) = path.parent() {
            dialog.set_initial_folder(Some(&gio::File::for_path(dir)));
        }
        let Ok(file) = dialog.save_future(Some(&self.window)).await else { return };
        let Some(mut target) = file.path() else {
            self.toast("Choose a local folder".into());
            return;
        };
        if target.extension().is_none() {
            target.set_extension("png");
        }
        if self.write_to(&target) {
            self.state.borrow_mut().path = target;
            self.sync();
        }
    }

    fn write_to(&self, path: &std::path::Path) -> bool {
        match self.rendered().save_to_png(path) {
            Ok(()) => {
                let mut st = self.state.borrow_mut();
                st.saved = st.doc.clone();
                drop(st);
                self.sync();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                eprintln!("shotter: editor saved {}", path.display());
                self.toast(format!("Saved {name}"));
                true
            }
            Err(e) => {
                self.toast(format!("Could not save: {e}"));
                false
            }
        }
    }

    async fn confirm_close(&self) {
        let dialog = adw::AlertDialog::new(
            Some("Save changes?"),
            Some("Your annotations are not saved yet. The file still holds the original."),
        );
        dialog.add_responses(&[("cancel", "Cancel"), ("discard", "Discard"), ("save", "Save")]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let response = dialog.choose_future(Some(&self.window)).await;
        let close = match response.as_str() {
            "discard" => true,
            "save" => self.save(),
            _ => false,
        };
        if close {
            self.state.borrow_mut().force_close = true;
            self.window.close();
        }
    }

    fn toast(&self, msg: String) {
        self.toasts.add_toast(adw::Toast::builder().title(msg).use_markup(false).timeout(2).build());
    }

    // ----- drawing -----------------------------------------------------

    fn draw(&self, cr: &cairo::Context, w: f64, h: f64, scale_factor: f64) {
        let mut st = self.state.borrow_mut();
        st.view = st.compute_view(w, h, scale_factor);
        let View { scale, ox, oy } = st.view;
        let area = st.shown_area();

        let _ = cr.save();
        cr.translate(ox, oy);
        cr.scale(scale, scale);
        cr.rectangle(area.x, area.y, area.w, area.h);
        cr.clip();
        render::draw_doc(cr, &st.base, &st.doc, st.draft.as_ref());

        let px = 1.0 / scale; // one logical pixel in image units
        if let Some(a) = st.selected.and_then(|i| st.doc.shapes.get(i)) {
            let b = a.bounds(render::text_extent).inflate(3.0 * px);
            cr.set_dash(&[4.0 * px, 3.0 * px], 0.0);
            cr.set_line_width(px);
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.rectangle(b.x, b.y, b.w, b.h);
            let _ = cr.stroke();
            cr.set_dash(&[4.0 * px, 3.0 * px], 4.0 * px);
            cr.set_source_rgb(0.21, 0.52, 0.89);
            cr.rectangle(b.x, b.y, b.w, b.h);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }

        if st.tool == Tool::Crop {
            let crop = match &st.gesture {
                Gesture::Crop { rect: Some(r), .. } => Some(*r),
                _ => st.doc.crop,
            };
            if let Some(c) = crop {
                cr.set_fill_rule(cairo::FillRule::EvenOdd);
                cr.rectangle(area.x, area.y, area.w, area.h);
                cr.rectangle(c.x, c.y, c.w, c.h);
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.5);
                let _ = cr.fill();
                cr.set_line_width(px);
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.rectangle(c.x, c.y, c.w, c.h);
                let _ = cr.stroke();
            }
        }
        let _ = cr.restore();
    }

    /// Development hook: `SHOTTER_TEST_EDITOR` draws a fixed set of
    /// annotations and a crop. Add `snapshot` to render the editor
    /// to a PNG in the temp folder, `save` to export and close afterwards,
    /// `close` to just close (as the window's close button does), or `copy`
    /// to press Copy.
    fn test_hook(self: &Rc<Self>, spec: &str) {
        let save = spec.contains("save");
        let (close, copy) = (spec.contains("close"), spec.contains("copy"));
        let snapshot = spec.contains("snapshot");
        let w = weak(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
            let Some(ed) = w.upgrade() else { return };
            {
                let mut st = ed.state.borrow_mut();
                let (fw, fh, width) = (st.full.w, st.full.h, st.width());
                let before = st.doc.clone();
                let pt = |fx: f64, fy: f64| Point::new(fw * fx, fh * fy);
                let mk = |shape, color| Annotation { shape, color, width };
                let size = st.text_size();
                st.doc.shapes = vec![
                    mk(Shape::Pixelate { rect: Rect::from_points(pt(0.55, 0.15), pt(0.9, 0.35)) }, COLORS[0].1),
                    mk(Shape::Rect { rect: Rect::from_points(pt(0.1, 0.1), pt(0.45, 0.4)) }, COLORS[0].1),
                    mk(Shape::Arrow { from: pt(0.2, 0.75), to: pt(0.42, 0.45) }, COLORS[0].1),
                    mk(Shape::Highlighter { points: vec![pt(0.5, 0.55), pt(0.85, 0.55)] }, COLORS[2].1),
                    mk(Shape::Pen { points: (0..40).map(|i| pt(0.55 + i as f64 * 0.008, 0.75 + (i as f64 * 0.4).sin() * 0.04)).collect() }, COLORS[4].1),
                    mk(Shape::Text { at: pt(0.1, 0.92), text: "Shotter editor test".into(), size }, COLORS[0].1),
                ];
                st.doc.crop = Some(Rect { x: (fw * 0.05).round(), y: (fh * 0.05).round(), w: (fw * 0.9).round(), h: (fh * 0.9).round() });
                st.history.record(before);
                st.selected = Some(1);
            }
            ed.select_tool_button(Tool::Select);
            ed.state.borrow_mut().selected = Some(1);
            ed.sync();
            ed.canvas.queue_draw();
            eprintln!("shotter: editor test annotations drawn");
            if snapshot {
                let window = ed.window.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
                    match crate::render_window_png(window.upcast_ref(), "shotter-editor-test.png") {
                        Some(p) => eprintln!("shotter: editor snapshot {}", p.display()),
                        None => eprintln!("shotter: editor snapshot failed"),
                    }
                });
            }
            if save {
                let w = weak(&ed);
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    if let Some(ed) = w.upgrade()
                        && ed.save()
                    {
                        ed.window.close();
                    }
                });
            } else if close || copy {
                let w = weak(&ed);
                glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                    if let Some(ed) = w.upgrade() {
                        eprintln!("shotter: editor test presses {}", if copy { "Copy" } else { "close" });
                        if copy { ed.copy() } else { ed.window.close() }
                    }
                });
            }
        });
    }
}

/// Drafts too small to see are dropped instead of cluttering the history.
fn meaningful(a: &Annotation) -> bool {
    match &a.shape {
        Shape::Arrow { from, to } => (to.x - from.x).hypot(to.y - from.y) >= 3.0,
        Shape::Rect { rect } | Shape::Pixelate { rect } => rect.w >= 2.0 && rect.h >= 2.0,
        Shape::Text { text, .. } => !text.is_empty(),
        Shape::Pen { .. } | Shape::Highlighter { .. } => true,
    }
}

fn window_title(path: &std::path::Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Edit Screenshot".into())
}

/// Big enough to show the capture at 1:1 when the monitor allows it
/// (up to 90% of the monitor), so it opens sharp instead of scaled down.
fn default_size(full: &Rect) -> (i32, i32) {
    let monitor = gdk::Display::default()
        .and_then(|d| d.monitors().item(0))
        .and_then(|m| m.downcast::<gdk::Monitor>().ok());
    let (scale, max_w, max_h) = monitor
        .map(|m| {
            let g = m.geometry();
            (m.scale_factor() as f64, g.width() as f64 * 0.9, g.height() as f64 * 0.9)
        })
        .unwrap_or((1.0, 1400.0, 900.0));
    // Header bar and tool bar take about this much height.
    const CHROME: f64 = 110.0;
    let w = (full.w / scale + 2.0 * MARGIN).clamp(640.0, max_w.max(640.0));
    let h = (full.h / scale + 2.0 * MARGIN + CHROME).clamp(420.0, max_h.max(420.0));
    (w.ceil() as i32, h.ceil() as i32)
}

fn icon_button(icon: &str, tooltip: &str, action: &str) -> gtk::Button {
    gtk::Button::builder().icon_name(icon).tooltip_text(tooltip).action_name(action).build()
}

/// Bottom bar: tools, colours, stroke widths.
fn tool_bar(style: &Style) -> (gtk::Box, Vec<(Tool, gtk::ToggleButton)>, gtk::Scale) {
    let bar = gtk::Box::builder()
        .spacing(6)
        .margin_start(8)
        .margin_end(8)
        .margin_top(6)
        .margin_bottom(6)
        .halign(gtk::Align::Center)
        .build();

    let tools_box = gtk::Box::builder().css_classes(["linked"]).build();
    let mut buttons = Vec::new();
    let mut first: Option<gtk::ToggleButton> = None;
    for tool in Tool::ALL {
        let b = gtk::ToggleButton::builder()
            .icon_name(tool.icon())
            .tooltip_text(format!("{} ({})", tool.label(), tool.key().to_ascii_uppercase()))
            .build();
        b.update_property(&[gtk::accessible::Property::Label(tool.label())]);
        b.set_group(first.as_ref());
        first.get_or_insert_with(|| b.clone());
        tools_box.append(&b);
        buttons.push((tool, b));
    }
    bar.append(&tools_box);
    bar.append(&gtk::Separator::new(gtk::Orientation::Vertical));

    let mut first: Option<gtk::ToggleButton> = None;
    for (i, (name, _)) in COLORS.iter().enumerate() {
        let b = gtk::ToggleButton::builder()
            .tooltip_text(*name)
            .name(format!("color-{i}"))
            .css_classes(["swatch", &format!("swatch-{i}")])
            .valign(gtk::Align::Center)
            .active(i == style.color)
            .build();
        b.set_group(first.as_ref());
        first.get_or_insert_with(|| b.clone());
        bar.append(&b);
    }
    bar.append(&gtk::Separator::new(gtk::Orientation::Vertical));

    let size = gtk::Scale::with_range(gtk::Orientation::Horizontal, SIZES.0, SIZES.1, 1.0);
    size.set_value(style.size);
    size.set_round_digits(0);
    size.set_digits(0);
    size.set_draw_value(true);
    size.set_value_pos(gtk::PositionType::Right);
    size.set_width_request(150);
    size.set_valign(gtk::Align::Center);
    size.set_tooltip_text(Some("Stroke and text size ([ and ])"));
    size.update_property(&[gtk::accessible::Property::Label("Size")]);
    bar.append(&gtk::Image::from_icon_name("com.digitalku.shotter.size-symbolic"));
    bar.append(&size);
    (bar, buttons, size)
}

fn install_css() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if DONE.with(|d| d.replace(true)) {
        return;
    }
    let mut css = String::from(
        ".swatch { min-width: 22px; min-height: 22px; padding: 0; border-radius: 999px; \
         border: 2px solid alpha(currentColor, 0.25); }\n\
         .swatch:checked { border-color: @accent_color; box-shadow: 0 0 0 2px alpha(@accent_color, 0.35); }\n\
         .editor-canvas { background: alpha(currentColor, 0.06); }\n",
    );
    for (i, (_, c)) in COLORS.iter().enumerate() {
        css.push_str(&format!(
            ".swatch-{i}, .swatch-{i}:hover, .swatch-{i}:checked {{ background: rgb({}, {}, {}); }}\n",
            (c.r * 255.0) as u8,
            (c.g * 255.0) as u8,
            (c.b * 255.0) as u8
        ));
    }
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css);
    if let Some(display) = gdk::Display::default() {
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

fn set_accels(app: &adw::Application) {
    app.set_accels_for_action("win.undo", &["<Control>z"]);
    app.set_accels_for_action("win.redo", &["<Control><Shift>z", "<Control>y"]);
    app.set_accels_for_action("win.copy", &["<Control>c"]);
    app.set_accels_for_action("win.save", &["<Control>s"]);
    app.set_accels_for_action("win.save-as", &["<Control><Shift>s"]);
    app.set_accels_for_action("win.actual-size", &["<Control>1"]);
    app.set_accels_for_action("win.upload", &["<Control>u"]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_style_is_restored() {
        let st = Style::parse(Some("p"), Some("4"), Some("7"));
        assert_eq!(st, Style { tool: Tool::Pen, color: 4, size: 7.0 });
    }

    #[test]
    fn unknown_or_missing_style_falls_back() {
        let default = Style { tool: Tool::Arrow, color: 0, size: DEFAULT_SIZE };
        assert_eq!(Style::parse(None, None, None), default);
        assert_eq!(Style::parse(Some("c"), Some("99"), Some("40")), default);
        assert_eq!(Style::parse(Some("?"), Some("x"), Some("NaN")), default);
    }

}
