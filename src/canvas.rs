use std::ptr::null_mut;
use windows::Win32::Foundation::{COLORREF, E_FAIL, RECT};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::Graphics::GdiPlus::{self as gdi, *};
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Shell::SHCreateMemStream;

pub(crate) mod native;

/// Shared typography roles, interpreted identically by GDI and DirectWrite.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum TextStyle {
    #[default]
    Regular,
    Medium,
    Semibold,
    Italic,
}
impl TextStyle {
    pub(crate) fn weight(self) -> i32 {
        match self { Self::Regular | Self::Italic => 400, Self::Medium => 500, Self::Semibold => 600 }
    }
    pub(crate) fn italic(self) -> bool { self == Self::Italic }
}

pub struct Startup(usize);

impl Startup {
    pub fn new() -> windows::core::Result<Self> {
        let mut token = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        if unsafe { GdiplusStartup(&mut token, &input, null_mut()) } == gdi::Ok {
            Result::Ok(Self(token))
        } else {
            Err(windows::core::Error::new(
                E_FAIL,
                tr!(
                    "Impossibile inizializzare il disegno vettoriale.",
                    "Couldn’t start the drawing engine."
                ),
            ))
        }
    }
}

impl Drop for Startup {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) };
    }
}

/// A continuous radial alpha profile. The visible halo starts at the disc
/// edge, drops gently, and reaches zero at the outer boundary.
pub(crate) fn shadow_profile(inner: f32) -> [(f32, u8); 6] {
    let edge = inner.clamp(0.0, 0.98);
    let at = |t: f32| edge + (1.0 - edge) * t;
    [(0.0, 38), (edge, 35), (at(0.23), 25), (at(0.48), 14),
        (at(0.73), 5), (1.0, 0)]
}

pub struct Canvas(
    *mut GpGraphics,
    Option<std::rc::Rc<native::Context>>,
    std::cell::Cell<u32>,
);

impl Canvas {
    pub(crate) fn opaque_stroke<const N: usize>(
        &self,
        polygons: impl Iterator<Item = [PointF; N]>,
        dots: impl Iterator<Item = (f32, f32, f32)>,
        color: u32,
    ) {
        if let Some(context) = &self.1 {
            context.opaque_stroke(polygons, dots, color);
            return;
        }
        self.brush(color, |brush| unsafe {
            for polygon in polygons {
                GdipFillPolygon(self.0, brush, polygon.as_ptr(), N as i32, FillModeWinding);
            }
            for (x, y, radius) in dots {
                GdipFillEllipse(self.0, brush, x - radius, y - radius, radius * 2.0, radius * 2.0);
            }
        });
    }

    pub(crate) fn stroke_group(&self, bounds: RECT, opacity: u8, draw: impl FnOnce(&Self)) -> bool {
        // An unrelated dirty rectangle may not overlap the stroke. Reject
        // empty or inverted bounds before either backend opens an opacity layer.
        if bounds.right <= bounds.left || bounds.bottom <= bounds.top { return true; }
        if opacity == 255 {
            draw(self);
            return true;
        }
        if let Some(context) = &self.1 {
            context.push_opacity(bounds, f32::from(opacity) / 255.0);
            draw(self);
            context.pop_opacity();
            return true;
        }
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        // GDI+ has no general opacity layer. Paint the opaque stroke into a
        // premultiplied bitmap of just its affected region and blend it once.
        const PREMULTIPLIED_BGRA: i32 = 0x000e_200b;
        unsafe {
            let mut bitmap = null_mut();
            if GdipCreateBitmapFromScan0(width, height, 0, PREMULTIPLIED_BGRA, None, &mut bitmap) != gdi::Ok {
                return false;
            }
            let mut graphics = null_mut();
            let mut attributes = null_mut();
            let ready = GdipGetImageGraphicsContext(bitmap.cast(), &mut graphics) == gdi::Ok
                && GdipCreateImageAttributes(&mut attributes) == gdi::Ok;
            let result = if ready {
                let canvas = Self(graphics, None, std::cell::Cell::new(0));
                GdipGraphicsClear(graphics, 0);
                GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
                GdipTranslateWorldTransform(graphics, -bounds.left as f32, -bounds.top as f32, MatrixOrderAppend);
                draw(&canvas);
                drop(canvas);
                graphics = null_mut();
                let mut matrix = ColorMatrix::default();
                for i in [0, 6, 12, 24] { matrix.m[i] = 1.0; }
                matrix.m[18] = f32::from(opacity) / 255.0;
                GdipSetImageAttributesColorMatrix(attributes, ColorAdjustTypeBitmap, true,
                    &matrix, null_mut(), ColorMatrixFlagsDefault) == gdi::Ok
                    && GdipDrawImageRectRectI(self.0, bitmap.cast(), bounds.left, bounds.top,
                        width, height, 0, 0, width, height, UnitPixel, attributes, 0, null_mut()) == gdi::Ok
            } else { false };
            if !graphics.is_null() { GdipDeleteGraphics(graphics); }
            if !attributes.is_null() { GdipDisposeImageAttributes(attributes); }
            GdipDisposeImage(bitmap.cast());
            result
        }
    }

