use super::*;

pub(super) const TIMER: usize = 14;
const MINIMUM: Duration = Duration::from_secs(1);
const PORTABLE_VERSION_LABEL: &str = concat!("v", env!("CARGO_PKG_VERSION"));

fn package_version(full_name: &str) -> Option<&str> {
    let (_, version_and_identity) = full_name.split_once('_')?;
    let (version, _) = version_and_identity.split_once('_')?;
    let parts: Vec<_> = version.split('.').collect();
    (parts.len() == 4 && parts.iter().all(|part| part.parse::<u16>().is_ok())).then_some(version)
}

pub(super) fn version_label() -> &'static str {
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
    use windows::core::PWSTR;
    static VERSION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let mut buffer = [0; 256];
        let mut count = buffer.len() as u32;
        unsafe { GetCurrentPackageFullName(&mut count, Some(PWSTR(buffer.as_mut_ptr()))) }.ok().ok()?;
        let name = String::from_utf16(buffer.get(..count.checked_sub(1)? as usize)?).ok()?;
        package_version(&name).map(|version| format!("v{version}"))
    }).as_deref().unwrap_or(PORTABLE_VERSION_LABEL)
}

fn draw_version(dc: HDC, area: RECT) {
    // Relative to the artwork so the caption scales with its fit on compact monitors.
    let width = area.right - area.left;
    let height = area.bottom - area.top;
    if width <= 0 || height <= 0 { return; }
    let right = area.right - width * 49 / 800;
    let center = area.top + height * 341 / 380;
    let size = (width * 14 / 800).max(1);
    let bounds = RECT { left: area.left + width / 2, right, top: center - size, bottom: center + size };
    let label = format!("{} {}", tr!("Versione", "Version"), version_label().trim_start_matches('v'));
    draw_text(dc, bounds, &label, COLORREF(0xa6bea9), size, false, DT_RIGHT);
}

/// The 1600px PNG already has 32px corner radii. GDI expects the diameter of
/// each corner ellipse, scaled to the actual drawn width, not just the DPI.
fn splash_corner_diameter(width: i32) -> i32 {
    ((width * 64 + 800) / 1600).max(1)
}

pub(super) struct Splash {
    window: HWND,
    _image: Box<canvas::Bitmap>,
    since: Instant,
}

impl Splash {
    pub(super) fn show(instance: HINSTANCE, main: HWND) -> Result<Self> {
        let image = Box::new(canvas::Bitmap::from_png(SPLASH_ART).ok_or_else(Error::from_thread)?);
        unsafe {
            let name = w!("ScoreDraw.Startup");
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: name,
                lpfnWndProc: Some(paint_window),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 { return Err(Error::from_thread()); }
            let monitor = MonitorFromWindow(main, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() { return Err(Error::from_thread()); }
            let dpi = GetDpiForWindow(main).max(96) as i32;
            let bounds = splash_bounds(info.rcWork, 800 * dpi / 96);
            let width = bounds.right - bounds.left;
            let height = bounds.bottom - bounds.top;
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                name, w!("ScoreDraw"), WS_POPUP,
                bounds.left, bounds.top, width, height, None, None, Some(instance),
                Some((&*image as *const canvas::Bitmap).cast()),
            )?;
            let diameter = splash_corner_diameter(width);
            let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
            if !region.is_invalid() && SetWindowRgn(window, Some(region), true) == 0 {
                let _ = DeleteObject(region.into());
            }
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(window);
            direct2d::trace(format_args!("Startup splash painted"));
            Ok(Self { window, _image: image, since: Instant::now() })
        }
    }

    pub(super) fn can_show_main(&self, ready: bool) -> bool {
        let elapsed = self.since.elapsed();
        let reveal = reveal_after(elapsed, ready);
        if reveal { direct2d::trace(format_args!("Startup splash visible for {:.1} ms", elapsed.as_secs_f64() * 1000.0)); }
        reveal
    }

    pub(super) fn arm_deadline(&self, main: HWND) {
        let remaining = MINIMUM.saturating_sub(self.since.elapsed());
        // One wake-up at the deadline, not another animation or frame loop.
        if !remaining.is_zero() {
            let _ = unsafe { SetTimer(Some(main), TIMER, remaining.as_millis() as u32 + 1, None) };
        }
    }
}

impl Drop for Splash {
    fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.window); } }
}

fn reveal_after(elapsed: Duration, ready: bool) -> bool { ready && elapsed >= MINIMUM }

unsafe extern "system" fn paint_window(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_NCCREATE => {
                let create = &*(lp.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                LRESULT(1)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                if !dc.is_invalid() {
                    let mut area = RECT::default();
                    let _ = GetClientRect(hwnd, &mut area);
                    fill(dc, paint.rcPaint, BACKGROUND);
                    let image = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const canvas::Bitmap;
                    if let Some(image) = image.as_ref() && let Some(canvas) = Canvas::new(dc) {
                        canvas.image(image, area);
                    }
                    draw_version(dc, area);
                }
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DefWindowProcW(hwnd, message, wp, lp)
            }
            _ => DefWindowProcW(hwnd, message, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_rounding_matches_the_artwork_at_each_scale() {
        assert_eq!(splash_corner_diameter(400), 16);
        assert_eq!(splash_corner_diameter(800), 32);
        assert_eq!(splash_corner_diameter(1200), 48);
        assert_eq!(splash_corner_diameter(1600), 64);
    }

    #[test]
    fn installed_splash_uses_the_package_version_when_available() {
        assert_eq!(package_version("ScoreDraw.Development_0.4.24.0_x64__abcdef"), Some("0.4.24.0"));
        assert_eq!(package_version("ScoreDraw"), None);
        assert_eq!(package_version("ScoreDraw_0.4.24_x64__abcdef"), None);
    }

    #[test]
    fn paints_the_build_version_in_the_lower_right() {
        let _canvas = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let surface = Surface::new(screen, 400, 190).unwrap();
        let area = RECT { right: 400, bottom: 190, ..RECT::default() };
        fill(surface.dc, area, BACKGROUND);
        draw_version(surface.dc, area);
        assert!(PORTABLE_VERSION_LABEL.ends_with(env!("CARGO_PKG_VERSION")));
        assert!((163..180).any(|y| (320..377).any(|x| unsafe { GetPixel(surface.dc, x, y) } != BACKGROUND)));
        assert_eq!(unsafe { GetPixel(surface.dc, 120, 172) }, BACKGROUND);
        drop(surface);
        unsafe { ReleaseDC(None, screen); }
    }

    #[test]
    fn waits_for_both_a_full_second_and_the_main_window() {
        assert!(!reveal_after(Duration::from_millis(999), true));
        assert!(!reveal_after(Duration::from_secs(2), false));
        assert!(reveal_after(Duration::from_secs(1), true));
        assert!(reveal_after(Duration::from_secs(2), true));
    }
}
