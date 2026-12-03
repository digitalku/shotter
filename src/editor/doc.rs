//! The editable document: annotations kept as objects (so they can still be
//! moved or deleted), an optional crop, and snapshot-based undo/redo.
//! All coordinates are image pixels of the original capture.
//!
//! A `Doc` serializes to JSON, which is how History keeps a capture's
//! annotations editable (see `crate::history`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn from_points(a: Point, b: Point) -> Self {
        Self { x: a.x.min(b.x), y: a.y.min(b.y), w: (a.x - b.x).abs(), h: (a.y - b.y).abs() }
    }

    pub fn contains(&self, p: Point, slop: f64) -> bool {
        p.x >= self.x - slop && p.x <= self.x + self.w + slop && p.y >= self.y - slop && p.y <= self.y + self.h + slop
    }

    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        (x1 > x0 && y1 > y0).then(|| Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
    }

    pub fn inflate(&self, d: f64) -> Rect {
        Rect { x: self.x - d, y: self.y - d, w: self.w + 2.0 * d, h: self.h + 2.0 * d }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Rgba {
    pub const fn hex(v: u32) -> Self {
        Self {
            r: ((v >> 16) & 0xff) as f64 / 255.0,
            g: ((v >> 8) & 0xff) as f64 / 255.0,
            b: (v & 0xff) as f64 / 255.0,
            a: 1.0,
        }
    }

    /// Perceived brightness, used to pick a contrasting text outline.
    pub fn luma(&self) -> f64 {
        0.299 * self.r + 0.587 * self.g + 0.114 * self.b
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Shape {
    Arrow { from: Point, to: Point },
    Rect { rect: Rect },
    Text { at: Point, text: String, size: f64 },
    Pen { points: Vec<Point> },
    Highlighter { points: Vec<Point> },
    Pixelate { rect: Rect },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub shape: Shape,
    pub color: Rgba,
    pub width: f64,
}

impl Annotation {
    /// Rough bounds, enough for hit-testing and the selection outline.
    /// Text bounds are estimated from the font size; the renderer refines
    /// them through `text_extent`.
    pub fn bounds(&self, text_extent: impl Fn(&str, f64) -> (f64, f64)) -> Rect {
        let pad = self.width / 2.0;
        match &self.shape {
            Shape::Arrow { from, to } => Rect::from_points(*from, *to).inflate(pad + self.width * 2.0),
            Shape::Rect { rect } | Shape::Pixelate { rect } => rect.inflate(pad),
            Shape::Text { at, text, size } => {
                // `at` is the first line's baseline; later lines go below it.
                let (w, h) = text_extent(text, *size);
                Rect { x: at.x, y: at.y - size, w, h: h + size * 0.25 }.inflate(size * 0.15)
            }
            Shape::Pen { points } | Shape::Highlighter { points } => {
                let pad = if matches!(self.shape, Shape::Highlighter { .. }) { pad * HIGHLIGHT_FACTOR } else { pad };
                points_bounds(points).inflate(pad)
            }
        }
    }

    /// Whether `p` touches this annotation. Arrows and strokes test the
    /// distance to their segments so empty space around them stays clickable.
    pub fn hit(&self, p: Point, slop: f64, text_extent: impl Fn(&str, f64) -> (f64, f64)) -> bool {
        let reach = self.width / 2.0 + slop;
        match &self.shape {
            Shape::Arrow { from, to } => seg_dist(p, *from, *to) <= reach + self.width,
            Shape::Pen { points } => polyline_dist(p, points) <= reach,
            Shape::Highlighter { points } => polyline_dist(p, points) <= reach * HIGHLIGHT_FACTOR,
            Shape::Rect { rect } => {
                // Outline only, so a shape inside the rectangle stays reachable.
                let outer = rect.inflate(reach);
                let inner = rect.inflate(-reach);
                outer.contains(p, 0.0) && !(inner.w > 0.0 && inner.h > 0.0 && inner.contains(p, 0.0))
            }
            _ => self.bounds(text_extent).contains(p, slop),
        }
    }

    pub fn translate(&mut self, dx: f64, dy: f64) {
        let mv = |p: &mut Point| {
            p.x += dx;
            p.y += dy;
        };
        match &mut self.shape {
            Shape::Arrow { from, to } => {
                mv(from);
                mv(to);
            }
            Shape::Rect { rect } | Shape::Pixelate { rect } => {
                rect.x += dx;
                rect.y += dy;
            }
            Shape::Text { at, .. } => mv(at),
            Shape::Pen { points } | Shape::Highlighter { points } => points.iter_mut().for_each(mv),
        }
    }
}

/// Highlighter strokes are this many times wider than the chosen width.
pub const HIGHLIGHT_FACTOR: f64 = 3.0;

fn points_bounds(points: &[Point]) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in points {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    if points.is_empty() { Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 } } else { Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 } }
}

fn seg_dist(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 { 0.0 } else { (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0) };
    ((p.x - a.x - t * dx).powi(2) + (p.y - a.y - t * dy).powi(2)).sqrt()
}

fn polyline_dist(p: Point, pts: &[Point]) -> f64 {
    match pts {
        [] => f64::MAX,
        [only] => seg_dist(p, *only, *only),
        _ => pts.windows(2).map(|w| seg_dist(p, w[0], w[1])).fold(f64::MAX, f64::min),
    }
}

/// Everything undo/redo restores.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Doc {
    pub shapes: Vec<Annotation>,
    pub crop: Option<Rect>,
}

