use super::*;
use crate::canvas::TextStyle;

const HEIGHT: i32 = 42;
const CAPTION_WIDTH: i32 = 43;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Menu {
    File,
    Edit,
    Annotations,
    Documents,
    TabContext(usize),
    View,
    Tools,
    Help,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Menu(Menu),
    Minimize,
    Maximize,
    Close,
}

pub(super) fn chrome_target_enabled(target: Target, organizer: bool) -> bool {
    !organizer || !matches!(target, Target::Menu(_))
}

#[derive(Clone, Copy)]
pub struct Strip {
    pub rect: RECT,
    scale: f32,
}

impl Strip {
    pub fn new(client: RECT, scale: f32) -> Self {
        let scale = scale.min((client.right - client.left) as f32 / 480.0);
        Self {
            rect: RECT {
                bottom: (HEIGHT as f32 * scale).round() as i32,
                ..client
            },
            scale,
        }
    }

    pub(super) fn document_px(self, dp: i32) -> i32 { self.px(dp) }

    pub(super) fn document_space(self) -> RECT {
        let left = self.tabs().last().map_or(self.rect.left, |(_, _, rect)| rect.right) + self.px(4);
        let right = self.rect.right - self.px(3 * CAPTION_WIDTH + 5);
        RECT { left, right, top: self.px(5), bottom: self.rect.bottom - self.px(5) }
    }

    fn px(self, dp: i32) -> i32 {
        (dp as f32 * self.scale).round() as i32
    }

    fn tabs(self) -> impl Iterator<Item = (Menu, &'static str, RECT)> {
        let menus = [
            (Menu::File, "File", 48),
            (Menu::Edit, tr!("Modifica", "Edit"), 73),
            (Menu::View, tr!("Vista", "View"), 56),
            (Menu::Tools, tr!("Strumenti", "Tools"), 83),
            (Menu::Help, "?", 36),
        ];
        let mut left = self.px(8);
        menus.into_iter().map(move |(menu, title, width)| {
            let right = left + self.px(width);
            let bounds = RECT {
                left,
                right,
                top: self.px(4),
                bottom: self.rect.bottom - self.px(4),
            };
            left = right;
            (menu, title, bounds)
        })
    }

    fn captions(self) -> impl Iterator<Item = (Target, RECT)> {
        [Target::Close, Target::Maximize, Target::Minimize]
            .into_iter()
            .enumerate()
            .map(move |(i, button)| {
                let right = self.rect.right - self.px(i as i32 * CAPTION_WIDTH);
                let left = self.rect.right - self.px((i as i32 + 1) * CAPTION_WIDTH);
                (
                    button,
                    RECT {
                        left,
                        right,
                        ..self.rect
                    },
                )
            })
    }

    pub fn hit(self, point: POINT) -> Option<Target> {
        self.captions()
            .find_map(|(button, rect)| inside(rect, point).then_some(button))
            .or_else(|| {
                self.tabs()
                    .find_map(|(menu, _, rect)| inside(rect, point).then_some(Target::Menu(menu)))
            })
    }

    pub fn draw(
        self,
        dc: HDC,
        caption: &str,
        hover: Option<Target>,
        active: Option<Menu>,
        maximized: bool,
        menus_disabled: bool,
    ) {
        fill(dc, self.rect, PANEL);
        let rule = RECT {
            top: self.rect.bottom - 1,
            ..self.rect
        };
        fill(dc, rule, MENU_BORDER);
        let mut caption_left = 0;
        for (menu, title, bounds) in self.tabs() {
            let selected = !menus_disabled && (active == Some(menu) || (menu == Menu::Edit && active == Some(Menu::Annotations)));
            if selected || !menus_disabled && hover == Some(Target::Menu(menu)) {
                rounded(dc, bounds, SURFACE, self.px(12));
            }
            text(
                dc,
                bounds,
                title,
                if menus_disabled { DISABLED_TEXT } else if selected { ACCENT } else { TEXT },
                self.px(14),
            );
            caption_left = bounds.right + self.px(13);
        }
        let mut caption_right = self.rect.right;
        for (button, bounds) in self.captions() {
            let hovered = hover == Some(button);
            if hovered {
                fill(
                    dc,
                    bounds,
                    if button == Target::Close {
                        COLORREF(0x3b36b3)
                    } else {
                        SURFACE
                    },
                );
            }
            let glyph = match button {
                Target::Minimize => Glyph::Minus,
                Target::Maximize if maximized => Glyph::Restore,
                Target::Maximize => Glyph::Square,
                Target::Close => Glyph::X,
                Target::Menu(_) => continue,
            };
            icons::draw(dc, glyph, bounds, 15.0 * self.scale, TEXT);
            caption_right = bounds.left - self.px(11);
        }
        if caption_right - caption_left >= self.px(54) {
            text_style(
                dc,
                RECT {
                    left: caption_left,
                    right: caption_right,
                    ..self.rect
                },
                caption,
                MUTED,
                self.px(13),
                TextStyle::Medium,
            );
        }
    }
}

