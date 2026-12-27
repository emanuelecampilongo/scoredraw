use crate::reader::{
    ACCENT, BACKGROUND, DISABLED_TEXT, PANEL, SURFACE, TEXT, fill, inside, point_from_mouse, rounded, text,
};
use std::cell::RefCell;
use windows::Win32::Foundation::{
    COLORREF, GlobalFree, HANDLE, HINSTANCE, HWND, LPARAM, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Controls::{
    DRAWITEMSTRUCT, EM_SETLIMITTEXT, EM_SETSEL, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, ODT_BUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, HSTRING, Result};

pub const BUTTON: u16 = 0x0080;
pub const EDIT: u16 = 0x0081;
pub const LABEL: u16 = 0x0082;
pub const LIST: u16 = 0x0083;
// Template-only roles for native static labels; strip both before Win32 sees the child style.
const LABEL_HEADING: u32 = 0x8000_0000;
const LABEL_NOTE: u32 = 0x4000_0000;
const LABEL_ROLE_MASK: u32 = LABEL_HEADING | LABEL_NOTE;
const FEEDBACK_ADDRESS_ID: u16 = 153;
const FEEDBACK_COPY: u16 = 151;
pub(crate) const ABOUT_APP_SITE: u16 = 221;
pub(crate) const ABOUT_SOURCE: u16 = 222;
pub(crate) const ABOUT_AUTHOR_SITE: u16 = 223;
pub(crate) const ABOUT_VERSION_LABEL: u16 = 224;
pub(crate) const ABOUT_COPY_VERSION: u16 = 225;
const FEEDBACK_ADDRESS: EditField = EditField {
    id: FEEDBACK_ADDRESS_ID,
    bounds: [13, 42, 252, 27],
};

pub struct Control<'a> {
    pub id: u16,
    pub class: u16,
    pub rect: [u16; 4],
    pub title: &'a str,
    pub style: u32,
}

impl<'a> Control<'a> {
    pub fn label(id: u16, rect: [u16; 4], title: &'a str) -> Self {
        const SS_NOPREFIX: u32 = 0x80;
        Self {
            id,
            class: LABEL,
            rect,
            title,
            style: SS_NOPREFIX,
        }
    }

    pub fn heading(id: u16, rect: [u16; 4], title: &'a str) -> Self {
        let mut label = Self::label(id, rect, title);
        label.style |= LABEL_HEADING;
        label
    }

    pub fn note(id: u16, rect: [u16; 4], title: &'a str) -> Self {
        let mut label = Self::label(id, rect, title);
        label.style |= LABEL_NOTE;
        label
    }

    pub fn button(id: u16, rect: [u16; 4], title: &'a str) -> Self {
        Self {
            id,
            class: BUTTON,
            rect,
            title,
            style: WS_TABSTOP.0,
        }
    }
}

#[derive(Default)]
struct DialogFonts(RefCell<Vec<HFONT>>);

impl Drop for DialogFonts {
    fn drop(&mut self) {
        // DialogBox has returned, including destruction of all children that use these fonts.
        for font in self.0.get_mut().drain(..) {
            let _ = unsafe { DeleteObject(font.into()) };
        }
    }
}

fn style_label_font(label: HWND, role: u32, owned: &DialogFonts) {
    if !matches!(role, LABEL_HEADING | LABEL_NOTE) { return; }
    unsafe {
        let inherited = HFONT(SendMessageW(label, WM_GETFONT, None, None).0 as _);
        if inherited.is_invalid() { return; }
        let mut metrics = LOGFONTW::default();
        if GetObjectW(inherited.into(), size_of::<LOGFONTW>() as i32, Some((&raw mut metrics).cast())) == 0 {
            return;
        }
        // Keep the native dialog font metrics, DPI, charset and face exactly as inherited.
        metrics.lfWeight = if role == LABEL_HEADING { 500 } else { 400 };
        metrics.lfItalic = u8::from(role == LABEL_NOTE);
        let font = CreateFontIndirectW(&metrics);
        if !font.is_invalid() {
            owned.0.borrow_mut().push(font);
            let _ = SendMessageW(label, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(0)));
        }
    }
}

pub fn show(
    owner: HWND,
    title: &str,
    size: [u16; 2],
    controls: &[Control<'_>],
    callback: DLGPROC,
    data: LPARAM,
) -> Result<isize> {
    // A Vec<u32> ensures the dialog starts on a DWORD boundary.
    // Each item is independently DWORD-aligned in the template.
    let mut words = Vec::new();
    let style = (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN).0
        | DS_MODALFRAME as u32
        | DS_SETFONT as u32
        | DS_CENTER as u32;
    dword(&mut words, style);
    dword(&mut words, 0);
    words.extend_from_slice(&[controls.len() as u16, 0, 0, size[0], size[1], 0, 0]);
    wide(&mut words, title);
    words.push(10);
    wide(&mut words, "Segoe UI");
    for control in controls {
        if words.len() % 2 != 0 {
            words.push(0);
        }
        let kind = control.style & 15;
        let styled = if control.class == BUTTON && kind <= BS_DEFPUSHBUTTON as u32 {
            (control.style & !15) | BS_OWNERDRAW as u32
        } else {
            control.style
        };
        let native_style = if control.class == LABEL { styled & !LABEL_ROLE_MASK } else { styled };
        dword(&mut words, (WS_CHILD | WS_VISIBLE).0 | native_style);
        dword(&mut words, 0);
        words.extend_from_slice(&control.rect);
        words.extend_from_slice(&[control.id, 0xffff, control.class]);
        wide(&mut words, control.title);
        words.push(0);
    }
    let template: Vec<u32> = words
        .chunks(2)
        .map(|pair| u32::from(pair[0]) | (u32::from(pair.get(1).copied().unwrap_or(0)) << 16))
        .collect();
    let module = unsafe { GetModuleHandleW(None)? };
    let fonts = DialogFonts::default();
    let init = (callback, data, controls, &fonts);
    let result = unsafe {
        DialogBoxIndirectParamW(
            Some(HINSTANCE(module.0)),
            template.as_ptr().cast(),
            Some(owner),
            Some(themed),
            LPARAM((&raw const init) as isize),
        )
    };
    if result == -1 {
        Err(Error::from_thread())
    } else {
        Ok(result)
    }
}

const BUTTON_HOVER_SUBCLASS: usize = 0x5344_2211;

pub(crate) fn button_hovered(hwnd: HWND) -> bool {
    unsafe { !GetPropW(hwnd, windows::core::w!("ScoreDraw.ButtonHover")).0.is_null() }
}

pub(crate) fn track_button_hover(button: HWND) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    let _ = unsafe { SetWindowSubclass(button, Some(button_hover_proc), BUTTON_HOVER_SUBCLASS, 0) };
}

unsafe extern "system" fn button_hover_proc(
    hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{IsWindowEnabled, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
        Shell::{DefSubclassProc, RemoveWindowSubclass},
    };
    unsafe {
        let marker = windows::core::w!("ScoreDraw.ButtonHover");
        let hovered = button_hovered(hwnd);
        match message {
            WM_ERASEBKGND => return windows::Win32::Foundation::LRESULT(1),
            WM_MOUSEMOVE if !hovered && IsWindowEnabled(hwnd).as_bool() => {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE,
                    hwndTrack: hwnd, dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut tracking).is_ok() {
                    let _ = SetPropW(hwnd, marker, Some(HANDLE(1usize as _)));
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE if hovered => {
                let _ = RemovePropW(hwnd, marker);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_ENABLE if wp.0 == 0 && hovered => {
                let _ = RemovePropW(hwnd, marker);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_NCDESTROY => {
                let _ = RemovePropW(hwnd, marker);
                let _ = RemoveWindowSubclass(hwnd, Some(button_hover_proc), id);
            }
            _ => {}
        }
        // Move/leave only change our hover state. Native handling is still
        // needed for drag-out while pressed, focus, capture and actual clicks.
        if message == WM_MOUSEMOVE && wp.0 & 1 == 0 {
            return windows::Win32::Foundation::LRESULT(0);
        }
        DefSubclassProc(hwnd, message, wp, lp)
    }
}

thread_local! {
    static DIALOGS: RefCell<std::collections::HashMap<isize, DLGPROC>> = RefCell::default();
}

#[cfg(test)]
thread_local! {
    static DIALOG_PREVIEW: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn apply_dark_titlebar(hwnd: HWND) {
    // The DWM keeps its native caption, drag, system menu, and active/inactive states. If unsupported, leave the system caption untouched.
    let enabled = 1i32;
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const enabled).cast(),
            size_of::<i32>() as u32,
        );
    }
}

pub(crate) fn dark_title(hwnd: HWND) {
    apply_dark_titlebar(hwnd);
}

unsafe extern "system" fn themed(hwnd: HWND, msg: u32, wp: WPARAM, mut lp: LPARAM) -> isize {
    let key = hwnd.0 as isize;
    if msg == WM_INITDIALOG {
        let (callback, payload, controls, fonts) = unsafe { *(lp.0 as *const (DLGPROC, LPARAM, &[Control<'_>], &DialogFonts)) };
        DIALOGS.with(|dialogs| {
            dialogs.borrow_mut().insert(key, callback);
        });
        lp = payload;
        apply_dark_titlebar(hwnd);
        unsafe {
            for control in controls {
                if control.class == LABEL && control.style & LABEL_ROLE_MASK != 0
                    && let Ok(label) = GetDlgItem(Some(hwnd), i32::from(control.id))
                {
                    style_label_font(label, control.style & LABEL_ROLE_MASK, fonts);
                }
                let kind = control.style & 15;
                if control.class == BUTTON
                    && (kind <= BS_DEFPUSHBUTTON as u32 || kind == BS_OWNERDRAW as u32)
                    && let Ok(button) = GetDlgItem(Some(hwnd), i32::from(control.id))
                {
                    track_button_hover(button);
                }
            }
            if GetDlgItem(Some(hwnd), 1).is_ok() {
                SendMessageW(hwnd, DM_SETDEFID, Some(WPARAM(1)), None);
            }
        }
    }
    let callback = DIALOGS.with(|dialogs| {
        let mut dialogs = dialogs.borrow_mut();
        if msg == WM_NCDESTROY {
            dialogs.remove(&key).flatten()
        } else {
            dialogs.get(&key).copied().flatten()
        }
    });
    unsafe {
        match msg {
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let dc = HDC(wp.0 as _);
                let address = msg == WM_CTLCOLORSTATIC
                    && matches!(GetDlgCtrlID(HWND(lp.0 as _)) as u16, UNSAVED_PDFS | READING_BODY | FEEDBACK_ADDRESS_ID | ABOUT_VERSION_LABEL);
                let color = if address || matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX) {
                    PANEL
                } else {
                    BACKGROUND
                };
                let section = msg == WM_CTLCOLORSTATIC
                    && SETTINGS_SECTIONS.contains(&(GetDlgCtrlID(HWND(lp.0 as _)) as u16));
                SetTextColor(dc, if section { ACCENT } else { TEXT });
                SetBkColor(dc, color);
                let brush = GetStockObject(DC_BRUSH);
                SetDCBrushColor(dc, color);
                return brush.0 as isize;
            }
            WM_DRAWITEM if (*(lp.0 as *const DRAWITEMSTRUCT)).CtlType == ODT_BUTTON => {
                let item = &*(lp.0 as *const DRAWITEMSTRUCT);
                draw_control_frame(item.hDC, item.rcItem, |dc| {
                    let item = DRAWITEMSTRUCT { hDC: dc, ..*item };
                    if let Some(callback) = callback
                        && callback(hwnd, msg, wp, LPARAM((&raw const item) as isize)) != 0
                    {
                        return;
                    }
                    let mut title = [0; 256];
                    let count = GetWindowTextW(item.hwndItem, &mut title).max(0) as usize;
                    let title = String::from_utf16_lossy(&title[..count]);
                    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
                    let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
                    let primary = item.CtlID == 1;
                    let hovered = button_hovered(item.hwndItem);
                    let keyboard_focus = item.itemState.0 & ODS_FOCUS.0 != 0
                        && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
                    let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
                    SetDCBrushColor(item.hDC, BACKGROUND);
                    FillRect(item.hDC, &item.rcItem, brush);
                    let (surface, color) = button_palette(primary, disabled, pressed, hovered, keyboard_focus);
                    let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96);
                    let radius = (14 * dpi / 96) as i32;
                    let outline = ACCENT;
                    if keyboard_focus && !disabled {
                        rounded(item.hDC, item.rcItem, outline, radius);
                        let inset = (2 * dpi / 96) as i32;
                        let inner = RECT { left: item.rcItem.left + inset, top: item.rcItem.top + inset,
                            right: item.rcItem.right - inset, bottom: item.rcItem.bottom - inset };
                        if inner.right > inner.left && inner.bottom > inner.top {
                            // A dark gap around the default action makes its focus ring visible against the green fill.
                            if primary { rounded(item.hDC, inner, BACKGROUND, radius.saturating_sub(inset)); }
                            let inner = if primary { RECT { left: inner.left + inset, top: inner.top + inset,
                                right: inner.right - inset, bottom: inner.bottom - inset } } else { inner };
                            if inner.right > inner.left && inner.bottom > inner.top {
                                rounded(item.hDC, inner, surface, (radius - inset).max(4));
                            }
                        }
                    } else {
                        rounded(item.hDC, item.rcItem, surface, radius);
                    }
                    use crate::icons::{self, Glyph};
                    let icon_size = 18.0 * dpi as f32 / 96.0;
                    match item.CtlID as u16 {
                        FEEDBACK_COPY | ABOUT_COPY_VERSION => {
                            icons::draw(item.hDC, Glyph::Copy, item.rcItem, icon_size, color);
                        }
                        ABOUT_APP_SITE | ABOUT_AUTHOR_SITE => {
                            icons::draw(item.hDC, Glyph::Globe, item.rcItem, icon_size, color);
                        }
                        ABOUT_SOURCE => icons::draw_github_mark(item.hDC, item.rcItem, icon_size),
                        _ => text(item.hDC, item.rcItem, &title, color, (14 * dpi / 96) as i32),
                    }
                });
                return 1;
            }
            _ => {}
        }
        let result = callback.map_or(0, |callback| callback(hwnd, msg, wp, lp));
        #[cfg(test)]
        if msg == WM_INITDIALOG
            && let Some(path) = DIALOG_PREVIEW.with(|preview| preview.borrow_mut().take())
        {
            // The real native dialog has initialized child controls, callbacks,
            // and the production skin; capture before it becomes visible.
            let mut bounds = RECT::default();
            GetWindowRect(hwnd, &mut bounds).unwrap();
            crate::reader::render_qa_preview(&path, bounds.right - bounds.left, bounds.bottom - bounds.top, |dc| {
                SendMessageW(hwnd, WM_PRINT, Some(WPARAM(dc.0 as usize)),
                    Some(LPARAM((PRF_NONCLIENT | PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize)));
            });
            let _ = EndDialog(hwnd, 2);
            return 1;
        }
        result
    }
}

fn button_palette(primary: bool, disabled: bool, pressed: bool, hovered: bool, focused: bool) -> (COLORREF, COLORREF) {
    if disabled {
        (PANEL, DISABLED_TEXT)
    } else if primary {
        (if pressed { COLORREF(0x7b9182) } else if hovered { COLORREF(0x9fdcc7) }
            else if focused { COLORREF(0x91cfb8) } else { ACCENT }, BACKGROUND)
    } else {
        // Secondary/cancel/destructive buttons share a neutral treatment.
        (if pressed { COLORREF(0x3f4c3e) } else if hovered { COLORREF(0x485746) }
            else { SURFACE }, TEXT)
    }
}

const FOOTER_MARGIN: u16 = 14;
const FOOTER_GAP: u16 = 6;
const FOOTER_HEIGHT: u16 = 26;
const FOOTER_BOTTOM: u16 = 12;

fn footer<'a, const N: usize>(width: u16, y: u16, actions: [(u16, u16, &'a str); N]) -> [Control<'a>; N] {
    // Keep consecutive actions on the left; reserve the far right for
    // dismissal, including "Not now" / "No, thanks" variants of Cancel.
    let mut x = FOOTER_MARGIN;
    std::array::from_fn(|i| {
        let (id, button_width, title) = actions[i];
        let left = if id == 2 && i + 1 == N {
            let right_aligned = width - FOOTER_MARGIN - button_width;
            debug_assert!(right_aligned >= x, "footer actions overlap");
            right_aligned
        } else {
            x
        };
        let button = Control::button(id, [left, y, button_width, FOOTER_HEIGHT], title);
        x = left + button_width + FOOTER_GAP;
        button
    })
}

