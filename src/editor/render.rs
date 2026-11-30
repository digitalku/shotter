//! Cairo drawing of the document, shared by the on-screen canvas and the
//! exported PNG so both look identical.

use gtk::{cairo, gdk, glib, prelude::*};

use super::doc::{Annotation, Doc, HIGHLIGHT_FACTOR, Point, Rect, Rgba, Shape};

const FONT: &str = "Sans";

/// Copy a texture into a Cairo ARGB32 surface (premultiplied BGRA in memory
/// on little-endian machines, which is what Cairo's ARGB32 is).
pub fn texture_to_surface(texture: &gdk::Texture) -> cairo::ImageSurface {
    let (w, h) = (texture.width(), texture.height());
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::B8g8r8a8Premultiplied);
    let (bytes, src_stride) = downloader.download_bytes();

    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).expect("allocate image surface");
    let dst_stride = surface.stride() as usize;
    {
        let mut data = surface.data().expect("surface data");
        let row = w as usize * 4;
        for y in 0..h as usize {
            data[y * dst_stride..y * dst_stride + row].copy_from_slice(&bytes[y * src_stride..y * src_stride + row]);
        }
    }
    surface
}

/// Rendered document (crop applied) as a texture, ready to save or copy.
pub fn export(base: &cairo::ImageSurface, doc: &Doc) -> gdk::Texture {
    let full = Rect { x: 0.0, y: 0.0, w: base.width() as f64, h: base.height() as f64 };
    let area = doc.crop.and_then(|c| c.intersect(&full)).unwrap_or(full);
    let (w, h) = (area.w.round().max(1.0) as i32, area.h.round().max(1.0) as i32);

    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).expect("allocate export surface");
    {
        let cr = cairo::Context::new(&surface).expect("cairo context");
        cr.translate(-area.x.round(), -area.y.round());
        draw_doc(&cr, base, doc, None);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let bytes = glib::Bytes::from_owned(surface.take_data().expect("export data").to_vec());
    gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride).upcast()
}

/// Draw the image and every annotation, in image pixel coordinates.
/// `draft` is the shape being drawn right now.
pub fn draw_doc(cr: &cairo::Context, base: &cairo::ImageSurface, doc: &Doc, draft: Option<&Annotation>) {
    let _ = cr.set_source_surface(base, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Good);
    let _ = cr.paint();
    for a in doc.shapes.iter().chain(draft) {
        draw_annotation(cr, base, a);
    }
}

pub fn draw_annotation(cr: &cairo::Context, base: &cairo::ImageSurface, a: &Annotation) {
    let _ = cr.save();
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    set_color(cr, a.color);
    match &a.shape {
        Shape::Arrow { from, to } => draw_arrow(cr, *from, *to, a.width),
        Shape::Rect { rect } => {
            rounded_rect(cr, rect, a.width.min(rect.w / 2.0).min(rect.h / 2.0));
            cr.set_line_width(a.width);
            let _ = cr.stroke();
        }
        Shape::Text { at, text, size } => draw_text(cr, *at, text, *size, a.color),
        Shape::Pen { points } => stroke_points(cr, points, a.width),
        Shape::Highlighter { points } => {
            // Multiply keeps text under the marker readable, like real ink.
            cr.set_operator(cairo::Operator::Multiply);
            cr.set_line_cap(cairo::LineCap::Square);
            stroke_points(cr, points, a.width * HIGHLIGHT_FACTOR);
        }
        Shape::Pixelate { rect } => pixelate(cr, base, rect, a.width),
    }
    let _ = cr.restore();
}

fn set_color(cr: &cairo::Context, c: Rgba) {
    cr.set_source_rgba(c.r, c.g, c.b, c.a);
}

fn draw_arrow(cr: &cairo::Context, from: Point, to: Point, width: f64) {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    let head_len = (width * 4.0).max(14.0).min(len);
    let head_half = head_len * 0.5;
    let base = Point::new(to.x - ux * head_len, to.y - uy * head_len);

    cr.set_line_width(width);
    cr.move_to(from.x, from.y);
    // Stop inside the head so the round cap does not poke through the tip.
    cr.line_to(base.x + ux * head_len * 0.3, base.y + uy * head_len * 0.3);
    let _ = cr.stroke();

    cr.move_to(to.x, to.y);
    cr.line_to(base.x - uy * head_half, base.y + ux * head_half);
    cr.line_to(base.x + uy * head_half, base.y - ux * head_half);
    cr.close_path();
    let _ = cr.fill();
}