    pub fn new(dc: HDC) -> Option<Self> {
        if let Some(context) = native::current(dc) {
            return Some(Self(null_mut(), Some(context), std::cell::Cell::new(0)));
        }
        let mut graphics = null_mut();
        unsafe {
            if GdipCreateFromHDC(dc, &mut graphics) != gdi::Ok {
                return None;
            }
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        }
        Some(Self(graphics, None, std::cell::Cell::new(0)))
    }

    pub fn clip(&self, rect: RECT) {
        if let Some(context) = &self.1 {
            context.push_clip(rect);
            self.2.set(self.2.get() + 1);
            return;
        }
        unsafe {
            GdipSetClipRectI(
                self.0,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                CombineModeIntersect,
            );
        }
    }

    pub fn image(&self, bitmap: &Bitmap, rect: RECT) {
        if self.0.is_null() { return; }
        unsafe {
            GdipSetInterpolationMode(self.0, InterpolationModeHighQualityBicubic);
            GdipSetPixelOffsetMode(self.0, PixelOffsetModeHalf);
            GdipDrawImageRectI(
                self.0,
                bitmap.image,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    pub fn rectangle(&self, x: f32, y: f32, w: f32, h: f32, color: u32) {
        if let Some(context) = &self.1 {
            context.rectangle(x, y, w, h, color);
            return;
        }
        self.brush(color, |brush| unsafe {
            GdipFillRectangle(self.0, brush, x, y, w, h);
        });
    }

    /// Draw a true radial gradient without allocating an offscreen bitmap.
    /// Direct2D retains reusable brushes; GDI+ uses its native path gradient.
    pub(crate) fn soft_shadow(&self, rect: RECT, inner: f32) -> bool {
        if let Some(context) = &self.1 { return context.soft_shadow(rect, inner); }
        let (x, y) = (rect.left as f32, rect.top as f32);
        let (w, h) = ((rect.right - rect.left) as f32, (rect.bottom - rect.top) as f32);
        if w <= 0.0 || h <= 0.0 { return true; }
        let Some(path) = Path::new() else { return false; };
        unsafe {
            if GdipAddPathEllipse(path.0, x, y, w, h) != gdi::Ok { return false; }
            let mut brush = null_mut();
            if GdipCreatePathGradientFromPath(path.0, &mut brush) != gdi::Ok { return false; }
            let profile = shadow_profile(inner);
            // GDI+ positions run boundary to center, opposite to Direct2D.
            let positions = std::array::from_fn::<_, 6, _>(|i| 1.0 - profile[5 - i].0);
            let colors = std::array::from_fn::<_, 6, _>(|i| argb(COLORREF(0), profile[5 - i].1));
            let success = GdipSetPathGradientPresetBlend(brush, colors.as_ptr(), positions.as_ptr(), 6) == gdi::Ok
                && GdipFillEllipse(self.0, brush.cast(), x, y, w, h) == gdi::Ok;
            GdipDeleteBrush(brush.cast());
            success
        }
    }

    pub fn ellipse(&self, rect: RECT, fill: u32, outline: u32, width: f32) {
        if let Some(context) = &self.1 {
            context.ellipse(rect, fill, outline, width);
            return;
        }
        unsafe { GdipSetSmoothingMode(self.0, SmoothingModeAntiAlias8x8) };
        let x = rect.left as f32;
        let y = rect.top as f32;
        let w = (rect.right - rect.left) as f32;
        let h = (rect.bottom - rect.top) as f32;
        self.brush(fill, |brush| unsafe {
            GdipFillEllipse(self.0, brush, x, y, w, h);
        });
        if width > 0.0 {
            let mut pen = null_mut();
            unsafe {
                if GdipCreatePen1(outline, width, UnitPixel, &mut pen) == gdi::Ok {
                    GdipDrawEllipse(
                        self.0,
                        pen,
                        x + width / 2.0,
                        y + width / 2.0,
                        w - width,
                        h - width,
                    );
                    GdipDeletePen(pen);
                }
            }
        }
    }

    pub fn rounded_rectangle(&self, rect: RECT, diameter: i32, color: u32) -> bool {
        if let Some(context) = &self.1 {
            context.rounded(rect, diameter, color);
            return true;
        }
        self.rounded_rectangle_path(rect, diameter, color, None)
    }

    pub fn bordered_round_rectangle(&self, rect: RECT, diameter: i32, fill: u32, border: u32, width: f32) -> bool {
        // Keep the entire stroke in the damage rectangle; the translucent
        // fill blends directly onto the page, not onto an opaque underlay.
        let inset = (width / 2.0).ceil() as i32;
        let inside = RECT { left: rect.left + inset, top: rect.top + inset,
            right: rect.right - inset, bottom: rect.bottom - inset };
        self.rounded_rectangle_path(inside, diameter.saturating_sub(2 * inset),
            fill, Some((border, width)))
    }

    fn rounded_rectangle_path(&self, rect: RECT, diameter: i32, color: u32,
        stroke: Option<(u32, f32)>) -> bool
    {
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        let diameter = diameter.clamp(0, width.min(height)) as f32;
        let (left, top, right, bottom) = (rect.left as f32, rect.top as f32, rect.right as f32, rect.bottom as f32);
        if diameter <= 1.0 {
            self.rectangle(left, top, width as f32, height as f32, color);
            return true;
        }
        let Some(path) = Path::new() else { return false };
        unsafe {
            GdipSetSmoothingMode(self.0, SmoothingModeAntiAlias8x8);
            GdipAddPathArc(path.0, left, top, diameter, diameter, 180.0, 90.0);
            GdipAddPathArc(path.0, right - diameter, top, diameter, diameter, 270.0, 90.0);
            GdipAddPathArc(path.0, right - diameter, bottom - diameter, diameter, diameter, 0.0, 90.0);
            GdipAddPathArc(path.0, left, bottom - diameter, diameter, diameter, 90.0, 90.0);
        }
        path.close();
        self.fill_path(&path, color);
        if let Some((border, width)) = stroke {
            self.stroke_path(&path, border, width);
        }
        true
    }

    pub fn fill_path(&self, path: &Path, color: u32) {
        if let Some(context) = &self.1 {
            context.path(path, color, None);
            return;
        }
        self.brush(color, |brush| unsafe {
            GdipFillPath(self.0, brush, path.0);
        });
    }

    pub fn stroke_path(&self, path: &Path, color: u32, width: f32) {
        if let Some(context) = &self.1 {
            context.path(path, color, Some(width));
            return;
        }
        let mut pen = null_mut();
        unsafe {
            if GdipCreatePen1(color, width, UnitPixel, &mut pen) == gdi::Ok {
                GdipSetPenLineJoin(pen, LineJoinRound);
                GdipSetPenStartCap(pen, LineCapRound);
                GdipSetPenEndCap(pen, LineCapRound);
                GdipDrawPath(self.0, pen, path.0);
                GdipDeletePen(pen);
            }
        }
    }

    fn brush(&self, color: u32, action: impl FnOnce(*mut GpBrush)) {
        let mut brush = null_mut();
        unsafe {
            if GdipCreateSolidFill(color, &mut brush) == gdi::Ok {
                action(brush.cast());
                GdipDeleteBrush(brush.cast());
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        if let Some(context) = &self.1 {
            for _ in 0..self.2.get() { context.pop_clip(); }
        } else {
            unsafe { GdipDeleteGraphics(self.0) };
        }
    }
}

pub struct Bitmap {
    image: *mut GpImage,
    _stream: IStream,
}

impl Bitmap {
    pub fn from_png(bytes: &[u8]) -> Option<Self> {
        let stream = unsafe { SHCreateMemStream(Some(bytes)) }?;
        let mut bitmap = null_mut();
        if unsafe { GdipCreateBitmapFromStream(&stream, &mut bitmap) } != gdi::Ok {
            return None;
        }
        // GDI+ can keep reading the stream until the image is disposed.
        Some(Self {
            image: bitmap.cast(),
            _stream: stream,
        })
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.image) };
    }
}

pub struct Path(*mut GpPath);

impl Path {
    pub fn new() -> Option<Self> {
        let mut path = null_mut();
        (unsafe { GdipCreatePath(FillModeWinding, &mut path) } == gdi::Ok).then_some(Self(path))
    }

    pub fn polygon(&self, points: &[PointF]) {
        unsafe {
            GdipAddPathPolygon(self.0, points.as_ptr(), points.len() as i32);
        }
    }

    pub fn start(&self) {
        unsafe { GdipStartPathFigure(self.0) };
    }

    pub fn close(&self) {
        unsafe { GdipClosePathFigure(self.0) };
    }

    pub fn line(&self, (x1, y1): (f32, f32), (x2, y2): (f32, f32)) {
        unsafe { GdipAddPathLine(self.0, x1, y1, x2, y2) };
    }

    pub fn curve(
        &self,
        (x1, y1): (f32, f32),
        (x2, y2): (f32, f32),
        (x3, y3): (f32, f32),
        (x4, y4): (f32, f32),
    ) {
        unsafe { GdipAddPathBezier(self.0, x1, y1, x2, y2, x3, y3, x4, y4) };
    }

    pub fn dot(&self, x: f32, y: f32, radius: f32) {
        unsafe {
            GdipAddPathEllipse(self.0, x - radius, y - radius, 2.0 * radius, 2.0 * radius);
        }
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { GdipDeletePath(self.0) };
        }
    }
}

pub fn argb(color: COLORREF, opacity: u8) -> u32 {
    let rgb = color.0 & 0x00ff_ffff;
    (u32::from(opacity) << 24) | ((rgb & 255) << 16) | (rgb & 0xff00) | (rgb >> 16)
}