pub struct History {
    past: Vec<Doc>,
    future: Vec<Doc>,
}

impl History {
    pub fn new() -> Self {
        Self { past: Vec::new(), future: Vec::new() }
    }

    /// Call with the document as it was *before* a change.
    pub fn record(&mut self, before: Doc) {
        self.past.push(before);
        self.future.clear();
    }

    pub fn undo(&mut self, current: &mut Doc) -> bool {
        let Some(prev) = self.past.pop() else { return false };
        self.future.push(std::mem::replace(current, prev));
        true
    }

    pub fn redo(&mut self, current: &mut Doc) -> bool {
        let Some(next) = self.future.pop() else { return false };
        self.past.push(std::mem::replace(current, next));
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ann(shape: Shape) -> Annotation {
        Annotation { shape, color: Rgba::hex(0xff0000), width: 4.0 }
    }
    const NO_TEXT: fn(&str, f64) -> (f64, f64) = |_, s| (s, s);

    #[test]
    fn undo_redo_round_trip() {
        let mut doc = Doc::default();
        let mut h = History::new();
        h.record(doc.clone());
        doc.shapes.push(ann(Shape::Rect { rect: Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 } }));
        assert!(h.undo(&mut doc));
        assert!(doc.shapes.is_empty());
        assert!(h.redo(&mut doc));
        assert_eq!(doc.shapes.len(), 1);
        assert!(!h.redo(&mut doc));
    }

    #[test]
    fn rect_hit_is_outline_only() {
        let a = ann(Shape::Rect { rect: Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 } });
        assert!(a.hit(Point::new(0.0, 50.0), 2.0, NO_TEXT));
        assert!(!a.hit(Point::new(50.0, 50.0), 2.0, NO_TEXT));
    }

    #[test]
    fn arrow_hit_uses_segment_distance() {
        let a = ann(Shape::Arrow { from: Point::new(0.0, 0.0), to: Point::new(100.0, 100.0) });
        assert!(a.hit(Point::new(50.0, 52.0), 2.0, NO_TEXT));
        assert!(!a.hit(Point::new(90.0, 10.0), 2.0, NO_TEXT));
    }

    #[test]
    fn translate_moves_every_point() {
        let mut a = ann(Shape::Pen { points: vec![Point::new(1.0, 1.0), Point::new(2.0, 3.0)] });
        a.translate(10.0, -1.0);
        assert_eq!(a.shape, Shape::Pen { points: vec![Point::new(11.0, 0.0), Point::new(12.0, 2.0)] });
    }

    #[test]
    fn intersect_clips_crop() {
        let img = Rect { x: 0.0, y: 0.0, w: 100.0, h: 100.0 };
        let r = Rect { x: 80.0, y: -10.0, w: 50.0, h: 50.0 }.intersect(&img).unwrap();
        assert_eq!(r, Rect { x: 80.0, y: 0.0, w: 20.0, h: 40.0 });
    }
}
