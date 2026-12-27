use crate::canvas::TextStyle;
use crate::data::{ScoreEntry, Setlist, Store};
use crate::dialog::{self, Control, LIST};
use crate::icons::{self, Glyph};
use crate::reader::{ACCENT, ALERT, BACKGROUND, MUTED, PANEL, SURFACE, TEXT, Surface, fill, inside, point_from_mouse, rounded, text_style, text_left};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, HDC, InvalidateRect, PAINTSTRUCT};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, ODT_BUTTON, ODT_LISTBOX, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Input::Pointer::{GetPointerInfo, GetPointerType, POINTER_INFO};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

const LISTS: u16 = 101;
const SCORES: u16 = 102;
const STATUS: u16 = 104;
const CREATE: u16 = 110;
const RENAME: u16 = 111;
const DELETE: u16 = 112;
const ADD_PDFS: u16 = 120;
const ADD_PLACEHOLDER: u16 = 121;
const EDIT_ENTRY: u16 = 127;
const REMOVE: u16 = 124;
const LOCATE: u16 = 125;
const RANGE: u16 = 126;
const PLAY: u16 = 1;
const CANCEL: u16 = 2;
const LISTS_PANEL: [i32; 4] = [12, 37, 119, 167];
const SCORES_PANEL: [i32; 4] = [137, 37, 277, 167];
const LIST_ROW_DP: u32 = 43;
const SCORE_ROW_DP: u32 = 52;