fn footer_dialog_height(y: u16) -> u16 { y + FOOTER_HEIGHT + FOOTER_BOTTOM }

fn draw_control_frame(target: HDC, area: RECT, draw: impl FnOnce(HDC)) {
    let width = area.right - area.left;
    let height = area.bottom - area.top;
    if width <= 0 || height <= 0 { return; }
    let Some(frame) = crate::reader::Surface::new(target, width, height) else {
        draw(target);
        return;
    };
    unsafe { let _ = SetViewportOrgEx(frame.dc, -area.left, -area.top, None); }
    draw(frame.dc);
    unsafe { let _ = SetViewportOrgEx(frame.dc, 0, 0, None); }
    frame.copy_to(target, area, 0, 0);
}

pub fn area(hwnd: HWND, [x, y, width, height]: [i32; 4]) -> RECT {
    let mut rect = RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    };
    let _ = unsafe { MapDialogRect(hwnd, &mut rect) };
    rect
}

pub fn background(hwnd: HWND, dc: HDC) {
    let mut client = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
        fill(dc, client, BACKGROUND);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddPagesChoice { Blank, Import, Cancel }

pub(crate) fn add_pages_choice(owner: HWND) -> Result<AddPagesChoice> {
    let controls = [
        Control::button(1, [12, 10, 260, 42], tr!("Pagina vuota", "Blank page")),
        Control::button(3, [12, 58, 260, 42], tr!("Importa da PDF", "Import from PDF")),
        Control::button(2, [194, 110, 78, 25], tr!("Annulla", "Cancel")),
    ];
    Ok(match show(owner, tr!("Aggiungi pagine", "Add pages"), [284, 147],
        &controls, Some(add_pages_proc), LPARAM(0))? {
        1 => AddPagesChoice::Blank,
        3 => AddPagesChoice::Import,
        _ => AddPagesChoice::Cancel,
    })
}

unsafe extern "system" fn add_pages_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg==WM_DRAWITEM && matches!(wp.0,1|3) {
        use crate::icons::{self,Glyph};
        use crate::reader::{MUTED,text_left};
        let item=unsafe{&*(lp.0 as *const DRAWITEMSTRUCT)};
        let bounds=item.rcItem;
        let dpi=unsafe{windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd)}.max(96) as i32;
        let px=|n:i32|(n*dpi+48)/96;
        let pressed=item.itemState.0&ODS_SELECTED.0!=0;
        let focused=item.itemState.0&ODS_FOCUS.0!=0&&item.itemState.0&ODS_NOFOCUSRECT.0==0;
        let hovered=button_hovered(item.hwndItem);
        let (title,description,glyph)=if wp.0==1 {
            (tr!("Pagina vuota","Blank page"),tr!("Inserisci un foglio bianco A4","Insert a blank A4 sheet"),Glyph::PagePlus)
        }else{
            (tr!("Importa da PDF","Import from PDF"),tr!("Aggiungi le pagine di un altro file","Add pages from another file"),Glyph::FolderOpen)
        };
        fill(item.hDC,bounds,BACKGROUND);
        let body=RECT{left:bounds.left+px(1),right:bounds.right-px(1),top:bounds.top+px(1),bottom:bounds.bottom-px(1)};
        let border=if focused{ACCENT}else{COLORREF(0x465147)};
        rounded(item.hDC,bounds,border,px(18));
        rounded(item.hDC,body,if pressed{COLORREF(0x465747)}else if hovered{COLORREF(0x39463b)}else{SURFACE},px(16));
        let icon=RECT{left:body.left+px(11),right:body.left+px(47),..body};
        icons::draw(item.hDC,glyph,icon,px(25)as f32,ACCENT);
        let middle=(body.top+body.bottom)/2;
        let words=RECT{left:icon.right+px(5),right:body.right-px(35),..body};
        text_left(item.hDC,RECT{top:middle-px(20),bottom:middle+px(2),..words},title,TEXT,px(16));
        text_left(item.hDC,RECT{top:middle+px(1),bottom:middle+px(19),..words},description,MUTED,px(12));
        icons::draw(item.hDC,Glyph::ChevronRight,RECT{left:body.right-px(30),right:body.right-px(7),..body},px(17)as f32,MUTED);
        return 1;
    }
    unsafe {choice_proc(hwnd,msg,wp,lp)}
}

#[cfg(test)]
#[test]
#[ignore="manual native UI preview"]
fn render_add_pages_preview(){
    crate::language::apply(crate::language::LanguagePreference::English);
    let folder=std::path::PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
    crate::reader::render_qa_preview(&folder.join("add-pages.bmp"),425,250,|dc|{
        for (id,top) in [(1usize,20),(3usize,102)]{
            let item=DRAWITEMSTRUCT{CtlType:ODT_BUTTON,CtlID:id as u32,hDC:dc,
                rcItem:RECT{left:18,top,right:407,bottom:top+70},..Default::default()};
            assert_eq!(unsafe{add_pages_proc(HWND(std::ptr::null_mut()),WM_DRAWITEM,WPARAM(id),LPARAM((&raw const item)as isize))},1);
        }
        let cancel=RECT{left:290,top:193,right:407,bottom:232};
        rounded(dc,cancel,SURFACE,px_for_qa());
        text(dc,cancel,tr!("Annulla","Cancel"),TEXT,14);
    });
}
#[cfg(test)]
fn px_for_qa()->i32{26}

pub(crate) fn confirm_page_structure(owner: HWND) -> Result<bool> {
    let [save, cancel] = footer(334, 57, [(1, 130, tr!("Applica e salva", "Apply and save")), (2, 78, tr!("Annulla", "Cancel"))]);
    let controls = [
        Control::label(101, [14, 12, 306, 14],
            tr!("Salvare le modifiche nel PDF originale?", "Save changes to the original PDF?")),
        Control::label(102, [14, 28, 306, 25],
            tr!("Dopo il salvataggio non sarà più possibile annullare le modifiche alle pagine.",
                "After saving, page changes can no longer be undone.")),
        save, cancel,
    ];
    show(owner, tr!("Applica e salva", "Apply and save"), [334, footer_dialog_height(57)],
        &controls, Some(safe_structure_proc), LPARAM(0)).map(|choice| choice == 1)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PageStructureExit { Save, Discard, Cancel }

pub(crate) fn page_structure_exit(hwnd: HWND) -> Result<PageStructureExit> {
    let [save, discard, cancel] = footer(350, 47, [
        (1, 118, tr!("Applica e salva", "Apply and save")),
        (3, 92, tr!("Non salvare", "Don't save")),
        (2, 74, tr!("Annulla", "Cancel")),
    ]);
    let controls = [
        Control::label(101, [14, 12, 322, 29], tr!(
            "Hai modifiche alle pagine non salvate. Vuoi applicarle e salvare il PDF prima di uscire?",
            "You have unsaved page changes. Apply them and save the PDF before exiting?")),
        save, discard, cancel,
    ];
    Ok(match show(hwnd, tr!("Modifiche alle pagine", "Page changes"), [350, footer_dialog_height(47)],
        &controls, Some(safe_structure_proc), LPARAM(0))? {
        1 => PageStructureExit::Save,
        3 => PageStructureExit::Discard,
        _ => PageStructureExit::Cancel,
    })
}

unsafe extern "system" fn safe_structure_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        // Cancellation is the safe default even when pressing Enter immediately.
        unsafe {
            SendMessageW(hwnd, DM_SETDEFID, Some(WPARAM(2)), None);
            if let Ok(cancel) = GetDlgItem(Some(hwnd), 2) {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(cancel));
            }
        }
        return 0;
    }
    unsafe { choice_proc(hwnd, msg, wp, lp) }
}

pub fn confirm_setlist_delete(owner: HWND, name: &str) -> Result<bool> {
    let message = trf!(
        "Eliminare «{name}»?\r\nGli spartiti restano disponibili.",
        "Delete “{name}”?\r\nThe scores will still be available."
    );
    let controls = [
        Control::label(100, [14, 12, 245, 37], &message),
        Control::button(2, [186, 51, 73, FOOTER_HEIGHT], tr!("Annulla", "Cancel")),
        Control::button(3, [14, 51, 81, FOOTER_HEIGHT], tr!("Elimina scaletta", "Delete setlist")),
    ];
    show(
        owner,
        tr!("Elimina scaletta", "Delete setlist"),
        [273, footer_dialog_height(51)],
        &controls,
        Some(safe_structure_proc),
        LPARAM(0),
    )
    .map(|choice| choice == 3)
}