fn stroke_points(cr: &cairo::Context, points: &[Point], width: f64) {
    let Some(first) = points.first() else { return };
    cr.set_line_width(width);
    cr.move_to(first.x, first.y);
    if points.len() == 1 {
        // A click without movement still leaves a dot.
        cr.line_to(first.x + 0.01, first.y);
    }
    for p in &points[1..] {
        cr.line_to(p.x, p.y);
    }
    let _ = cr.stroke();
}

fn draw_text(cr: &cairo::Context, at: Point, text: &str, size: f64, color: Rgba) {
    cr.select_font_face(FONT, cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(size);
    // Contrasting outline so the text stays legible on any background.
    let outline = if color.luma() > 0.6 { 0.0 } else { 1.0 };
    for (i, line) in text.lines().enumerate() {
        cr.move_to(at.x, at.y + i as f64 * size * 1.2);
        cr.text_path(line);
    }
    cr.set_source_rgba(outline, outline, outline, 0.9);
    cr.set_line_width((size * 0.14).max(2.0));
    let _ = cr.stroke_preserve();
    set_color(cr, color);
    let _ = cr.fill();
}

/// Width and height of `text` drawn by `draw_text` at `size`.
pub fn text_extent(text: &str, size: f64) -> (f64, f64) {
    thread_local! {
        static SCRATCH: cairo::Context = cairo::Context::new(
            cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).expect("scratch surface"),
        )
        .expect("scratch context");
    }
    SCRATCH.with(|cr| {
        cr.select_font_face(FONT, cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        cr.set_font_size(size);
        let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.lines().collect() };
        let w = lines
            .iter()
            .filter_map(|l| cr.text_extents(l).ok())
            .map(|e| e.x_advance())
            .fold(0.0, f64::max);
        let h = size * (1.0 + 1.2 * (lines.len().saturating_sub(1)) as f64);
        (w, h)
    })
}

/// Replace `rect` with coarse blocks of the *original* image, so whatever
/// was underneath cannot be read back.
fn pixelate(cr: &cairo::Context, base: &cairo::ImageSurface, rect: &Rect, width: f64) {
    let img = Rect { x: 0.0, y: 0.0, w: base.width() as f64, h: base.height() as f64 };
    let Some(r) = rect.intersect(&img) else { return };
    let block = (width * 2.5).max(10.0);
    let (sw, sh) = ((r.w / block).ceil().max(1.0) as i32, (r.h / block).ceil().max(1.0) as i32);
    let Ok(small) = cairo::ImageSurface::create(cairo::Format::ARgb32, sw, sh) else { return };
    {
        let Ok(scr) = cairo::Context::new(&small) else { return };
        scr.scale(sw as f64 / r.w, sh as f64 / r.h);
        scr.translate(-r.x, -r.y);
        let _ = scr.set_source_surface(base, 0.0, 0.0);
        scr.source().set_filter(cairo::Filter::Good);
        let _ = scr.paint();
    }
    cr.rectangle(r.x, r.y, r.w, r.h);
    cr.clip();
    cr.translate(r.x, r.y);
    cr.scale(r.w / sw as f64, r.h / sh as f64);
    let _ = cr.set_source_surface(&small, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Nearest);
    let _ = cr.paint();
}

pub fn rounded_rect(cr: &cairo::Context, r: &Rect, radius: f64) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let rad = radius.max(0.0);
    cr.new_sub_path();
    cr.arc(r.x + r.w - rad, r.y + rad, rad, -FRAC_PI_2, 0.0);
    cr.arc(r.x + r.w - rad, r.y + r.h - rad, rad, 0.0, FRAC_PI_2);
    cr.arc(r.x + rad, r.y + r.h - rad, rad, FRAC_PI_2, PI);
    cr.arc(r.x + rad, r.y + rad, rad, PI, 3.0 * FRAC_PI_2);
    cr.close_path();
}