#[cfg(test)]
thread_local! {
    static SETLIST_PREVIEW: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

pub fn show(owner: HWND, store: &Store, lists: Vec<Setlist>, open: Vec<String>, active: Option<String>) -> Result<Option<Setlist>, String> {
    let list = active.as_ref().and_then(|id| lists.iter().position(|list| &list.id == id))
        .or_else(|| (!lists.is_empty()).then_some(0));
    let state = LibraryHost::new(Library {
        list,
        open,
        touch: None,
        score: None,
        lists,
        store: store.clone(),
        files: None,
        missing: Vec::new(),
        contact: None,
        hovered_action: None,
        drag_offsets: Vec::new(),
        drag_autoscroll: None,
    });
    let list = |id, rect| Control {
        id,
        class: LIST,
        rect,
        title: "",
        style: (WS_TABSTOP | WS_VSCROLL).0
            | LBS_NOTIFY as u32
            | LBS_NOINTEGRALHEIGHT as u32
            | LBS_OWNERDRAWFIXED as u32
            | LBS_HASSTRINGS as u32,
    };
    let controls = [
        Control::heading(200, [15, 18, 57, 13], tr!("Scalette", "Setlists")),
        Control::button(CREATE, [74, 12, 17, 22], tr!("Nuova scaletta", "New setlist")),
        Control::button(RENAME, [93, 12, 17, 22], tr!("Rinomina", "Rename")),
        Control::button(DELETE, [112, 12, 17, 22], tr!("Elimina scaletta", "Delete setlist")),
        list(LISTS, [16, 41, 111, 159]),
        Control::heading(201, [141, 18, 52, 13], tr!("Brani", "Pieces")),
        Control::button(ADD_PLACEHOLDER, [210, 12, 104, 22], tr!("Segnaposto +", "Placeholder +")),
        Control::button(ADD_PDFS, [318, 12, 96, 22], tr!("Aggiungi PDF", "Add PDFs")),
        list(SCORES, [141, 41, 269, 159]),
        Control::button(PLAY, [12, 212, 83, 25], tr!("Apri scaletta", "Open setlist")),
        Control::label(STATUS, [104, 217, 243, 17], ""),
        Control::button(CANCEL, [357, 212, 57, 25], tr!("Chiudi", "Close")),
    ];
    dialog::show(
        owner,
        tr!("Scalette · ScoreDraw", "Setlists · ScoreDraw"),
        [426, 248],
        &controls,
        Some(procedure),
        LPARAM((&raw const state) as isize),
    )
    .map_err(|e| e.to_string())?;
    Ok(state.data.into_inner().files)
}

/// A modal child can pump messages while a command holds Library mutably.
/// Keep the last complete frame independent of that borrow so parent paints
/// remain finite, and never invalidate again from a paint which cannot draw.
struct LibraryHost {
    data: RefCell<Library>,
    score_buffer: RefCell<Option<(Surface, i32, i32)>>,
}

impl LibraryHost {
    fn new(data: Library) -> Self {
        Self { data: RefCell::new(data), score_buffer: RefCell::new(None) }
    }

    fn paint_frame(&self, dc: HDC, bounds: RECT, draw: impl FnOnce(&Library, HDC)) {
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        if dc.is_invalid() || width <= 0 || height <= 0 { return; }
        let Ok(mut cache) = self.score_buffer.try_borrow_mut() else { return; };
        if let Ok(state) = self.data.try_borrow() {
            if cache.as_ref().is_none_or(|(_, w, h)| *w != width || *h != height) {
                *cache = Surface::new(dc, width, height).map(|buffer| (buffer, width, height));
            }
            let target = cache.as_ref().map_or(dc, |(buffer, _, _)| buffer.dc);
            draw(&state, target);
            if let Some((buffer, _, _)) = cache.as_ref() {
                buffer.copy_to(dc, bounds, bounds.left, bounds.top);
            }
        } else if let Some((buffer, w, h)) = cache.as_ref()
            && *w == width && *h == height {
            // The parent dialog can be exposed while its modal child is open.
            // Reuse the complete frame; do not queue another WM_PAINT.
            buffer.copy_to(dc, bounds, bounds.left, bounds.top);
        } else {
            // A modal opened before the first paint (or after a size change).
            fill(dc, bounds, PANEL);
        }
    }

    fn paint_scores(&self, hwnd: HWND, control: HWND, dc: HDC) {
        unsafe {
            let mut bounds = RECT::default();
            if GetClientRect(control, &mut bounds).is_err() { return; }
            self.paint_frame(dc, bounds, |state, target| {
                let first = SendMessageW(control, LB_GETTOPINDEX, None, None).0.max(0) as usize;
                let row_height = SendMessageW(control, LB_GETITEMHEIGHT, Some(WPARAM(0)), None).0.max(1) as i32;
                let selected = usize::try_from(SendMessageW(control, LB_GETCURSEL, None, None).0).ok();
                let focused = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == control
                    && SendMessageW(control, WM_QUERYUISTATE, None, None).0 & UISF_HIDEFOCUS as isize == 0;
                state.draw_score_frame(hwnd, target, bounds, first, row_height, selected, focused);
            });
        }
    }
}

fn repaint_scores(hwnd: HWND) {
    if let Ok(control) = unsafe { GetDlgItem(Some(hwnd), SCORES.into()) } {
        let _ = unsafe { InvalidateRect(Some(control), None, false) };
    }
}

struct Library {
    store: Store,
    lists: Vec<Setlist>,
    list: Option<usize>,
    score: Option<usize>,
    files: Option<Setlist>,
    open: Vec<String>,
    touch: Option<RowTouch>,
    missing: Vec<bool>,
    contact: Option<RowContact>,
    hovered_action: Option<(usize, u16)>,
    drag_offsets: Vec<f32>,
    drag_autoscroll: Option<Instant>,
}

#[derive(Clone, Copy)]
enum RowContact {
    Action { index: usize, action: u16 },
    Drag { from: usize, to: usize, grab_y: i32, y: i32 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TouchIntent { Handle, Action(u16), Body, Scroll }

#[derive(Clone, Copy)]
struct RowTouch {
    id: u32,
    index: usize,
    origin: POINT,
    last: POINT,
    grab_y: i32,
    top: isize,
    intent: TouchIntent,
    moved: bool,
}

impl RowTouch {
    fn advance(&mut self, point: POINT, threshold: i32) {
        self.last = point;
        let dx = point.x.abs_diff(self.origin.x);
        let dy = point.y.abs_diff(self.origin.y);
        if dx.max(dy) >= threshold.max(1) as u32 {
            self.moved = true;
            if self.intent != TouchIntent::Handle { self.intent = TouchIntent::Scroll; }
        }
    }
}

impl Library {
    fn scores(&self) -> &[ScoreEntry] {
        self.list
            .map_or(&[], |index| self.lists[index].scores.as_slice())
    }

    fn name_available(&self, name: &str, ignore: Option<usize>) -> bool {
        !self
            .lists
            .iter()
            .enumerate()
            .any(|(index, list)| Some(index) != ignore && list.name.eq_ignore_ascii_case(name))
    }

    fn refresh_lists(&self, hwnd: HWND) {
        dialog::rows(
            hwnd,
            LISTS,
            self.lists.iter().map(|list| list.name.clone()),
            self.list,
        );
        show_list(hwnd, LISTS, !self.lists.is_empty());
    }

    fn refresh_scores(&mut self, hwnd: HWND) {
        self.hovered_action = None;
        self.missing = self.scores().iter().map(|entry| entry.pdf_path().is_some_and(|p| !p.is_file())).collect();
        let scores = self.scores();
        dialog::rows(
            hwnd,
            SCORES,
            scores.iter().map(entry_title),
            self.score,
        );
        show_list(hwnd, SCORES, !scores.is_empty());
        self.update_controls(hwnd);
        let _ = unsafe { InvalidateRect(Some(hwnd), None, true) };
    }

    fn update_controls(&self, hwnd: HWND) {
        let scores = self.scores();
        for id in [RENAME, DELETE, ADD_PDFS, ADD_PLACEHOLDER] {
            dialog::enable(hwnd, id, self.list.is_some());
        }
        dialog::enable(hwnd, PLAY, !scores.is_empty());
        let updating = self.list.is_some_and(|index| self.open.contains(&self.lists[index].id));
        dialog::set_value(hwnd, PLAY, if updating { tr!("Aggiorna scaletta", "Update setlist") }
            else { tr!("Apri scaletta", "Open setlist") });
        self.status(hwnd);
    }

    fn status(&self, hwnd: HWND) {
        let label = match (self.list, self.scores().len()) {
            (None, _) => tr!(
                "Crea una scaletta per iniziare.",
                "Create a setlist to get started."
            )
            .into(),
            (Some(_), 0) => tr!("La scaletta è vuota.", "The setlist is empty.").into(),
            (Some(_), 1) => tr!("1 brano", "1 score").into(),
            (Some(_), count) => trf!("{count} brani", "{count} scores"),
        };
        set_status(hwnd, &label);
    }

    fn command(&mut self, hwnd: HWND, id: u16, notification: u16) -> Result<(), String> {
        match id {
            CANCEL => {
                let _ = unsafe { EndDialog(hwnd, 0) };
            }
            LISTS if notification == LBN_SELCHANGE as u16 => {
                self.list = dialog::selection(hwnd, LISTS);
                self.score = None;
                self.refresh_scores(hwnd);
            }
            SCORES if notification == LBN_SELCHANGE as u16 => {
                self.score = dialog::selection(hwnd, SCORES);
                self.update_controls(hwnd);
            }
            CREATE => {
                let Some(name) =
                    dialog::setlist_name(hwnd, None, |name| self.name_available(name, None))
                        .map_err(|e| e.to_string())?
                else {
                    return Ok(());
                };
                let list = Setlist::new(name);
                self.store.save_setlist(&list).map_err(|e| e.to_string())?;
                self.list = Some(self.lists.len());
                self.lists.push(list);
                self.score = None;
                self.refresh_lists(hwnd);
                self.refresh_scores(hwnd);
            }
            RENAME => {
                let Some(index) = self.list else {
                    return Ok(());
                };
                let mut list = self.lists[index].clone();
                let Some(name) = dialog::setlist_name(hwnd, Some(&list.name), |name| {
                    self.name_available(name, Some(index))
                })
                .map_err(|e| e.to_string())?
                else {
                    return Ok(());
                };
                list.name = name;
                self.update(hwnd, index, list, self.score)?;
                self.refresh_lists(hwnd);
            }
            DELETE => {
                let Some(index) = self.list else {
                    return Ok(());
                };
                if dialog::confirm_setlist_delete(hwnd, &self.lists[index].name)
                    .map_err(|e| e.to_string())?
                {
                    self.store
                        .delete_setlist(&self.lists[index].id)
                        .map_err(|e| e.to_string())?;
                    self.lists.remove(index);
                    self.list = (!self.lists.is_empty()).then(|| index.min(self.lists.len() - 1));
                    self.score = None;
                    self.refresh_lists(hwnd);
                    self.refresh_scores(hwnd);
                }
            }
            ADD_PDFS => self.add(hwnd)?,
            ADD_PLACEHOLDER => {
                let Some(list_index) = self.list else { return Ok(()) };
                let Some((title, note)) = dialog::placeholder_fields(hwnd, "", "", false).map_err(|e| e.to_string())? else { return Ok(()) };
                let mut list = self.lists[list_index].clone();
                let index = list.scores.len();
                list.scores.push(ScoreEntry::placeholder(title, note));
                self.update(hwnd, list_index, list, Some(index))?;
            }
            REMOVE | LOCATE | RANGE | EDIT_ENTRY => {
                let (Some(list_index), Some(index)) = (self.list, self.score) else {
                    return Ok(());
                };
                let mut list = self.lists[list_index].clone();
                let mut selected = Some(index);
                match id {
                    REMOVE => {
                        list.scores.remove(index);
                        selected =
                            (!list.scores.is_empty()).then(|| index.min(list.scores.len() - 1));
                    }
                    LOCATE => {
                        let files =
                            crate::reader::choose_files(hwnd, false).map_err(|e| e.to_string())?;
                        let Some(path) = files.into_iter().next() else {
                            return Ok(());
                        };
                        let entry = &list.scores[index];
                        if entry.pdf_path().is_none() { return Ok(()); }
                        list.scores[index] = ScoreEntry::with_pdf(path, entry.range(), entry.alias().unwrap_or(""));
                    }
                    RANGE => {
                        let entry = &list.scores[index];
                        let Some(path) = entry.pdf_path() else { return Ok(()) };
                        let initial = entry.range().map_or_else(String::new, |(start, end)| format!("{start}-{end}"));
                        let Some(value) = dialog::prompt_text(
                            hwnd, tr!("Intervallo pagine", "Page range"),
                            tr!("Da-a (es. 2-5). Vuoto = tutto il PDF.", "First-last (e.g. 2-5). Blank = entire PDF."),
                            &initial, tr!("Salva", "Save"), |value| parse_range(value).map(|_| ()),
                        ).map_err(|error| error.to_string())? else {
                            return Ok(());
                        };
                        list.scores[index] = ScoreEntry::with_pdf(path.to_owned(), parse_range(&value)?, entry.alias().unwrap_or(""));
                    }
                    EDIT_ENTRY => {
                        let entry = &list.scores[index];
                        if let ScoreEntry::Placeholder { placeholder, title, note } = entry {
                            let Some((title, note)) = dialog::placeholder_fields(hwnd, title, note, true).map_err(|e| e.to_string())? else { return Ok(()) };
                            list.scores[index] = ScoreEntry::Placeholder { placeholder: placeholder.clone(), title, note };
                        } else if let Some(path) = entry.pdf_path() {
                            let Some(title) = dialog::prompt_text(hwnd, tr!("Titolo nella scaletta", "Title in setlist"),
                                tr!("Vuoto = nome del PDF.", "Blank = PDF filename."),
                                entry.alias().unwrap_or(""), tr!("Salva", "Save"), |value| validate_text(value, 160, false))
                                .map_err(|error| error.to_string())? else { return Ok(()) };
                            list.scores[index] = ScoreEntry::with_pdf(path.to_owned(), entry.range(), &title);
                        }
                    }
                    _ => return Ok(()),
                }
                self.update(hwnd, list_index, list, selected)?;
            }
            PLAY => {
                let Some(index) = self.list else {
                    return Ok(());
                };
                let scores = &self.lists[index].scores;
                if scores.is_empty() {
                    return Ok(());
                }
                let missing: Vec<_> = scores
                    .iter()
                    .filter(|entry| entry.pdf_path().is_some_and(|path| !path.is_file()))
                    .map(entry_title)
                    .collect();
                if !missing.is_empty() {
                    return Err(trf!(
                        "Ricollega questi spartiti prima di avviare il concerto:\n\n{}",
                        "Relink these scores before starting the concert:\n\n{}",
                        missing.join("\n")
                    ));
                }
                self.files = self.list.map(|index| self.lists[index].clone());
                let _ = unsafe { EndDialog(hwnd, 1) };
            }
            _ => {}
        }
        Ok(())
    }

    fn update(
        &mut self,
        hwnd: HWND,
        index: usize,
        list: Setlist,
        selected: Option<usize>,
    ) -> Result<(), String> {
        self.store.save_setlist(&list).map_err(|e| e.to_string())?;
        self.lists[index] = list;
        self.score = selected;
        self.refresh_scores(hwnd);
        Ok(())
    }

    fn add(&mut self, hwnd: HWND) -> Result<(), String> {
        let Some(index) = self.list else {
            return Ok(());
        };
        let files = crate::reader::choose_files(hwnd, true).map_err(|e| e.to_string())?;
        if files.is_empty() {
            return Ok(());
        }
        let mut list = self.lists[index].clone();
        let first = list.scores.len();
        list.scores.extend(files.into_iter().map(ScoreEntry::Whole));
        self.update(hwnd, index, list, Some(first))
    }

    fn draw_backdrop(&self, hwnd: HWND, dc: HDC) {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let px = |dp| (dp * dpi / 96) as i32;
        dialog::background(hwnd, dc);
        for (frame, empty) in [
            (
                LISTS_PANEL,
                self.lists
                    .is_empty()
                    .then_some(tr!("Nessuna scaletta", "No setlists")),
            ),
            (
                SCORES_PANEL,
                self.scores().is_empty().then_some(if self.list.is_some() {
                    tr!("Aggiungi il primo spartito", "Add the first score")
                } else {
                    tr!("Seleziona una scaletta", "Select a setlist")
                }),
            ),
        ] {
            let rect = dialog::area(hwnd, frame);
            rounded(dc, rect, PANEL, px(22));
            if let Some(label) = empty {
                text_style(dc, rect, label, MUTED, px(14),
                    if frame == SCORES_PANEL { TextStyle::Italic } else { TextStyle::Regular });
            }
        }
        let divider = dialog::area(hwnd, [12, 208, 402, 1]);
        fill(
            dc,
            RECT {
                bottom: divider.top + px(1),
                ..divider
            },
            SURFACE,
        );
    }

    fn draw_score_frame(&self, hwnd: HWND, target: HDC, bounds: RECT, first: usize,
        row_height: i32, selected: Option<usize>, focused: bool) {
        fill(target, bounds, PANEL);
        for (index, y) in score_row_positions(self.scores().len(), first, row_height, bounds.bottom - bounds.top,
            self.contact, &self.drag_offsets) {
            let mut flags = if selected == Some(index) { ODS_SELECTED } else { Default::default() };
            if focused && selected == Some(index) { flags.0 |= ODS_FOCUS.0; }
            let item = DRAWITEMSTRUCT {
                CtlID: u32::from(SCORES), itemID: index as u32, itemState: flags,
                hDC: target, rcItem: RECT { top: y, bottom: y + row_height, ..bounds },
                ..Default::default()
            };
            self.draw_row(hwnd, &item);
        }
    }

    fn draw_row(&self, hwnd: HWND, item: &DRAWITEMSTRUCT) {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let px = |dp| (dp * dpi / 96) as i32;
        fill(item.hDC, item.rcItem, PANEL);
        let index = item.itemID as usize;
        let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
        let focused = item.itemState.0 & ODS_FOCUS.0 != 0
            && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
        let is_list = item.CtlID == u32::from(LISTS);
        let name = if is_list {
            let Some(list) = self.lists.get(index) else {
                return;
            };
            std::borrow::Cow::Borrowed(list.name.as_str())
        } else {
            let Some(path) = self.scores().get(index) else {
                return;
            };
            std::borrow::Cow::Owned(path.display_title())
        };
        let row = row_body(item.rcItem, dpi);
        let dragged = !is_list && matches!(self.contact, Some(RowContact::Drag { from, .. }) if from == index);
        if dragged {
            let shadow = RECT { top: row.top + px(3), bottom: row.bottom + px(4), ..row };
            rounded(item.hDC, shadow, BACKGROUND, px(14));
        }
        if selected || focused || dragged {
            rounded(item.hDC, row, SURFACE, px(14));
        }
        if selected {
            let marker = RECT {
                left: row.left + px(3),
                right: row.left + px(6),
                top: row.top + px(9),
                bottom: row.bottom - px(9),
            };
            rounded(item.hDC, marker, ACCENT, px(3));
        }
        let leading = RECT {
            left: row.left + px(12),
            right: row.left + px(41),
            ..row
        };
        let tone = if selected { ACCENT } else { MUTED };
        if is_list {
            icons::draw(item.hDC, Glyph::List, leading, px(18) as f32, tone);
        } else {
            icons::draw(item.hDC, Glyph::Move, leading, px(17) as f32, tone);
        }
        let missing = !is_list && self.missing.get(index) == Some(&true);
        let placeholder = !is_list && self.scores().get(index).is_some_and(|entry| entry.pdf_path().is_none());
        let title_rect = if is_list {
            RECT { left: leading.right + px(7), right: row.right - px(8), ..row }
        } else {
            score_text_bounds(row, dpi, placeholder)
        };
        if placeholder {
            let tone = if selected || focused || dragged { MUTED } else { SURFACE };
            let mut x = row.left + px(10);
            while x < row.right - px(10) {
                let right = (x + px(5)).min(row.right - px(10));
                for y in [row.top + px(1), row.bottom - px(2)] {
                    fill(item.hDC, RECT { left: x, right, top: y, bottom: y + px(1) }, tone);
                }
                x += px(10);
            }
        }
        let (primary, secondary) = score_text_rects(title_rect, dpi);
        text_left(
            item.hDC,
            if is_list { title_rect } else { primary },
            &name,
            if missing { ALERT } else { TEXT },
            px(15),
        );
        if !is_list {
            let metadata = entry_metadata(&self.scores()[index]);
            text_left(item.hDC, secondary, &metadata, MUTED, px(12));
            for (action, glyph, slot) in [(EDIT_ENTRY, Glyph::Pencil, if placeholder { 1 } else { 3 }),
                (RANGE, Glyph::PageRange, 2), (LOCATE, Glyph::FolderOpen, 1), (REMOVE, Glyph::Trash, 0)] {
                if placeholder && matches!(action, RANGE | LOCATE) { continue; }
                let bounds = row_action_rect(row, dpi, slot);
                let pressed = matches!(self.contact, Some(RowContact::Action { index: i, action: a }) if i == index && a == action);
                let hovered = self.contact.is_none() && self.hovered_action == Some((index, action));
                if pressed || hovered {
                    rounded(item.hDC, bounds, if pressed || selected || focused { BACKGROUND } else { SURFACE }, px(10));
                }
                let ink = if (action == LOCATE && missing) || (action == REMOVE && (pressed || hovered)) { ALERT }
                    else if pressed || hovered { TEXT } else { MUTED };
                icons::draw(item.hDC, glyph, bounds, px(16) as f32, ink);
            }

        }
    }
}

fn max_score_top(count: usize, height: i32, bottom: i32) -> usize {
    count.saturating_sub((bottom / height.max(1)).max(1) as usize)
}

fn score_row_positions(count: usize, first: usize, height: i32, bottom: i32,
    contact: Option<RowContact>, offsets: &[f32]) -> Vec<(usize, i32)> {
    let drag = match contact {
        Some(RowContact::Drag { from, grab_y, y, .. }) if from < count => Some((from, y - grab_y)),
        _ => None,
    };
    let mut positions = Vec::new();
    let start = if drag.is_some() { first.saturating_sub(1) } else { first };
    let last = first.saturating_add((bottom / height.max(1) + 3) as usize).min(count);
    for index in start..last {
        if drag.is_some_and(|(from, _)| from == index) { continue; }
        let shift = if drag.is_some() { offsets.get(index).copied().unwrap_or(0.0) } else { 0.0 };
        let y = ((index as f32 - first as f32 + shift) * height as f32).round() as i32;
        if y < bottom && y + height > 0 { positions.push((index, y)); }
    }
    if let Some((from, top)) = drag { positions.push((from, top.clamp(0, (bottom - height).max(0)))); }
    positions
}

fn set_status(hwnd: HWND, label: &str) {
    if dialog::value(hwnd, STATUS) != label { dialog::set_value(hwnd, STATUS, label); }
}

fn clear_score_contact(state: &mut Library, control: HWND) -> Option<RowContact> {
    let contact = state.contact.take();
    state.drag_offsets.clear();
    state.drag_autoscroll = None;
    unsafe {
        let _ = KillTimer(Some(control), DRAG_TIMER);
        let _ = InvalidateRect(Some(control), None, false);
    }
    contact
}

fn show_list(hwnd: HWND, id: u16, visible: bool) {
    if let Ok(control) = unsafe { GetDlgItem(Some(hwnd), i32::from(id)) } {
        let _ = unsafe { ShowWindow(control, if visible { SW_SHOW } else { SW_HIDE }) };
    }
}

fn parse_range(value: &str) -> Result<Option<(u32, u32)>, &'static str> {
    if value.is_empty() {
        return Ok(None);
    }
    let range = value.split_once('-').and_then(|(start, end)| {
        let start = start.trim().parse::<u32>().ok()?;
        let end = end.trim().parse::<u32>().ok()?;
        (start > 0 && start <= end).then_some((start, end))
    });
    range.map(Some).ok_or(tr!("Usa un intervallo come 2-5.", "Use a range like 2-5."))
}

fn entry_title(entry: &ScoreEntry) -> String {
    let title = entry.display_title();
    let title = if entry.pdf_path().is_none() { format!("{} · {title}", tr!("Segnaposto", "Placeholder")) } else { title };
    match entry.range() {
        Some((start, end)) => format!("{title} · {start}–{end}"),
        None => title,
    }
}

fn entry_metadata(entry: &ScoreEntry) -> String {
    if let ScoreEntry::Placeholder { note, .. } = entry {
        return if note.trim().is_empty() {
            tr!("Segnaposto", "Placeholder").into()
        } else {
            let label = tr!("Segnaposto", "Placeholder");
            format!("{label} \u{00b7} {}", note.trim().lines().next().unwrap_or("").trim())
        };
    }
    match entry.range() {
        Some((start, end)) => trf!("Pagine {start}\u{2013}{end}", "Pages {start}\u{2013}{end}"),
        None => tr!("Tutte le pagine", "All pages").into(),
    }
}

fn score_text_bounds(row: RECT, dpi: u32, placeholder: bool) -> RECT {
    let px = |dp| (dp * dpi / 96) as i32;
    RECT {
        left: row.left + px(41) + px(7),
        right: row_action_rect(row, dpi, if placeholder { 1 } else { 3 }).left - px(8),
        ..row
    }
}

fn score_text_rects(row: RECT, dpi: u32) -> (RECT, RECT) {
    let px = |dp| (dp * dpi / 96) as i32;
    let mid = row.top + (row.bottom - row.top) / 2;
    (RECT { top: row.top + px(3), bottom: mid + px(2), ..row },
        RECT { top: mid + px(2), bottom: row.bottom - px(3), ..row })
}

fn validate_text(value: &str, max: usize, required: bool) -> Result<(), &'static str> {
    if required && value.trim().is_empty() { return Err(tr!("Inserisci un titolo.", "Enter a title.")); }
    if value.chars().count() > max { return Err(tr!("Il testo è troppo lungo.", "Text is too long.")); }
    Ok(())
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    unsafe {
        if msg == WM_INITDIALOG {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
        }
        if msg == WM_DRAWITEM {
            let item = &*(lp.0 as *const DRAWITEMSTRUCT);
            // Synchronous native selection changes may request drawing
            // while Library is borrowed. Queue the frame instead.
            if item.CtlType == ODT_LISTBOX && item.CtlID == u32::from(SCORES) {
                let _ = InvalidateRect(Some(item.hwndItem), None, false);
                return 1;
            }
            if item.CtlType == ODT_BUTTON {
                return isize::from(draw_toolbar_button(hwnd, item));
            }
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const LibraryHost;
        let Some(cell) = ptr.as_ref() else { return 0 };
        let Ok(mut state) = cell.data.try_borrow_mut() else {
            return 0;
        };
        match msg {
            WM_INITDIALOG => {
                let dpi = GetDpiForWindow(hwnd).max(96);
                for (id, dp) in [(LISTS, LIST_ROW_DP), (SCORES, SCORE_ROW_DP)] {
                    let row_height = (dp * dpi / 96) as isize;
                    SendDlgItemMessageW(
                        hwnd,
                        id.into(),
                        LB_SETITEMHEIGHT,
                        WPARAM(0),
                        LPARAM(row_height),
                    );
                }
                if let Ok(control) = GetDlgItem(Some(hwnd), SCORES.into()) {
                    let _ = SetWindowSubclass(control, Some(score_list_proc), 1, 0);
                }
                state.refresh_lists(hwnd);
                state.refresh_scores(hwnd);
                #[cfg(test)]
                if let Some(path) = SETLIST_PREVIEW.with(|preview| preview.borrow_mut().take()) {
                    // Render the actual initialized native dialog before Windows
                    // makes it visible; never take over an existing user window.
                    drop(state);
                    let mut bounds = RECT::default();
                    GetWindowRect(hwnd, &mut bounds).unwrap();
                    crate::reader::render_qa_preview(&path, bounds.right - bounds.left, bounds.bottom - bounds.top, |dc| {
                        SendMessageW(hwnd, WM_PRINT, Some(WPARAM(dc.0 as usize)),
                            Some(LPARAM((PRF_NONCLIENT | PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize)));
                    });
                    let _ = EndDialog(hwnd, 0);
                    return 1;
                }
            }
            WM_COMMAND => {
                if let Err(error) = state.command(hwnd, wp.0 as u16, (wp.0 >> 16) as u16) {
                    let _ = dialog::notice(
                        hwnd,
                        tr!("Scalette · ScoreDraw", "Setlists · ScoreDraw"),
                        &error,
                    );
                }
                // Restore a fresh frame after returning from any modal command.
                repaint_scores(hwnd);
            }
            WM_ERASEBKGND => state.draw_backdrop(hwnd, HDC(wp.0 as _)),
            WM_DRAWITEM => {
                let item = &*(lp.0 as *const DRAWITEMSTRUCT);
                if item.CtlType != ODT_LISTBOX {
                    return 0;
                }
                state.draw_row(hwnd, item);
            }
            WM_CLOSE => {
                let _ = EndDialog(hwnd, 0);
            }
            _ => return 0,
        }
        1
    }
}

fn row_body(rect: RECT, dpi: u32) -> RECT {
    let inset = (2 * dpi / 96) as i32;
    RECT {
        left: rect.left + inset,
        right: rect.right - inset,
        top: rect.top + inset,
        bottom: rect.bottom - inset,
    }
}

fn row_action_rect(row: RECT, dpi: u32, slot: i32) -> RECT {
    let px = |dp| dp * dpi as i32 / 96;
    let right = row.right - px(4 + slot * 38);
    RECT {
        left: right - px(35),
        right,
        top: row.top + px(4),
        bottom: row.bottom - px(4),
    }
}

fn draw_toolbar_button(hwnd: HWND, item: &DRAWITEMSTRUCT) -> bool {
    let glyph = match item.CtlID as u16 {
        CREATE => Glyph::Plus,
        RENAME => Glyph::Pencil,
        DELETE => Glyph::Trash,
        _ => return false,
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let key_focus = item.itemState.0 & ODS_FOCUS.0 != 0
        && item.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
    let engaged = !disabled && (item.itemState.0 & ODS_SELECTED.0 != 0
        || key_focus || dialog::button_hovered(item.hwndItem));
    let background = if engaged && !disabled { SURFACE } else { PANEL };
    fill(item.hDC, item.rcItem, BACKGROUND);
    rounded(item.hDC, item.rcItem, background, (15 * dpi / 96) as i32);
    icons::draw(
        item.hDC,
        glyph,
        item.rcItem,
        17.0 * dpi as f32 / 96.0,
        if disabled { crate::reader::DISABLED_TEXT } else if engaged && item.CtlID as u16 == DELETE { ALERT } else if engaged { ACCENT } else { TEXT },
    );
    true
}

fn update_score_action_hover(
    state: &mut Library, control: HWND, next: Option<(usize, u16)>,
) {
    if state.hovered_action == next { return; }
    let old = std::mem::replace(&mut state.hovered_action, next);
    for (index, _) in old.into_iter().chain(next.filter(|(index, _)| old.is_none_or(|(previous, _)| previous != *index))) {
        let mut row = RECT::default();
        let result = unsafe {
            SendMessageW(control, LB_GETITEMRECT, Some(WPARAM(index)), Some(LPARAM((&mut row as *mut RECT) as isize)))
        };
        if result.0 >= 0 {
            let _ = unsafe { InvalidateRect(Some(control), Some(&row), false) };
        }
    }
}

fn row_at(control: HWND, point: POINT, count: usize) -> Option<(usize, RECT)> {
    let packed = u32::from(point.x as u16) | (u32::from(point.y as u16) << 16);
    let result = unsafe { SendMessageW(control, LB_ITEMFROMPOINT, None, Some(LPARAM(packed as isize))) }.0 as u32;
    let index = (result & 0xffff) as usize;
    if index >= count {
        return None;
    }
    let mut bounds = RECT::default();
    let found = unsafe { SendMessageW(control, LB_GETITEMRECT, Some(WPARAM(index)), Some(LPARAM((&raw mut bounds) as isize))) };
    (found.0 != LB_ERR as isize).then_some((index, bounds))
}

fn row_action(bounds: RECT, dpi: u32, point: POINT, entry: &ScoreEntry) -> Option<u16> {
    let placeholder = entry.pdf_path().is_none();
    [(EDIT_ENTRY, if placeholder { 1 } else { 3 }), (RANGE, 2), (LOCATE, 1), (REMOVE, 0)]
        .into_iter().filter(|(action, _)| !placeholder || !matches!(*action, RANGE | LOCATE))
        .find_map(|(action, slot)| inside(row_action_rect(row_body(bounds, dpi), dpi, slot), point).then_some(action))
}

fn reorder_entries(entries: &mut [ScoreEntry], from: usize, to: usize) {
    if from >= entries.len() || to >= entries.len() { return; }
    if from < to { entries[from..=to].rotate_left(1); }
    else if from > to { entries[to..=from].rotate_right(1); }
}

fn move_score(state: &mut Library, hwnd: HWND, from: usize, to: usize) -> Result<(), String> {
    if let Some(index) = state.list && from != to && from < state.scores().len() && to < state.scores().len() {
        let mut list = state.lists[index].clone();
        reorder_entries(&mut list.scores, from, to);
        state.update(hwnd, index, list, Some(to))?;
    }
    Ok(())
}

const DRAG_TIMER: usize = 1;

fn advance_drag(state: &mut Library, control: HWND, point: POINT, dpi: u32, count: usize, timer: bool) -> bool {
    unsafe {
                if let Some(RowContact::Drag { from, to, grab_y, .. }) = state.contact {
                    let mut client = RECT::default();
                    let _ = GetClientRect(control, &mut client);
                    let threshold = (19 * dpi / 96) as i32;
                    if timer
                        && state.drag_autoscroll.is_none_or(|at| at.elapsed() >= Duration::from_millis(95))
                    {
                        state.drag_autoscroll = Some(Instant::now());
                        let top = SendMessageW(control, LB_GETTOPINDEX, None, None).0.max(0);
                        let row_height = SendMessageW(control, LB_GETITEMHEIGHT, Some(WPARAM(0)), None).0.max(1) as i32;
                        let maximum = max_score_top(count, row_height, client.bottom) as isize;
                        let next = if point.y < threshold {
                            top.saturating_sub(1).max(0)
                        } else if point.y >= client.bottom - threshold {
                            (top + 1).min(maximum)
                        } else { top };
                        if next != top {
                            SendMessageW(control, LB_SETTOPINDEX, Some(WPARAM(next as usize)), None);
                        }
                    }
                    let within = POINT { y: point.y.clamp(0, (client.bottom - 1).max(0)), ..point };
                    let first = SendMessageW(control, LB_GETTOPINDEX, None, None).0.max(0) as usize;
                    let height = SendMessageW(control, LB_GETITEMHEIGHT, Some(WPARAM(0)), None).0.max(1) as i32;
                    let to = if count > 0 { first.saturating_add((within.y / height) as usize).min(count - 1) } else { to };
                    state.contact = Some(RowContact::Drag { from, to, grab_y, y: within.y });
                    if timer {
                        for (index, shift) in state.drag_offsets.iter_mut().enumerate() {
                            let target = if from < index && index <= to {
                                -1.0
                            } else if to <= index && index < from {
                                1.0
                            } else {
                                0.0
                            };
                            let gap = target - *shift;
                            *shift = if gap.abs() < 0.005 { target } else { *shift + gap * 0.28 };
                        }
                    }
                    let _ = InvalidateRect(Some(control), None, false);
                    return true;
                }
        false
    }
}

fn touch_row(state: &mut Library, hwnd: HWND, control: HWND, message: u32, id: u32, dpi: u32) -> Option<Result<(), String>> {
    unsafe {
        if message == WM_POINTERCAPTURECHANGED {
            if state.touch.is_some_and(|touch| touch.id == id) {
                state.touch = None;
                clear_score_contact(state, control);
                state.status(hwnd);
                return Some(Ok(()));
            }
            return None;
        }
        let mut kind = PT_POINTER;
        if GetPointerType(id, &mut kind).is_err() || kind != PT_TOUCH { return None; }
        let mut info = POINTER_INFO::default();
        if GetPointerInfo(id, &mut info).is_err() { return None; }
        let mut point = info.ptPixelLocation;
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(control, &mut point);
        let count = state.scores().len();
        let hit = || row_at(control, point, count).filter(|(_, bounds)| inside(*bounds, point));
        if message == WM_POINTERDOWN {
            if state.touch.is_some() { return Some(Ok(())); }
            let Some((index,bounds)) = hit() else { return Some(Ok(())); };
            let intent = if let Some(action) = row_action(bounds,dpi,point,&state.scores()[index]) {
                TouchIntent::Action(action)
            } else if point.x < bounds.left + (44*dpi/96) as i32 && count > 1 {
                TouchIntent::Handle
            } else { TouchIntent::Body };
            state.touch = Some(RowTouch { id, index, origin: point, last: point,
                grab_y: point.y-bounds.top, top: SendMessageW(control, LB_GETTOPINDEX,None,None).0.max(0),
                intent, moved: false });
            state.contact = match intent { TouchIntent::Action(action) => Some(RowContact::Action { index, action }), _ => None };
            state.score = Some(index);
            let _ = SetFocus(Some(control));
            SendMessageW(control, LB_SETCURSEL, Some(WPARAM(index)), None);
            state.update_controls(hwnd);
            if intent == TouchIntent::Handle {
                set_status(hwnd, tr!("Trascina per riordinare", "Drag to reorder"));
            }
            let _ = InvalidateRect(Some(control), None, false);
            return Some(Ok(()));
        }
        let Some(mut touch) = state.touch.filter(|touch| touch.id == id) else { return Some(Ok(())); };
        touch.advance(point, (8*dpi/96) as i32);
        state.touch = Some(touch);
        if touch.moved {
            match touch.intent {
                TouchIntent::Handle => {
                    if !matches!(state.contact, Some(RowContact::Drag { .. })) {
                        SetTimer(Some(control), DRAG_TIMER, 16, None);
                        state.drag_offsets = vec![0.0; count];
                        state.drag_autoscroll = Some(Instant::now());
                        state.contact = Some(RowContact::Drag { from: touch.index, to: touch.index, grab_y: touch.grab_y, y: point.y });
                    }
                    advance_drag(state,control,point,dpi,count,false);
                }
                TouchIntent::Scroll => {
                    state.contact = None;
                    let row_height = SendMessageW(control, LB_GETITEMHEIGHT, Some(WPARAM(0)), None).0.max(1);
                    let delta = ((touch.origin.y-point.y) as f32 / row_height as f32).round() as isize;
                    let mut client = RECT::default();
                    let _ = GetClientRect(control, &mut client);
                    let maximum = max_score_top(count, row_height as i32, client.bottom) as isize;
                    let top = (touch.top+delta).clamp(0, maximum);
                    SendMessageW(control, LB_SETTOPINDEX, Some(WPARAM(top as usize)), None);
                    let _ = InvalidateRect(Some(control), None, false);
                }
                _ => {}
            }
        }
        if message != WM_POINTERUP { return Some(Ok(())); }
        state.touch = None;
        let contact = clear_score_contact(state, control);
        state.status(hwnd);
        match contact {
            Some(RowContact::Action { index, action }) if !touch.moved &&
                hit().is_some_and(|(row,bounds)| row == index && row_action(bounds,dpi,point,&state.scores()[index])==Some(action)) =>
                Some(state.command(hwnd,action,0)),
            Some(RowContact::Drag { from,to,.. }) => {
                let mut client = RECT::default();
                let _ = GetClientRect(control,&mut client);
                Some(if (client.left..client.right).contains(&point.x) { move_score(state,hwnd,from,to) } else { Ok(()) })
            }
            _ => Some(Ok(())),
        }
    }
}

unsafe extern "system" fn score_list_proc(
    control: HWND, message: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize,
) -> LRESULT {
    unsafe {
        if message == WM_NCDESTROY {
            let _ = windows::Win32::UI::Shell::RemoveWindowSubclass(control, Some(score_list_proc), 1);
            return DefSubclassProc(control, message, wp, lp);
        }
        if message == WM_ERASEBKGND { return LRESULT(1); }
        if !matches!(message, WM_PAINT | WM_PRINTCLIENT | WM_CANCELMODE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_MOUSELEAVE | WM_CAPTURECHANGED | WM_TIMER | WM_KEYDOWN | WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED) {
            return DefSubclassProc(control, message, wp, lp);
        }
        let Ok(hwnd) = GetParent(control) else { return DefSubclassProc(control, message, wp, lp) };
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const LibraryHost;
        let Some(cell) = ptr.as_ref() else { return DefSubclassProc(control, message, wp, lp) };
        if matches!(message, WM_PAINT | WM_PRINTCLIENT) {
            let mut paint = PAINTSTRUCT::default();
            let dc = if message == WM_PAINT { BeginPaint(control, &mut paint) } else { HDC(wp.0 as _) };
            cell.paint_scores(hwnd, control, dc);
            if message == WM_PAINT { let _ = EndPaint(control, &paint); }
            return LRESULT(0);
        }
        let Ok(mut state) = cell.data.try_borrow_mut() else { return DefSubclassProc(control, message, wp, lp) };
        let dpi = GetDpiForWindow(hwnd).max(96);
        let count = state.scores().len();
        if matches!(message, WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED) {
            if let Some(result) = touch_row(&mut state, hwnd, control, message, (wp.0 & 0xffff) as u32, dpi) {
                if let Err(error) = result { let _ = dialog::notice(hwnd, tr!("Scalette – ScoreDraw", "Setlists – ScoreDraw"), &error); }
                if matches!(message, WM_POINTERUP | WM_POINTERCAPTURECHANGED) { repaint_scores(hwnd); }
                return LRESULT(0);
            }
            drop(state);
            return DefSubclassProc(control,message,wp,lp);
        }
        if state.touch.is_some() && matches!(message, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_CAPTURECHANGED) {
            return LRESULT(0);
        }
        let mut point = point_from_mouse(lp);
        if message == WM_TIMER {
            if wp.0 != DRAG_TIMER { return DefSubclassProc(control,message,wp,lp); }
            if let Some(touch) = state.touch { point = touch.last; }
            else {
                if GetCursorPos(&mut point).is_err() { return DefSubclassProc(control,message,wp,lp); }
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(control, &mut point);
            }
        }
        let hit = || row_at(control, point, count);
        let action = match message {
            WM_LBUTTONDOWN => {
                if let Some((index, bounds)) = hit().filter(|(_, bounds)| inside(*bounds, point)) {
                    state.contact = if let Some(action) = row_action(bounds, dpi, point, &state.scores()[index]) {
                        Some(RowContact::Action { index, action })
                    } else if point.x < bounds.left + (44 * dpi / 96) as i32 && count > 1 {
                        SetTimer(Some(control), DRAG_TIMER, 16, None);
                        state.drag_offsets = vec![0.0; count];
                        state.drag_autoscroll = Some(Instant::now());
                        Some(RowContact::Drag { from: index, to: index, grab_y: point.y - bounds.top, y: point.y })
                    } else {
                        None
                    };
                    if state.contact.is_some() {
                        state.score = Some(index);
                        let _ = SetFocus(Some(control));
                        SendMessageW(control, LB_SETCURSEL, Some(WPARAM(index)), None);
                        SetCapture(control);
                        let _ = InvalidateRect(Some(control), None, false);
                        return LRESULT(0);
                    }
                }
                None
            }
            WM_MOUSEMOVE | WM_TIMER => {
                if advance_drag(&mut state, control, point, dpi, count, message == WM_TIMER) { return LRESULT(0); }
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: control,
                    ..TRACKMOUSEEVENT::default()
                };
                let _ = TrackMouseEvent(&mut track);
                let row = hit().filter(|(_, bounds)| inside(*bounds, point));
                let hover = row.and_then(|(index, bounds)| row_action(bounds, dpi, point, &state.scores()[index]).map(|id| (index, id)));
                update_score_action_hover(&mut state, control, hover);
                if let Some((index, bounds)) = row {
                    let hint = match row_action(bounds, dpi, point, &state.scores()[index]) {
                        Some(RANGE) => Some(tr!("Intervallo pagine", "Page range")),
                        Some(EDIT_ENTRY) => Some(tr!("Modifica titolo o segnaposto", "Edit title or placeholder")),
                        Some(LOCATE) => Some(tr!("Ricollega PDF", "Relink PDF")),
                        Some(REMOVE) => Some(tr!("Rimuovi dalla scaletta", "Remove from setlist")),
                        _ if point.x < bounds.left + (44 * dpi / 96) as i32 && count > 1 =>
                            Some(tr!("Trascina per riordinare", "Drag to reorder")),
                        _ => None,
                    };
                    if let Some(hint) = hint {
                        set_status(hwnd, hint);
                    } else {
                        state.status(hwnd);
                    }
                } else {
                    state.status(hwnd);
                }
                if message == WM_TIMER || wp.0 & 1 == 0 { return LRESULT(0); }
                None
            }
            WM_MOUSELEAVE => {
                update_score_action_hover(&mut state, control, None);
                state.status(hwnd);
                None
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                if message == WM_CANCELMODE { state.touch = None; }
                clear_score_contact(&mut state, control);
                state.status(hwnd);
                None
            }
            WM_LBUTTONUP => {
                // Recompute the drop target from the final mouse position.
                advance_drag(&mut state, control, point, dpi, count, false);
                let Some(contact) = clear_score_contact(&mut state, control) else { return DefSubclassProc(control, message, wp, lp) };
                let _ = ReleaseCapture();
                state.status(hwnd);
                let result = match contact {
                    RowContact::Action { index, action }
                        if hit().is_some_and(|(row, bounds)| row == index && row_action(bounds, dpi, point, &state.scores()[index]) == Some(action)) =>
                            state.command(hwnd, action, 0),
                    RowContact::Drag { from, to, .. } => {
                        let mut client = RECT::default();
                        let _ = GetClientRect(control, &mut client);
                        if (client.left..client.right).contains(&point.x) {
                            move_score(&mut state, hwnd, from, to)
                        } else { Ok(()) }
                    }
                    _ => Ok(()),
                };
                Some(result)
            }
            WM_KEYDOWN if wp.0 == 0x2e && state.score.is_some() => Some(state.command(hwnd, REMOVE, 0)),
            _ => None,
        };
        if let Some(result) = action {
            if let Err(error) = result {
                let _ = dialog::notice(hwnd, tr!("Scalette · ScoreDraw", "Setlists · ScoreDraw"), &error);
            }
            repaint_scores(hwnd);
            return LRESULT(0);
        }
        drop(state);
        DefSubclassProc(control, message, wp, lp)
    }
}

#[cfg(test)]
mod touch_tests {
    use super::*;

    fn contact(intent: TouchIntent) -> RowTouch {
        RowTouch { id: 1, index: 0, origin: POINT { x: 10, y: 10 },
            last: POINT { x: 10, y: 10 }, grab_y: 10, top: 0, intent, moved: false }
    }

    #[test]
    #[ignore = "native visual preview"]
    fn render_setlist_editor_preview() {
        crate::language::apply(crate::language::LanguagePreference::English);
        let folder = std::path::PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        let scratch = crate::data::Scratch::new();
        let store = Store::at(scratch.0.clone());
        let first = scratch.0.join("opening.pdf");
        let last = scratch.0.join("closing.pdf");
        std::fs::write(&first, b"synthetic file identity").unwrap();
        std::fs::write(&last, b"synthetic file identity").unwrap();
        let mut concert = Setlist::new("Evening concert".into());
        concert.scores = vec![
            ScoreEntry::with_pdf(first, Some((1, 3)), "Opening selection"),
            ScoreEntry::placeholder("Intermission".into(), "15 minutes".into()),
            ScoreEntry::with_pdf(last, None, "Closing selection"),
        ];
        let id = concert.id.clone();
        let other = Setlist::new("Rehearsal".into());
        SETLIST_PREVIEW.with(|preview| *preview.borrow_mut() = Some(folder.join("setlist-editor.bmp")));
        assert!(show(HWND::default(), &store, vec![concert, other], vec![id.clone()], Some(id)).unwrap().is_none());
        assert!(folder.join("setlist-editor.bmp").is_file());
    }

    #[test]
    fn drag_and_release_never_leave_a_duplicate_floating_row() {
        let drag = Some(RowContact::Drag { from: 1, to: 1, grab_y: 10, y: 318 });
        assert_eq!(score_row_positions(2, 0, 43, 344, drag, &[0.0, 0.0]), vec![(0, 0), (1, 301)]);
        assert_eq!(score_row_positions(2, 0, 43, 344, None, &[1.0, -1.0]), vec![(0, 0), (1, 43)]);
        assert_eq!(max_score_top(2, 43, 344), 0);
        assert_eq!(max_score_top(10, 43, 344), 2);
        let down = Some(RowContact::Drag { from: 0, to: 2, grab_y: 10, y: 340 });
        assert_eq!(score_row_positions(3, 0, 43, 344, down, &[0.0, -1.0, -1.0]), vec![(1, 0), (2, 43), (0, 301)]);
        assert_eq!(score_row_positions(3, 0, 43, 344, None, &[0.0, -1.0, -1.0]), vec![(0, 0), (1, 43), (2, 86)]);
    }

    #[test]
    fn buffered_score_frame_clears_the_unused_list_area_after_release() {
        use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, GetPixel};
        let scratch = crate::data::Scratch::new();
        let mut list = Setlist::new("Test".into());
        list.scores = vec![ScoreEntry::Whole("one.pdf".into()), ScoreEntry::Whole("two.pdf".into())];
        let mut state = Library { list: Some(0), open: vec![], touch: None, score: Some(1),
            lists: vec![list], store: Store::at(scratch.0.clone()), files: None,
            missing: vec![false; 2], contact: None, hovered_action: None,
            drag_offsets: vec![0.0; 2], drag_autoscroll: None };
        let screen = unsafe { GetDC(None) };
        let frame = Surface::new(screen, 400, 344).unwrap();
        unsafe { ReleaseDC(None, screen); }
        let bounds = RECT { right: 400, bottom: 344, ..Default::default() };
        state.contact = Some(RowContact::Drag { from: 1, to: 1, grab_y: 10, y: 318 });
        state.draw_score_frame(HWND::default(), frame.dc, bounds, 0, 43, Some(1), false);
        assert_eq!(unsafe { GetPixel(frame.dc, 180, 320) }, SURFACE);
        state.contact = None;
        state.draw_score_frame(HWND::default(), frame.dc, bounds, 0, 43, Some(1), false);
        assert_eq!(unsafe { GetPixel(frame.dc, 180, 320) }, PANEL);
        assert_eq!(unsafe { GetPixel(frame.dc, 180, 64) }, SURFACE);
        // Repeated hover updates must keep the blank area fully painted.
        for action in [EDIT_ENTRY, RANGE, LOCATE, REMOVE, EDIT_ENTRY] {
            state.hovered_action = Some((0, action));
            state.draw_score_frame(HWND::default(), frame.dc, bounds, 0, 43, Some(1), false);
            assert_eq!(unsafe { GetPixel(frame.dc, 180, 320) }, PANEL);
        }
    }

    #[test]
    fn reentrant_modal_paints_reuse_the_frame_until_the_command_releases_state() {
        use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, GetPixel};
        let scratch = crate::data::Scratch::new();
        let mut list = Setlist::new("Open setlist".into());
        list.scores = vec![ScoreEntry::placeholder("Pause".into(), "Rest".into())];
        let host = LibraryHost::new(Library { list: Some(0), open: vec![list.id.clone()],
            touch: None, score: Some(0), lists: vec![list], store: Store::at(scratch.0.clone()),
            files: None, missing: vec![false], contact: None, hovered_action: None,
            drag_offsets: vec![], drag_autoscroll: None });
        let screen = unsafe { GetDC(None) };
        let frame = Surface::new(screen, 400, 344).unwrap();
        unsafe { ReleaseDC(None, screen); }
        let bounds = RECT { right: 400, bottom: 344, ..Default::default() };
        let paint = |state: &Library, dc: HDC| state.draw_score_frame(
            HWND::default(), dc, bounds, 0, 43, state.score, false);
        host.paint_frame(frame.dc, bounds, paint);
        assert_eq!(unsafe { GetPixel(frame.dc, 250, 20) }, SURFACE);
        {
            // Equivalent to Library::command while placeholder_fields is modal.
            let mut command = host.data.borrow_mut();
            command.score = None;
            for _ in 0..24 {
                fill(frame.dc, bounds, BACKGROUND);
                host.paint_frame(frame.dc, bounds, |_, _| panic!("Nested paint must not borrow the command model"));
                assert_eq!(unsafe { GetPixel(frame.dc, 250, 20) }, SURFACE);
            }
        }
        host.paint_frame(frame.dc, bounds, paint);
        assert_eq!(unsafe { GetPixel(frame.dc, 250, 20) }, PANEL);
        assert_eq!(unsafe { GetPixel(frame.dc, 180, 320) }, PANEL);
    }

    #[test]
    fn reorder_persists_exact_entries_even_for_matching_titles() {
        let scratch = crate::data::Scratch::new();
        let store = Store::at(scratch.0.clone());
        let mut list = Setlist::new("Test".into());
        let a = ScoreEntry::with_pdf("one.pdf".into(), Some((1, 2)), "Same title");
        let b = ScoreEntry::with_pdf("two.pdf".into(), None, "Same title");
        let c = ScoreEntry::placeholder("Pause".into(), "Rest".into());
        list.scores = vec![a.clone(), b.clone(), c.clone()];
        reorder_entries(&mut list.scores, 0, 2);
        assert_eq!(list.scores, vec![b.clone(), c.clone(), a.clone()]);
        store.save_setlist(&list).unwrap();
        assert_eq!(store.setlists().unwrap()[0].scores, list.scores);
        reorder_entries(&mut list.scores, 2, 0);
        reorder_entries(&mut list.scores, 1, 1);
        reorder_entries(&mut list.scores, 1, 99);
        assert_eq!(list.scores, vec![a, b, c]);
    }

    #[test]
    fn virtual_rows_expose_edit_remove_but_no_pdf_actions() {
        let bounds = RECT { left: 0, top: 0, right: 400, bottom: 45 };
        let rest = ScoreEntry::placeholder("Pause".into(), "".into());
        let pdf = ScoreEntry::Whole(std::path::PathBuf::from("score.pdf"));
        let point = |slot| {
            let outer = row_action_rect(row_body(bounds, 96), 96, slot);
            POINT { x: (outer.left + outer.right) / 2, y: (outer.top + outer.bottom) / 2 }
        };
        assert_eq!(row_action(bounds, 96, point(3), &pdf), Some(EDIT_ENTRY));
        assert_eq!(row_action(bounds, 96, point(2), &pdf), Some(RANGE));
        assert_eq!(row_action(bounds, 96, point(1), &pdf), Some(LOCATE));
        assert_eq!(row_action(bounds, 96, point(0), &pdf), Some(REMOVE));
        assert_eq!(row_action(bounds, 96, point(3), &rest), None);
        assert_eq!(row_action(bounds, 96, point(2), &rest), None);
        assert_eq!(row_action(bounds, 96, point(1), &rest), Some(EDIT_ENTRY));
        assert_eq!(row_action(bounds, 96, point(0), &rest), Some(REMOVE));
    }

    #[test]
    fn row_metadata_keeps_titles_ranges_and_placeholder_notes_distinct() {
        let pdf = ScoreEntry::with_pdf("score.pdf".into(), Some((17, 24)), "Opening");
        assert_eq!(pdf.display_title(), "Opening");
        let metadata = entry_metadata(&pdf);
        assert!(metadata.contains("17\u{2013}24"));
        assert!(!metadata.contains("Opening"));
        let rest = ScoreEntry::placeholder("Pause".into(), "Rest for musicians".into());
        assert_eq!(rest.display_title(), "Pause");
        let metadata = entry_metadata(&rest);
        assert!(metadata.contains("Rest for musicians"));
        assert!(!metadata.contains("Pause"));
    }

    #[test]
    fn score_text_and_actions_have_separate_targets_at_common_dpi() {
        let pdf = ScoreEntry::Whole("score.pdf".into());
        for dpi in [96u32, 120, 144, 192] {
            let px = |dp| (dp * dpi / 96) as i32;
            let bounds = RECT { right: px(400), bottom: px(SCORE_ROW_DP), ..Default::default() };
            let row = row_body(bounds, dpi);
            let leftmost = row_action_rect(row, dpi, 3);
            let text = score_text_bounds(row, dpi, false);
            let (primary, secondary) = score_text_rects(text, dpi);
            assert!(primary.bottom <= secondary.top);
            assert!(primary.bottom - primary.top >= px(15));
            assert!(secondary.bottom - secondary.top >= px(12));
            assert!(text.right < leftmost.left);
            let placeholder_text = score_text_bounds(row, dpi, true);
            assert!(placeholder_text.right > text.right);
            assert!(placeholder_text.right < row_action_rect(row, dpi, 1).left);
            for (slot, action) in [(0, REMOVE), (1, LOCATE), (2, RANGE), (3, EDIT_ENTRY)] {
                let target = row_action_rect(row, dpi, slot);
                assert!(target.right - target.left >= px(35));
                assert!(target.bottom - target.top >= px(35));
                for x in [target.left, target.right - 1] {
                    assert_eq!(row_action(bounds, dpi, POINT { x, y: (target.top + target.bottom) / 2 }, &pdf), Some(action));
                }
                if slot > 0 { assert!(target.right < row_action_rect(row, dpi, slot - 1).left); }
            }
        }
    }

    #[test]
    fn touch_handle_reorders_after_threshold_but_action_tap_does_not() {
        let mut handle = contact(TouchIntent::Handle);
        let mut action = contact(TouchIntent::Action(REMOVE));
        for touch in [&mut handle, &mut action] {
            touch.advance(POINT { x: 11, y: 14 }, 8);
            assert!(!touch.moved);
            touch.advance(POINT { x: 10, y: 30 }, 8);
            assert!(touch.moved);
        }
        assert_eq!(handle.intent, TouchIntent::Handle);
        assert_eq!(action.intent, TouchIntent::Scroll);
        let mut row = contact(TouchIntent::Body);
        row.advance(POINT { x: 10, y: 42 }, 8);
        assert_eq!(row.intent, TouchIntent::Scroll);
    }
}