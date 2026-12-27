use super::*;
use std::collections::VecDeque;
use std::io::Write;
use windows::Win32::Graphics::Direct2D::{Common::*, *};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::core::{Interface, Result};

const PIXEL_FORMAT: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_IGNORE,
};

pub(super) struct Renderer {
    target: ID2D1HwndRenderTarget,
    canvas: std::rc::Rc<canvas::native::Context>,
    size: D2D_SIZE_U,
    textures: VecDeque<(u64, u64, ID2D1Bitmap)>,
    hardware: bool,
    presented: bool,
    loading_session: Option<u64>,
}

impl Renderer {
    fn new(hwnd: HWND, size: D2D_SIZE_U) -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let window = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: size,
                // The reader already paces animation submissions. A second wait
                // here can turn a slightly late submission into a missed frame.
                presentOptions: D2D1_PRESENT_OPTIONS_RETAIN_CONTENTS | D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            };
            let mut properties = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_HARDWARE,
                pixelFormat: PIXEL_FORMAT,
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let (target, hardware) = match factory.CreateHwndRenderTarget(&properties, &window) {
                Ok(target) => (target, true),
                Err(_) => {
                    properties.r#type = D2D1_RENDER_TARGET_TYPE_SOFTWARE;
                    (factory.CreateHwndRenderTarget(&properties, &window)?, false)
                }
            };
            let canvas = canvas::native::Context::new(target.cast()?, factory)?;
            Ok(Self {
                target,
                canvas,
                size,
                textures: VecDeque::new(),
                hardware,
                presented: false,
                loading_session: None,
            })
        }
    }

    fn paint(&mut self, reader: &Reader, hwnd: HWND, window_dc: HDC, layout: &Layout, mut damage: RECT) -> Result<()> {
        let size = client_size(layout);
        if size.width != self.size.width || size.height != self.size.height {
            unsafe { self.target.Resize(&size)? };
            self.size = size;
            damage = layout.client;
        }
        unsafe {
            self.target.BeginDraw();
            self.target.PushAxisAlignedClip(&rectangle(damage), D2D1_ANTIALIAS_MODE_ALIASED);
            self.target.Clear(Some(&background()));
            self.target.PopAxisAlignedClip();
        }
        let result = self.scene(reader, hwnd, window_dc, layout, damage);
        let presented = unsafe { self.target.EndDraw(None, None) };
        result.and(presented)
    }

    fn scene(&mut self, reader: &Reader, hwnd: HWND, window_dc: HDC, layout: &Layout, damage: RECT) -> Result<()> {
        if reader.visible.is_none() {
            // Keep the existing composition target while a tab's raster is pending.
            // Switching to GDI here would refit the same radial labels differently.
            canvas::native::with_target(window_dc, &self.canvas, || {
                with_clip(window_dc, damage, || {
                    if !reader.status.is_empty() {
                        text(window_dc, layout.viewport, &reader.status, MUTED, layout.px(17));
                    }
                    reader.draw_chrome(hwnd, window_dc, layout, damage);
                });
            });
            return Ok(());
        }
        let page = reader.page_surface.as_ref().expect("page already prepared");
        let source = page.composite.as_ref().unwrap_or(&page.raster);
        let bounds = reader.view.bounds(fit(&page.frame, layout.viewport), layout.viewport);
        let turn = reader.page_animation.as_ref().and_then(PageAnimation::position);
        let clip = intersect(layout.viewport, damage);
        if let Some(clip) = clip {
            unsafe {
                self.target.PushAxisAlignedClip(&rectangle(clip), D2D1_ANTIALIAS_MODE_ALIASED);
            }
            let drawn: Result<()> = (|| {
                if let Some(drag) = &reader.page_drag {
                    let dx = drag.offset();
                    self.bitmap(source, offset(page.clip, dx, 0), clip)?;
                    if let Some((surface, bounds)) = reader.drag_neighbor_surface(drag) && dx != 0 {
                        let width = layout.viewport.right - layout.viewport.left;
                        self.bitmap(surface, offset(bounds, dx - dx.signum() * width, 0), clip)?;
                    }
                } else if let Some((travel, width, direction, _, _)) = turn
                    && let Some(animation) = &reader.page_animation
                {
                    self.bitmap(&animation.outgoing, offset(animation.clip, travel, 0), clip)?;
                    self.bitmap(source, offset(page.clip, travel - width * direction, 0), clip)?;
                } else {
                    self.bitmap(source, if page.bounds == bounds { page.clip } else { bounds }, clip)?;
                }
                Ok(())
            })();
            unsafe { self.target.PopAxisAlignedClip() };
            drawn?;
        }
        if (turn.is_some() || reader.page_drag.is_some() || reader.view_moving)
            && reader.turn_probe.as_ref().is_some_and(|probe| probe.hide_chrome)
        {
            return Ok(());
        }
        canvas::native::with_target(window_dc, &self.canvas, || {
            with_clip(window_dc, damage, || {
                if let Some(clip) = clip {
                    if let Some((_, _, direction, edge, progress)) = turn
                        && let Some(animation) = &reader.page_animation
                    {
                        with_clip(window_dc, clip, || animation.draw_edge(window_dc, edge, direction, progress));
                    } else if reader.page_drag.is_none() {
                        reader.ink.draw_live(window_dc, layout.ink_area(bounds), clip, reader.tool);
                    }
                }
                reader.draw_scene_transition(window_dc, layout, damage);
                reader.draw_chrome(hwnd, window_dc, layout, damage);
            });
        });
        Ok(())
    }

    fn bitmap(&mut self, surface: &Surface, bounds: RECT, clip: RECT) -> Result<()> {
        if intersect(bounds, clip).is_none() {
            return Ok(());
        }
        let bitmap = self.texture(surface)?;
        unsafe {
            self.target.DrawBitmap(&bitmap, Some(&rectangle(bounds)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
        }
        Ok(())
    }

    pub(super) fn warm_surface(&mut self, surface: &Surface) {
        let _ = self.texture(surface);
    }

    fn texture(&mut self, surface: &Surface) -> Result<ID2D1Bitmap> {
        let previous = self.textures.iter().position(|(id, _, _)| *id == surface.id)
            .and_then(|index| self.textures.remove(index));
        let pitch = (surface.width as u32).checked_mul(4)
            .ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG))?;
        let bitmap = match previous {
            Some((_, revision, bitmap)) if revision == surface.revision => bitmap,
            Some((_, revision, bitmap))
                if revision.checked_add(1) == Some(surface.revision)
                    && surface.patch.is_some_and(|patch| valid_patch(patch, surface.width, surface.height))
                    && surface.pixels.is_some() =>
            {
                let patch = surface.patch.unwrap();
                let pixels = surface.pixels.unwrap();
                let region = D2D_RECT_U { left: patch.left as u32, top: patch.top as u32,
                    right: patch.right as u32, bottom: patch.bottom as u32 };
                unsafe {
                    GdiFlush().ok()?;
                    let start = pixels.as_ptr().add(patch.top as usize * pitch as usize + patch.left as usize * 4);
                    bitmap.CopyFromMemory(Some(&region), start.cast(), pitch)?;
                }
                bitmap
            }
            _ => self.upload_surface(surface, pitch)?,
        };
        self.textures.push_back((surface.id, surface.revision, bitmap.clone()));
        if self.textures.len() > 4 {
            self.textures.pop_front();
        }
        Ok(bitmap)
    }

    fn upload_surface(&self, surface: &Surface, pitch: u32) -> Result<ID2D1Bitmap> {
        let readback;
        let pixels = if let Some(pixels) = surface.pixels {
            unsafe { GdiFlush().ok()? };
            pixels.as_ptr().cast_const()
        } else {
            readback = read_pixels(surface)?;
            readback.as_ptr()
        };
            unsafe {
                self.target.CreateBitmap(
                    D2D_SIZE_U { width: surface.width as u32, height: surface.height as u32 },
                    Some(pixels.cast()),
                    pitch,
                    &D2D1_BITMAP_PROPERTIES { pixelFormat: PIXEL_FORMAT, dpiX: 96.0, dpiY: 96.0 },
                )
            }
    }
}