pub(crate) fn confirm_missing_recent(owner: HWND, filename: &str) -> Result<bool> {
    // Keep a pathological long filename inside the compact, regular-text
    // dialog without allowing it to consume the confirmation footer.
    let name = if filename.chars().count() > 112 {
        format!("{}…{}", filename.chars().take(78).collect::<String>(),
            filename.chars().skip(filename.chars().count() - 24).collect::<String>())
    } else { filename.to_owned() };
    let message = trf!(
        "Impossibile aprire «{name}». Rimuovere il riferimento dall’elenco dei PDF recenti?",
        "Couldn't open “{name}”. Remove its reference from the recent PDFs list?"
    );
    let y = if name.chars().count() > 60 { 66 } else { 51 };
    let [yes, no] = footer(350, y, [(3, 82, tr!("Sì", "Yes")), (2, 82, tr!("No", "No"))]);
    let controls = [
        Control::label(100, [14, 12, 322, y - 18], &message),
        yes, no,
    ];
    // Both actions use the neutral style; No, close and Escape retain the
    // reference, and Enter by default cannot remove it.
    show(owner, tr!("PDF non disponibile", "PDF unavailable"), [350, footer_dialog_height(y)],
        &controls, Some(safe_structure_proc), LPARAM(0)).map(|choice| choice == 3)
}

pub fn notice(owner: HWND, title: &str, message: &str) -> Result<()> {
    if message.chars().count() > 210 || message.lines().count() > 3 {
        return reading(owner, title, message);
    }
    let body_height = if message.lines().count() == 1 && message.chars().count() <= 55 {
        18
    } else {
        40
    };
    let controls = [
        Control::label(100, [14, 12, 254, body_height], message),
        Control::button(1, [14, 18 + body_height, 75, FOOTER_HEIGHT], "OK"),
    ];
    show(
        owner,
        title,
        [282, footer_dialog_height(18 + body_height)],
        &controls,
        Some(choice_proc),
        LPARAM(0),
    )
    .map(|_| ())
}

#[derive(Clone, Copy)]
pub(crate) struct EditField {
    pub id: u16,
    pub bounds: [i32; 4],
}

impl EditField {
    pub fn control(self, title: &str, extra: u32) -> Control<'_> {
        let [x, y, width, height] = self.bounds;
        Control {
            id: self.id,
            class: EDIT,
            rect: [
                (x + 7) as u16,
                (y + (height - 10) / 2) as u16,
                (width - 14) as u16,
                10,
            ],
            title,
            style: WS_TABSTOP.0 | ES_AUTOHSCROLL as u32 | extra,
        }
    }
}

pub(crate) fn field_background(hwnd: HWND, dc: HDC, fields: &[EditField]) {
    background(hwnd, dc);
    let radius = area(hwnd, [0, 0, 12, 0]).right;
    for field in fields {
        rounded(dc, area(hwnd, field.bounds), PANEL, radius);
    }
}

pub(crate) fn field_focus(hwnd: HWND, input: LPARAM, fields: &[EditField]) -> bool {
    fields
        .iter()
        .find(|field| inside(area(hwnd, field.bounds), point_from_mouse(input)))
        .and_then(|field| unsafe { GetDlgItem(Some(hwnd), field.id.into()).ok() })
        .is_some_and(|edit| {
            let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit)) };
            true
        })
}

const NAME_FIELD: EditField = EditField {
    id: 101,
    bounds: [14, 34, 230, 30],
};
const BOOKMARK_TITLE: EditField = EditField {
    id: 101,
    bounds: [14, 31, 259, 30],
};
const BOOKMARK_PAGE: EditField = EditField {
    id: 102,
    bounds: [14, 86, 83, 30],
};
const BOOKMARK_FIELDS: [EditField; 2] = [BOOKMARK_TITLE, BOOKMARK_PAGE];
const PLACEHOLDER_NOTE: EditField = EditField { id: 102, bounds: [14, 86, 259, 30] };
const PLACEHOLDER_FIELDS: [EditField; 2] = [BOOKMARK_TITLE, PLACEHOLDER_NOTE];

pub fn setlist_name(
    owner: HWND,
    initial: Option<&str>,
    available: impl Fn(&str) -> bool,
) -> Result<Option<String>> {
    let (caption, action) = if initial.is_some() {
        (
            tr!("Rinomina scaletta", "Rename setlist"),
            tr!("Salva nome", "Save name"),
        )
    } else {
        (
            tr!("Nuova scaletta", "New setlist"),
            tr!("Crea scaletta", "Create setlist"),
        )
    };
    prompt_text(owner, caption, tr!("Nome della scaletta", "Setlist name"),
        initial.unwrap_or_default(), action, |name| {
            if !(1..=100).contains(&name.chars().count()) {
                Err(tr!("Usa un nome tra 1 e 100 caratteri.", "Use a name between 1 and 100 characters long."))
            } else if !available(name) {
                Err(tr!("Esiste già una scaletta con questo nome.", "A setlist already has this name."))
            } else {
                Ok(())
            }
        })
}

pub fn prompt_text(
    owner: HWND, caption: &str, label: &str, initial: &str, action: &str,
    validate: impl Fn(&str) -> std::result::Result<(), &'static str>,
) -> Result<Option<String>> {
    let [submit, cancel] = footer(258, 85, [(1, 94, action), (2, 65, tr!("Annulla", "Cancel"))]);
    let controls = [
        Control::label(200, [14, 16, 230, 14], label),
        NAME_FIELD.control(initial, 0),
        Control::label(201, [14, 69, 230, 14], ""),
        submit, cancel,
    ];
    let prompt = NamePrompt {
        validate: &validate,
        selected: RefCell::default(),
    };
    show(
        owner,
        caption,
        [258, footer_dialog_height(85)],
        &controls,
        Some(setlist_name_proc),
        LPARAM((&raw const prompt) as isize),
    )?;
    Ok(prompt.selected.into_inner())
}

struct NamePrompt<'a> {
    validate: &'a dyn Fn(&str) -> std::result::Result<(), &'static str>,
    selected: RefCell<Option<String>>,
}

unsafe extern "system" fn setlist_name_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
            SendDlgItemMessageW(hwnd, 101, EM_SETLIMITTEXT, WPARAM(200), LPARAM(0));
            SendDlgItemMessageW(hwnd, 101, EM_SETSEL, WPARAM(0), LPARAM(-1));
            if let Ok(edit) = GetDlgItem(Some(hwnd), 101) {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
            }
            0
        },
        WM_ERASEBKGND => {
            field_background(hwnd, HDC(wp.0 as _), &[NAME_FIELD]);
            1
        }
        WM_LBUTTONDOWN if field_focus(hwnd, lp, &[NAME_FIELD]) => 1,
        WM_COMMAND if wp.0 as u16 == 1 => {
            let name = value(hwnd, 101).trim().to_owned();
            unsafe {
                let prompt = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const NamePrompt<'_>;
                if let Some(prompt) = prompt.as_ref() {
                    if let Err(error) = (prompt.validate)(&name) {
                        set_value(hwnd, 201, error);
                        return 1;
                    }
                    *prompt.selected.borrow_mut() = Some(name);
                }
                let _ = EndDialog(hwnd, 1);
            }
            1
        }
        _ => unsafe { choice_proc(hwnd, msg, wp, lp) },
    }
}

pub fn placeholder_fields(owner: HWND, title: &str, note: &str, edit: bool) -> Result<Option<(String, String)>> {
    let caption = if edit { tr!("Modifica segnaposto", "Edit placeholder") }
        else { tr!("Nuovo segnaposto", "New placeholder") };
    let controls = [
        Control::label(200, [14, 13, 259, 14], tr!("Titolo", "Title")),
        BOOKMARK_TITLE.control(title, 0),
        Control::label(201, [14, 68, 259, 14], tr!("Testo o durata (facoltativo)", "Text or duration (optional)")),
        PLACEHOLDER_NOTE.control(note, 0),
        Control::button(1, [14, 123, 72, FOOTER_HEIGHT], tr!("Salva", "Save")),
        Control::button(2, [201, 123, 72, FOOTER_HEIGHT], tr!("Annulla", "Cancel")),
    ];
    let selection: RefCell<Option<(String, String)>> = RefCell::default();
    show(owner, caption, [287, footer_dialog_height(123)], &controls, Some(placeholder_proc), LPARAM((&raw const selection) as isize))?;
    Ok(selection.into_inner())
}

unsafe extern "system" fn placeholder_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
                SendDlgItemMessageW(hwnd, 101, EM_SETLIMITTEXT, WPARAM(160), LPARAM(0));
                SendDlgItemMessageW(hwnd, 102, EM_SETLIMITTEXT, WPARAM(300), LPARAM(0));
                if let Ok(edit) = GetDlgItem(Some(hwnd), 101) {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
                }
                SendDlgItemMessageW(hwnd, 101, EM_SETSEL, WPARAM(0), LPARAM(-1));
            }
            WM_ERASEBKGND => field_background(hwnd, HDC(wp.0 as _), &PLACEHOLDER_FIELDS),
            WM_LBUTTONDOWN if field_focus(hwnd, lp, &PLACEHOLDER_FIELDS) => {}
            WM_COMMAND if wp.0 as u16 == 1 => {
                let title = value(hwnd, 101).trim().to_owned();
                if title.is_empty() {
                    let _ = notice(hwnd, tr!("Segnaposto", "Placeholder"), tr!("Inserisci un titolo.", "Enter a title."));
                    return 1;
                }
                let note = value(hwnd, 102).trim().to_owned();
                let selection = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<Option<(String, String)>>;
                if let Some(selection) = selection.as_ref() { *selection.borrow_mut() = Some((title, note)); }
                let _ = EndDialog(hwnd, 1);
            }
            WM_COMMAND if wp.0 as u16 == 2 => { let _ = EndDialog(hwnd, 0); }
            WM_CLOSE => { let _ = EndDialog(hwnd, 0); }
            _ => return 0,
        }
        isize::from(msg != WM_INITDIALOG)
    }
}

pub fn bookmark_fields(
    owner: HWND,
    caption: &str,
    initial: &str,
    page: &str,
) -> Result<Option<(String, String)>> {
    let controls = [
        Control::label(200, [14, 13, 259, 14], tr!("Titolo", "Title")),
        BOOKMARK_TITLE.control(initial, 0),
        Control::label(
            201,
            [14, 68, 259, 14],
            tr!("Pagina di destinazione", "Target page"),
        ),
        BOOKMARK_PAGE.control(page, ES_NUMBER as u32),
        Control::button(1, [14, 123, 72, FOOTER_HEIGHT], tr!("Salva", "Save")),
        Control::button(2, [201, 123, 72, FOOTER_HEIGHT], tr!("Annulla", "Cancel")),
    ];
    let selection: RefCell<Option<(String, String)>> = RefCell::default();
    show(
        owner,
        caption,
        [287, footer_dialog_height(123)],
        &controls,
        Some(bookmark_proc),
        LPARAM((&raw const selection) as isize),
    )?;
    Ok(selection.into_inner())
}

unsafe extern "system" fn bookmark_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
                SendDlgItemMessageW(hwnd, 101, EM_SETLIMITTEXT, WPARAM(400), LPARAM(0));
                SendDlgItemMessageW(hwnd, 102, EM_SETLIMITTEXT, WPARAM(10), LPARAM(0));
                if let Ok(edit) = GetDlgItem(Some(hwnd), 101) {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
                }
                SendDlgItemMessageW(hwnd, 101, EM_SETSEL, WPARAM(0), LPARAM(-1));
            }
            WM_ERASEBKGND => field_background(hwnd, HDC(wp.0 as _), &BOOKMARK_FIELDS),
            WM_LBUTTONDOWN if field_focus(hwnd, lp, &BOOKMARK_FIELDS) => {}
            WM_COMMAND if wp.0 as u16 == 1 => {
                let title: String = value(hwnd, 101).trim().chars().take(200).collect();
                if !title.is_empty() {
                    let selection = GetWindowLongPtrW(hwnd, GWLP_USERDATA)
                        as *const RefCell<Option<(String, String)>>;
                    if let Some(selection) = selection.as_ref() {
                        *selection.borrow_mut() = Some((title, value(hwnd, 102)));
                    }
                    let _ = EndDialog(hwnd, 1);
                }
            }
            WM_COMMAND if wp.0 as u16 == 2 => {
                let _ = EndDialog(hwnd, 0);
            }
            WM_CLOSE => {
                let _ = EndDialog(hwnd, 0);
            }
            _ => return 0,
        }
        isize::from(msg != WM_INITDIALOG)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsavedAnnotationsChoice {
    Save,
    Discard,
    Cancel,
}

const UNSAVED_PDFS: u16 = 103;
const UNSAVED_SCROLL: u16 = 106;
const EDIT_SCROLL_SUBCLASS: usize = 0xa59;
const SCROLL_RAIL_SUBCLASS: usize = 0xa5a;