// ScoreDraw owns the title bar and its three buttons. Keep the native sizing and
// system-command styles, but do not ask DWM to create a second caption.
pub(super) const READER_WINDOW_STYLE: WINDOW_STYLE =
    WINDOW_STYLE((WS_OVERLAPPEDWINDOW.0 & !WS_CAPTION.0) | WS_CLIPCHILDREN.0);

// Windows can otherwise continue treating a borderless maximized window as
// full-screen after the concert ends. Explicitly classify our own HWND.
pub(super) fn mark_windowed(hwnd: HWND) {
    unsafe {
        let _ = SetPropW(hwnd, w!("NonRudeHWND"),
            Some(windows::Win32::Foundation::HANDLE(1usize as *mut c_void)));
    }
}

fn mark_shell_fullscreen(hwnd: HWND, fullscreen: bool) {
    use windows::Win32::UI::Shell::{ITaskbarList2, TaskbarList};
    let taskbar: Result<ITaskbarList2> = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) };
    if let Ok(taskbar) = taskbar {
        unsafe {
            if taskbar.HrInit().is_ok() { let _ = taskbar.MarkFullscreenWindow(hwnd, fullscreen); }
        }
    }
}

pub(super) fn enter_fullscreen(hwnd: HWND, bounds: RECT) {
    unsafe {
        let _ = RemovePropW(hwnd, w!("NonRudeHWND"));
        SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN).0 as isize);
        let _ = SetWindowPos(hwnd, None, bounds.left, bounds.top,
            bounds.right - bounds.left, bounds.bottom - bounds.top,
            SWP_FRAMECHANGED | SWP_NOZORDER);
    }
    mark_shell_fullscreen(hwnd, true);
}

// Preserve the invisible DWM resizing insets from the real windowed frame.
// A maximized restore can otherwise retain the full-monitor outer bounds
// after the shell temporarily lowered its taskbar during fullscreen.
#[derive(Clone, Copy, Default)]
pub(super) struct WindowFrameInsets {
    edges: [i32; 4],
    dpi: u32,
}

impl WindowFrameInsets {
    pub(super) fn capture(hwnd: HWND) -> Self {
        use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
        let mut outer = RECT::default();
        let mut visible = RECT::default();
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1);
        let edges = unsafe {
            if GetWindowRect(hwnd, &mut outer).is_ok()
                && DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&mut visible as *mut RECT).cast(), size_of::<RECT>() as u32).is_ok()
            {
                [visible.left - outer.left, visible.top - outer.top,
                    outer.right - visible.right, outer.bottom - visible.bottom].map(|n| n.clamp(0, 64))
            } else { [0; 4] }
        };
        Self { edges, dpi }
    }

    fn maximized_bounds(self, work: RECT, dpi: u32) -> RECT {
        let factor = dpi.max(1) as f32 / self.dpi.max(1) as f32;
        let [left, top, right, bottom] = self.edges.map(|n| (n as f32 * factor).round() as i32);
        RECT { left: work.left - left, top: work.top - top,
            right: work.right + right, bottom: work.bottom + bottom }
    }
}

