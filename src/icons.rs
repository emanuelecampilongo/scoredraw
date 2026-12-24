use crate::canvas::{self, Canvas, Path};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::HDC;


// Primer Octicons mark-github-16. See THIRD_PARTY_NOTICES.md.
pub fn draw_github_mark(dc: HDC, rect: RECT, size: f32) {
    let (Some(canvas), Some(path)) = (Canvas::new(dc), Path::new()) else { return };
    let size = size.min((rect.right - rect.left).min(rect.bottom - rect.top) as f32);
    if size <= 0.0 { return; }
    let left = (rect.left + rect.right) as f32 * 0.5 - size * 0.5;
    let top = (rect.top + rect.bottom) as f32 * 0.5 - size * 0.5;
    let at = |x: f32, y: f32| (left + x * size / 16.0, top + y * size / 16.0);
    path.curve(at(8.0, 0.0), at(3.58, 0.0), at(0.0, 3.58), at(0.0, 8.0));
    path.curve(at(0.0, 8.0), at(0.0, 11.54), at(2.29, 14.53), at(5.47, 15.59));
    path.curve(at(5.47, 15.59), at(5.87, 15.66), at(6.02, 15.42), at(6.02, 15.21));
    path.curve(at(6.02, 15.21), at(6.02, 15.02), at(6.01, 14.39), at(6.01, 13.72));
    path.curve(at(6.01, 13.72), at(4.0, 14.09), at(3.48, 13.23), at(3.32, 12.78));
    path.curve(at(3.32, 12.78), at(3.23, 12.55), at(2.84, 11.84), at(2.5, 11.65));
    path.curve(at(2.5, 11.65), at(2.22, 11.5), at(1.82, 11.13), at(2.49, 11.12));
    path.curve(at(2.49, 11.12), at(3.12, 11.11), at(3.57, 11.7), at(3.72, 11.94));
    path.curve(at(3.72, 11.94), at(4.44, 13.15), at(5.59, 12.81), at(6.05, 12.6));
    path.curve(at(6.05, 12.6), at(6.12, 12.08), at(6.33, 11.73), at(6.56, 11.53));
    path.curve(at(6.56, 11.53), at(4.78, 11.33), at(2.92, 10.64), at(2.92, 7.58));
    path.curve(at(2.92, 7.58), at(2.92, 6.71), at(3.23, 5.99), at(3.74, 5.43));
    path.curve(at(3.74, 5.43), at(3.66, 5.23), at(3.38, 4.41), at(3.82, 3.31));
    path.curve(at(3.82, 3.31), at(3.82, 3.31), at(4.49, 3.1), at(6.02, 4.13));
    path.curve(at(6.02, 4.13), at(6.66, 3.95), at(7.34, 3.86), at(8.02, 3.86));
    path.curve(at(8.02, 3.86), at(8.7, 3.86), at(9.38, 3.95), at(10.02, 4.13));
    path.curve(at(10.02, 4.13), at(11.55, 3.09), at(12.22, 3.31), at(12.22, 3.31));
    path.curve(at(12.22, 3.31), at(12.66, 4.41), at(12.38, 5.23), at(12.3, 5.43));
    path.curve(at(12.3, 5.43), at(12.81, 5.99), at(13.12, 6.7), at(13.12, 7.58));
    path.curve(at(13.12, 7.58), at(13.12, 10.65), at(11.25, 11.33), at(9.47, 11.53));
    path.curve(at(9.47, 11.53), at(9.76, 11.78), at(10.01, 12.26), at(10.01, 13.01));
    path.curve(at(10.01, 13.01), at(10.01, 14.08), at(10.0, 14.94), at(10.0, 15.21));
    path.curve(at(10.0, 15.21), at(10.0, 15.42), at(10.15, 15.67), at(10.55, 15.59));
    path.curve(at(10.55, 15.59), at(13.806, 14.491), at(15.999, 11.437), at(16.0, 8.0));
    path.curve(at(16.0, 8.0), at(16.0, 3.58), at(12.42, 0.0), at(8.0, 0.0));
    path.close();
    canvas.fill_path(&path, 0xffff_ffff);
}

mod lucide;
pub use lucide::Glyph;

#[derive(Clone, Copy)]
enum Segment {
    Move(f32, f32),
    Line(f32, f32),
    Curve(f32, f32, f32, f32, f32, f32),
    Close,
}

pub fn draw(dc: HDC, glyph: Glyph, rect: RECT, size: f32, color: COLORREF) {
    if let Some(canvas) = Canvas::new(dc) {
        draw_on(&canvas, glyph, rect, size, color);
    }
}

pub fn draw_on(canvas: &Canvas, glyph: Glyph, rect: RECT, size: f32, color: COLORREF) {
    draw_on_transformed(canvas, glyph, rect, size, color, 0.0, 255);
}

/// Rotate the vector geometry about its own center and fade the stroke.
/// No intermediate bitmap or world transform shared with other controls.
pub(crate) fn draw_on_transformed(canvas: &Canvas, glyph: Glyph, rect: RECT,
    size: f32, color: COLORREF, angle: f32, alpha: u8) {
    if alpha == 0 { return; }
    let Some(path) = Path::new() else { return };
    let size = size.min((rect.right - rect.left).min(rect.bottom - rect.top) as f32);
    if size <= 0.0 {
        return;
    }
    let center = ((rect.left + rect.right) as f32 / 2.0, (rect.top + rect.bottom) as f32 / 2.0);
    let (sin, cos) = if angle == 0.0 { (0.0, 1.0) } else { angle.sin_cos() };
    let point = |x, y| {
        if angle == 0.0 { return (center.0 - size / 2.0 + x * size / 24.0, center.1 - size / 2.0 + y * size / 24.0); }
        let (x, y) = ((x - 12.0) * size / 24.0, (y - 12.0) * size / 24.0);
        (center.0 + x * cos - y * sin, center.1 + x * sin + y * cos)
    };
    let mut current = (0.0, 0.0);
    for &segment in glyph.path() {
        match segment {
            Segment::Move(x, y) => {
                path.start();
                current = point(x, y);
            }
            Segment::Line(x, y) => {
                let end = point(x, y);
                path.line(current, end);
                current = end;
            }
            Segment::Curve(x1, y1, x2, y2, x3, y3) => {
                let end = point(x3, y3);
                path.curve(current, point(x1, y1), point(x2, y2), end);
                current = end;
            }
            Segment::Close => path.close(),
        }
    }
    let color = canvas::argb(color, alpha);
    canvas.stroke_path(&path, color, (size / 12.0).max(1.25));
}