fn unsaved_pdf_labels(paths: &[std::path::PathBuf]) -> Vec<String> {
    use std::{collections::{HashMap, HashSet}, path::Path};
    let mut seen = HashSet::new();
    let mut records = Vec::new();
    let mut names = HashMap::new();
    let mut parents = HashMap::new();
    for path in paths {
        if !seen.insert(path.as_path()) {
            continue;
        }
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let parent = path.parent().unwrap_or(Path::new(""));
        let short_parent = parent.file_name().unwrap_or(parent.as_os_str()).to_string_lossy();
        let name_key = name.to_lowercase();
        let short_key = short_parent.to_lowercase();
        *names.entry(name_key.clone()).or_insert(0usize) += 1;
        *parents.entry((name_key.clone(), short_key.clone())).or_insert(0usize) += 1;
        records.push((name, parent, short_parent, (name_key, short_key)));
    }
    records.into_iter().map(|(name, parent, short_parent, key)| {
        if names[&key.0] == 1 {
            name.into_owned()
        } else {
            let folder = if parents[&key] == 1 && !short_parent.is_empty() {
                short_parent
            } else if parent.as_os_str().is_empty() {
                ".".into()
            } else {
                parent.to_string_lossy()
            };
            format!("{name}  ({folder})")
        }
    }).collect()
}

pub fn unsaved_annotations_choice(
    owner: HWND,
    paths: &[std::path::PathBuf],
    window_close: bool,
) -> Result<UnsavedAnnotationsChoice> {
    annotation_close_choice(owner, paths, window_close, false)
}

pub(crate) fn closing_recovery_choice(
    owner: HWND,
    paths: &[std::path::PathBuf],
    window_close: bool,
) -> Result<UnsavedAnnotationsChoice> {
    annotation_close_choice(owner, paths, window_close, true)
}

fn affected_list_height(document_count: usize) -> u16 {
    (document_count.clamp(1, 8) * 13 + 4) as u16
}

const AFFECTED_LIST_Y: u16 = 62;
fn affected_footer_y(document_count: usize) -> u16 {
    AFFECTED_LIST_Y + affected_list_height(document_count) + 8
}

fn annotation_close_choice(
    owner: HWND, paths: &[std::path::PathBuf], window_close: bool, recovery: bool,
) -> Result<UnsavedAnnotationsChoice> {
    let labels = unsaved_pdf_labels(paths);
    let document_count = labels.len();
    let list_text = labels.join("\r\n");
    let list_height = affected_list_height(document_count);
    let list_y = AFFECTED_LIST_Y;
    let button_y = affected_footer_y(document_count);
    let message = if recovery {
        tr!("Uno o più PDF non sono più disponibili nel percorso originale.",
            "One or more PDFs are no longer available at their original location.").to_owned()
    } else if document_count > 1 {
        trf!(
            "Ci sono modifiche non salvate in {document_count} PDF.",
            "There are unsaved changes in {document_count} PDFs."
        )
    } else {
        tr!("Ci sono modifiche non salvate nel PDF.",
            "This PDF has unsaved changes.").to_owned()
    };
    let explanation = if recovery {
        tr!("Prima di chiudere, puoi scegliere dove salvare una copia dei PDF mancanti.",
            "Before closing, you can choose where to save a copy of the missing PDFs.")
    } else if window_close {
        tr!("Salva le modifiche nei PDF oppure scartale. Le schede aperte sono una scelta separata.",
            "Save your edits to the PDFs or discard them. Open tabs are a separate choice.")
    } else if document_count > 1 {
        tr!("Salva le modifiche nei PDF prima di chiudere la scheda, oppure scartale.",
            "Save your edits to the PDFs before closing this tab, or discard them.")
    } else {
        tr!("Salva le modifiche nel PDF prima di chiuderlo, oppure scartale.",
            "Save your edits to the PDF before closing it, or discard them.")
    };
    let mut controls = vec![
        Control::label(101, [14, 12, 340, 14], &message),
        Control::label(102, [14, 28, 340, 22], explanation),
        Control::heading(105, [14, 50, 340, 12], tr!("PDF interessati", "Affected PDFs")),
        Control {
            id: UNSAVED_PDFS,
            class: EDIT,
            rect: [14, list_y, 329, list_height],
            title: &list_text,
            style: WS_TABSTOP.0 | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        },
        Control { id: UNSAVED_SCROLL, class: LABEL, rect: [343, list_y, 11, list_height], title: "", style: 0x0100 },
    ];
    let save = if recovery { tr!("Salva…", "Save…") }
        else if window_close || document_count > 1 { tr!("Salva tutto", "Save all") }
        else { tr!("Salva", "Save") };
    let discard = if recovery || window_close { tr!("Non salvare", "Don't save") } else { tr!("Scarta", "Discard") };
    controls.extend(footer(368, button_y, [(1, 86, save), (3, 92, discard), (2, 74, tr!("Annulla", "Cancel"))]));
    Ok(match show(
        owner, if recovery { tr!("PDF mancanti", "Missing PDFs") } else { tr!("Modifiche non salvate", "Unsaved changes") },
        [368, footer_dialog_height(button_y)], &controls, Some(unsaved_annotations_proc), LPARAM(0),
    )? {
        1 => UnsavedAnnotationsChoice::Save,
        3 => UnsavedAnnotationsChoice::Discard,
        _ => UnsavedAnnotationsChoice::Cancel,
    })
}

#[cfg(test)]
mod unsaved_pdf_tests {
    use super::*;
    use std::path::PathBuf;
    use windows::core::w;

    #[test]
    fn affected_pdf_scrollbar_only_appears_for_overflow_and_scrolls_the_list() {
        unsafe {
            let frame = CreateWindowExW(WINDOW_EX_STYLE::default(), w!("STATIC"), w!(""),
                WS_POPUP, 0, 0, 440, 220, None, None, None, None).unwrap();
            struct Window(HWND);
            impl Drop for Window {
                fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
            }
            let _frame = Window(frame);
            let edit = CreateWindowExW(WINDOW_EX_STYLE::default(), w!("EDIT"), w!("First\r\nSecond"),
                WS_CHILD | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32),
                0, 0, 400, 80, Some(frame), None, None, None).unwrap();
            let rail = CreateWindowExW(WINDOW_EX_STYLE::default(), w!("STATIC"), w!(""),
                WS_CHILD, 400, 0, 15, 80, Some(frame), None, None, None).unwrap();
            assert!(edit_scroll_position(edit, rail).is_none());
            let items = (0..20).map(|i| format!("Score {i:02}.pdf")).collect::<Vec<_>>().join("\r\n");
            let _ = SetWindowTextW(edit, &HSTRING::from(items));
            let (bar, first, max) = edit_scroll_position(edit, rail).unwrap();
            assert_eq!(first, 0);
            assert!(max >= 10);
            assert!(bar.thumb.bottom < bar.track.bottom);
            scroll_edit_lines(edit, rail, 3);
            assert_eq!(edit_scroll_position(edit, rail).unwrap().1, 3);
        }
    }

    #[test]
    fn keeps_list_order_deduplicates_and_disambiguates_only_when_needed() {
        let paths = [
            "tour.pdf",
            "spring/Act I/score.pdf",
            "autumn/Act II/score.pdf",
            "autumn/Act I/score.pdf",
            "spring/Act I/score.pdf",
        ].map(PathBuf::from);
        assert_eq!(
            unsaved_pdf_labels(&paths),
            [
                "tour.pdf",
                "score.pdf  (spring/Act I)",
                "score.pdf  (Act II)",
                "score.pdf  (autumn/Act I)",
            ]
        );
    }
}

const RECOVERY_ALERT: u16 = 104;

pub fn recover_annotations_choice(owner: HWND) -> Result<bool> {
    let [resume, later] = footer(340, 59, [(1, 138, tr!("Riprendi sessione", "Resume session")), (2, 83, tr!("Non ora", "Not now"))]);
    let controls = [
        Control { id: RECOVERY_ALERT, class: LABEL, rect: [14, 12, 31, 32], title: "", style: 0x0d },
        Control::label(101, [52, 12, 274, 22],
            tr!("Sono state trovate annotazioni non salvate dopo un’interruzione.",
                "Unsaved annotations were found after an interruption.")),
        Control::note(102, [52, 35, 274, 18],
            tr!("Puoi riprendere la sessione ora o dalla Home più tardi.",
                "You can resume the session now or later from Home.")),
        resume, later,
    ];
    show(owner, tr!("Recupero annotazioni", "Recover annotations"),
        [340, footer_dialog_height(59)], &controls, Some(recover_annotations_proc), LPARAM(0)).map(|choice| choice == 1)
}