pub(super) fn restore_windowed(hwnd: HWND, placement: &WINDOWPLACEMENT, frame: WindowFrameInsets) {
    // Restore the frame before applying workspace-relative WINDOWPLACEMENT.
    // Mark as non-fullscreen before the native resize and maximize sequence.
    mark_windowed(hwnd);
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, (READER_WINDOW_STYLE | WS_VISIBLE).0 as isize);
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = SetWindowPlacement(hwnd, placement);
        if placement.showCmd == SW_SHOWMAXIMIZED.0 as u32 {
            if !IsZoomed(hwnd).as_bool() { let _ = ShowWindow(hwnd, SW_MAXIMIZE); }
            let display = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(display, &mut monitor).as_bool() {
                let bounds = frame.maximized_bounds(monitor.rcWork, GetDpiForWindow(hwnd));
                // The native placement contains the restored (not maximized)
                // rectangle; explicitly restore the maximized work-area size.
                let _ = SetWindowPos(hwnd, None, bounds.left, bounds.top,
                    bounds.right - bounds.left, bounds.bottom - bounds.top,
                    SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    mark_shell_fullscreen(hwnd, false);
}

fn enabled(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0 }
}

fn top_resize_hit(client: RECT, point: POINT, border: i32) -> Option<i32> {
    (point.y < client.top + border).then(|| {
        if point.x < client.left + border {
            HTTOPLEFT as i32
        } else if point.x >= client.right - border {
            HTTOPRIGHT as i32
        } else {
            HTTOP as i32
        }
    })
}

pub fn frame_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_NCCALCSIZE | WM_NCHITTEST) || !enabled(hwnd) {
        return None;
    }
    unsafe {
        if msg == WM_NCCALCSIZE {
            let rect = if wp.0 == 0 {
                lp.0 as *mut RECT
            } else {
                (lp.0 as *mut NCCALCSIZE_PARAMS).cast::<RECT>()
            };
            let proposed = *rect;
            DefWindowProcW(hwnd, msg, wp, lp);
            // Preserve monitor-edge clipping when maximized, but reserve
            // only the sizing inset, not the native caption height.
            let side_inset = ((*rect).left - proposed.left).max(0);
            let maximized = IsZoomed(hwnd).as_bool();
            (*rect).top = proposed.top + if maximized { side_inset } else { 0 };
            // A maximized custom frame must never paint over the taskbar.
            if maximized {
                let display = MonitorFromRect(&proposed, MONITOR_DEFAULTTONEAREST);
                let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if GetMonitorInfoW(display, &mut monitor).as_bool() {
                    let clipped = RECT {
                        left: (*rect).left.max(monitor.rcWork.left),
                        top: (*rect).top.max(monitor.rcWork.top),
                        right: (*rect).right.min(monitor.rcWork.right),
                        bottom: (*rect).bottom.min(monitor.rcWork.bottom),
                    };
                    if clipped.left < clipped.right && clipped.top < clipped.bottom {
                        *rect = clipped;
                    }
                }
            }
            return Some(LRESULT(0));
        }
        let mut point = point_from_mouse(lp);
        let _ = ScreenToClient(hwnd, &mut point);
        let layout = Layout::new(hwnd, false);
        if !IsZoomed(hwnd).as_bool() {
            let mut bounds = RECT::default();
            let mut origin = POINT::default();
            let border = if GetWindowRect(hwnd, &mut bounds).is_ok()
                && ClientToScreen(hwnd, &mut origin).as_bool()
            {
                (origin.x - bounds.left).max(1)
            } else {
                1
            };
            if let Some(code) = top_resize_hit(layout.client, point, border) {
                return Some(LRESULT(code as isize));
            }
        }
        if !inside(layout.client, point) {
            return None;
        }
        let strip = layout.strip?;
        let code = if inside(strip.rect, point) && strip.hit(point).is_none() {
            HTCAPTION
        } else {
            HTCLIENT
        };
        Some(LRESULT(code as isize))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn organizer_disables_menus_but_keeps_all_window_controls() {
        for target in [Target::Minimize, Target::Maximize, Target::Close] {
            assert!(chrome_target_enabled(target, true));
        }
        for menu in [Menu::File, Menu::Edit, Menu::View, Menu::Tools, Menu::Help, Menu::Documents, Menu::TabContext(0)] {
            assert!(!chrome_target_enabled(Target::Menu(menu), true));
            assert!(chrome_target_enabled(Target::Menu(menu), false));
        }
    }

    #[test]
    fn custom_window_has_sizing_styles_without_native_caption() {
        assert_eq!(READER_WINDOW_STYLE.0 & WS_CAPTION.0, 0);
        for flag in [WS_THICKFRAME, WS_SYSMENU, WS_MINIMIZEBOX, WS_MAXIMIZEBOX] {
            assert_ne!(READER_WINDOW_STYLE.0 & flag.0, 0);
        }
    }

    #[test]
    fn maximized_bounds_exclude_taskbar_and_scale_invisible_frame_insets() {
        let frame = WindowFrameInsets { edges: [7, 7, 7, 7], dpi: 96 };
        let work = RECT { left: 0, top: 0, right: 1718, bottom: 872 };
        assert_eq!(frame.maximized_bounds(work, 96), RECT { left: -7, top: -7, right: 1725, bottom: 879 });
        let secondary = RECT { left: -1600, top: 60, right: 0, bottom: 960 };
        assert_eq!(frame.maximized_bounds(secondary, 144), RECT { left: -1611, top: 49, right: 11, bottom: 971 });
    }

    #[test]
    fn fullscreen_round_trips_normal_and_maximized_window_placement() {
        unsafe extern "system" fn test_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            frame_message(hwnd, msg, wp, lp).unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
        }
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = w!("ScoreDrawFullscreenPlacementQA");
            let wc = WNDCLASSW { hInstance: instance.into(), lpszClassName: class,
                lpfnWndProc: Some(test_proc), ..Default::default() };
            assert_ne!(RegisterClassW(&wc), 0);
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE::default(), class, w!("ScoreDraw fullscreen QA"),
                READER_WINDOW_STYLE, 80, 90, 600, 500, None, None, Some(instance.into()), None).unwrap();
            let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            assert!(GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut monitor).as_bool());
            mark_windowed(hwnd);
            for mode in [SW_SHOWNORMAL, SW_MAXIMIZE] {
                let _ = ShowWindow(hwnd, mode);
                let mut before = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                GetWindowPlacement(hwnd, &mut before).unwrap();
                let mut normal = RECT::default();
                GetWindowRect(hwnd, &mut normal).unwrap();
                let frame = WindowFrameInsets::capture(hwnd);
                for _ in 0..3 {
                    enter_fullscreen(hwnd, monitor.rcMonitor);
                    let mut full = RECT::default();
                    GetWindowRect(hwnd, &mut full).unwrap();
                    assert_eq!(full, monitor.rcMonitor);
                    restore_windowed(hwnd, &before, frame);
                    let mut after = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                    GetWindowPlacement(hwnd, &mut after).unwrap();
                    assert_eq!(after.showCmd, before.showCmd);
                    let mut bounds = RECT::default();
                    GetWindowRect(hwnd, &mut bounds).unwrap();
                    assert_eq!(after.rcNormalPosition, before.rcNormalPosition);
                    let expected = if mode == SW_MAXIMIZE {
                        frame.maximized_bounds(monitor.rcWork, GetDpiForWindow(hwnd))
                    } else { normal };
                    assert_eq!(bounds, expected);
                    assert!(!GetPropW(hwnd, w!("NonRudeHWND")).is_invalid());
                    let mut client = RECT::default();
                    GetClientRect(hwnd, &mut client).unwrap();
                    let mut top_left = POINT { x: client.left, y: client.top };
                    let mut bottom_right = POINT { x: client.right, y: client.bottom };
                    assert!(ClientToScreen(hwnd, &mut top_left).as_bool());
                    assert!(ClientToScreen(hwnd, &mut bottom_right).as_bool());
                    if IsZoomed(hwnd).as_bool() {
                        assert!(top_left.x >= monitor.rcWork.left && top_left.y >= monitor.rcWork.top);
                        assert!(bottom_right.x <= monitor.rcWork.right && bottom_right.y <= monitor.rcWork.bottom);
                    }
                }
            }
            let _ = RemovePropW(hwnd, w!("NonRudeHWND"));
            DestroyWindow(hwnd).unwrap();
            UnregisterClassW(class, Some(instance.into())).unwrap();
        }
    }

    #[test]
    fn restored_top_edge_resizes_without_stealing_caption_button_center() {
        let client = RECT { left: 0, top: 0, right: 800, bottom: 600 };
        assert_eq!(top_resize_hit(client, POINT { x: 2, y: 1 }, 8), Some(HTTOPLEFT as i32));
        assert_eq!(top_resize_hit(client, POINT { x: 400, y: 1 }, 8), Some(HTTOP as i32));
        assert_eq!(top_resize_hit(client, POINT { x: 798, y: 1 }, 8), Some(HTTOPRIGHT as i32));
        let close_center = POINT { x: 778, y: 21 };
        assert_eq!(top_resize_hit(client, close_center, 8), None);
        assert_eq!(Strip::new(client, 1.0).hit(close_center), Some(Target::Close));
    }
}