impl Reader {
    pub(super) fn paint_direct2d(&mut self, hwnd: HWND, window_dc: HDC, layout: &Layout, damage: RECT) -> bool {
        let loading_tab = self.visible.is_none() && self.radial.showing_during_load();
        if self.page_grid_open() || (self.visible.is_none() && !loading_tab) {
            self.direct2d = None;
            return false;
        }
        if self.direct2d_unavailable
            || (loading_tab && self.direct2d.is_none())
            || (!loading_tab && self.page_surface.as_ref().is_none_or(|page| page.ink_version.is_none()))
            || layout.client.right <= 0 || layout.client.bottom <= 0
        {
            // GDI may paint over only part of the window. An old D2D target
            // retains its own contents, not those GDI pixels; discard it
            // so the next eligible paint creates a full fresh composition.
            self.direct2d = None;
            return false;
        }
        let (mut renderer, damage) = if let Some(renderer) = self.direct2d.take() {
            (renderer, damage)
        } else {
            match Renderer::new(hwnd, client_size(layout)) {
                Ok(renderer) => (renderer, layout.client),
                Err(error) => {
                    trace(format_args!("Direct2D initialization failed, using GDI: {error}"));
                    self.direct2d_unavailable = true;
                    return false;
                }
            }
        };
        if let Err(error) = renderer.paint(self, hwnd, window_dc, layout, damage) {
            self.direct2d_unavailable = error.code() != windows::Win32::Foundation::D2DERR_RECREATE_TARGET;
            trace(format_args!("Direct2D presentation failed: {error}"));
            repaint(hwnd);
            return false;
        }
        if loading_tab && renderer.loading_session != Some(self.session) {
            renderer.loading_session = Some(self.session);
            trace(format_args!("Direct2D retained during tab load (session {})", self.session));
        }
        if !renderer.presented {
            trace(format_args!("Direct2D presented ({})", if renderer.hardware { "hardware" } else { "software" }));
            renderer.presented = true;
        }
        self.direct2d = Some(renderer);
        true
    }
}