unsafe extern "system" fn recover_annotations_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_DRAWITEM && wp.0 == usize::from(RECOVERY_ALERT) {
        let item = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
        let bounds = item.rcItem;
        fill(item.hDC, bounds, BACKGROUND);
        let size = (bounds.right - bounds.left).min(bounds.bottom - bounds.top);
        let badge = RECT { right: bounds.left + size, bottom: bounds.top + size, ..bounds };
        rounded(item.hDC, badge, COLORREF(0x29383f), (size / 3).max(4));
        crate::icons::draw(item.hDC, crate::icons::Glyph::AlertTriangle, badge, size as f32 * 0.63, crate::reader::ALERT);
        return 1;
    }
    unsafe { choice_proc(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn unsaved_annotations_proc(
    hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM,
) -> isize {
    if msg == WM_INITDIALOG {
        unsafe {
            install_edit_scrollbar(hwnd, UNSAVED_PDFS, UNSAVED_SCROLL);
        }
    }
    unsafe { choice_proc(hwnd, msg, wp, lp) }
}

const REMEMBER_CLOSE_SESSION: u16 = 109;

const SESSION_DIALOG_WIDTH: u16 = 344;
const SESSION_FOOTER_Y: u16 = 76;

fn close_session_controls() -> [Control<'static>; 6] {
    let [keep, forget, cancel] = footer(SESSION_DIALOG_WIDTH, SESSION_FOOTER_Y, [
        (1, 102, tr!("Conserva sessione", "Keep session")),
        (3, 108, tr!("Non conservare", "Don't keep")),
        (2, 78, tr!("Annulla", "Cancel")),
    ]);
    [
        Control::label(101, [14, 12, 316, 14], tr!("Vuoi conservare questa sessione?", "Keep this session?")),
        Control::note(102, [14, 28, 316, 20],
            tr!("Potrai riaprire queste schede, comprese le scalette, dal pulsante «Riprendi sessione».",
                "You can reopen these tabs, including setlists, using Resume session.")),
        Control { id: REMEMBER_CLOSE_SESSION, class: BUTTON, rect: [14, 48, 316, 22],
            title: tr!("Ricorda la scelta (modificabile nelle Preferenze)", "Remember my choice (change it in Settings)"),
            style: WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32 },
        keep, forget, cancel,
    ]
}

pub(crate) fn close_session_choice(owner: HWND) -> Result<Option<(bool, bool)>> {
    let controls = close_session_controls();
    let result = show(owner, tr!("Sessione", "Session"), [SESSION_DIALOG_WIDTH, footer_dialog_height(SESSION_FOOTER_Y)], &controls,
        Some(close_session_proc), LPARAM(0))?;
    Ok(match result {
        1 | 3 | 11 | 13 => Some((result % 10 == 1, result >= 10)),
        _ => None,
    })
}

const CHECKBOX_PAINT_SUBCLASS: usize = 0x5344_2212;

unsafe extern "system" fn checkbox_paint_proc(
    hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::{
        Controls::BST_CHECKED,
        Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled},
        Shell::{DefSubclassProc, RemoveWindowSubclass},
    };
    unsafe {
        // Keep the native checkbox for input, keyboard, accessibility and state.
        // Paint only its client pixels in the same buffered frame as the dialog buttons.
        if matches!(message, WM_PAINT | WM_PRINTCLIENT) {
            let mut paint = PAINTSTRUCT::default();
            let dc = if message == WM_PAINT { BeginPaint(hwnd, &mut paint) } else { HDC(wp.0 as _) };
            let mut area = RECT::default();
            if !dc.is_invalid() && GetClientRect(hwnd, &mut area).is_ok() {
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
                let px = |n: i32| (n * dpi + 48) / 96;
                let enabled = IsWindowEnabled(hwnd).as_bool();
                let hovered = enabled && button_hovered(hwnd);
                let focused = GetFocus() == hwnd
                    && SendMessageW(hwnd, WM_QUERYUISTATE, None, None).0 & UISF_HIDEFOCUS as isize == 0;
                let checked = DefSubclassProc(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0
                    == BST_CHECKED.0 as isize;
                let pressed = DefSubclassProc(hwnd, BM_GETSTATE, WPARAM(0), LPARAM(0)).0 & 4 != 0;
                let mut title = [0; 256];
                let count = GetWindowTextW(hwnd, &mut title).max(0) as usize;
                let title = String::from_utf16_lossy(&title[..count]);
                draw_control_frame(dc, area, |dc| {
                    use crate::icons::{self, Glyph};
                    fill(dc, area, BACKGROUND);
                    let size = px(34).min(area.bottom - area.top);
                    let top = area.top + (area.bottom - area.top - size) / 2;
                    let left = area.left + px(1);
                    let mark = RECT { left, top, right: left + size, bottom: top + size };
                    let border = if pressed || focused || (enabled && checked) { ACCENT }
                        else if hovered { COLORREF(0x9fdcc7) } else if enabled { COLORREF(0x6b796b) }
                        else { DISABLED_TEXT };
                    rounded(dc, mark, border, px(10));
                    let inset = px(1);
                    let interior = RECT { left: mark.left + inset, top: mark.top + inset,
                        right: mark.right - inset, bottom: mark.bottom - inset };
                    let shade = if enabled && checked {
                        if hovered { COLORREF(0x9fdcc7) } else { ACCENT }
                    } else if hovered || pressed { COLORREF(0x485746) } else { SURFACE };
                    rounded(dc, interior, shade, px(9));
                    if checked {
                        icons::draw(dc, Glyph::Check, mark, px(25) as f32,
                            if enabled { BACKGROUND } else { DISABLED_TEXT });
                    }
                    let bounds = RECT { left: mark.right + px(11), ..area };
                    crate::reader::text_left(dc, bounds, &title,
                        if !enabled { DISABLED_TEXT } else if hovered { ACCENT } else { TEXT }, px(14));
                });
            }
            if message == WM_PAINT { let _ = EndPaint(hwnd, &paint); }
            return LRESULT(0);
        }
        let result = DefSubclassProc(hwnd, message, wp, lp);
        if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(checkbox_paint_proc), id);
        } else if matches!(message, BM_SETCHECK | BM_SETSTATE | WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE | WM_UPDATEUISTATE | WM_SETTEXT) {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        result
    }
}

unsafe extern "system" fn close_session_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG
        && let Ok(checkbox) = unsafe { GetDlgItem(Some(hwnd), i32::from(REMEMBER_CLOSE_SESSION)) }
    {
        use windows::Win32::UI::Shell::SetWindowSubclass;
        track_button_hover(checkbox);
        let _ = unsafe { SetWindowSubclass(checkbox, Some(checkbox_paint_proc), CHECKBOX_PAINT_SUBCLASS, 0) };
    }
    let id = wp.0 as u16;
    if msg == WM_COMMAND && matches!(id, 1 | 3) {
        use windows::Win32::UI::Controls::BST_CHECKED;
        let checked = unsafe { GetDlgItem(Some(hwnd), i32::from(REMEMBER_CLOSE_SESSION)) }
            .is_ok_and(|button| unsafe { SendMessageW(button, BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize });
        let _ = unsafe { EndDialog(hwnd, id as isize + if checked { 10 } else { 0 }) };
        return 1;
    }
    unsafe { choice_proc(hwnd, msg, wp, lp) }
}

unsafe fn install_edit_scrollbar(hwnd: HWND, edit_id: u16, rail_id: u16) {
    use windows::Win32::UI::Shell::SetWindowSubclass;
    unsafe {
        if let (Ok(edit), Ok(rail)) = (GetDlgItem(Some(hwnd), i32::from(edit_id)),
            GetDlgItem(Some(hwnd), i32::from(rail_id)))
        {
            let _ = SetWindowSubclass(edit, Some(edit_scroll_proc), EDIT_SCROLL_SUBCLASS, rail.0 as usize);
            let _ = SetWindowSubclass(rail, Some(scroll_rail_proc), SCROLL_RAIL_SUBCLASS, edit.0 as usize);
        }
    }
}

fn edit_scroll_position(edit: HWND, rail: HWND) -> Option<(crate::overlay::Scrollbar, i32, i32)> {
    use windows::Win32::UI::Controls::{EM_GETFIRSTVISIBLELINE, EM_GETLINECOUNT, EM_GETRECT};
    let (mut text, mut rail_bounds) = (RECT::default(), RECT::default());
    unsafe {
        let _ = GetClientRect(rail, &mut rail_bounds);
        SendMessageW(edit, EM_GETRECT, None, Some(LPARAM((&raw mut text) as isize)));
        let dc = GetDC(Some(edit));
        let height = if dc.is_invalid() { 1 } else {
            let font = HFONT(SendMessageW(edit, WM_GETFONT, None, None).0 as _);
            let old = if font.is_invalid() { HGDIOBJ::default() } else { SelectObject(dc, font.into()) };
            let mut metric = TEXTMETRICW::default();
            let found = GetTextMetricsW(dc, &mut metric).as_bool();
            if !old.is_invalid() { let _ = SelectObject(dc, old); }
            ReleaseDC(Some(edit), dc);
            if found { metric.tmHeight.max(1) } else { 1 }
        };
        let visible = ((text.bottom - text.top) / height).max(1);
        let lines = SendMessageW(edit, EM_GETLINECOUNT, None, None).0 as i32;
        let first = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, None, None).0 as i32;
        let max = (lines - visible).max(0);
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(rail).max(96) as i32;
        let padding = (4 * dpi / 96).max(1);
        let width = (5 * dpi / 96).max(2);
        let right = rail_bounds.right - padding;
        let track = RECT { left: right - width, right, top: padding, bottom: rail_bounds.bottom - padding };
        crate::overlay::Scrollbar::new(track, max as f32, first as f32, (16 * dpi / 96).max(8), height as f32)
            .map(|bar| (bar, first, max))
    }
}

fn scroll_edit_lines(edit: HWND, rail: HWND, delta: i32) {
    use windows::Win32::UI::Controls::EM_LINESCROLL;
    unsafe {
        let _ = SendMessageW(edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(delta as isize)));
        let _ = InvalidateRect(Some(rail), None, false);
    }
}

unsafe extern "system" fn edit_scroll_proc(
    edit: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    let rail = HWND(data as _);
    unsafe {
        if msg == WM_MOUSEWHEEL {
            let detents = (wp.0 >> 16) as i16 as i32;
            if detents != 0 { scroll_edit_lines(edit, rail, -detents.signum() * (detents.abs() / 120).max(1) * 3); }
            return windows::Win32::Foundation::LRESULT(0);
        }
        if msg == WM_NCDESTROY { let _ = RemoveWindowSubclass(edit, Some(edit_scroll_proc), id); }
        let result = DefSubclassProc(edit, msg, wp, lp);
        if matches!(msg, WM_KEYDOWN | WM_CHAR | WM_LBUTTONUP | WM_VSCROLL | WM_SIZE)
            || msg == WM_MOUSEMOVE && wp.0 & 1 != 0
        { let _ = InvalidateRect(Some(rail), None, false); }
        result
    }
}

unsafe extern "system" fn scroll_rail_proc(
    rail: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::{Foundation::LRESULT, UI::{
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture}, Shell::{DefSubclassProc, RemoveWindowSubclass},
    }};
    let edit = HWND(data as _);
    unsafe {
        match msg {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(rail, &mut paint);
                if !dc.is_invalid() {
                    fill(dc, paint.rcPaint, PANEL);
                    if let Some((bar, _, _)) = edit_scroll_position(edit, rail) {
                        rounded(dc, bar.track, BACKGROUND, 4);
                        rounded(dc, bar.thumb, COLORREF(0x697f68), 4);
                    }
                }
                let _ = EndPaint(rail, &paint);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONDOWN | WM_MOUSEMOVE => {
                let grab = GetWindowLongPtrW(rail, GWLP_USERDATA);
                if (msg == WM_LBUTTONDOWN || grab > 0) && let Some((bar, first, max)) = edit_scroll_position(edit, rail) {
                    let y = point_from_mouse(lp).y;
                    let offset = if msg == WM_LBUTTONDOWN {
                        let offset = bar.grab(y);
                        SetWindowLongPtrW(rail, GWLP_USERDATA, offset as isize + 1);
                        SetCapture(rail);
                        offset
                    } else { grab as i32 - 1 };
                    let desired = (bar.scroll(y, offset).round() as i32).clamp(0, max);
                    scroll_edit_lines(edit, rail, desired - first);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if SetWindowLongPtrW(rail, GWLP_USERDATA, 0) > 0 { let _ = ReleaseCapture(); }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => { SetWindowLongPtrW(rail, GWLP_USERDATA, 0); }
            WM_MOUSEWHEEL => return SendMessageW(edit, msg, Some(wp), Some(lp)),
            WM_NCDESTROY => { let _ = RemoveWindowSubclass(rail, Some(scroll_rail_proc), id); }
            _ => {}
        }
        DefSubclassProc(rail, msg, wp, lp)
    }
}

pub fn permanent_scope(owner: HWND, count: usize) -> Result<Option<bool>> {
    choose(
        owner,
        tr!("Rendi modifiche permanenti", "Make changes permanent"),
        tr!(
            "Su quali PDF vuoi incorporare annotazioni e segnalibri?",
            "Which PDFs should get the annotations and bookmarks?"
        ),
        tr!(
            "Il PDF corrente comprende tutte le sue pagine.",
            "This applies to every page in the current PDF."
        ),
        tr!("PDF corrente", "Current PDF"),
        &trf!("Tutta la scaletta ({count})", "Entire setlist ({count})"),
        tr!("Annulla", "Cancel"),
    )
}

pub fn permanent_target(owner: HWND, count: usize) -> Result<Option<bool>> {
    if count > 1 {
        return choose(
            owner,
            tr!("Rendi modifiche permanenti", "Make changes permanent"),
            &trf!(
                "Incorpora annotazioni e segnalibri nei {count} PDF della scaletta.",
                "Embed annotations and bookmarks in all {count} PDFs in this setlist."
            ),
            tr!(
                "Puoi creare le copie in una cartella. Sovrascrivere gli originali è irreversibile.",
                "You can save the copies in a folder. Overwriting the originals is permanent."
            ),
            tr!("Crea copie…", "Create copies…"),
            tr!("Sovrascrivi gli originali", "Overwrite originals"),
            tr!("Annulla", "Cancel"),
        );
    }
    choose(
        owner,
        tr!("Rendi modifiche permanenti", "Make changes permanent"),
        tr!(
            "Incorpora annotazioni e segnalibri nel PDF corrente.",
            "Embed annotations and bookmarks in the current PDF."
        ),
        tr!(
            "Aggiornare l’originale è irreversibile. Per mantenere il PDF com’è, crea una copia.",
            "Updating the original is permanent. To keep the original PDF intact, create a copy."
        ),
        tr!("Crea una copia…", "Create a copy…"),
        tr!("Sovrascrivi l’originale", "Overwrite original"),
        tr!("Annulla", "Cancel"),
    )
}

pub fn default_pdf(owner: HWND) -> Result<bool> {
    offer(
        owner,
        tr!("App predefinita per i PDF", "Default PDF app"),
        tr!(
            "Vuoi usare ScoreDraw per aprire i PDF?",
            "Use ScoreDraw to open PDFs?"
        ),
        tr!(
            "Si apriranno le Impostazioni di Windows, dove potrai confermare la scelta.",
            "Windows Settings will open so you can confirm your choice."
        ),
        tr!("Apri Impostazioni di Windows", "Open Windows Settings"),
        tr!("No, grazie", "No, thanks"),
    )
}

pub fn feedback(owner: HWND, address: &str) -> Result<()> {
    let controls = [
        Control::label(
            100,
            [13, 12, 290, 26],
            tr!(
                "Segnala un problema o proponi una modifica via email.\r\nSe puoi, indica la versione di ScoreDraw.",
                "Report a problem or suggest a change by email.\r\nInclude your ScoreDraw version if you can."
            ),
        ),
        FEEDBACK_ADDRESS.control(address, ES_READONLY as u32),
        Control::button(
            FEEDBACK_COPY,
            [271, 42, 32, 27],
            tr!("Copia indirizzo email", "Copy email address"),
        ),
        Control::button(2, [228, 77, 75, 25], tr!("Chiudi", "Close")),
    ];
    show(
        owner,
        tr!("Segnalazioni · ScoreDraw", "Feedback · ScoreDraw"),
        [316, 114],
        &controls,
        Some(feedback_proc),
        LPARAM(0),
    )
    .map(|_| ())
}

unsafe extern "system" fn feedback_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_ERASEBKGND => {
            field_background(hwnd, HDC(wp.0 as _), &[FEEDBACK_ADDRESS]);
            1
        }
        WM_LBUTTONDOWN => isize::from(field_focus(hwnd, lp, &[FEEDBACK_ADDRESS])),
        WM_COMMAND if wp.0 as u16 == FEEDBACK_COPY => {
            let address = value(hwnd, FEEDBACK_ADDRESS.id);
            let copied = copy_text(hwnd, &address).is_ok();
            crate::reader::notify_copy(hwnd, crate::reader::CopyNotice::Address, copied);
            1
        }
        _ => unsafe { choice_proc(hwnd, msg, wp, lp) },
    }
}

