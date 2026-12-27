use super::{Path, TextStyle, argb};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use windows::Win32::{
    Foundation::{COLORREF, RECT},
    Graphics::{
        Direct2D::{Common::*, *},
        DirectWrite::*,
        Gdi::HDC,
        GdiPlus::{GdipGetPathPoints, GdipGetPathTypes, GdipGetPointCount, PointF, Ok as GDI_OK},
    },
};
use windows::core::{Result, w};
use windows_numerics::Vector2;

thread_local! {
    static ACTIVE: RefCell<Option<(HDC, Rc<Context>)>> = const { RefCell::new(None) };
}

pub(crate) fn current(dc: HDC) -> Option<Rc<Context>> {
    ACTIVE.with(|active| active.borrow().as_ref()
        .filter(|(target_dc, _)| *target_dc == dc)
        .map(|(_, context)| context.clone()))
}

pub(crate) fn with_target(dc: HDC, context: &Rc<Context>, draw: impl FnOnce()) {
    let old = ACTIVE.with(|active| active.replace(Some((dc, context.clone()))));
    draw();
    ACTIVE.with(|active| active.replace(old));
}

pub(crate) struct Context {
    target: ID2D1RenderTarget,
    factory: ID2D1Factory,
    write: IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    stroke: ID2D1StrokeStyle,
    layer: ID2D1Layer,
    formats: RefCell<HashMap<(i32, bool, TextStyle), IDWriteTextFormat>>,
    shadow_brushes: RefCell<HashMap<u8, ID2D1RadialGradientBrush>>,
}