pub(super) fn trace(message: std::fmt::Arguments<'_>) {
    if let Some(path) = std::env::var_os("SCOREDRAW_RENDER_TRACE")
        && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(file, "{message}");
    }
}

fn valid_patch(patch: RECT, width: i32, height: i32) -> bool {
    patch.left >= 0 && patch.top >= 0 &&
        patch.right > patch.left && patch.bottom > patch.top &&
        patch.right <= width && patch.bottom <= height
}

fn client_size(layout: &Layout) -> D2D_SIZE_U {
    D2D_SIZE_U { width: layout.client.right as u32, height: layout.client.bottom as u32 }
}

fn rectangle(rect: RECT) -> D2D_RECT_F {
    D2D_RECT_F {
        left: rect.left as f32,
        top: rect.top as f32,
        right: rect.right as f32,
        bottom: rect.bottom as f32,
    }
}

fn background() -> D2D1_COLOR_F {
    let color = BACKGROUND.0;
    D2D1_COLOR_F {
        r: (color & 0xff) as f32 / 255.0,
        g: ((color >> 8) & 0xff) as f32 / 255.0,
        b: ((color >> 16) & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}

fn read_pixels(surface: &Surface) -> Result<Vec<u8>> {
    let mut pixels = vec![0; surface.width as usize * surface.height as usize * 4];
    let mut info = bitmap_info(surface.width, surface.height);
    unsafe {
        SelectObject(surface.dc, surface.previous);
        let rows = GetDIBits(
            surface.dc, surface.bitmap, 0, surface.height as u32,
            Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS,
        );
        SelectObject(surface.dc, surface.bitmap.into());
        if rows != surface.height {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_texture_upload_rejects_bad_geometry() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        assert!(valid_patch(rect(0, 0, 20, 30), 20, 30));
        assert!(valid_patch(rect(19, 29, 20, 30), 20, 30));
        for invalid in [rect(-1, 0, 10, 10), rect(0, -1, 10, 10), rect(0, 0, 21, 30),
            rect(0, 0, 20, 31), rect(1, 2, 1, 4), rect(5, 6, 3, 10), rect(0, 0, 0, 0)] {
            assert!(!valid_patch(invalid, 20, 30));
        }
    }

    #[test]
    fn fallback_discards_retained_direct2d_target_before_partial_redraw() {
        let _drawing = canvas::Startup::new().unwrap();
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw renderer fallback test"),
            WS_POPUP, 0, 0, 320, 400, None, None, None, None,
        ) }.unwrap();
        let layout = Layout::new(hwnd, false);
        let dc = unsafe { GetDC(Some(hwnd)) };
        let renderer = Renderer::new(hwnd, client_size(&layout)).unwrap();
        let frame = Arc::new(Frame { width: 4, height: 5, pixels: vec![255; 80] });
        let key = PageKey { session: 1, index: 0, width: 4, height: 5 };
        let mut reader = Reader {
            visible: Some((key, frame)), direct2d: Some(renderer), ..Reader::default()
        };
        // No usable page surface: this paint must go through GDI, making any
        // old Direct2D retained contents obsolete. The next eligible paint
        // creates a new renderer, using the existing full-client redraw path.
        let damage = RECT { left: 30, top: 50, right: 80, bottom: 90 };
        assert!(!reader.paint_direct2d(hwnd, dc, &layout, damage));
        let cleared = reader.direct2d.is_none() && !reader.direct2d_unavailable;
        drop(reader);
        unsafe {
            let _ = ReleaseDC(Some(hwnd), dc);
            let _ = DestroyWindow(hwnd);
        }
        assert!(cleared);
    }
}