pub(crate) fn copy_text(owner: HWND, value: &str) -> Result<()> {
    const CF_UNICODETEXT: u32 = 13;
    let utf16: Vec<_> = value.encode_utf16().chain([0]).collect();
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(utf16.as_slice()))?;
        let result = (|| {
            let target = GlobalLock(memory).cast::<u16>();
            if target.is_null() {
                return Err(Error::from_thread());
            }
            target.copy_from_nonoverlapping(utf16.as_ptr(), utf16.len());
            let _ = GlobalUnlock(memory);
            OpenClipboard(Some(owner))?;
            let result = EmptyClipboard()
                .and_then(|_| SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))));
            let _ = CloseClipboard();
            result.map(|_| ())
        })();
        if result.is_err() {
            // On success, Windows owns and releases the handle.
            let _ = GlobalFree(Some(memory));
        }
        result
    }
}

fn offer(
    owner: HWND,
    title: &str,
    prompt: &str,
    detail: &str,
    action: &str,
    cancel: &str,
) -> Result<bool> {
    let message = format!("{prompt}\r\n{detail}");
    let controls = [
        Control::label(101, [13, 12, 271, 35], &message),
        Control::button(1, [14, 48, 158, FOOTER_HEIGHT], action),
        Control::button(2, [180, 48, 84, FOOTER_HEIGHT], cancel),
    ];
    show(
        owner,
        title,
        [278, footer_dialog_height(48)],
        &controls,
        Some(choice_proc),
        LPARAM(0),
    )
    .map(|result| result == 1)
}

fn choose(
    owner: HWND,
    title: &str,
    prompt: &str,
    detail: &str,
    first: &str,
    second: &str,
    cancel: &str,
) -> Result<Option<bool>> {
    let message = format!("{prompt}\r\n{detail}");
    let controls = [
        Control::label(101, [13, 12, 323, 35], &message),
        Control::button(1, [14, 48, 106, FOOTER_HEIGHT], first),
        Control::button(3, [126, 48, 129, FOOTER_HEIGHT], second),
        Control::button(2, [267, 48, 68, FOOTER_HEIGHT], cancel),
    ];
    match show(
        owner,
        title,
        [349, footer_dialog_height(48)],
        &controls,
        Some(choice_proc),
        LPARAM(0),
    )? {
        1 => Ok(Some(false)),
        3 => Ok(Some(true)),
        _ => Ok(None),
    }
}

const READING_BODY: u16 = 108;
const READING_SCROLL: u16 = 109;

pub fn reading(owner: HWND, title: &str, content: &str) -> Result<()> {
    let controls = [
        Control {
            id: READING_BODY,
            class: EDIT,
            rect: [13, 13, 304, 200],
            title: content,
            style: WS_TABSTOP.0 | (ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32,
        },
        Control { id: READING_SCROLL, class: LABEL, rect: [317, 13, 11, 200], title: "", style: 0x0100 },
        Control {
            id: 2,
            class: BUTTON,
            rect: [270, 223, 58, 26],
            title: "×",
            style: WS_TABSTOP.0,
        },
    ];
    show(
        owner,
        title,
        [341, 261],
        &controls,
        Some(reading_proc),
        LPARAM(0),
    )
    .map(|_| ())
}

unsafe extern "system" fn reading_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    use windows::Win32::UI::Controls::EM_SCROLLCARET;
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    unsafe {
        if msg == WM_INITDIALOG {
            if let Ok(close) = GetDlgItem(Some(hwnd), 2) {
                let _ = SetFocus(Some(close));
            }
            install_edit_scrollbar(hwnd, READING_BODY, READING_SCROLL);
            if let Ok(body) = GetDlgItem(Some(hwnd), i32::from(READING_BODY)) {
                SendMessageW(body, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(0)));
                SendMessageW(body, EM_SCROLLCARET, None, None);
            }
            // Focus was set explicitly; don't give it back to the edit control.
            return 0;
        }
        choice_proc(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn choice_proc(hwnd: HWND, msg: u32, wp: WPARAM, _lp: LPARAM) -> isize {
    let id = wp.0 as u16;
    if msg == WM_CLOSE || msg == WM_COMMAND && (1..=3).contains(&id) {
        let _ = unsafe { EndDialog(hwnd, if msg == WM_CLOSE { 0 } else { id as isize }) };
        1
    } else {
        0
    }
}

fn dword(words: &mut Vec<u16>, value: u32) {
    words.extend_from_slice(&[value as u16, (value >> 16) as u16]);
}

fn wide(words: &mut Vec<u16>, text: &str) {
    words.extend(text.encode_utf16());
    words.push(0);
}

pub fn value(hwnd: HWND, id: u16) -> String {
    let Ok(control) = (unsafe { GetDlgItem(Some(hwnd), id.into()) }) else {
        return String::new();
    };
    let length = unsafe { GetWindowTextLengthW(control) };
    let mut text = vec![0u16; length.max(0) as usize + 1];
    let read = unsafe { GetWindowTextW(control, &mut text) };
    String::from_utf16_lossy(&text[..read.max(0) as usize])
}

pub fn set_value(hwnd: HWND, id: u16, value: &str) {
    let text = HSTRING::from(value);
    let _ = unsafe { SetDlgItemTextW(hwnd, id.into(), &text) };
}

pub fn enable(hwnd: HWND, id: u16, enabled: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    if let Ok(control) = unsafe { GetDlgItem(Some(hwnd), id.into()) } {
        let _ = unsafe { EnableWindow(control, enabled) };
    }
}

pub fn selection(hwnd: HWND, id: u16) -> Option<usize> {
    let result =
        unsafe { SendDlgItemMessageW(hwnd, id.into(), LB_GETCURSEL, WPARAM(0), LPARAM(0)) };
    usize::try_from(result.0).ok()
}

pub fn rows(
    hwnd: HWND,
    id: u16,
    labels: impl IntoIterator<Item = String>,
    selected: Option<usize>,
) {
    let Ok(list) = (unsafe { GetDlgItem(Some(hwnd), i32::from(id)) }) else {
        return;
    };
    unsafe {
        let first = SendMessageW(list, LB_GETTOPINDEX, None, None).0.max(0) as usize;
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(0)), None);
        SendDlgItemMessageW(hwnd, id.into(), LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in labels {
            let text = HSTRING::from(label);
            SendDlgItemMessageW(
                hwnd,
                id.into(),
                LB_ADDSTRING,
                WPARAM(0),
                LPARAM(text.as_ptr() as isize),
            );
        }
        if let Some(index) = selected {
            SendMessageW(list, LB_SETTOPINDEX, Some(WPARAM(first.min(index))), None);
            SendDlgItemMessageW(hwnd, id.into(), LB_SETCURSEL, WPARAM(index), LPARAM(0));
        }
        SendMessageW(list, WM_SETREDRAW, Some(WPARAM(1)), None);
        let _ = InvalidateRect(Some(list), None, true);
    }
}

pub fn message(hwnd: HWND, title: &str, text: &str, kind: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from(text),
            &HSTRING::from(title),
            kind,
        )
    }
}

const SETTINGS_LANG: u16 = 311;
const SETTINGS_STARTUP: u16 = 313;
const SETTINGS_TAP: u16 = 315;
const SETTINGS_RECENT: u16 = 319;
const SETTINGS_CLOSE_SESSION: u16 = 321;
const SETTINGS_DEFAULT_PDF: u16 = 316;
const SETTINGS_SHORTCUT: u16 = 317;
const COMBOBOX: u16 = 0x0085;
const SETTINGS_COMBOS: [u16; 4] = [SETTINGS_LANG, SETTINGS_STARTUP, SETTINGS_RECENT, SETTINGS_CLOSE_SESSION];
const SETTINGS_SECTIONS: [u16; 4] = [322, 323, 324, 325];

pub enum SettingsAction {
    None,
    DefaultPdf,
    DesktopShortcut,
}

pub struct SettingsOptions {
    pub language: crate::language::LanguagePreference,
    pub startup_behavior: crate::data::StartupBehavior,
    pub close_session_behavior: crate::data::CloseSessionBehavior,
    pub tap_turn: bool,
    pub recent_open_last_page: bool,
}

const LANGUAGE_VALUES: [crate::language::LanguagePreference; 3] = [
    crate::language::LanguagePreference::System,
    crate::language::LanguagePreference::Italian,
    crate::language::LanguagePreference::English,
];

const STARTUP_VALUES: [crate::data::StartupBehavior; 2] = [
    crate::data::StartupBehavior::Home,
    crate::data::StartupBehavior::Restore,
];

const CLOSE_SESSION_VALUES: [crate::data::CloseSessionBehavior; 3] = [
    crate::data::CloseSessionBehavior::Ask,
    crate::data::CloseSessionBehavior::Keep,
    crate::data::CloseSessionBehavior::Forget,
];

fn settings_combo(id: u16, y: u16) -> Control<'static> {
    Control {
        id,
        class: COMBOBOX,
        // A drop-down list uses the template height for its open list.
        rect: [145, y, 209, 94],
        title: "",
        style: (WS_TABSTOP | WS_CLIPSIBLINGS).0 | (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32,
    }
}

const SETTINGS_DIALOG_SIZE: [u16; 2] = [368, 277];

fn settings_controls() -> [Control<'static>; 17] {
    // Keep a single native modal and its top-to-bottom Tab order.
    // Section headers remain informational and do not receive focus.
    [
        Control::heading(SETTINGS_SECTIONS[0], [14, 10, 340, 12], tr!("Generali", "General")),
        Control::label(310, [14, 29, 127, 12], tr!("Lingua", "Language")),
        settings_combo(SETTINGS_LANG, 24),

        Control::heading(SETTINGS_SECTIONS[1], [14, 48, 340, 12], tr!("Lettura", "Reading")),
        Control {
            id: SETTINGS_TAP, class: BUTTON, rect: [14, 62, 340, 22],
            title: tr!("Cambia pagina con un tocco ai bordi", "Turn pages by tapping the edges"),
            style: WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        },
        Control::label(318, [14, 90, 127, 12], tr!("Apertura dai PDF recenti", "Open from Recent PDFs")),
        settings_combo(SETTINGS_RECENT, 85),

        Control::heading(SETTINGS_SECTIONS[2], [14, 110, 340, 12], tr!("Sessione", "Session")),
        Control::label(312, [14, 129, 127, 12], tr!("Avvio del programma", "On startup")),
        settings_combo(SETTINGS_STARTUP, 124),
        Control::label(320, [14, 152, 127, 12], tr!("Sessione alla chiusura", "Session on exit")),
        settings_combo(SETTINGS_CLOSE_SESSION, 147),

        Control::heading(SETTINGS_SECTIONS[3], [14, 172, 340, 12], tr!("Integrazione con Windows", "Windows integration")),
        Control::button(SETTINGS_DEFAULT_PDF, [14, 187, 340, 23],
            tr!("Imposta come app predefinita per i PDF…", "Set as default PDF app…")),
        Control::button(SETTINGS_SHORTCUT, [14, 214, 340, 23],
            tr!("Crea collegamento sul desktop", "Create desktop shortcut")),
        Control::button(1, [14, 241, 74, FOOTER_HEIGHT], tr!("Salva", "Save")),
        Control::button(2, [280, 241, 74, FOOTER_HEIGHT], tr!("Annulla", "Cancel")),
    ]
}

pub fn settings(
    owner: HWND,
    initial: SettingsOptions,
) -> Result<Option<(SettingsOptions, SettingsAction)>> {
    let controls = settings_controls();
    let mut options = initial;
    let result = show(owner, tr!("Preferenze", "Settings"), SETTINGS_DIALOG_SIZE, &controls,
        Some(settings_proc), LPARAM((&raw mut options) as isize))?;
    let action = match result as u16 {
        1 => SettingsAction::None,
        SETTINGS_DEFAULT_PDF => SettingsAction::DefaultPdf,
        SETTINGS_SHORTCUT => SettingsAction::DesktopShortcut,
        _ => return Ok(None),
    };
    Ok(Some((options, action)))
}

fn settings_labels(id: u16) -> [&'static str; 3] {
    if id == SETTINGS_RECENT {
        [
            tr!("Prima pagina", "First page"),
            tr!("Ultima pagina letta", "Last page read"),
            "",
        ]
    } else if id == SETTINGS_CLOSE_SESSION {
        [
            tr!("Chiedi ogni volta", "Ask every time"),
            tr!("Conserva la sessione", "Keep the session"),
            tr!("Non conservare la sessione", "Don't keep the session"),
        ]
    } else if id == SETTINGS_LANG {
        [tr!("Automatica", "Automatic"), "Italiano", "English"]
    } else {
        [
            tr!("Mostra la schermata iniziale", "Show the Home screen"),
            tr!("Riprendi la sessione precedente", "Resume the previous session"),
            "",
        ]
    }
}

