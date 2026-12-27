use super::*;
use crate::canvas::TextStyle;
use std::collections::VecDeque;
#[path = "organizer.rs"] mod organizer;
pub(super) use organizer::{IMPORT,APPLY,RESULT,ADD,EXIT,add_dialog,import_dialog,apply_dialog,exit_dialog};
use windows::Win32::UI::Controls::{EM_LIMITTEXT, EM_SETCUEBANNER};

pub(super) const SEARCH_ID: u16 = 271;
pub(super) const SEARCH_KEY: u32 = WM_APP + 32;
pub(super) const RECENT_PROBE: u32 = WM_APP + 52;

type RecentResult = std::io::Result<data::RetainedPdf>;

struct RecentProbe {
    entry: ReadingPosition,
    session: u64,
    result: mpsc::Receiver<RecentResult>,
}

fn probe_recent(hwnd: HWND, entry: ReadingPosition, session: u64) -> std::io::Result<RecentProbe> {
    let (send, result) = mpsc::channel();
    let path = entry.path.clone();
    let window = hwnd.0 as isize;
    // Open/hash on a worker, not the UI thread. A detached/network PDF may
    // take time to open. Reuse its retained handle for rendering so a later
    // deletion or rename cannot create a missing-document tab in between.
    std::thread::Builder::new().name("PDF recenti".into()).spawn(move || {
        let opened = data::RetainedPdf::open(&path);
        if send.send(opened).is_ok() && window != 0 {
            let _ = unsafe { PostMessageW(Some(HWND(window as _)), RECENT_PROBE, WPARAM(0), LPARAM(0)) };
        }
    })?;
    Ok(RecentProbe { entry, session, result })
}

fn recent_path_missing(error: &std::io::Error) -> bool {
    // Do not mistake access-denied, sharing violations, unavailable drives or
    // network failures for a missing file/path. These need a different notice.
    matches!(error.raw_os_error(), Some(2 | 3))
}

fn recent_without_entry(recent: &[ReadingPosition], entry: &ReadingPosition) -> Option<Vec<ReadingPosition>> {
    let index = recent.iter().position(|item| item == entry)?;
    let mut remaining = recent.to_vec();
    remaining.remove(index);
    Some(remaining)
}