impl Context {
    pub(crate) fn new(target: ID2D1RenderTarget, factory: ID2D1Factory) -> Result<Rc<Self>> {
        unsafe {
            let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let brush = target.CreateSolidColorBrush(&color(0xffffffff), None)?;
            let layer = target.CreateLayer(None)?;
            let stroke = factory.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                ..Default::default()
            }, None)?;
            Ok(Rc::new(Self { target, factory, write, brush, stroke, layer, formats: RefCell::default(), shadow_brushes: RefCell::default() }))
        }
    }

    pub(crate) fn push_clip(&self, bounds: RECT) {
        unsafe { self.target.PushAxisAlignedClip(&rect(bounds), D2D1_ANTIALIAS_MODE_ALIASED) };
    }

    pub(crate) fn pop_clip(&self) {
        unsafe { self.target.PopAxisAlignedClip() };
    }

    pub(crate) fn push_opacity(&self, bounds: RECT, opacity: f32) {
        unsafe {
            self.target.PushLayer(&D2D1_LAYER_PARAMETERS {
                contentBounds: rect(bounds),
                maskTransform: windows_numerics::Matrix3x2::identity(),
                opacity,
                ..Default::default()
            }, &self.layer);
        }
    }

    pub(crate) fn pop_opacity(&self) {
        unsafe { self.target.PopLayer() };
    }

    pub(crate) fn fill(&self, bounds: RECT, tint: COLORREF) {
        let r = rect(bounds);
        self.rectangle(r.left, r.top, r.right - r.left, r.bottom - r.top, argb(tint, 255));
    }

    pub(super) fn rectangle(&self, x: f32, y: f32, w: f32, h: f32, tint: u32) {
        unsafe {
            self.brush.SetColor(&color(tint));
            self.target.FillRectangle(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, &self.brush);
        }
    }

    pub(super) fn rounded(&self, bounds: RECT, diameter: i32, tint: u32) {
        let radius = diameter.min((bounds.right - bounds.left).min(bounds.bottom - bounds.top)).max(0) as f32 / 2.0;
        unsafe {
            self.brush.SetColor(&color(tint));
            self.target.FillRoundedRectangle(&D2D1_ROUNDED_RECT {
                rect: rect(bounds), radiusX: radius, radiusY: radius,
            }, &self.brush);
        }
    }

    pub(super) fn soft_shadow(&self, bounds: RECT, inner: f32) -> bool {
        let r = rect(bounds);
        let shape = D2D1_ELLIPSE {
            point: Vector2 { X: (r.left + r.right) / 2.0, Y: (r.top + r.bottom) / 2.0 },
            radiusX: (r.right - r.left) / 2.0,
            radiusY: (r.bottom - r.top) / 2.0,
        };
        if shape.radiusX <= 0.0 || shape.radiusY <= 0.0 { return true; }
        // Bucket only the ratio, not the position or size. At most 64 GPU
        // brushes exist per render target; moving the menu creates no brushes.
        let key = (inner.clamp(0.0, 0.98) * 64.0).round() as u8;
        let mut brushes = self.shadow_brushes.borrow_mut();
        unsafe {
            if let std::collections::hash_map::Entry::Vacant(slot) = brushes.entry(key) {
                let stops = super::shadow_profile(f32::from(key) / 64.0).map(|(position, alpha)|
                    D2D1_GRADIENT_STOP { position, color: color(argb(COLORREF(0), alpha)) });
                let Ok(collection) = self.target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else { return false; };
                let properties = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: shape.point, gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
                    radiusX: shape.radiusX, radiusY: shape.radiusY,
                };
                let Ok(brush) = self.target.CreateRadialGradientBrush(&properties, None, &collection) else { return false; };
                slot.insert(brush);
            }
            let brush = &brushes[&key];
            brush.SetCenter(shape.point);
            brush.SetRadiusX(shape.radiusX);
            brush.SetRadiusY(shape.radiusY);
            self.target.FillEllipse(&shape, brush);
        }
        true
    }

    pub(super) fn ellipse(&self, bounds: RECT, fill: u32, outline: u32, width: f32) {
        let r = rect(bounds);
        let mut shape = D2D1_ELLIPSE {
            point: Vector2 { X: (r.left + r.right) / 2.0, Y: (r.top + r.bottom) / 2.0 },
            radiusX: (r.right - r.left) / 2.0,
            radiusY: (r.bottom - r.top) / 2.0,
        };
        unsafe {
            self.brush.SetColor(&color(fill));
            self.target.FillEllipse(&shape, &self.brush);
            if width > 0.0 {
                shape.radiusX = (shape.radiusX - width / 2.0).max(0.0);
                shape.radiusY = (shape.radiusY - width / 2.0).max(0.0);
                self.brush.SetColor(&color(outline));
                self.target.DrawEllipse(&shape, &self.brush, width, &self.stroke);
            }
        }
    }

    pub(super) fn path(&self, path: &Path, tint: u32, stroke: Option<f32>) {
        if let Ok(geometry) = self.geometry(path) {
            unsafe {
                self.brush.SetColor(&color(tint));
                if let Some(width) = stroke {
                    self.target.DrawGeometry(&geometry, &self.brush, width, &self.stroke);
                } else {
                    self.target.FillGeometry(&geometry, &self.brush, None::<&ID2D1Brush>);
                }
            }
        }
    }

    pub(super) fn opaque_stroke<const N: usize>(
        &self,
        polygons: impl Iterator<Item = [PointF; N]>,
        dots: impl Iterator<Item = (f32, f32, f32)>,
        tint: u32,
    ) {
        unsafe {
            self.brush.SetColor(&color(tint));
            for polygon in polygons {
                let points = polygon.map(|p| Vector2 { X: p.X, Y: p.Y });
                let Ok(geometry) = self.factory.CreatePathGeometry() else { continue };
                let Ok(sink) = geometry.Open() else { continue };
                sink.BeginFigure(points[0], D2D1_FIGURE_BEGIN_FILLED);
                sink.AddLines(&points[1..]);
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                if sink.Close().is_ok() {
                    self.target.FillGeometry(&geometry, &self.brush, None::<&ID2D1Brush>);
                }
            }
            for (x, y, radius) in dots {
                self.target.FillEllipse(&D2D1_ELLIPSE {
                    point: Vector2 { X: x, Y: y }, radiusX: radius, radiusY: radius,
                }, &self.brush);
            }
        }
    }

    fn geometry(&self, path: &Path) -> Result<ID2D1PathGeometry> {
        unsafe {
            let geometry = self.factory.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            let mut count = 0;
            if GdipGetPointCount(path.0, &mut count) == GDI_OK && count > 0 {
                let mut points = vec![PointF::default(); count as usize];
                let mut kinds = vec![0; count as usize];
                if GdipGetPathPoints(path.0, points.as_mut_ptr(), count) == GDI_OK
                    && GdipGetPathTypes(path.0, &mut kinds) == GDI_OK
                {
                    let point = |index| {
                        let p: PointF = points[index];
                        Vector2 { X: p.X, Y: p.Y }
                    };
                    let mut open = false;
                    let mut i = 0;
                    while i < points.len() {
                        match kinds[i] & 7 {
                            0 => {
                                if open { sink.EndFigure(D2D1_FIGURE_END_OPEN); }
                                sink.BeginFigure(point(i), D2D1_FIGURE_BEGIN_FILLED);
                                open = true;
                            }
                            1 if open => sink.AddLine(point(i)),
                            3 if open && i + 2 < points.len() => {
                                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                                    point1: point(i), point2: point(i + 1), point3: point(i + 2),
                                });
                                i += 2;
                            }
                            _ => {}
                        }
                        if open && kinds[i] & 128 != 0 {
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            open = false;
                        }
                        i += 1;
                    }
                    if open { sink.EndFigure(D2D1_FIGURE_END_OPEN); }
                }
            }
            sink.Close()?;
            Ok(geometry)
        }
    }

    fn format(&self, size: i32, centered: bool, style: TextStyle) -> Result<IDWriteTextFormat> {
        let mut formats = self.formats.borrow_mut();
        if let Some(format) = formats.get(&(size, centered, style)) {
            return Ok(format.clone());
        }
        unsafe {
            let format = self.write.CreateTextFormat(w!("Segoe UI"), None::<&IDWriteFontCollection>,
                DWRITE_FONT_WEIGHT(style.weight()), if style.italic() { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL }, DWRITE_FONT_STRETCH_NORMAL,
                size as f32, w!("en-US"))?;
            format.SetTextAlignment(if centered { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let ellipsis = self.write.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &ellipsis)?;
            formats.insert((size, centered, style), format.clone());
            Ok(format)
        }
    }

    pub(crate) fn text_width(&self, label: &str, size: i32) -> Option<i32> {
        if label.is_empty() { return Some(0); }
        let label: Vec<u16> = label.encode_utf16().collect();
        let format = self.format(size, true, TextStyle::Regular).ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            let layout = self.write.CreateTextLayout(&label, &format, 16_384.0, size as f32 * 2.0).ok()?;
            layout.GetMetrics(&mut metrics).ok()?;
        }
        Some(metrics.widthIncludingTrailingWhitespace.ceil() as i32)
    }

    pub(crate) fn text(&self, bounds: RECT, label: &str, tint: COLORREF, mut size: i32, fit: bool, centered: bool, style: TextStyle) {
        let width = (bounds.right - bounds.left) as f32;
        let height = (bounds.bottom - bounds.top) as f32;
        if width <= 0.0 || height <= 0.0 { return; }
        let label: Vec<u16> = label.encode_utf16().collect();
        unsafe {
            if fit && let Ok(format) = self.format(size, centered, style)
                && let Ok(layout) = self.write.CreateTextLayout(&label, &format, 8192.0, height)
            {
                let mut metrics = DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() && metrics.width > width {
                    size = (size as f32 * width / metrics.width).floor().max(1.0) as i32;
                }
            }
            if let Ok(format) = self.format(size, centered, style) {
                self.brush.SetColor(&color(argb(tint, 255)));
                self.target.DrawText(&label, &format, &rect(bounds), &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            }
        }
    }
}