fn fill_settings_combo(hwnd: HWND, id: u16, selection: usize) {
    if let Ok(combo) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
        unsafe {
            let item = area(hwnd, [0, 0, 0, 15]).bottom.max(1) as isize;
            let _ = SendMessageW(combo, CB_SETITEMHEIGHT, Some(WPARAM(0)), Some(LPARAM(item)));
            let _ = SendMessageW(combo, CB_SETITEMHEIGHT, Some(WPARAM(usize::MAX)), Some(LPARAM(item)));
            for label in settings_labels(id).into_iter().filter(|label| !label.is_empty()) {
                let value = HSTRING::from(label);
                let _ = SendMessageW(combo, CB_ADDSTRING, None, Some(LPARAM(value.as_ptr() as isize)));
            }
            let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selection)), None);
            // Keep the native control, menu, all input messages and UI Automation.
            // Replace only the drawing of the collapsed field with the ScoreDraw skin.
            use windows::Win32::UI::Shell::SetWindowSubclass;
            if SetWindowSubclass(combo, Some(settings_combo_proc), SETTINGS_COMBO_SUBCLASS, 0).as_bool() {
                let _ = SetWindowLongPtrW(combo, GWLP_USERDATA, 1);
                let style = GetWindowLongPtrW(combo, GWL_STYLE) & !(WS_BORDER.0 as isize);
                let ex_style = GetWindowLongPtrW(combo, GWL_EXSTYLE) & !(WS_EX_CLIENTEDGE.0 as isize);
                let _ = SetWindowLongPtrW(combo, GWL_STYLE, style);
                let _ = SetWindowLongPtrW(combo, GWL_EXSTYLE, ex_style);
                let _ = SetWindowPos(combo, None, 0, 0, 0, 0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
                use windows::Win32::UI::Controls::{COMBOBOXINFO, GetComboBoxInfo};
                let mut info = COMBOBOXINFO { cbSize: size_of::<COMBOBOXINFO>() as u32, ..Default::default() };
                if GetComboBoxInfo(combo, &mut info).is_ok() && !info.hwndList.0.is_null() {
                    let _ = SetWindowSubclass(info.hwndList, Some(settings_list_proc), SETTINGS_COMBO_SUBCLASS, 0);
                }
            }
        }
    }
}


const SETTINGS_COMBO_SUBCLASS: usize = 1;

fn paint_settings_combo(combo: HWND, dc: HDC, bounds: RECT) {
    use crate::icons::Glyph;
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(combo) }.max(96);
    let px = |n: u32| (n * dpi / 96).max(1) as i32;
    let opened = unsafe { SendMessageW(combo, CB_GETDROPPEDSTATE, None, None).0 != 0 };
    let selected = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
    let id = unsafe { GetDlgCtrlID(combo) } as u16;
    fill(dc, bounds, BACKGROUND);
    let focused = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == combo
        && SendMessageW(combo, WM_QUERYUISTATE, None, None).0 & UISF_HIDEFOCUS as isize == 0 };
    let surface = if opened || focused {
        rounded(dc, bounds, ACCENT, px(16));
        RECT { left: bounds.left + px(1), top: bounds.top + px(1),
            right: bounds.right - px(1), bottom: bounds.bottom - px(1) }
    } else {
        bounds
    };
    rounded(dc, surface, SURFACE, px(16));
    let arrow = RECT { left: bounds.right - px(36), right: bounds.right - px(4), ..bounds };
    crate::icons::draw(dc, Glyph::ChevronDown, arrow, px(17) as f32, ACCENT);
    if let Some(label) = (selected >= 0).then(|| settings_labels(id).get(selected as usize).copied()).flatten() {
        let text_bounds = RECT { left: bounds.left + px(13), right: arrow.left, ..bounds };
        crate::reader::text_left(dc, text_bounds, label, TEXT, px(14));
    }
}

unsafe extern "system" fn settings_combo_proc(
    combo: HWND, message: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    unsafe {
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(combo, &mut paint);
                let mut bounds = RECT::default();
                if !dc.is_invalid() && GetClientRect(combo, &mut bounds).is_ok() {
                    draw_control_frame(dc, bounds, |dc| paint_settings_combo(combo, dc, bounds));
                }
                let _ = EndPaint(combo, &paint);
                return LRESULT(0);
            }
            WM_PRINTCLIENT => {
                let mut bounds = RECT::default();
                if GetClientRect(combo, &mut bounds).is_ok() {
                    paint_settings_combo(combo, HDC(wp.0 as _), bounds);
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND | WM_NCPAINT => return LRESULT(1),
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(combo, Some(settings_combo_proc), id);
            }
            _ => {}
        }
        let result = DefSubclassProc(combo, message, wp, lp);
        if matches!(message,
            WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE | WM_CAPTURECHANGED | WM_CANCELMODE
                | CB_SETCURSEL | CB_SHOWDROPDOWN)
        {
            // WM_PAINT is dispatched after the native focus/drop state settles.
            let _ = InvalidateRect(Some(combo), None, false);
        }
        result
    }
}