impl Reader {
    pub(super) fn update_chrome_hover(&mut self, hwnd: HWND, point: POINT) {
        // Most pointer events are on the page. Skip building the strip geometry there.
        if self.chrome_hover.is_none() && point.y > 125 {
            return;
        }
        let Some(strip) = Layout::new(hwnd, false).strip else {
            return;
        };
        let hovering = strip.hit(point).filter(|target| chrome_target_enabled(*target, self.organizer_open()));
        if self.chrome_hover != hovering {

            self.chrome_hover = hovering;
            repaint_rect(hwnd, strip.rect);
        }
    }

    pub(super) fn chrome_contact(&mut self, hwnd: HWND, msg: u32, id: u32, point: POINT) -> bool {
        if self.document_contact(hwnd, msg, id, point) { return true; }
        if self.fullscreen.is_some() || (msg == WM_POINTERDOWN && point.y > 125) {
            return false;
        }
        match (msg, self.chrome_press) {
            (WM_POINTERDOWN, None) => {
                let Some(target) = Layout::new(hwnd, false)
                    .strip
                    .and_then(|strip| strip.hit(point))
                else {
                    return false;
                };
                if !chrome_target_enabled(target, self.organizer_open()) { return true; }
                self.chrome_press = Some((id, target));
                true
            }
            (WM_POINTERUPDATE, Some((contact, _))) if contact == id => true,
            (WM_POINTERUP, Some((contact, target))) if contact == id => {
                self.chrome_press = None;
                if Layout::new(hwnd, false)
                    .strip
                    .and_then(|strip| strip.hit(point))
                    == Some(target)
                {
                    self.invoke_chrome(hwnd, target);
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn cancel_chrome_press(&mut self, id: u32) {
        if self.chrome_press.is_some_and(|(contact, _)| contact == id) {
            self.chrome_press = None;
        }
    }

    fn invoke_chrome(&mut self, hwnd: HWND, target: Target) {
        let system = match target {
            Target::Menu(menu) => {
                if self.organizer_open() { return; }
                let open = self.chrome_menu == Some(menu)
                    || menu == Menu::Edit && self.chrome_menu == Some(Menu::Annotations);
                self.chrome_menu = (!open).then_some(menu);
                repaint(hwnd);
                return;
            }
            Target::Minimize => SC_MINIMIZE,
            Target::Maximize if unsafe { IsZoomed(hwnd) }.as_bool() => SC_RESTORE,
            Target::Maximize => SC_MAXIMIZE,
            Target::Close => SC_CLOSE,
        };
        let _ = unsafe {
            PostMessageW(
                Some(hwnd),
                WM_SYSCOMMAND,
                WPARAM(system as usize),
                LPARAM(0),
            )
        };
    }
}

impl Reader {
    pub(super) fn chrome_card(&self, layout: &Layout) -> Option<overlay::Card> {
        self.chrome_card_for(layout, self.chrome_menu?)
    }

    pub(super) fn chrome_card_for(&self, layout: &Layout, menu: Menu) -> Option<overlay::Card> {
        use Command as C;
        use Event as E;
        if self.organizer_open() { return None; }
        let strip = layout.strip?;
        if menu == Menu::Documents { return self.document_card(layout, strip); }
        if let Menu::TabContext(index) = menu { return self.tab_context_card(layout, strip, index); }
        let parent = if menu == Menu::Annotations { Menu::Edit } else { menu };
        let (_, _, anchor) = strip.tabs().find(|(id, _, _)| *id == parent)?;
        let s = self.total > 0;
        let has_options = s && self.tool.has_options();
        let tool = if has_options { trf!(
            "Opzioni · {}",
            "Options · {}",
            Command::Tool(self.tool).label()
        ) } else { tr!("Opzioni strumento corrente", "Current tool options").into() };
        let entries: &[(&str, Glyph, Event, bool)] = match menu {
            Menu::File => &[
                (
                    tr!("Apri PDF…", "Open PDF…"),
                    Glyph::FolderOpen,
                    E::Command(C::Open),
                    true,
                ),
                (
                    tr!("Scalette…", "Setlists…"),
                    Glyph::List,
                    E::Command(C::Library),
                    true,
                ),
                (
                    tr!("Salva", "Save"),
                    Glyph::Save,
                    E::SavePdf(false),
                    self.can_save_annotations(),
                ),
                (
                    tr!("Salva con nome…", "Save as…"),
                    Glyph::SaveAs,
                    E::SavePdf(true),
                    self.can_save_annotations(),
                ),
                (
                    tr!("Rendi permanente la scaletta…", "Make setlist changes permanent…"),
                    Glyph::Save,
                    E::Finalize,
                    self.can_save_annotations(),
                ),
                (
                    tr!("Chiudi scheda", "Close tab"),
                    Glyph::X,
                    E::CloseDocument,
                    self.can_close_current_document(),
                ),
                (
                    tr!("Vai alla Home", "Go to Home"),
                    Glyph::Home,
                    E::ShowHome,
                    !self.workspace.tabs.is_empty() && !self.showing_workspace_home && !self.tab_mutation_blocked(),
                ),
            ],
            Menu::Edit => &[
                (
                    tr!("Modifica PDF", "Edit PDF"),
                    Glyph::EditPdf,
                    E::OrganizePages,
                    self.can_organize_pages(),
                ),
                (
                    tr!("Annulla", "Cancel"),
                    Glyph::Undo,
                    E::Command(C::Undo),
                    self.can_undo(),
                ),
                (
                    tr!("Ripeti", "Redo"),
                    Glyph::Redo,
                    E::Command(C::Redo),
                    self.can_redo(),
                ),
                (
                    tr!("Elimina oggetto selezionato", "Delete selected object"),
                    Glyph::Trash,
                    E::DeleteShape,
                    self.can_delete_shape(),
                ),
                (
                    tr!("Annotazioni…", "Annotations…"),
                    Glyph::Pencil,
                    E::Annotations,
                    self.visible.is_some(),
                ),
                (
                    tr!("Preferenze…", "Settings…"),
                    Glyph::Sliders,
                    E::Advanced,
                    true,
                ),
            ],
            Menu::Documents | Menu::TabContext(_) => unreachable!(),
            Menu::Annotations => &[
                (
                    if self.annotations_hidden {
                        tr!("Mostra annotazioni di ScoreDraw", "Show ScoreDraw annotations")
                    } else {
                        tr!("Nascondi annotazioni di ScoreDraw", "Hide ScoreDraw annotations")
                    },
                    if self.annotations_hidden { Glyph::EyeOff } else { Glyph::Eye },
                    E::ToggleAnnotations,
                    self.visible.is_some(),
                ),
                (
                    tr!("Rendi permanenti…", "Make permanent…"),
                    Glyph::Save,
                    E::FlattenAnnotations,
                    self.can_save_annotations(),
                ),
                (
                    tr!("Elimina annotazioni…", "Delete annotations…"),
                    Glyph::Trash,
                    E::DeleteAnnotations,
                    self.can_save_annotations(),
                ),
            ],
            Menu::View => &[
                (
                    tr!("Schermo intero", "Full screen"),
                    Glyph::Expand,
                    E::Command(C::Fullscreen),
                    s,
                ),
                (
                    tr!("Vai a pagina…", "Go to page…"),
                    Glyph::FileText,
                    E::Sheet(Sheet::Page),
                    s,
                ),
                (
                    tr!("Segnalibri", "Bookmarks"),
                    Glyph::Bookmark,
                    E::Sheet(Sheet::Bookmarks),
                    s,
                ),
                (
                    tr!("Adatta pagina", "Fit page"),
                    Glyph::Minimize,
                    E::ResetZoom,
                    s && self.view.zoom() > 1.0,
                ),
            ],
            Menu::Tools => &[
                (
                    tr!("Metronomo", "Metronome"),
                    Glyph::Metronome,
                    E::Command(C::Metronome),
                    self.visible.is_some(),
                ),
                (
                    tr!("Accordatore", "Tuner"),
                    Glyph::Gauge,
                    E::Command(C::Tuner),
                    self.visible.is_some(),
                ),
                (
                    &tool,
                    C::Tool(self.tool).icon(),
                    E::Command(C::Settings),
                    has_options,
                ),
            ],
            Menu::Help => &[
                (tr!("Manuale utente", "User manual"), Glyph::BookOpen, E::UserManual, true),
                (tr!("Informazioni", "About"), Glyph::Info, E::About, true),
                (
                    tr!("Segnalazioni…", "Feedback…"),
                    Glyph::FileText,
                    E::Feedback,
                    true,
                ),
            ],
        };
        let entries = entries.iter().filter(|entry| self.concert || entry.2 != E::Finalize);
        let px = |x| strip.px(x);
        let popup_y = strip.rect.bottom + px(3) - px((4.0 * (1.0 - self.overlay.popup_opacity)).round() as i32);
        let gap = px(3);
        // Keep room for the child without moving the parent when it opens.
        let width_dp = if matches!(menu, Menu::Edit | Menu::Annotations) {
            (((layout.client.right - anchor.left - gap) as f32 / strip.scale / 2.0) as i32).clamp(120, 300)
        } else {
            300
        };
        let width = px(width_dp);
        let x = anchor.left.min((layout.client.right - width).max(0));
        let (x, y) = if menu == Menu::Annotations {
            let edit = self.chrome_card_for(layout, Menu::Edit)?;
            let annotation = edit.buttons.iter().find(|row| row.event == E::Annotations)?;
            (edit.rect.right + gap, annotation.rect.top - px(8))
        } else {
            (x, popup_y)
        };
        let mut card = overlay::Card::new(
            x,
            y,
            width,
            px(16 + 53 * entries.clone().count() as i32 + if menu == Menu::File { 12 } else { 0 }),
            strip.scale,
            None,
        );
        card.opacity = self.overlay.popup_opacity;
        for (i, &(label, icon, event, enabled)) in entries.enumerate() {
            let row = 8 + 53 * i as i32;
            if menu == Menu::File && event == E::CloseDocument {
                let top = y + px(row + 4);
                card.separators.push(RECT { left: x + px(14), right: x + width - px(14),
                    top, bottom: top + px(1).max(1) });
            }
            let shift = if menu == Menu::File && matches!(event, E::CloseDocument | E::ShowHome) { 12 } else { 0 };
            card.menu_item([8, row + shift, width_dp - 16, 48], label, icon, event, enabled);
            if event == E::Annotations {
                if let Some(row) = card.buttons.last() {
                    card.labels.push(overlay::Label {
                        rect: RECT { left: row.rect.right - px(24), right: row.rect.right - px(8), ..row.rect },
                        text: "›".into(), size: 19, muted: !enabled, dark: false, style: TextStyle::Regular,
                    });
                }
            }
        }
        Some(card)
    }
}