/// Called by the main message loop, never inside a borrowed Reader or a
/// nested Win32 callback. Polling on each loop also handles a wake consumed
/// by an unrelated modal dialog's native message pump.
pub(super) fn poll_recent_open(hwnd: HWND, state: &RefCell<Reader>) {
    let result = state.borrow_mut().take_recent_result();
    let Some((entry, session, result)) = result else { return };
    match result {
        Ok(retained) => state.borrow_mut().open_probed_recent(hwnd, entry, session, retained),
        Err(error) => {
            let name = entry.path.file_name().unwrap_or(entry.path.as_os_str()).to_string_lossy();
            if recent_path_missing(&error) {
                if crate::dialog::confirm_missing_recent(hwnd, &name).unwrap_or(false) {
                    let mut app = state.borrow_mut();
                    if app.recent_probe_current(&entry, session) {
                        app.remove_recent_reference(hwnd, &entry);
                    }
                }
            } else {
                let message = trf!("Impossibile aprire «{name}». {error}",
                    "Couldn't open “{name}”. {error}");
                let _ = crate::dialog::notice(hwnd, tr!("PDF non disponibile", "PDF unavailable"), &message);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Browser {
    edit: Option<HWND>,
    edit_rect: RECT,
    edit_shown: bool,
    mode: Option<Mode>,
    home_query: String,
    page_query: String,
    home_scroll: i32,
    page_scroll: i32,
    score: usize,
    hover: Option<POINT>,
    grab: Option<BrowseGrab>,
    previews: HashMap<PageKey, Option<Arc<Frame>>>,
    preview_order: VecDeque<PageKey>,
    requested: Vec<PageKey>,
    cells: RefCell<VecDeque<(GridCell, Surface)>>,
    loading_since: Option<Instant>,
    organizer:Option<organizer::Organizer>,
    recent_probe: Option<RecentProbe>,
}

#[derive(Clone, Copy, PartialEq)]
struct GridCell {
    key: PageKey,
    width: i32,
    height: i32,
    scale: f32,
    selected: bool,
    hovered: bool,
    ready: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode { Home, Pages }

#[derive(Clone, Copy)]
struct BrowseGrab {
    id: u32,
    origin: POINT,
    scroll: i32,
    moved: bool,
    bar: Option<(overlay::Scrollbar, i32)>,
}

#[derive(Clone, Copy)]
struct Home {
    left: RECT,
    panel: RECT,
    search: RECT,
    list: RECT,
    open: RECT,
    setlists: RECT,
    resume: RECT,
    logo: RECT,
    row: i32,
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

#[cfg(test)]
pub(super) fn home_logo(layout: &Layout) -> RECT { Home::new(layout).logo }

impl Home {
    fn new(layout: &Layout) -> Self {
        let view = layout.viewport;
        let px = |value| layout.px(value);
        let w = view.right - view.left;
        let split = view.left + w * 48 / 100;
        let left = RECT { left: view.left + px(9), right: split - px(9), ..view };
        let center = (left.left + left.right) / 2;
        let y = ((view.top + view.bottom) / 2 + px(24)).max(view.top + px(175));
        let actions = (left.right - left.left - px(8)).min(px(324)).max(8);
        let action_x = center - actions / 2;
        let half = actions / 2 - px(4);
        let panel = RECT {
            left: split + px(5), right: view.right - px(12),
            top: view.top + px(16), bottom: view.bottom - px(16),
        };
        let search = rect(panel.left + px(13), panel.top + px(45), (panel.right - panel.left - px(26)).max(10), px(29));
        let list = RECT { top: search.bottom + px(8), bottom: panel.bottom - px(9), ..search };
        Self {
            left, panel, search, list,
            open: rect(action_x, y, half, px(43)),
            setlists: rect(center + px(4), y, half, px(43)),
            resume: rect(action_x, y + px(55), actions, px(66)),
            logo: rect(center - px(38), y - px(179), px(76), px(76)),
            row: px(49).max(1),
        }
    }
}

#[derive(Clone, Copy)]
struct Grid {
    search: RECT,
    title: RECT,
    subtitle: RECT,
    edit_pdf: Option<RECT>,
    close: RECT,
    back: RECT,
    next: RECT,
    list: RECT,
    cols: usize,
    cell_width: i32,
    cell_height: i32,
}

impl Grid {
    fn new(layout: &Layout, multi: bool, editable: bool) -> Self {
        let v = layout.viewport;
        let px = |value| layout.px(value);
        let left = v.left + px(14);
        let right = v.right - px(14);
        let width = (right - left).max(1);
        let gap = px(8);
        let close = rect(right - px(40), v.top + px(11), px(40), px(40));
        let row = v.top + px(11);
        let edit_width = px(150).min(width * 52 / 100);
        // Keep navigation and editing in a single, aligned command row.
        // On portrait/narrow windows both actions move to a shared second row,
        // never over the document title or the native search field.
        let wrapped = editable && width < px(580);
        let (search, edit_pdf, title_right, subtitle_y) = if wrapped {
            let second = row + px(47);
            let edit = rect(right - edit_width, second, edit_width, px(40));
            let search = rect(left, second, (edit.left - gap - left).max(1), px(40));
            (search, Some(edit), close.left - gap, second + px(45))
        } else {
            let edit = editable.then(|| rect(close.left - gap - edit_width, row, edit_width, px(40)));
            let search_right = edit.map_or(close.left - gap, |r| r.left - gap);
            let search_width = px(190).min((search_right - left - px(150)).max(px(76)));
            let search = rect(search_right - search_width, row, search_width, px(40));
            (search, edit, search.left - gap, row + px(45))
        };
        let subtitle = rect(left, subtitle_y, width, px(34));
        let extra = if wrapped { px(47) } else { 0 };
        let list = RECT { left, right: v.right - px(16),
            top: v.top + px(if multi { 152 } else { 103 }) + extra,
            bottom: v.bottom - px(6) };
        let list_width = (list.right - list.left).max(1);
        let cols = (list_width / px(206).max(1)).max(1) as usize;
        let nav_width = ((list_width - px(10)) / 2).min(px(268));
        Self {
            close, search, edit_pdf, subtitle, list, cols,
            title: RECT { left, right:title_right, top:row, bottom:row+px(40) },
            back: rect(list.left, v.top + px(93) + extra, nav_width, px(47)),
            next: rect(list.right - nav_width, v.top + px(93) + extra, nav_width, px(47)),
            cell_width: list_width / cols as i32,
            cell_height: px(262).max(1),
        }
    }

    fn cell(self, index: usize, scroll: i32) -> RECT {
        rect(
            self.list.left + (index % self.cols) as i32 * self.cell_width,
            self.list.top + (index / self.cols) as i32 * self.cell_height - scroll,
            self.cell_width, self.cell_height,
        )
    }

    fn card(self, index: usize, scroll: i32, layout: &Layout) -> RECT {
        let cell = self.cell(index, scroll);
        RECT {
            left: cell.left + layout.px(5),
            top: cell.top + layout.px(5),
            right: cell.right - layout.px(5),
            bottom: cell.bottom - layout.px(6),
        }
    }

    fn visible(self, count: usize, scroll: i32) -> std::ops::Range<usize> {
        let first = (scroll / self.cell_height) as usize * self.cols;
        let rows = ((self.list.bottom - self.list.top).max(0) / self.cell_height + 2) as usize;
        first.min(count)..(first + rows * self.cols).min(count)
    }
}

fn search_edit_bounds(bounds: RECT, mode: Mode, layout: &Layout) -> RECT {
    let height = layout.px(18).max(17).min(bounds.bottom - bounds.top);
    let left = layout.px(if mode == Mode::Pages { 33 } else { 8 });
    rect(
        bounds.left + left, (bounds.top + bounds.bottom - height) / 2,
        (bounds.right - bounds.left - left - layout.px(8)).max(1), height,
    )
}

fn entry_name(entry: &ReadingPosition) -> String {
    entry.path.file_stem().unwrap_or(entry.path.as_os_str()).to_string_lossy().into_owned()
}

fn max_scroll(bounds: RECT, height: i32) -> i32 {
    (height - (bounds.bottom - bounds.top)).max(0)
}

fn home_recent_row(home: Home, row: i32, scroll: i32, layout: &Layout) -> RECT {
    let top = home.list.top + row * home.row - scroll;
    RECT { top, bottom: top + home.row - layout.px(2), ..home.list }
}

fn home_recent_trash(home: Home, point: POINT, layout: &Layout) -> bool {
    point.x >= home.list.right - layout.px(36)
}

fn browse_action(dc: HDC, bounds: RECT, label: &str, primary: bool, hot: bool, scale: f32) {
    if !hot {
        button(dc, bounds, label, primary, scale);
        return;
    }
    let background = if primary { blend_color(ACCENT, TEXT, 27) } else { blend_color(SURFACE, ACCENT, 20) };
    rounded(dc, bounds, background, (scale * 25.0).round() as i32);
    text(dc, bounds, label, if primary { BACKGROUND } else { TEXT }, (scale * 15.0).round() as i32);
}

/// Shared visual language for the navigator and organizer. Selection never
/// changes page geometry or the hit target; keep the music, not the card, bright.
fn page_card_style(selected: bool, hovered: bool) -> (COLORREF, Option<COLORREF>, COLORREF) {
    if selected {
        (blend_color(PANEL, ACCENT, if hovered { 22 } else { 12 }), Some(ACCENT), ACCENT)
    } else {
        (if hovered { blend_color(SURFACE, ACCENT, 13) } else { PANEL }, None, TEXT)
    }
}

fn draw_page_card(dc: HDC, card: RECT, layout: &Layout, selected: bool, hovered: bool) -> COLORREF {
    let (background, border, ink) = page_card_style(selected, hovered);
    let diameter = layout.px(15);
    if let Some(border) = border {
        let width = layout.px(2).max(1);
        if let Some(canvas) = Canvas::new(dc)
            && canvas.bordered_round_rectangle(card, diameter, canvas::argb(background, 255),
                canvas::argb(border, 255), width as f32)
        {
            return ink;
        }
        rounded(dc, card, border, diameter);
        let inner = RECT { left: card.left + width, top: card.top + width,
            right: card.right - width, bottom: card.bottom - width };
        rounded(dc, inner, background, (diameter - 2 * width).max(1));
    } else {
        rounded(dc, card, background, diameter);
    }
    ink
}

fn browse_icon(dc: HDC, bounds: RECT, glyph: Glyph, hot: bool, tint: COLORREF, scale: f32) {
    if !hot {
        icon_button(dc, bounds, glyph, true, scale);
        return;
    }
    rounded(dc, bounds, blend_color(SURFACE, tint, 26), (scale * 19.0).round() as i32);
    icons::draw(dc, glyph, bounds, scale * 20.0, tint);
}


fn scroll_bar(bounds: RECT, height: i32, scroll: i32, layout: &Layout) -> Option<overlay::Scrollbar> {
    let left = bounds.right + layout.px(1);
    let track = RECT { left, right: left + layout.px(12).max(4), ..bounds };
    overlay::Scrollbar::new(track, max_scroll(bounds, height) as f32, scroll as f32, layout.px(24), 1.0)
}

impl Reader {
    fn grid_layout(&self, layout: &Layout) -> Grid {
        Grid::new(layout, self.scores.len() > 1, self.has_page_editor())
    }

    fn browse_mode(&self) -> Option<Mode> {
        if self.startup_pending {
            None
        } else if self.overlay.drawer && self.overlay.sheet == Some(Sheet::Page) {
            Some(Mode::Pages)
        } else if self.total == 0 && self.status.is_empty() {
            Some(Mode::Home)
        } else {
            None
        }
    }

    pub(super) fn page_grid_open(&self) -> bool { self.browse_mode() == Some(Mode::Pages) }

    pub(super) fn start_page_grid(&mut self, hwnd: HWND) {
        let _ = unsafe { KillTimer(Some(hwnd), THUMBNAIL_WARMUP_TIMER) };
        self.browser.score = self.scores.iter().rposition(|score| score.first_page <= self.selected).unwrap_or(0);
        self.browser.page_query.clear();
        self.browser.page_scroll = 0;
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let grid = self.grid_layout(&layout);
        if let Some(score) = self.scores.get(self.browser.score) {
            let row = (self.selected - score.first_page) as usize / grid.cols;
            self.browser.page_scroll = (row as i32).saturating_mul(grid.cell_height);
        }
        self.radial.open = false;
        self.sync_search(hwnd, &layout);
        self.update_thumbnails(hwnd, &layout);
    }

    pub(super) fn leave_page_grid(&mut self) {
        self.browser.organizer = None;
        self.browser.grab = None;
        self.cancel_thumbnails();
    }

    pub(super) fn cancel_thumbnails(&mut self) {
        if !self.browser.requested.is_empty() {
            self.request_thumbnails(Vec::new());
        }
    }

    pub(super) fn reset_thumbnails(&mut self) {
        self.leave_page_grid();
        self.browser.previews.clear();
        self.browser.preview_order.clear();
        self.browser.cells.get_mut().clear();
    }

    fn search_text(&self, mode: Mode) -> &str {
        match mode { Mode::Home => &self.browser.home_query, Mode::Pages => &self.browser.page_query }
    }

    pub(super) fn sync_search(&mut self, hwnd: HWND, layout: &Layout) {
        if hwnd.0.is_null() { return; }
        if self.organizer_open() { self.hide_search(hwnd); return; }
        let Some(mode) = self.browse_mode() else {
            self.browser.mode = None;
            self.hide_search(hwnd);
            return;
        };
        if mode == Mode::Home && self.scene_transition.is_some() {
            self.hide_search(hwnd);
            return;
        }
        let bounds = match mode { Mode::Home => Home::new(layout).search, Mode::Pages => self.grid_layout(layout).search };
        unsafe {
            if self.browser.edit.is_none() {
                let Ok(edit) = CreateWindowExW(
                    WINDOW_EX_STYLE::default(), w!("EDIT"), None,
                    WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    0, 0, 1, 1, Some(hwnd), Some(HMENU(usize::from(SEARCH_ID) as _)), None, None,
                ) else { return };
                SendMessageW(edit, WM_SETFONT, Some(WPARAM(GetStockObject(DEFAULT_GUI_FONT).0 as usize)), Some(LPARAM(1)));
                SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(100)), None);
                let _ = windows::Win32::UI::Shell::SetWindowSubclass(edit, Some(search_proc), 1, 0);
                self.browser.edit = Some(edit);
            }
            let edit = self.browser.edit.unwrap();
            let changed = self.browser.mode.replace(mode) != Some(mode);
            if changed {
                let cue = HSTRING::from(match mode {
                    Mode::Home => tr!("Cerca nei recenti", "Search recent PDFs"),
                    Mode::Pages => tr!("Cerca una pagina", "Find a page"),
                });
                SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(0)), Some(LPARAM(cue.as_ptr() as isize)));
                let _ = SetWindowTextW(edit, &HSTRING::from(self.search_text(mode)));
            }
            let edit_bounds = search_edit_bounds(bounds, mode, layout);
            if self.search_covered(layout, edit_bounds) {
                self.hide_search(hwnd);
            } else if !self.browser.edit_shown || self.browser.edit_rect != edit_bounds {
                self.browser.edit_rect = edit_bounds;
                self.browser.edit_shown = SetWindowPos(
                    edit, None, edit_bounds.left, edit_bounds.top,
                    edit_bounds.right - edit_bounds.left, edit_bounds.bottom - edit_bounds.top,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ).is_ok();
            }
        }
    }

    fn search_covered(&self, layout: &Layout, edit_bounds: RECT) -> bool {
        // A native EDIT child always paints and receives clicks above the parent's custom menu.
        // Hide it only where it would overlap, including during the menu's closing animation.
        self.chrome_cards_for(layout, self.chrome_menu.or(self.chrome_visual))
            .any(|card| intersect(card.rect, edit_bounds).is_some())
    }

    fn hide_search(&mut self, hwnd: HWND) {
        if let Some(edit) = self.browser.edit && std::mem::take(&mut self.browser.edit_shown) {
            unsafe {
                use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
                if GetFocus() == edit {
                    let _ = SetFocus(Some(hwnd));
                }
                let _ = ShowWindow(edit, SW_HIDE);
            }
        }
    }

    fn draw_search_fallback(&self, dc: HDC, layout: &Layout, bounds: RECT, mode: Mode) {
        if self.browser.edit_shown { return; }
        let query = self.search_text(mode);
        let (label, color) = if query.is_empty() {
            (match mode {
                Mode::Home => tr!("Cerca nei recenti", "Search recent PDFs"),
                Mode::Pages => tr!("Cerca una pagina", "Find a page"),
            }, MUTED)
        } else {
            (query, TEXT)
        };
        text_left(dc, search_edit_bounds(bounds, mode, layout), label, color, layout.px(14));
    }

    pub(super) fn search_command(&mut self, hwnd: HWND, wp: WPARAM) -> bool {
        if wp.0 as u16 != SEARCH_ID || (wp.0 >> 16) as u32 != EN_CHANGE { return false; }
        let value = crate::dialog::value(hwnd, SEARCH_ID);
        match self.browser.mode {
            Some(Mode::Home) => {
                self.browser.home_query = value;
                self.browser.home_scroll = 0;
            }
            Some(Mode::Pages) => {
                self.browser.page_query = value;
                self.browser.page_scroll = 0;
                self.update_thumbnails(hwnd, &Layout::new(hwnd, self.fullscreen.is_some()));
            }
            None => {}
        }
        repaint(hwnd);
        true
    }

    pub(super) fn search_key(&mut self, hwnd: HWND, key: usize) {
        if key == 27 && self.chrome_menu.take().is_some() {
            repaint(hwnd);
            return;
        }
        match (self.browse_mode(), key) {
            (Some(Mode::Pages), 13) => {
                if let Some((first, 1)) = self.grid_pages() { self.select_grid_page(hwnd, first); }
            }
            (Some(Mode::Pages), 27) => self.close_drawer(hwnd),
            (Some(Mode::Home), 13) => {
                if let Some(index) = self.recent_indices().first().copied() { self.resume_recent(hwnd, index); }
            }
            _ => {}
        }
    }

    pub(super) fn focus_browse_search(&mut self, hwnd: HWND) -> bool {
        if self.browse_mode().is_none() {
            return false;
        }
        self.sync_search(hwnd, &Layout::new(hwnd, self.fullscreen.is_some()));
        if self.browser.edit_shown && let Some(edit) = self.browser.edit {
            let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit)) };
        }
        true
    }

    pub(super) fn grid_key_down(&mut self, hwnd: HWND, key: usize) {
        if key == 13 {
            self.search_key(hwnd, key);
            return;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let grid = self.grid_layout(&layout);
        let distance = match key {
            0x26 => -layout.px(54),
            0x28 => layout.px(54),
            0x21 => grid.list.top - grid.list.bottom,
            0x22 => grid.list.bottom - grid.list.top,
            _ => return,
        };
        self.browser.page_scroll = self.browser.page_scroll.saturating_add(distance);
        self.update_thumbnails(hwnd, &layout);
        repaint(hwnd);
    }

    fn recent_indices(&self) -> Vec<usize> {
        let query = self.browser.home_query.trim().to_lowercase();
        self.recent.iter().enumerate().filter_map(|(index, item)| {
            (query.is_empty() || entry_name(item).to_lowercase().contains(&query))
                .then_some(index)
        }).collect()
    }

    fn home_click(&mut self, hwnd: HWND, home: Home, point: POINT, layout: &Layout) {
        if inside(home.open, point) { request_file_picker(hwnd); }
        else if inside(home.setlists, point) { post(hwnd, OPEN_LIBRARY); }
        else if inside(home.resume, point) && self.home_document_count() > 0 { self.reopen_previous(hwnd); }
        else if inside(home.list, point) {
            let scroll = self.home_scroll(home);
            let row = (point.y - home.list.top + scroll) / home.row;
            if let Some(index) = self.recent_indices().get(row as usize).copied() {
                if home_recent_trash(home, point, layout) {
                    let entry = self.recent[index].clone();
                    self.remove_recent_reference(hwnd, &entry);
                } else {
                    self.resume_recent(hwnd, index);
                }
            }
        }
    }

    fn remove_recent_reference(&mut self, hwnd: HWND, entry: &ReadingPosition) {
        let Some(recent) = recent_without_entry(&self.recent, entry) else { return };
        if let Some(store) = &self.store && let Err(error) = store.save_recent(&recent) {
            self.notify(hwnd, error.to_string());
            return;
        }
        self.recent = recent;
        let home = Home::new(&Layout::new(hwnd, self.fullscreen.is_some()));
        self.browser.home_scroll = self.home_scroll(home);
        repaint(hwnd);
    }

    fn resume_recent(&mut self, hwnd: HWND, index: usize) {
        let Some(entry) = self.recent.get(index).cloned() else { return };
        if !self.recent_probe_current(&entry, self.session) { return; }
        if self.browser.recent_probe.as_ref().is_some_and(|probe|
            probe.entry == entry && probe.session == self.session) { return; }
        match probe_recent(hwnd, entry, self.session) {
            Ok(probe) => self.browser.recent_probe = Some(probe),
            Err(error) => self.notify(hwnd, trf!("Impossibile controllare il PDF: {error}",
                "Couldn't check the PDF: {error}")),
        }
    }

    fn recent_probe_current(&self, entry: &ReadingPosition, session: u64) -> bool {
        self.session == session && self.browse_mode() == Some(Mode::Home)
            && !self.tab_mutation_blocked() && self.recent.contains(entry)
    }

    fn take_recent_result(&mut self) -> Option<(ReadingPosition, u64, RecentResult)> {
        let probe = self.browser.recent_probe.as_ref()?;
        let result = match probe.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(std::io::Error::other(
                tr!("Controllo del PDF interrotto.", "PDF check interrupted."))),
        };
        let probe = self.browser.recent_probe.take()?;
        self.recent_probe_current(&probe.entry, probe.session)
            .then_some((probe.entry, probe.session, result))
    }

    fn open_probed_recent(&mut self, hwnd: HWND, entry: ReadingPosition, session: u64,
        retained: data::RetainedPdf)
    {
        if !self.recent_probe_current(&entry, session) { return; }
        let key = sessions::path_key(&entry.path);
        // Keep any already-open original revision (it can have annotations).
        // New paths use the retained PDF acquired by the async preflight.
        let inserted = !self.retained_pdfs.contains_key(&key);
        self.retained_pdfs.entry(key.clone()).or_insert(retained);
        self.open(hwnd, vec![entry.path], false);
        if self.session != session && self.settings.recent_open_last_page { self.resume_page = Some(entry.page); }
        if inserted && !self.workspace.tabs.iter().flat_map(|tab| &tab.entries)
            .filter_map(ScoreEntry::pdf_path).any(|path| sessions::path_key(path) == key)
        {
            self.retained_pdfs.remove(&key);
        }
    }

    fn home_scroll(&self, home: Home) -> i32 {
        self.browser.home_scroll.clamp(0, max_scroll(home.list, self.recent_indices().len() as i32 * home.row))
    }

    fn grid_pages(&self) -> Option<(u32, usize)> {
        let score = self.scores.get(self.browser.score)?;
        let query = self.browser.page_query.trim();
        if query.is_empty() { return Some((score.first_page, score.count as usize)); }
        let page = query.parse::<u32>().ok()?.checked_sub(1)?;
        Some((score.index(page)?, 1))
    }

    fn grid_scroll(&self, grid: Grid, count: usize) -> i32 {
        let total = (count.div_ceil(grid.cols) as i32).saturating_mul(grid.cell_height);
        self.browser.page_scroll.clamp(0, max_scroll(grid.list, total))
    }

    fn grid_key(&self, index: u32) -> PageKey {
        PageKey { session: self.session, index, width: 300, height: 380 }
    }

    pub(super) fn schedule_thumbnail_warmup(&self, hwnd: HWND) {
        unsafe { SetTimer(Some(hwnd), THUMBNAIL_WARMUP_TIMER, 650, None) };
    }

    pub(super) fn warm_thumbnails(&mut self, hwnd: HWND) {
        let _ = unsafe { KillTimer(Some(hwnd), THUMBNAIL_WARMUP_TIMER) };
        if self.page_grid_open() || self.editable_frame().is_none() { return; }
        if self.view_moving || self.ink.is_drawing() || self.page_animation.is_some()
            || self.page_drag.is_some() || self.desired.is_some_and(|key| self.queued.contains(&key))
        {
            self.schedule_thumbnail_warmup(hwnd);
            return;
        }
        let Some(score) = self.current_score() else { return };
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let columns = self.grid_layout(&layout).cols as u32;
        let row = (self.selected - score.first_page) / columns * columns + score.first_page;
        let end = (row + (columns * 2).min(24)).min(score.first_page + score.count);
        let pages = std::iter::once(self.selected).chain((row..end).filter(|&page| page != self.selected));
        self.request_thumbnails(pages.map(|index| self.grid_key(index)).collect());
    }

    pub(super) fn update_thumbnails(&mut self, hwnd: HWND, layout: &Layout) {
        if !self.page_grid_open() { return; }
        if self.organizer_open() { self.update_organizer_thumbnails(hwnd,layout); return; }
        let grid = self.grid_layout(layout);
        let (first, count) = self.grid_pages().unwrap_or_default();
        let scroll = self.grid_scroll(grid, count);
        self.browser.page_scroll = scroll;
        let visible = grid.visible(count, scroll);
        let ahead = visible.end..(visible.end + grid.cols).min(count);
        let behind = visible.start.saturating_sub(grid.cols)..visible.start;
        let selected = self.selected.checked_sub(first).map(|index| index as usize)
            .filter(|index| visible.contains(index));
        let pages = selected.into_iter()
            .chain(visible.filter(|index| Some(*index) != selected))
            .chain(ahead).chain(behind)
            .map(|index| self.grid_key(first + index as u32))
            .collect();
        self.request_thumbnails(pages);
        if !self.browser.requested.is_empty() && self.browser.loading_since.is_none() {
            self.browser.loading_since = Some(Instant::now());
            unsafe { SetTimer(Some(hwnd), GRID_LOADING_TIMER, 85, None) };
        }
    }

    pub(super) fn tick_grid_loading(&mut self, hwnd: HWND) {
        if self.organizer_open() {
            self.browser.loading_since = None;
            let _ = unsafe { KillTimer(Some(hwnd), GRID_LOADING_TIMER) };
            return;
        }
        if !self.page_grid_open() || self.browser.requested.is_empty() {
            self.browser.loading_since = None;
            let _ = unsafe { KillTimer(Some(hwnd), GRID_LOADING_TIMER) };
            return;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let grid = self.grid_layout(&layout);
        let (first, count) = self.grid_pages().unwrap_or_default();
        let scroll = self.grid_scroll(grid, count);
        for index in grid.visible(count, scroll) {
            let key = self.grid_key(first + index as u32);
            if self.browser.requested.contains(&key)
                && let Some(rect) = intersect(grid.list, loading_bounds(grid.card(index, scroll, &layout), &layout))
            {
                repaint_rect(hwnd, rect);
            }
        }
    }

    fn request_thumbnails(&mut self, mut missing: Vec<PageKey>) {
        missing.retain(|key| !self.browser.previews.contains_key(key));
        if missing != self.browser.requested {
            self.browser.requested = missing;
            if let Some(worker) = &self.requests {
                let _ = worker.send(Request::Thumbnails(self.browser.requested.clone()));
            }
        }
    }

    pub(super) fn thumbnail(&mut self, hwnd: HWND, key: PageKey, frame: Option<Arc<Frame>>) {
        if key.session != self.session || !self.browser.requested.contains(&key) { return; }
        self.browser.requested.retain(|requested| *requested != key);
        self.browser.preview_order.push_back(key);
        self.browser.previews.insert(key, frame);
        self.browser.cells.get_mut().retain(|(cell, _)| cell.key != key);
        if self.browser.preview_order.len() > 96
            && let Some(oldest) = self.browser.preview_order.pop_front()
        {
            self.browser.previews.remove(&oldest);
        }
        if self.organizer_open() { repaint(hwnd); return; }
        if self.page_grid_open()
            && let Some((first, count)) = self.grid_pages()
            && let Some(index) = key.index.checked_sub(first).map(|index| index as usize)
        {
            let layout = Layout::new(hwnd, self.fullscreen.is_some());
            let grid = self.grid_layout(&layout);
            let scroll = self.grid_scroll(grid, count);
            if index < count && let Some(damage) = intersect(grid.cell(index, scroll), grid.list) {
                repaint_rect(hwnd, damage);
            }
        }
    }

    fn grid_click(&mut self, hwnd: HWND, grid: Grid, point: POINT, layout: &Layout) {
        if inside(grid.close, point) { self.close_drawer(hwnd); return; }
        if self.can_organize_pages() && grid.edit_pdf.is_some_and(|r|inside(r,point)) {self.start_organizer(hwnd);return;}
        let step = if self.scores.len() < 2 { 0 } else if inside(grid.back, point) { -1 } else if inside(grid.next, point) { 1 } else { 0 };
        let score = self.browser.score.saturating_add_signed(step);
        if step != 0 && score != self.browser.score && score < self.scores.len() {
            self.browser.score = score;
            self.browser.page_scroll = 0;
            self.browser.page_query.clear();
            if let Some(edit) = self.browser.edit { unsafe { let _ = SetWindowTextW(edit, w!("")); } }
            self.update_thumbnails(hwnd, layout);
            repaint(hwnd);
            return;
        }
        if !inside(grid.list, point) { return; }
        let Some((first, count)) = self.grid_pages() else { return };
        let scroll = self.grid_scroll(grid, count);
        for index in grid.visible(count, scroll) {
            if inside(grid.cell(index, scroll), point) {
                self.select_grid_page(hwnd, first + index as u32);
                break;
            }
        }
    }

    fn select_grid_page(&mut self, hwnd: HWND, index: u32) {
        self.close_drawer(hwnd);
        self.go_to(hwnd, index);
    }

    pub(super) fn browse_wheel(&mut self, hwnd: HWND, point: POINT, delta: i32) -> bool {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if self.organizer_open() {if inside(layout.viewport,point){self.organizer_scroll(hwnd,&layout,self.browser.page_scroll.saturating_sub(delta));}return true;}
        match self.browse_mode() {
            Some(Mode::Home) if inside(Home::new(&layout).list, point) => {
                let scroll = self.home_scroll(Home::new(&layout)).saturating_sub(delta);
                self.scroll_browse(hwnd, Mode::Home, &layout, scroll);
            }
            Some(Mode::Pages) if inside(layout.viewport, point) => {
                let grid = self.grid_layout(&layout);
                let scroll = self.grid_scroll(grid, self.grid_pages().map_or(0, |(_, count)| count)).saturating_sub(delta);
                self.scroll_browse(hwnd, Mode::Pages, &layout, scroll);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn browse_cancel(&mut self, id: u32) {
        self.organizer_cancel_contact(id);
        if self.browser.grab.is_some_and(|grab| grab.id == id) { self.browser.grab = None; }
    }

    pub(super) fn browse_contact(&mut self, hwnd: HWND, msg: u32, id: u32, point: POINT) -> bool {
        if self.organizer_open() {return self.organizer_contact(hwnd,msg,id,point);}
        let Some(mode) = self.browse_mode() else { return false };
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let home = Home::new(&layout);
        let grid = self.grid_layout(&layout);
        if self.browser.grab.is_some_and(|grab| grab.id != id) { return inside(layout.viewport, point); }
        let count = self.grid_pages().map_or(0, |(_, count)| count);
        match msg {
            WM_POINTERDOWN if inside(layout.viewport, point) => {
                // A title-bar menu or floating panel gets first chance at a press.
                let (list, height, scroll) = match mode {
                    Mode::Home => (home.list, self.recent_indices().len() as i32 * home.row, self.home_scroll(home)),
                    Mode::Pages => (
                        grid.list,
                        (count.div_ceil(grid.cols) as i32).saturating_mul(grid.cell_height),
                        self.grid_scroll(grid, count),
                    ),
                };
                let bar = scroll_bar(list, height, scroll, &layout)
                    .filter(|bar| inside(bar.track, point))
                    .map(|bar| (bar, bar.grab(point.y)));
                self.browser.grab = Some(BrowseGrab { id, origin: point, scroll, moved: bar.is_some(), bar });
                if let Some((bar, offset)) = bar
                    && !(bar.thumb.top..bar.thumb.bottom).contains(&point.y)
                {
                    self.scroll_browse(hwnd, mode, &layout, bar.scroll(point.y, offset).round() as i32);
                }
            }
            WM_POINTERUPDATE => {
                let Some(grab) = &mut self.browser.grab else { return false };
                let list = if mode == Mode::Home { home.list } else { grid.list };
                let dy = point.y - grab.origin.y;
                if let Some((bar, offset)) = grab.bar {
                    self.scroll_browse(hwnd, mode, &layout, bar.scroll(point.y, offset).round() as i32);
                } else if inside(list, grab.origin) && (grab.moved || dy.abs() > layout.px(5)) {
                    grab.moved = true;
                    let scroll = grab.scroll.saturating_sub(dy);
                    self.scroll_browse(hwnd, mode, &layout, scroll);
                }
            }
            WM_POINTERUP => {
                let Some(grab) = self.browser.grab.take() else { return false };
                if !grab.moved {
                    match mode {
                        Mode::Home => self.home_click(hwnd, home, point, &layout),
                        Mode::Pages => self.grid_click(hwnd, grid, point, &layout),
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn scroll_browse(&mut self, hwnd: HWND, mode: Mode, layout: &Layout, scroll: i32) {
        let list = if mode == Mode::Home {
            self.browser.home_scroll = scroll;
            self.browser.home_scroll = self.home_scroll(Home::new(layout));
            Home::new(layout).list
        } else {
            self.browser.page_scroll = scroll;
            self.update_thumbnails(hwnd, layout);
            self.grid_layout(layout).list
        };
        repaint_rect(hwnd, RECT { right: list.right + layout.px(14), ..list });
    }

    pub(super) fn browse_hover(&mut self, hwnd: HWND, point: Option<POINT>) {
        if self.organizer_open() { self.organizer_hover(hwnd,point);return; }
        let Some(mode) = self.browse_mode() else {
            self.browser.hover = None;
            return;
        };
        if self.browser.hover == point { return; }
        let previous = std::mem::replace(&mut self.browser.hover, point);
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        // Each candidate supplies its damage bounds. Distinguish the two actions in a
        // recent row so crossing into its trash hit zone redraws that row as well.
        let hit = |point: POINT| -> Option<(RECT, bool)> {
            match mode {
                Mode::Pages => {
                    let grid = self.grid_layout(&layout);
                    let count = self.grid_pages().map_or(0, |(_, count)| count);
                    let scroll = self.grid_scroll(grid, count);
                    [Some(grid.close), grid.edit_pdf, (self.browser.score > 0).then_some(grid.back),
                        (self.browser.score + 1 < self.scores.len()).then_some(grid.next)]
                        .into_iter().flatten()
                        .chain(grid.visible(count, scroll)
                            .filter_map(|index| intersect(grid.card(index, scroll, &layout), grid.list)))
                        .find(|rect| inside(*rect, point)).map(|rect| (rect, false))
                }
                Mode::Home => {
                    let home = Home::new(&layout);
                    for bounds in [Some(home.open), Some(home.setlists),
                        (self.home_document_count() > 0).then_some(home.resume)].into_iter().flatten() {
                        if inside(bounds, point) { return Some((bounds, false)); }
                    }
                    if !inside(home.list, point) { return None; }
                    let scroll = self.home_scroll(home);
                    let row = (point.y - home.list.top + scroll) / home.row;
                    if row as usize >= self.recent_indices().len() { return None; }
                    let bounds = home_recent_row(home, row, scroll, &layout);
                    let visible = intersect(bounds, home.list)?;
                    inside(visible, point).then_some((visible, home_recent_trash(home, point, &layout)))
                }
            }
        };
        let old = previous.and_then(hit);
        let new = point.and_then(hit);
        if old != new {
            if let Some((rect, _)) = old { repaint_rect(hwnd, rect); }
            if let Some((rect, _)) = new && old.is_none_or(|(old, _)| old != rect) {
                repaint_rect(hwnd, rect);
            }
        }
    }

    pub(super) fn draw_home(&self, dc: HDC, layout: &Layout, damage: RECT) {
        let home = Home::new(layout);
        let px = |value| layout.px(value);
        if let Some(logo) = &self.welcome_logo
            && let Some(clip) = intersect(home.logo, damage)
            && let Some(canvas) = Canvas::new(dc)
        {
            canvas.clip(clip);
            canvas.image(logo, home.logo);
        }
        draw_text_styled(dc, RECT { top: home.open.top - px(99), bottom: home.open.top - px(41), ..home.left }, "ScoreDraw", TEXT, px(42), true, DT_CENTER, TextStyle::Semibold);
        text(dc, RECT { top: home.open.top - px(44), bottom: home.open.top - px(12), ..home.left },
            tr!("I tuoi spartiti. Il tuo spazio.", "Your scores. Your space."), ACCENT, px(18));
        if !self.status.is_empty() {
            text(dc, RECT { top: home.open.top, bottom: home.open.bottom, ..home.left }, &self.status, MUTED, px(16));
            return;
        }
        let hot = |bounds| self.browser.hover.is_some_and(|point| inside(bounds, point));
        browse_action(dc, home.open, tr!("Apri PDF", "Open PDF"), true, hot(home.open), layout.scale);
        browse_action(dc, home.setlists, tr!("Scalette", "Setlists"), false, hot(home.setlists), layout.scale);
        if let Some((count, title)) = self.home_resume_preview() {
            let hovered = hot(home.resume);
            rounded(dc, home.resume, if hovered { blend_color(SURFACE, ACCENT, 16) } else { SURFACE }, px(16));
            let stripe = RECT { left: home.resume.left + px(5), right: home.resume.left + px(8),
                top: home.resume.top + px(10), bottom: home.resume.bottom - px(10) };
            rounded(dc, stripe, ACCENT, px(3));
            let narrow = home.resume.right - home.resume.left < px(190);
            let body = RECT { left: home.resume.left + px(15),
                right: home.resume.right - px(if narrow { 8 } else { 29 }), ..home.resume };
            text_left(dc, RECT { top: body.top + px(5), bottom: body.top + px(27), ..body },
                tr!("Riprendi sessione", "Resume session"), TEXT, px(if narrow { 13 } else { 15 }));
            text_left(dc, RECT { top: body.top + px(27), bottom: body.top + px(44), ..body },
                &title, ACCENT, px(13));
            let detail = if count == 1 { tr!("1 documento", "1 document").into() }
                else { trf!("{count} documenti", "{count} documents") };
            text_left(dc, RECT { top: body.top + px(44), bottom: body.bottom - px(3), ..body },
                &detail, MUTED, px(12));
            if !narrow {
                icons::draw(dc, Glyph::ChevronRight, RECT { left: home.resume.right - px(28),
                    right: home.resume.right - px(5), ..home.resume }, px(18) as f32, ACCENT);
            }
        } else {
            rounded(dc, home.resume, PANEL, px(16));
            text(dc, RECT { bottom: home.resume.top + px(34), ..home.resume },
                tr!("Riprendi sessione", "Resume session"), DISABLED_TEXT, px(14));
            text(dc, RECT { top: home.resume.top + px(34), ..home.resume },
                tr!("Nessuna sessione", "No session available"), MUTED, px(12));
        }
        rounded(dc, home.panel, PANEL, px(22));
        text_left_style(dc, RECT { left: home.search.left, top: home.panel.top + px(8), bottom: home.search.top, ..home.search },
            tr!("PDF recenti", "Recent PDFs"), TEXT, px(20), TextStyle::Medium);
        rounded(dc, home.search, SURFACE, px(12));
        self.draw_search_fallback(dc, layout, home.search, Mode::Home);
        let hits = self.recent_indices();
        if hits.is_empty() {
            text(dc, home.list, if self.recent.is_empty() { tr!("Nessun PDF recente", "No recent PDFs") }
                else { tr!("Nessun risultato", "No results") }, MUTED, px(14));
            return;
        }
        let scroll = self.home_scroll(home);
        with_clip(dc, home.list, || {
            for (row, index) in hits.iter().enumerate().skip((scroll / home.row) as usize) {
                let bounds = home_recent_row(home, row as i32, scroll, layout);
                let top = bounds.top;
                if top >= home.list.bottom { break; }
                let over_row = self.browser.hover.filter(|point| inside(home.list, *point) && inside(bounds, *point));
                let trash_hot = over_row.is_some_and(|point| home_recent_trash(home, point, layout));
                if over_row.is_some() && !trash_hot { rounded(dc, bounds, SURFACE, px(12)); }
                icons::draw(dc, Glyph::FileText, RECT { right: bounds.left + px(28), ..bounds }, px(16) as f32, ACCENT);
                let body = RECT { left: bounds.left + px(30), right: bounds.right - px(37), ..bounds };
                let entry = &self.recent[*index];
                text_left(dc, RECT { top: top + px(4), bottom: top + px(25), ..body }, &entry_name(entry), TEXT, px(14));
                text_left(dc, RECT { top: top + px(24), bottom: bounds.bottom, ..body },
                    &trf!("Pagina {}", "Page {}", entry.page + 1), MUTED, px(12));
                browse_icon(dc, RECT { left: bounds.right - px(35), top: top + px(7), bottom: bounds.bottom - px(6), ..bounds },
                    Glyph::Trash, trash_hot, ALERT, layout.scale);
                fill(dc, RECT { top: bounds.bottom, bottom: bounds.bottom + 1, ..body }, SURFACE);
            }
        });
        if let Some(bar) = scroll_bar(home.list, hits.len() as i32 * home.row, scroll, layout) {
            draw_scrollbar(dc, bar, layout.scale);
        }
    }

    pub(super) fn draw_page_grid(&self, dc: HDC, layout: &Layout, damage: RECT) {
        if self.organizer_open(){self.draw_organizer(dc,layout,damage);return;}
        let grid = self.grid_layout(layout);
        let px = |value| layout.px(value);
        let Some(score) = self.scores.get(self.browser.score) else { return };
        if damage.top < grid.list.top {
            text_left_style(dc, grid.title, tr!("Vai a pagina", "Go to page"), TEXT, px(23), TextStyle::Medium);
            rounded(dc, grid.search, SURFACE, px(14));
            self.draw_search_fallback(dc, layout, grid.search, Mode::Pages);
            icons::draw(dc, Glyph::Search, RECT { right: grid.search.left + px(31), ..grid.search },
                px(17) as f32, MUTED);
            browse_icon(dc, grid.close, Glyph::X,
                self.browser.hover.is_some_and(|point| inside(grid.close, point)), ACCENT, layout.scale);
            if let Some(edit) = grid.edit_pdf {
                let enabled = self.can_organize_pages();
                let hot = enabled && self.browser.hover.is_some_and(|point| inside(edit, point));
                let ink = if enabled { BACKGROUND } else { DISABLED_TEXT };
                rounded(dc, edit, if !enabled { PANEL } else if hot { blend_color(ACCENT, TEXT, 25) } else { ACCENT }, px(25));
                let icon = RECT { left:edit.left + px(7), right: edit.left + px(39), ..edit };
                icons::draw(dc, Glyph::EditPdf, icon, px(21) as f32, ink);
                text_left(dc, RECT { left: icon.right, right: edit.right - px(8), ..edit },
                    tr!("Modifica PDF", "Edit PDF"), ink, px(15));
            }
            text(dc, grid.subtitle, &score.title, MUTED, px(15));
            fill(dc, RECT { top: grid.list.top - px(5), bottom: grid.list.top - px(4), ..grid.list }, SURFACE);
            if self.scores.len() > 1 {
                let previous = self.browser.score.checked_sub(1).and_then(|index| self.scores.get(index));
                let next = self.scores.get(self.browser.score + 1);
                for (bounds, glyph, label, neighbor) in [
                    (grid.back, Glyph::ChevronLeft, tr!("Spartito precedente", "Previous score"), previous),
                    (grid.next, Glyph::ChevronRight, tr!("Spartito successivo", "Next score"), next),
                ] {
                    let enabled = neighbor.is_some();
                    let hot = enabled && self.browser.hover.is_some_and(|point| inside(bounds, point));
                    rounded(dc, bounds, if hot { blend_color(SURFACE, ACCENT, 15) } else if enabled { SURFACE } else { PANEL }, px(15));
                    let glyph_bounds = RECT { right: bounds.left + px(35), ..bounds };
                    icons::draw(dc, glyph, glyph_bounds, px(19) as f32, if enabled { ACCENT } else { MUTED });
                    let side = RECT { left: glyph_bounds.right, right: bounds.right - px(8), ..bounds };
                    let label_bounds = if enabled { RECT { bottom: bounds.top + px(26), ..side } } else { side };
                    text_left(dc, label_bounds, label, if enabled { TEXT } else { DISABLED_TEXT }, px(14));
                    if let Some(neighbor) = neighbor {
                        text_left(dc, RECT { top: bounds.top + px(24), bottom: bounds.bottom - px(2), ..side },
                            &neighbor.title, MUTED, px(12));
                    }
                }
            }
        }
        let Some((first, count)) = self.grid_pages() else {
            text(dc, grid.list, tr!("Nessuna pagina corrispondente", "No matching page"), MUTED, px(16));
            return;
        };
        let scroll = self.grid_scroll(grid, count);
        with_clip(dc, grid.list, || {
            for index in grid.visible(count, scroll) {
                let global = first + index as u32;
                let cell = grid.cell(index, scroll);
                if intersect(cell, damage).is_none() { continue; }
                let card = grid.card(index, scroll, layout);
                let key = self.grid_key(global);
                let frame = self.browser.previews.get(&key).and_then(Option::as_deref);
                let style = GridCell {
                    key,
                    width: card.right - card.left,
                    height: card.bottom - card.top,
                    scale: layout.scale,
                    selected: self.selected == global,
                    hovered: self.browser.hover.is_some_and(|point| inside(grid.list, point) && inside(card, point)),
                    ready: frame.is_some(),
                };
                self.browser.paint_cell(dc, layout, card, style, frame, score.pdf_page(global) + 1);
                if frame.is_none() {
                    let area = loading_bounds(card, layout);
                    if intersect(area, damage).is_some() {
                        let color = if style.selected { ACCENT } else { MUTED };
                        if self.browser.requested.contains(&key) && let Some(start) = self.browser.loading_since {
                            draw_grid_loading(dc, area, color, start.elapsed());
                        } else {
                            icons::draw(dc, Glyph::FileText, area, px(22) as f32, color);
                        }
                    }
                }
            }
        });
        if let Some(bar) = scroll_bar(grid.list, (count.div_ceil(grid.cols) as i32).saturating_mul(grid.cell_height), scroll, layout) {
            draw_scrollbar(dc, bar, layout.scale);
        }
    }
}

impl Browser {
    fn paint_cell(&self, dc: HDC, layout: &Layout, card: RECT, style: GridCell, frame: Option<&Frame>, page: u32) {
        let px = |value| layout.px(value);
        let draw = |dc, card: RECT| {
            fill(dc, card, BACKGROUND);
            let ink = draw_page_card(dc, card, layout, style.selected, style.hovered);
            let preview = RECT { left: card.left + px(11), right: card.right - px(11),
                top: card.top + px(10), bottom: card.bottom - px(31) };
            if let Some(frame) = frame {
                draw_bitmap(dc, fit(frame, preview), frame);
            }
            let label = RECT { top: preview.bottom, ..card };
            text(dc, label, &page.to_string(), ink, px(15));
            if style.selected {
                icons::draw(dc, Glyph::Check, RECT { left: card.right - px(33),
                    right: card.right - px(7), ..label }, px(17) as f32, ACCENT);
            }
        };
        let mut cells = self.cells.borrow_mut();
        let surface = if let Some(index) = cells.iter().position(|(key, _)| *key == style) {
            cells.remove(index).unwrap().1
        } else if let Some(surface) = Surface::new(dc, style.width, style.height) {
            draw(surface.dc, rect(0, 0, style.width, style.height));
            surface
        } else {
            draw(dc, card);
            return;
        };
        surface.copy_to(dc, card, 0, 0);
        cells.push_back((style, surface));
        if cells.len() > 64 {
            cells.pop_front();
        }
    }
}

fn loading_bounds(card: RECT, layout: &Layout) -> RECT {
    let radius = layout.px(15);
    let x = (card.left + card.right) / 2;
    let y = (card.top + card.bottom - layout.px(21)) / 2;
    rect(x - radius, y - radius, 2 * radius, 2 * radius)
}

pub(super) fn draw_grid_loading(dc: HDC, area: RECT, color: COLORREF, elapsed: Duration) {
    let Some(canvas) = Canvas::new(dc) else { return };
    let radius = (area.right - area.left) as f32 * 0.34;
    let x = (area.left + area.right) as f32 / 2.0;
    let y = (area.top + area.bottom) as f32 / 2.0;
    let step = elapsed.as_millis() / 85 % 8;
    for dot in 0..8 {
        let angle = dot as f32 * std::f32::consts::TAU / 8.0;
        let alpha = 32 + ((dot + 8 - step) % 8) as u8 * 23;
        let cx = (x + radius * angle.cos()).round() as i32;
        let cy = (y + radius * angle.sin()).round() as i32;
        let size = (radius * 0.22).round().max(1.0) as i32;
        canvas.ellipse(rect(cx - size, cy - size, size * 2, size * 2), canvas::argb(color, alpha), 0, 0.0);
    }
}

unsafe extern "system" fn search_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        if msg == WM_KEYDOWN && matches!(wp.0, 13 | 27) {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = PostMessageW(Some(parent), SEARCH_KEY, wp, LPARAM(0));
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(parent));
            }
            return LRESULT(0);
        }
        if msg == WM_CHAR && matches!(wp.0, 13 | 27) { return LRESULT(0); }
        if msg == WM_NCDESTROY {
            let _ = windows::Win32::UI::Shell::RemoveWindowSubclass(hwnd, Some(search_proc), 1);
        }
        windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_missing_check_creates_no_tab_and_keeps_reference_until_confirmed() {
        let missing = std::env::temp_dir().join(format!("ScoreDraw-absent-recent-{}-{}.pdf",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let entry = ReadingPosition { path: missing, page: 17 };
        let other = ReadingPosition { path: PathBuf::from("Other.pdf"), page: 2 };
        let mut reader = Reader { recent: vec![entry.clone(), other.clone()], ..Default::default() };
        reader.resume_recent(HWND::default(), 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        let (resolved, session, result) = loop {
            if let Some(result) = reader.take_recent_result() { break result; }
            assert!(Instant::now() < deadline, "recent preflight never finished");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(resolved, entry);
        assert_eq!(session, reader.session);
        assert!(recent_path_missing(&result.unwrap_err()));
        assert!(reader.workspace.tabs.is_empty());
        assert_eq!(reader.recent, vec![entry.clone(), other.clone()]);
        assert_eq!(recent_without_entry(&reader.recent, &entry), Some(vec![other]));
        assert!(recent_without_entry(&reader.recent, &ReadingPosition { page: 18, ..entry }).is_none());
    }

    #[test]
    fn recent_probe_does_not_confuse_access_network_or_sharing_errors_with_missing_files() {
        for code in [2, 3] { assert!(recent_path_missing(&std::io::Error::from_raw_os_error(code))); }
        for code in [5, 15, 21, 32, 53, 65, 67, 123, 1231] {
            assert!(!recent_path_missing(&std::io::Error::from_raw_os_error(code)));
        }
        let entry = ReadingPosition { path: PathBuf::from("Score.pdf"), page: 0 };
        let mut reader = Reader { recent: vec![entry.clone()], session: 8, ..Default::default() };
        assert!(reader.recent_probe_current(&entry, 8));
        assert!(!reader.recent_probe_current(&entry, 7));
        reader.recent.clear();
        assert!(!reader.recent_probe_current(&entry, 8));
    }

    #[test]
    fn recent_preflight_retains_exact_file_if_path_disappears_before_open() {
        let path = std::env::temp_dir().join(format!("ScoreDraw-retained-recent-{}-{}.pdf",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::write(&path, b"synthetic retained bytes").unwrap();
        let entry = ReadingPosition { path: path.clone(), page: 4 };
        let probe = probe_recent(HWND::default(), entry, 0).unwrap();
        let retained = probe.result.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!retained.matches_path());
        assert!(retained.verify().is_ok());
    }

    #[test]
    fn page_selection_uses_neutral_card_with_accessible_accent_marker() {
        let (fill, border, ink) = page_card_style(true, false);
        assert_ne!(fill, ACCENT);
        assert_eq!(border, Some(ACCENT));
        assert_eq!(ink, ACCENT);
        assert_eq!(page_card_style(false, false), (PANEL, None, TEXT));
        assert_eq!(page_card_style(true, true).1, Some(ACCENT));
    }

    #[test]
    fn home_resume_card_stays_within_viewport_at_supported_layouts() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for (width, height) in [(460, 450), (650, 540), (1000, 720)] {
                let viewport = rect(0, 0, (width as f32 * scale) as i32, (height as f32 * scale) as i32);
                let layout = Layout { client: viewport, viewport, strip: None, scale, dpi: scale };
                let home = Home::new(&layout);
                assert!(home.resume.bottom <= viewport.bottom && home.logo.top >= viewport.top);
                assert!(home.resume.top > home.open.bottom);
                assert!(intersect(home.resume, home.panel).is_none());
                assert!(home.resume.right <= home.left.right);
            }
        }
    }

    #[test]
    #[ignore="manual native UI preview"]
    fn render_home_design_preview() {
        let folder = PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        crate::language::apply(crate::language::LanguagePreference::English);
        let _drawing = canvas::Startup::new().unwrap();
        let mut reader = Reader {
            welcome_logo: Some(canvas::Bitmap::from_png(WELCOME_LOGO).unwrap()),
            recent: vec![
                ReadingPosition { path: PathBuf::from("Concert variations.pdf"), page: 17 },
                ReadingPosition { path: PathBuf::from("Evening rehearsal.pdf"), page: 4 },
                ReadingPosition { path: PathBuf::from("Act I practice.pdf"), page: 83 },
            ],
            showing_workspace_home: true,
            ..Reader::default()
        };
        reader.workspace.tabs = vec![
            sessions::document(vec![ScoreEntry::Whole(PathBuf::from("Concert variations.pdf"))], false),
            sessions::document(vec![ScoreEntry::Whole(PathBuf::from("Evening rehearsal.pdf"))], false),
        ];
        reader.workspace.active = 1;
        for (width, height) in [(1000, 720), (460, 560)] {
            let area = rect(0, 0, width, height);
            let layout = Layout { client: area, viewport: area, strip: None, scale: 1.0, dpi: 1.0 };
            crate::reader::render_qa_preview(&folder.join(format!("home-design-{width}-{height}.bmp")), width, height,
                |dc| reader.draw_home(dc, &layout, area));
        }
    }

    #[test]
    fn menu_masks_overlapping_home_search_until_the_fade_finishes() {
        let client = rect(0, 0, 800, 600);
        let strip = chrome::Strip::new(client, 1.0);
        let layout = Layout { client, viewport: RECT { top: strip.rect.bottom, ..client },
            strip: Some(strip), scale: 1.0, dpi: 1.0 };
        let edit = search_edit_bounds(Home::new(&layout).search, Mode::Home, &layout);
        let mut reader = Reader::default();
        assert!(!reader.search_covered(&layout, edit));
        reader.chrome_menu = Some(chrome::Menu::Help);
        assert!(reader.search_covered(&layout, edit));
        assert!(!reader.search_covered(&layout, rect(700, edit.top, 50, 20)));
        reader.chrome_visual = reader.chrome_menu.take();
        reader.overlay.popup_opacity = 0.3;
        assert!(reader.search_covered(&layout, edit));
        reader.chrome_visual = None;
        assert!(!reader.search_covered(&layout, edit));
    }

    #[test]
    fn recent_search_preserves_order_and_matches_file_names() {
        let mut reader = Reader {
            recent: ["Sonata.pdf", "Suite.pdf", "Sonata breve.pdf"].map(|name| ReadingPosition {
                path: PathBuf::from(name),
                page: 0,
            }).into(),
            ..Default::default()
        };
        reader.browser.home_query = " SONATA ".into();
        assert_eq!(reader.recent_indices(), [0, 2]);
        reader.browser.home_query = "assente".into();
        assert!(reader.recent_indices().is_empty());
    }

    #[test]
    fn scrollbar_drag_reaches_both_ends_and_keeps_the_grab_offset() {
        let track = rect(0, 20, 12, 200);
        let bar = overlay::Scrollbar::new(track, 900.0, 450.0, 24, 1.0).unwrap();
        let y = bar.thumb.top + 8;
        let grab = bar.grab(y);
        assert_eq!(grab, 8);
        assert!((bar.scroll(y, grab) - 450.0).abs() < 3.0);
        assert_eq!(bar.scroll(track.top - 10, grab), 0.0);
        assert_eq!(bar.scroll(track.bottom + 10, grab), 900.0);
    }

    #[test]
    fn grid_scroll_reuses_a_composed_thumbnail_cell() {
        let _drawing = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let area = rect(0, 0, 320, 400);
        let target = Surface::new(screen, 320, 400).unwrap();
        unsafe { ReleaseDC(None, screen); }
        let layout = Layout { client: area, viewport: area, strip: None, scale: 1.0, dpi: 1.0 };
        let style = GridCell { key: PageKey { session: 1, index: 0, width: 16, height: 16 },
            width: 170, height: 210, scale: 1.0, selected: false, hovered: false, ready: true };
        let frame = Frame { width: 16, height: 16, pixels: vec![255; 16 * 16 * 4] };
        let browser = Browser::default();
        browser.paint_cell(target.dc, &layout, rect(6, 100, 170, 210), style, Some(&frame), 1);
        let first = browser.cells.borrow().front().unwrap().1.id;
        browser.paint_cell(target.dc, &layout, rect(6, 88, 170, 210), style, Some(&frame), 1);
        assert_eq!(browser.cells.borrow().front().unwrap().1.id, first);
    }

    #[test]
    fn edit_pdf_button_does_not_overlap_search_close_or_thumbnails() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for width in [340.0, 410.0, 650.0, 1000.0] {
                let area = rect(0, 0, (width * scale) as i32, (800.0 * scale) as i32);
                let layout = Layout { client: area, viewport: area, strip: None, scale, dpi: scale };
                let grid = Grid::new(&layout, false, true);
                let edit = grid.edit_pdf.unwrap();
                assert!(edit.left >= area.left && edit.right <= area.right);
                assert!(edit.bottom < grid.list.top);
                assert_eq!(edit.top,grid.search.top);
                assert_eq!(edit.bottom,grid.search.bottom);
                assert!(edit.right - edit.left >= layout.px(140));
                let all=[edit,grid.search,grid.close,grid.title,grid.subtitle];
                for (i,r) in all.iter().enumerate() {
                    assert!(r.right>r.left && r.bottom>r.top, "invalid header bounds");
                    for q in &all[i+1..] { assert!(intersect(*r,*q).is_none(), "header overlap: {width} {scale}"); }
                }
                assert!(Grid::new(&layout, true, false).edit_pdf.is_none());
            }
        }
    }

    #[test]
    fn thumbnail_grid_only_requests_rows_near_the_viewport() {
        let viewport = rect(0, 0, 940, 740);
        let layout = Layout { client: viewport, viewport, strip: None, scale: 1.0, dpi: 1.0 };
        let grid = Grid::new(&layout, false, false);
        let pages = grid.visible(1000, 4 * grid.cell_height);
        assert_eq!(pages.start, 4 * grid.cols);
        assert!(pages.len() < 30);
        assert_eq!(grid.cell(pages.start, 4 * grid.cell_height).top, grid.list.top);
    }
}