unsafe extern "system" fn settings_list_proc(
    list: HWND, message: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    unsafe {
        match message {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(list, &mut paint);
                let mut bounds = RECT::default();
                if !dc.is_invalid() && GetClientRect(list, &mut bounds).is_ok() {
                    // Let the native list lay out the popup and issue owner-draw
                    // notifications, but make the entire client frame visible at once.
                    draw_control_frame(dc, bounds, |dc| {
                        fill(dc, bounds, PANEL);
                        let _ = DefSubclassProc(list, WM_PRINTCLIENT, WPARAM(dc.0 as usize), LPARAM(PRF_CLIENT as isize));
                    });
                }
                let _ = EndPaint(list, &paint);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(list, Some(settings_list_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(list, message, wp, lp)
    }
}

fn settings_selection(hwnd: HWND, id: u16) -> Option<usize> {
    let combo = unsafe { GetDlgItem(Some(hwnd), i32::from(id)).ok()? };
    let value = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
    usize::try_from(value).ok()
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
                if let Some(options) = (lp.0 as *const SettingsOptions).as_ref() {
                    let language = LANGUAGE_VALUES.iter().position(|v| *v == options.language).unwrap_or(0);
                    let startup = STARTUP_VALUES.iter().position(|v| *v == options.startup_behavior).unwrap_or(0);
                    fill_settings_combo(hwnd, SETTINGS_LANG, language);
                    fill_settings_combo(hwnd, SETTINGS_STARTUP, startup);
                    if let Ok(checkbox) = GetDlgItem(Some(hwnd), i32::from(SETTINGS_TAP)) {
                        use windows::Win32::UI::{Controls::{BST_CHECKED, BST_UNCHECKED}, Shell::SetWindowSubclass};
                        track_button_hover(checkbox);
                        let _ = SetWindowSubclass(checkbox, Some(checkbox_paint_proc), CHECKBOX_PAINT_SUBCLASS, 0);
                        let check = if options.tap_turn { BST_CHECKED } else { BST_UNCHECKED };
                        let _ = SendMessageW(checkbox, BM_SETCHECK, Some(WPARAM(check.0 as usize)), None);
                    }
                    fill_settings_combo(hwnd, SETTINGS_RECENT, usize::from(options.recent_open_last_page));
                    let close = CLOSE_SESSION_VALUES.iter().position(|v| *v == options.close_session_behavior).unwrap_or(0);
                    fill_settings_combo(hwnd, SETTINGS_CLOSE_SESSION, close);
                }
                return 1;
            }
            WM_DRAWITEM => {
                let item = &*(lp.0 as *const DRAWITEMSTRUCT);
                let id = item.CtlID as u16;
                if !SETTINGS_COMBOS.contains(&id) {
                    return 0;
                }
                // The native list has its own owner-drawn rows; never draw its
                // collapsed selection over our skin as selection/focus changes.
                use windows::Win32::UI::Controls::ODS_COMBOBOXEDIT;
                if item.itemState.0 & ODS_COMBOBOXEDIT.0 != 0
                    && GetWindowLongPtrW(item.hwndItem, GWLP_USERDATA) == 1
                {
                    // Win32 also paints the collapsed selection synchronously while
                    // handing capture to another dropdown. The native field has
                    // already cleared its content, so postponing the draw produces
                    // an empty frame, even when WM_PAINT itself is buffered.
                    let mut bounds = RECT::default();
                    if !item.hDC.is_invalid() && GetClientRect(item.hwndItem, &mut bounds).is_ok() {
                        draw_control_frame(item.hDC, bounds, |dc| paint_settings_combo(item.hwndItem, dc, bounds));
                        return 1;
                    }
                    return 0;
                }
                let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
                let focus = item.itemState.0 & ODS_FOCUS.0 != 0;
                draw_control_frame(item.hDC, item.rcItem, |dc| {
                    fill(dc, item.rcItem, PANEL);
                    if selected || focus {
                        let highlight = RECT { left: item.rcItem.left + 2, right: item.rcItem.right - 2,
                            top: item.rcItem.top + 1, bottom: item.rcItem.bottom - 1 };
                        rounded(dc, highlight, if selected { COLORREF(0x465746) } else { SURFACE }, 11);
                        if selected {
                            let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96);
                            let px = |n: u32| (n * dpi / 96).max(1) as i32;
                            rounded(dc, RECT { left: highlight.left + px(3),
                                right: highlight.left + px(5), top: highlight.top + px(4),
                                bottom: highlight.bottom - px(4) }, ACCENT, px(3));
                        }
                    }
                    if let Some(label) = settings_labels(id).get(item.itemID as usize).copied() {
                        let mut bounds = item.rcItem;
                        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96);
                        bounds.left += (13 * dpi / 96) as i32;
                        crate::reader::text_left(dc, bounds, label,
                            TEXT, (14 * dpi / 96) as i32);
                    }
                });
                return 1;
            }
            WM_COMMAND => {
                let id = wp.0 as u16;
                if SETTINGS_COMBOS.contains(&id) && lp.0 != 0 {
                    let code = (wp.0 >> 16) as u32 & 0xffff;
                    if matches!(code, CBN_DROPDOWN | CBN_CLOSEUP | CBN_SELCHANGE | CBN_SELENDOK | CBN_SELENDCANCEL) {
                        let _ = InvalidateRect(Some(HWND(lp.0 as _)), None, false);
                    }
                    return 1;
                }
                if matches!(id, 1 | SETTINGS_DEFAULT_PDF | SETTINGS_SHORTCUT) {
                    if let Some(options) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA)
                        as *mut SettingsOptions).as_mut()
                    {
                        if let Some(language) = settings_selection(hwnd, SETTINGS_LANG)
                            .and_then(|i| LANGUAGE_VALUES.get(i).copied())
                        {
                            options.language = language;
                        }
                        if let Some(startup_behavior) = settings_selection(hwnd, SETTINGS_STARTUP)
                            .and_then(|i| STARTUP_VALUES.get(i).copied())
                        {
                            options.startup_behavior = startup_behavior;
                        }
                        if let Some(close) = settings_selection(hwnd, SETTINGS_CLOSE_SESSION)
                            .and_then(|i| CLOSE_SESSION_VALUES.get(i).copied()) {
                            options.close_session_behavior = close;
                        }
                        if let Ok(checkbox) = GetDlgItem(Some(hwnd), i32::from(SETTINGS_TAP)) {
                            use windows::Win32::UI::Controls::BST_CHECKED;
                            options.tap_turn = SendMessageW(checkbox, BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize;
                        }
                        if let Some(recent) = settings_selection(hwnd, SETTINGS_RECENT) {
                            options.recent_open_last_page = recent != 0;
                        }
                    }
                    let _ = EndDialog(hwnd, id as isize);
                    return 1;
                }
            }
            _ => {}
        }
        choice_proc(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
#[test]
#[ignore = "native visual preview"]
fn render_secondary_dialog_previews() {
    crate::language::apply(crate::language::LanguagePreference::English);
    let folder = std::path::PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
    let session = folder.join("session-dialog.bmp");
    DIALOG_PREVIEW.with(|preview| *preview.borrow_mut() = Some(session.clone()));
    assert!(close_session_choice(HWND::default()).unwrap().is_none());
    assert!(session.is_file());

    let unsaved = folder.join("unsaved-dialog.bmp");
    DIALOG_PREVIEW.with(|preview| *preview.borrow_mut() = Some(unsaved.clone()));
    assert_eq!(unsaved_annotations_choice(HWND::default(), &[std::path::PathBuf::from("Concert score.pdf")], false).unwrap(),
        UnsavedAnnotationsChoice::Cancel);
    assert!(unsaved.is_file());

    let page_structure = folder.join("page-structure-exit-dialog.bmp");
    DIALOG_PREVIEW.with(|preview| *preview.borrow_mut() = Some(page_structure.clone()));
    assert_eq!(page_structure_exit(HWND::default()).unwrap(), PageStructureExit::Cancel);
    assert!(page_structure.is_file());
}

#[cfg(test)]
mod dialog_policy_tests {
    use super::*;

    unsafe extern "system" fn inspect_text_roles(hwnd: HWND, msg: u32, _: WPARAM, _: LPARAM) -> isize {
        if msg != WM_INITDIALOG { return 0; }
        let role_metrics = |id| -> Option<LOGFONTW> {
            unsafe {
                let label = GetDlgItem(Some(hwnd), id).ok()?;
                let font = HFONT(SendMessageW(label, WM_GETFONT, None, None).0 as _);
                let mut metrics = LOGFONTW::default();
                if font.is_invalid() || GetObjectW(font.into(), size_of::<LOGFONTW>() as i32, Some((&raw mut metrics).cast())) == 0 {
                    None
                } else {
                    Some(metrics)
                }
            }
        };
        let success = role_metrics(501).zip(role_metrics(502)).zip(role_metrics(503))
            .is_some_and(|((regular, heading), note)| {
                regular.lfWeight == 400 && regular.lfItalic == 0
                    && heading.lfWeight == 500 && heading.lfItalic == 0
                    && note.lfWeight == 400 && note.lfItalic == 1
                    && regular.lfHeight == heading.lfHeight && regular.lfHeight == note.lfHeight
                    && regular.lfFaceName == heading.lfFaceName && regular.lfFaceName == note.lfFaceName
            });
        let _ = unsafe { EndDialog(hwnd, if success { 1 } else { 2 }) };
        1
    }

    #[test]
    fn native_label_roles_keep_the_dialog_metrics_and_only_change_weight_or_italic() {
        let controls = [
            Control::label(501, [14, 10, 160, 12], "Regular text"),
            Control::heading(502, [14, 25, 160, 12], "Section heading"),
            Control::note(503, [14, 40, 160, 12], "A short note"),
        ];
        assert_eq!(show(HWND::default(), "Font roles", [190, 65], &controls,
            Some(inspect_text_roles), LPARAM(0)).unwrap(), 1);
    }

    #[test]
    fn only_primary_buttons_use_green_fill_and_secondary_actions_stay_neutral() {
        assert_eq!(button_palette(true, false, false, false, false), (ACCENT, BACKGROUND));
        for pressed in [false, true] {
            for hovered in [false, true] {
                for focused in [false, true] {
                    let (surface, label) = button_palette(false, false, pressed, hovered, focused);
                    assert!(matches!(surface.0, 0x3f4c3e | 0x485746) || surface == SURFACE);
                    assert_eq!(label, TEXT);
                }
            }
        }
        assert_eq!(button_palette(true, true, true, true, true), (PANEL, DISABLED_TEXT));
    }

    fn assert_footer(buttons: &[Control<'_>], width: u16, y: u16) {
        assert!(buttons.iter().all(|button| button.class == BUTTON && button.rect[1] == y
            && button.rect[3] == FOOTER_HEIGHT && button.style & WS_TABSTOP.0 != 0));
        for pair in buttons.windows(2) {
            let minimum_left = pair[0].rect[0] + pair[0].rect[2] + FOOTER_GAP;
            if pair[1].id == 2 {
                assert!(pair[1].rect[0] >= minimum_left, "Cancel overlaps an action");
            } else {
                assert_eq!(minimum_left, pair[1].rect[0]);
            }
        }
        let last = buttons.last().unwrap();
        assert_eq!(last.rect[0] + last.rect[2], width - FOOTER_MARGIN);
        assert_eq!(buttons[0].rect[0], FOOTER_MARGIN);
    }

    #[test]
    fn session_template_remains_compact_with_actions_left_and_cancel_right() {
        let controls = close_session_controls();
        let checkbox = &controls[2];
        assert_eq!(checkbox.id, REMEMBER_CLOSE_SESSION);
        assert_eq!(checkbox.style & 15, BS_AUTOCHECKBOX as u32);
        assert_eq!(controls[3..].iter().map(|control| control.id).collect::<Vec<_>>(), [1, 3, 2]);
        assert_footer(&controls[3..], SESSION_DIALOG_WIDTH, SESSION_FOOTER_Y);
        assert_eq!(SESSION_FOOTER_Y - checkbox.rect[1] - checkbox.rect[3], 6);
        assert!(footer_dialog_height(SESSION_FOOTER_Y) < 140);
    }

    #[test]
    fn narrow_footer_actions_never_overlap_the_right_aligned_cancel() {
        let [submit, cancel] = footer(258, 85, [(1, 94, "Create setlist"), (2, 65, "Cancel")]);
        assert_footer(&[submit, cancel], 258, 85);
        let [save, discard, cancel] = footer(350, 47, [(1, 118, "Apply and save"), (3, 92, "Don't save"), (2, 74, "Cancel")]);
        assert_footer(&[save, discard, cancel], 350, 47);
        // Here the minimum possible gap is exactly the standard gap.
        let [yes, no] = footer(188, 48, [(1, 90, "Continue"), (2, 64, "Cancel")]);
        assert_footer(&[yes, no], 188, 48);
    }

    #[test]
    fn affected_pdf_list_has_no_artificial_second_row_and_footer_stays_below_real_rows() {
        assert_eq!(affected_list_height(0), affected_list_height(1));
        assert_eq!(affected_list_height(1), 17);
        assert_eq!(affected_list_height(2) - affected_list_height(1), 13);
        assert_eq!(affected_list_height(9), affected_list_height(8));
        for count in [0, 1, 2, 8, 24] {
            let y = affected_footer_y(count);
            let buttons = footer(368, y, [(1, 86, "Save"), (3, 92, "Don't save"), (2, 74, "Cancel")]);
            assert_footer(&buttons, 368, y);
            assert_eq!(y - AFFECTED_LIST_Y - affected_list_height(count), 8);
        }
    }
}

#[cfg(test)]
mod settings_regression {
    use super::*;
    use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};

    #[test]
    fn settings_tab_order_stays_native_and_section_headings_are_not_focusable() {
        let controls = settings_controls();
        let tabs: Vec<_> = controls.iter().filter(|control| control.style & WS_TABSTOP.0 != 0)
            .map(|control| control.id).collect();
        assert_eq!(tabs, [SETTINGS_LANG, SETTINGS_TAP, SETTINGS_RECENT, SETTINGS_STARTUP,
            SETTINGS_CLOSE_SESSION, SETTINGS_DEFAULT_PDF, SETTINGS_SHORTCUT, 1, 2]);
        let tap = controls.iter().find(|control| control.id == SETTINGS_TAP).unwrap();
        assert_eq!(tap.class, BUTTON);
        assert_eq!(tap.style & 15, BS_AUTOCHECKBOX as u32);
        assert!(!SETTINGS_COMBOS.contains(&SETTINGS_TAP));
        // Dropdown rectangles reserve popup height; check only the collapsed width.
        assert!(controls.iter().all(|control| control.rect[0] + control.rect[2] <= SETTINGS_DIALOG_SIZE[0]));
        assert!(controls.iter().filter(|control| control.class != COMBOBOX)
            .all(|control| control.rect[1] + control.rect[3] <= SETTINGS_DIALOG_SIZE[1]));
    }

    // Open the same Win32 modal template used by Settings, then exercise its
    // native checkbox and command callback without displaying a foreground UI.
    unsafe fn exercise_tap(hwnd: HWND, lp: LPARAM, action: u16) -> isize {
        unsafe {
            settings_proc(hwnd, WM_INITDIALOG, WPARAM(0), lp);
            let Ok(checkbox) = GetDlgItem(Some(hwnd), i32::from(SETTINGS_TAP)) else {
                let _ = EndDialog(hwnd, -2);
                return 1;
            };
            let current = SendMessageW(checkbox, BM_GETCHECK, None, None).0;
            let expected = (*(lp.0 as *const SettingsOptions)).tap_turn;
            if (current == BST_CHECKED.0 as isize) != expected {
                let _ = EndDialog(hwnd, -3);
                return 1;
            }
            let check = if expected { BST_UNCHECKED } else { BST_CHECKED };
            let _ = SendMessageW(checkbox, BM_SETCHECK, Some(WPARAM(check.0 as usize)), None);
            settings_proc(hwnd, WM_COMMAND, WPARAM(action as usize), LPARAM(0))
        }
    }

    unsafe extern "system" fn accept(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
        unsafe { if msg == WM_INITDIALOG { exercise_tap(hwnd, lp, 1) } else { settings_proc(hwnd, msg, wp, lp) } }
    }

    unsafe extern "system" fn cancel(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
        unsafe { if msg == WM_INITDIALOG { exercise_tap(hwnd, lp, 2) } else { settings_proc(hwnd, msg, wp, lp) } }
    }

    unsafe extern "system" fn shortcut(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
        unsafe { if msg == WM_INITDIALOG { exercise_tap(hwnd, lp, SETTINGS_SHORTCUT) } else { settings_proc(hwnd, msg, wp, lp) } }
    }

    #[test]
    fn native_settings_checkbox_is_initialized_and_committed_only_on_acceptance() {
        for (initial, action, callback) in [
            (false, 1, Some(accept as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize)),
            (true, 2, Some(cancel as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize)),
            (true, SETTINGS_SHORTCUT, Some(shortcut as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> isize)),
        ] {
            let mut options = SettingsOptions {
                language: LANGUAGE_VALUES[0], startup_behavior: STARTUP_VALUES[0],
                close_session_behavior: CLOSE_SESSION_VALUES[0], tap_turn: initial,
                recent_open_last_page: true,
            };
            let controls = settings_controls();
            let result = show(HWND::default(), "Settings test", SETTINGS_DIALOG_SIZE, &controls,
                callback, LPARAM((&raw mut options) as isize)).unwrap();
            assert_eq!(result, action as isize);
            assert_eq!(options.tap_turn, if action == 2 { initial } else { !initial });
            assert!(options.recent_open_last_page);
        }
    }
}

#[cfg(test)]
mod button_frame_tests {
    use super::*;

    #[test]
    fn button_preserves_previous_frame_until_background_and_content_are_ready() {
        let desktop = unsafe { GetDC(None) };
        let target = crate::reader::Surface::new(desktop, 80, 60).unwrap();
        let bounds = RECT { left: 10, top: 8, right: 70, bottom: 52 };
        let old = COLORREF(0x0000ffff);
        let final_color = COLORREF(0x00ff8030);
        fill(target.dc, bounds, old);
        draw_control_frame(target.dc, bounds, |dc| {
            fill(dc, bounds, BACKGROUND);
            assert_eq!(unsafe { GetPixel(target.dc, 13, 12) }, old);
            fill(dc, bounds, final_color);
            assert_eq!(unsafe { GetPixel(target.dc, 13, 12) }, old);
        });
        assert_eq!(unsafe { GetPixel(target.dc, 13, 12) }, final_color);
        assert_eq!(unsafe { GetPixel(target.dc, 68, 50) }, final_color);
        drop(target);
        unsafe { ReleaseDC(None, desktop); }
    }
}

#[cfg(test)]
mod combo_handoff_regression {
    use super::*;
    use windows::Win32::UI::Controls::{ODA_DRAWENTIRE, ODS_COMBOBOXEDIT, ODT_COMBOBOX};
    use windows::core::w;

    #[test]
    fn native_collapsed_combo_handoff_paints_the_selected_label() {
        let _canvas = crate::canvas::Startup::new().unwrap();
        unsafe {
            let frame = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("STATIC"), None, WS_POPUP,
                0, 0, 360, 140, None, None, None, None,
            ).unwrap();
            let combo = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("COMBOBOX"), None,
                WS_CHILD | WINDOW_STYLE((CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32),
                0, 0, 270, 110, Some(frame), Some(HMENU(SETTINGS_LANG as usize as _)), None, None,
            ).unwrap();
            fill_settings_combo(frame, SETTINGS_LANG, 2);
            let mut bounds = RECT::default();
            GetClientRect(combo, &mut bounds).unwrap();
            let dc = GetDC(None);
            let raster = crate::reader::Surface::new(dc, bounds.right, bounds.bottom).unwrap();
            fill(raster.dc, bounds, COLORREF(0x00ff00ff));
            let item = DRAWITEMSTRUCT {
                CtlType: ODT_COMBOBOX, CtlID: SETTINGS_LANG.into(), itemID: 2,
                itemAction: ODA_DRAWENTIRE, itemState: ODS_COMBOBOXEDIT,
                hwndItem: combo, hDC: raster.dc, rcItem: bounds, itemData: 0,
            };
            assert_eq!(settings_proc(
                frame, WM_DRAWITEM, WPARAM(SETTINGS_LANG.into()), LPARAM((&raw const item) as isize),
            ), 1);
            let has_label = (3..bounds.bottom - 3).any(|y| (12..100).any(|x| {
                let rgb = GetPixel(raster.dc, x, y).0;
                rgb != u32::MAX && rgb & 0xff > 150 && (rgb >> 8) & 0xff > 150 && (rgb >> 16) & 0xff > 130
            }));
            drop(raster);
            ReleaseDC(None, dc);
            DestroyWindow(frame).unwrap();
            assert!(has_label, "native combo selection repaint erased its label");
        }
    }
}