fn rect(bounds: RECT) -> D2D_RECT_F {
    D2D_RECT_F { left: bounds.left as f32, top: bounds.top as f32, right: bounds.right as f32, bottom: bounds.bottom as f32 }
}

fn color(argb: u32) -> D2D1_COLOR_F {
    let channel = |shift| ((argb >> shift) & 255u32) as f32 / 255.0;
    D2D1_COLOR_F { r: channel(16), g: channel(8), b: channel(0), a: channel(24) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{canvas, reader::Surface};
    use windows::Win32::Graphics::{
        Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        Gdi::{GetDC, GetPixel, ReleaseDC},
    };

    #[test]
    fn native_radial_shadow_fades_continuously_and_reuses_brush() {
        let _startup = canvas::Startup::new().unwrap();
        let bounds = RECT { right: 144, bottom: 144, ..Default::default() };
        unsafe {
            let screen = GetDC(None);
            let buffer = Surface::new(screen, 144, 144).unwrap();
            ReleaseDC(None, screen);
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0, dpiY: 96.0, ..Default::default()
            }).unwrap();
            target.BindDC(buffer.dc, &bounds).unwrap();
            use windows::core::Interface;
            let context = Context::new(target.cast().unwrap(), factory).unwrap();
            let shadow = RECT { left: 32, top: 32, right: 112, bottom: 112 };
            target.BeginDraw();
            target.Clear(Some(&color(0xffffffff)));
            assert!(context.soft_shadow(shadow, 0.75));
            assert!(context.soft_shadow(RECT { left: 2, top: 2, right: 22, bottom: 22 }, 0.75));
            assert_eq!(context.shadow_brushes.borrow().len(), 1);
            target.EndDraw(None, None).unwrap();
            let samples: Vec<_> = (102..=113).map(|x| GetPixel(buffer.dc, x, 72).0 & 255).collect();
            assert!(samples[0] < 235 && *samples.last().unwrap() == 255, "{:?}", samples);
            assert!(samples.windows(2).all(|pair| pair[0] <= pair[1]), "{:?}", samples);
            assert!(samples.windows(2).filter(|pair| pair[0] != pair[1]).count() >= 7, "{:?}", samples);
        }
    }

    #[test]
    fn native_canvas_draws_geometry_transparency_and_text() {
        let _startup = canvas::Startup::new().unwrap();
        let bounds = RECT { left: 0, top: 0, right: 144, bottom: 70 };
        unsafe {
            let screen = GetDC(None);
            let buffer = Surface::new(screen, 144, 70).unwrap();
            ReleaseDC(None, screen);
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            }).unwrap();
            target.BindDC(buffer.dc, &bounds).unwrap();
            use windows::core::Interface;
            let context = Context::new(target.cast().unwrap(), factory).unwrap();
            target.BeginDraw();
            target.Clear(Some(&color(0xff000000)));
            // Dirty-region intersection may be empty when an active stroke
            // lies outside a toast or toolbar repaint. Do not push an invalid
            // D2D opacity layer or invoke the draw callback.
            with_target(buffer.dc, &context, || {
                let canvas = canvas::Canvas::new(buffer.dc).unwrap();
                for bounds in [
                    RECT { left: 20, top: 4, right: 5, bottom: 24 },
                    RECT { left: 1, top: 4, right: 24, bottom: 4 },
                ] {
                    for opacity in [128, 255] {
                        assert!(canvas.stroke_group(bounds, opacity, |_| {
                            panic!("empty damage must not draw");
                        }));
                    }
                }
            });
            let box_rect = RECT { left: 6, top: 6, right: 32, bottom: 32 };
            context.push_opacity(box_rect, 0.5);
            context.rounded(box_rect, 8, 0xffff0000);
            context.rounded(box_rect, 8, 0xffff0000);
            context.pop_opacity();
            let path = Path::new().unwrap();
            path.line((48.0, 16.0), (68.0, 16.0));
            context.path(&path, 0xff00ff00, Some(4.0));
            let text_bounds = RECT { left: 84, top: 0, right: 144, bottom: 45 };
            context.text(text_bounds, "Text", COLORREF(0xffffff), 18, false, true, TextStyle::Regular);
            for style in [TextStyle::Regular, TextStyle::Medium, TextStyle::Semibold, TextStyle::Italic] {
                let format=context.format(18,true,style).unwrap();
                assert_eq!(format.GetFontWeight(),DWRITE_FONT_WEIGHT(style.weight()));
                assert_eq!(format.GetFontStyle(),if style.italic(){DWRITE_FONT_STYLE_ITALIC}else{DWRITE_FONT_STYLE_NORMAL});
            }
            assert_eq!(context.formats.borrow().len(),4);
            target.EndDraw(None, None).unwrap();
            assert!((120..=136).contains(&(GetPixel(buffer.dc, 16, 16).0 & 255)));
            assert!(GetPixel(buffer.dc, 56, 16).0 & 0xff00 > 0);
            assert!((6..40).any(|y| (84..144).any(|x| GetPixel(buffer.dc, x, y).0 != 0)));
        }
    }
}
