use super::*;
use crate::canvas::TextStyle;
use crate::data;
use std::borrow::Cow;



#[derive(Default)]
pub(super) struct Workspace {
    pub tabs: Vec<ResumeSession>,
    pub active: usize,
    pub previous: Option<data::ResumeWorkspace>,
    pointer: Option<TabPointer>,
    aux_press: Option<AuxPress>,
    context_tab: Option<(usize, ResumeSession)>,
    hover: Option<(Hit, RECT)>,
    tab_scroll: i32,
    pub menu_start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit { Tab(usize), Menu }

const TAB_HOLD_TIME: Duration = Duration::from_millis(250);

struct AuxPress {
    release: u32,
    index: usize,
    tab: ResumeSession,
}

pub(super) fn path_key(path: &std::path::Path) -> String {
    let path = path.to_string_lossy();
    if let Some(tail) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{tail}").to_lowercase();
    }
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_lowercase()
}

fn same_entry(a: &ScoreEntry, b: &ScoreEntry) -> bool {
    if let Some((a, b)) = a.placeholder_id().zip(b.placeholder_id()) { return a == b; }
    a.range() == b.range() && a.alias() == b.alias() && a.pdf_path().zip(b.pdf_path())
        .is_some_and(|(a,b)| a == b || path_key(a) == path_key(b))
}

fn same_entries(a: &[ScoreEntry], b: &[ScoreEntry]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_entry(a, b))
}

fn same(a: &ResumeSession, b: &ResumeSession) -> bool {
    if a.concert != b.concert { return false; }
    match (&a.setlist_id, &b.setlist_id) {
        (Some(a), Some(b)) => a == b,
        // A saved, legacy named setlist can match a newly identified one, but a
        // temporary concert or another named list with equal files is distinct.
        (Some(_), None) | (None, Some(_)) => a.label.as_ref().zip(b.label.as_ref())
            .is_some_and(|(a,b)| a.eq_ignore_ascii_case(b)) && same_entries(&a.entries, &b.entries),
        (None, None) => a.label == b.label && same_entries(&a.entries, &b.entries),
    }
}

fn bind_legacy_setlists(tabs: &mut [ResumeSession], lists: &[data::Setlist]) {
    for tab in tabs {
        if !tab.concert || tab.setlist_id.is_some() { continue; }
        let Some(label) = tab.label.as_ref() else { continue };
        let mut candidates = lists.iter().filter(|list| list.name.eq_ignore_ascii_case(label));
        if let Some(list) = candidates.next() && candidates.next().is_none() {
            tab.setlist_id = Some(list.id.clone());
        }
    }
}

fn first_physical_page(entry: &ScoreEntry) -> u32 {
    entry.range().map_or(0, |(start, _)| start.saturating_sub(1))
}

fn position_after_edit(old: &ResumeSession, entries: &[ScoreEntry]) -> Option<data::SetlistPosition> {
    let position = old.setlist_position;
    if entries.is_empty() { return None; }
    let Some(position) = position.filter(|p| p.entry < old.entries.len()) else {
        return Some(data::SetlistPosition { entry: 0, pdf_page: first_physical_page(&entries[0]) });
    };
    let before = &old.entries[position.entry];
    // A duplicated score/range retains the occurrence being read, if still available.
    let ordinal = old.entries[..position.entry].iter().filter(|e| same_entry(e, before)).count();
    let mut exact = entries.iter().enumerate().filter(|(_, e)| same_entry(e, before));
    let entry = exact.clone().nth(ordinal).or_else(|| exact.next()).map(|(i, _)| i);
    let same_path = |e: &ScoreEntry| e.pdf_path().zip(before.pdf_path())
        .is_some_and(|(a,b)| path_key(a) == path_key(b));
    let contains = |e: &ScoreEntry| e.range().is_none_or(|(start,end)|
        (start.saturating_sub(1)..end).contains(&position.pdf_page));
    // If the range changed, choose the range containing the physical page first.
    if let Some(entry) = entry.or_else(|| entries.iter().position(|e| same_path(e) && contains(e)))
        .or_else(|| entries.iter().position(same_path)) {
        return Some(data::SetlistPosition { entry, pdf_page: position.pdf_page });
    }
    // If the piece was removed, prefer the next surviving piece, then the previous.
    let entry = old.entries[position.entry + 1..].iter().chain(old.entries[..position.entry].iter().rev())
        .find_map(|old| entries.iter().position(|e| same_entry(e, old)))
        .unwrap_or(position.entry.min(entries.len()-1));
    Some(data::SetlistPosition { entry, pdf_page: first_physical_page(&entries[entry]) })
}

pub(super) fn resolve_setlist_position(position: data::SetlistPosition, scores: &[ScoreInfo]) -> Option<u32> {
    let score = scores.get(position.entry)?;
    if score.count == 0 { return None; }
    Some(score.first_page + position.pdf_page.saturating_sub(score.pdf_start).min(score.count - 1))
}

fn label(tab: &ResumeSession) -> Cow<'_, str> {
    if let Some(title) = &tab.label { return Cow::Borrowed(title); }
    let file = tab.entries.first().map_or_else(|| "PDF".to_owned(), ScoreEntry::display_title);
    if tab.concert { Cow::Owned(trf!("Scaletta · {file}", "Setlist · {file}")) } else { Cow::Owned(file) }
}

pub(super) fn document(entries: Vec<ScoreEntry>, concert: bool) -> ResumeSession {
    ResumeSession { entries, page: 0, concert, view: View::default(), label: None, setlist_id: None, setlist_position: None }
}

fn merge_tabs(tabs: &mut Vec<ResumeSession>, incoming: Vec<ResumeSession>) -> Option<usize> {
    let mut activate = None;
    for doc in incoming {
        let at = if let Some(index) = tabs.iter().position(|tab| same(tab, &doc)) { index } else {
            let index = tabs.len();
            tabs.push(doc);
            index
        };
        activate.get_or_insert(at);
    }
    activate
}

pub(super) fn with_opened_pdfs(
    mut session: data::ResumeWorkspace, paths: &[PathBuf],
) -> data::ResumeWorkspace {
    let docs = paths.iter().cloned()
        .map(|path| document(vec![ScoreEntry::Whole(path)], false)).collect();
    if let Some(active) = merge_tabs(&mut session.tabs, docs) { session.active = active; }
    session
}

pub(super) const TAB_TIMER: usize = 0x3333;
const TRASH_DROP_DISTANCE: f32 = 0.88;
const TRASH_PEN_RED: COLORREF = COLORREF(0x005951E1); // #E15159, pen preset.
const TRASH_LIGHT_INK: COLORREF = COLORREF(0x00EEF5FF);
const TRASH_TAB_GRAY: COLORREF = COLORREF(0x00D5D9D6);
const TRASH_TAB_EDGE: COLORREF = COLORREF(0x00EAEEEB);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabPhase { Hold, Scroll, Drag }

#[derive(Clone, Copy)]
struct TabPointer {
    id: u32,
    hit: Hit,
    point: POINT,
    origin: POINT,
    start_scroll: i32,
    started: Instant,
    grab_x: i32,
    grab_y: i32,
    phase: TabPhase,
    lid: f32,
}

struct TabBar {
    viewport: RECT,
    menu: Option<RECT>,
    count: usize,
    step: i32,
    gap: i32,
}

impl TabBar {
    fn new(area: RECT, px: impl Fn(i32) -> i32, count: usize) -> Self {
        let width = (area.right - area.left).max(0);
        let menu_width = px(42).min(width);
        let menu = (count > 0 && menu_width >= px(19).max(1))
            .then_some(RECT { left: area.right - menu_width, ..area });
        let mut viewport = RECT { right: area.right - menu_width - px(4), ..area };
        let clip = viewport.right - viewport.left;
        // A very small window still provides the list; clips never squeeze tab titles.
        let step = if count > 0 && clip >= px(56).max(1) {
            (clip / count as i32).clamp(px(116).max(1), px(166).max(1))
        } else {
            viewport.right = viewport.left;
            0
        };
        Self { viewport, menu, count, step, gap: px(3) }
    }

    fn max_scroll(&self) -> i32 {
        if self.step <= 0 { return 0; }
        (self.step * self.count as i32 - self.gap - (self.viewport.right - self.viewport.left)).max(0)
    }

    fn bounds(&self, slot: usize, scroll: i32) -> RECT {
        let left = self.viewport.left + slot as i32 * self.step - scroll;
        RECT { left, right: left + self.step - self.gap, ..self.viewport }
    }

    fn destination(&self, x: i32, scroll: i32) -> usize {
        if self.step == 0 { return 0; }
        (((x - self.viewport.left + scroll).max(0) / self.step) as usize)
            .min(self.count.saturating_sub(1))
    }
}

fn moved_index(index: usize, from: usize, to: usize) -> usize {
    if index == from { to }
    else if from < index && index <= to { index - 1 }
    else if to <= index && index < from { index + 1 }
    else { index }
}

fn blend_tab_color(from: COLORREF, to: COLORREF, heat: f32) -> COLORREF {
    let channel = |shift: u32| {
        let a = ((from.0 >> shift) & 255) as f32;
        let b = ((to.0 >> shift) & 255) as f32;
        ((a + (b - a) * heat).round() as u32) << shift
    };
    COLORREF(channel(0) | channel(8) | channel(16))
}

fn trash_disc(target: RECT, heat: f32) -> RECT {
    let size = target.right - target.left;
    let inset = (size as f32 * (0.17 - 0.14 * heat)).round() as i32;
    RECT {
        left: target.left + inset, right: target.right - inset,
        top: target.top + inset, bottom: target.bottom - inset,
    }
}

fn drag_chip_colors(background: COLORREF, ink: COLORREF, _active: bool, heat: f32) -> (COLORREF, COLORREF, COLORREF) {
    let fill = blend_tab_color(background, TRASH_TAB_GRAY, heat);
    let border = blend_tab_color(ACCENT, TRASH_TAB_EDGE, heat);
    let ink = if heat == 0.0 { ink } else {
        // Both active and inactive chips now start from a dark panel. Keep
        // their glyph, label and dirty marker readable as the trash fill lightens.
        let linear = |shift| {
            let channel = ((fill.0 >> shift) & 255u32) as f32 / 255.0;
            if channel <= 0.04045 { channel / 12.92 }
            else { ((channel + 0.055) / 1.055).powf(2.4) }
        };
        let luminance = linear(0) * 0.2126 + linear(8) * 0.7152 + linear(16) * 0.0722;
        if luminance >= 0.179 { COLORREF(0) } else { COLORREF(0x00FFFFFF) }
    };
    (fill, border, ink)
}

fn draw_tab_trash(dc: HDC, area: RECT, size: i32, lid: f32, ink: COLORREF) {
    // Animate the lid around its left-hand hinge; leave the Lucide-style can stationary.
    let (Some(canvas), Some(path)) = (Canvas::new(dc), canvas::Path::new()) else {
        icons::draw(dc, Glyph::Trash, area, size as f32, ink);
        return;
    };
    let unit = size.max(1) as f32 / 24.0;
    let cx = (area.left + area.right - size) as f32 / 2.0;
    let cy = (area.top + area.bottom - size) as f32 / 2.0 + unit;
    let pt = |x: f32, y: f32| (cx + x * unit, cy + y * unit);
    let angle = -0.92 * lid;
    let hinge = |x: f32, y: f32| {
        let (sin, cos) = angle.sin_cos();
        pt(3.0 + (x - 3.0) * cos - (y - 6.0) * sin,
            6.0 + (x - 3.0) * sin + (y - 6.0) * cos)
    };
    path.line(hinge(3.0, 6.0), hinge(21.0, 6.0));
    path.start();
    path.line(hinge(9.0, 6.0), hinge(9.5, 3.0));
    path.line(hinge(9.5, 3.0), hinge(14.5, 3.0));
    path.line(hinge(14.5, 3.0), hinge(15.0, 6.0));
    path.start();
    path.line(pt(5.5, 8.0), pt(6.6, 19.9));
    path.line(pt(6.6, 19.9), pt(8.0, 21.0));
    path.line(pt(8.0, 21.0), pt(16.0, 21.0));
    path.line(pt(16.0, 21.0), pt(17.4, 19.9));
    path.line(pt(17.4, 19.9), pt(18.5, 8.0));
    path.start();
    path.line(pt(10.0, 10.0), pt(10.0, 17.0));
    path.start();
    path.line(pt(14.0, 10.0), pt(14.0, 17.0));
    canvas.stroke_path(&path, canvas::argb(ink, 255), (1.8 * unit).max(1.0));
}


impl Reader {
    pub(super) fn remember_tab(&mut self) {
        if let Some(current) = self.resume_snapshot()
            && let Some(tab) = self.workspace.tabs.get_mut(self.workspace.active)
        {
            *tab = current;
        }
    }

    pub(super) fn workspace_snapshot(&self) -> Option<data::ResumeWorkspace> {
        if self.workspace.tabs.is_empty() { return self.workspace.previous.clone(); }
        let mut tabs = self.workspace.tabs.clone();
        let active = self.workspace.active.min(tabs.len() - 1);
        if let Some(tab) = self.resume_snapshot() { tabs[active] = tab; }
        Some(data::ResumeWorkspace { tabs, active, restore_on_launch: false })
    }

    pub(super) fn persist_tab_order(&mut self, hwnd: HWND) {
        self.checkpoint_workspace();
        if self.editing_saved_session {
            let open = if self.workspace.tabs.is_empty() { None } else { self.workspace_snapshot() };
            self.workspace.previous = open;
            if let Some(store) = &self.store
                && let Err(error) = store.save_workspace(self.workspace.previous.as_ref())
            {
                self.notify(hwnd, trf!("Impossibile aggiornare la sessione: {error}",
                    "Couldn't update the saved session: {error}"));
            }
            if self.workspace.tabs.is_empty() { self.editing_saved_session = false; }
        }
    }

    pub(super) fn persist_closed_tab(&mut self, hwnd: HWND, closed: &ResumeSession) {
        self.retained_pdfs.retain(|key, _| self.workspace.tabs.iter().any(|tab|
            tab.entries.iter().filter_map(ScoreEntry::pdf_path).any(|path| &path_key(path) == key)));
        let editing_saved = self.editing_saved_session;
        self.persist_tab_order(hwnd);
        if editing_saved { return; }
        // A tab reopened from Recents may also exist in the older snapshot.
        // Closing it must not make it reappear when the live workspace reaches Home.
        let empty = {
            let Some(saved) = &mut self.workspace.previous else { return };
            let Some(index) = saved.tabs.iter().position(|tab| same(tab, closed)) else { return };
            saved.tabs.remove(index);
            if index < saved.active { saved.active -= 1; }
            saved.active = saved.active.min(saved.tabs.len().saturating_sub(1));
            saved.tabs.is_empty()
        };
        if empty { self.workspace.previous = None; }
        if let Some(store) = &self.store
            && let Err(error) = store.save_workspace(self.workspace.previous.as_ref())
        {
            self.notify(hwnd, trf!("Impossibile aggiornare la sessione: {error}",
                "Couldn't update the saved session: {error}"));
        }
    }

    pub(super) fn restore_workspace(&mut self, hwnd: HWND, saved: data::ResumeWorkspace) {
        if saved.tabs.is_empty() || self.exporting.is_some() || self.annotation_job.is_some() || self.close_batch.is_some() { return; }
        let active = saved.active.min(saved.tabs.len() - 1);
        let tab = &saved.tabs[active];
        if self.load_entries(hwnd, tab.entries.clone(), tab.concert, Some(tab.page), tab.view) {
            self.workspace.tabs = saved.tabs;
            self.workspace.active = active;
            self.showing_workspace_home = false;
            self.editing_saved_session = true;
            self.reveal_document_tab(hwnd);
            self.refresh_drafts();
            self.checkpoint_workspace();
        }
    }

    pub(super) fn home_document_count(&self) -> usize {
        if self.showing_workspace_home { self.workspace.tabs.len() }
        else { self.workspace.previous.as_ref().map_or(0, |session| session.tabs.len()) }
    }

    /// Describe the exact active tab that the existing Resume action will open.
    /// No filesystem access and no change to the saved session.
    pub(super) fn home_resume_preview(&self) -> Option<(usize, String)> {
        let (tabs, active) = if self.showing_workspace_home {
            (&self.workspace.tabs, self.workspace.active)
        } else {
            let session = self.workspace.previous.as_ref()?;
            (&session.tabs, session.active)
        };
        let tab = tabs.get(active.min(tabs.len().saturating_sub(1)))?;
        Some((tabs.len(), label(tab).into_owned()))
    }

    pub(super) fn reopen_previous(&mut self, hwnd: HWND) {
        if self.showing_workspace_home {
            self.select_document(hwnd, self.workspace.active);
        } else if let Some(previous) = self.workspace.previous.clone() {
            self.restore_workspace(hwnd, previous);
        }
    }

    /// Associate older saved tabs with their named library identity before the dialog
    /// can rename or reorder anything. The optional fields preserve legacy JSON.
    pub(super) fn bind_setlist_ids(&mut self, lists: &[data::Setlist]) {
        bind_legacy_setlists(&mut self.workspace.tabs, lists);
        if let Some(previous) = &mut self.workspace.previous {
            bind_legacy_setlists(&mut previous.tabs, lists);
        }
    }

    pub(super) fn open_setlist(&mut self, hwnd: HWND, list: data::Setlist) {
        if list.scores.is_empty() || self.exporting.is_some() || self.annotation_job.is_some() || self.close_batch.is_some() { return; }
        self.remember_tab();
        let mut next = document(list.scores, true);
        next.label = Some(list.name);
        next.setlist_id = Some(list.id);
        let matches: Vec<usize> = self.workspace.tabs.iter().enumerate().filter_map(|(i, tab)| same(tab, &next).then_some(i)).collect();
        let Some(at) = matches.iter().copied().find(|i| *i == self.workspace.active).or_else(|| matches.first().copied()) else {
            self.add_documents(hwnd, vec![next]);
            return;
        };
        let old = self.workspace.tabs[at].clone();
        // Identity is used for placement; metadata edits also require reopening
        // so aliases and virtual page text update immediately.
        let changed = old.entries != next.entries;
        next.view = old.view;
        next.page = old.page;
        next.setlist_position = if changed { position_after_edit(&old, &next.entries) } else { old.setlist_position };
        // Keep the existing live view for a rename or an unchanged list.
        if !changed && matches.len() == 1 && !self.showing_workspace_home && at == self.workspace.active {
            self.workspace.tabs[at] = next;
            self.persist_tab_order(hwnd);
            repaint(hwnd);
            return;
        }
        // A PDF removed from a setlist may still contain pending annotation edits or
        // be available only through the retained original. Keep it as an independent
        // tab unless another tab still references it. Closing that tab uses the usual
        // save/discard/recovery prompt; no draft silently leaves the workspace.
        self.ink.cancel_contact();
        if !self.save_ink(hwnd) { return; }
        self.refresh_drafts();
        let mut tabs = self.workspace.tabs.clone();
        tabs[at] = next;
        for duplicate in matches.iter().copied().rev().filter(|i| *i != at) { tabs.remove(duplicate); }
        let at = at - matches.iter().filter(|i| **i < at).count();
        let initial_count = tabs.len();
        if changed || matches.len() > 1 {
            for old in matches.iter().map(|i| &self.workspace.tabs[*i]) {
            for (index, entry) in old.entries.iter().enumerate() {
                let Some(path) = entry.pdf_path() else { continue };
                let key = path_key(path);
                let retained = self.retained_pdfs.get(&key);
                let dirty = self.dirty_documents.get(&key);
                let missing_original = retained.is_some_and(|held| !held.matches_path());
                if dirty.is_none() && !missing_original { continue; }
                let source = retained.map(|held| &held.source).or(dirty);
                let still_referenced = tabs.iter().flat_map(|tab| &tab.entries).any(|e| {
                    let Some(path) = e.pdf_path() else { return false };
                    let other_key = path_key(path);
                    if other_key == key { return true; }
                    let other = self.retained_pdfs.get(&other_key).map(|held| &held.source)
                        .or_else(|| self.dirty_documents.get(&other_key));
                    other.zip(source).is_some_and(|(a,b)| a.same_revision(b))
                });
                if still_referenced { continue; }
                let mut standalone = document(vec![ScoreEntry::Whole(path.to_owned())], false);
                if let Some(position) = old.setlist_position.filter(|p| p.entry == index) {
                    standalone.page = position.pdf_page;
                }
                tabs.push(standalone);
            }
            }
        }
        let next = &tabs[at];
        if self.load_entries(hwnd, next.entries.clone(), true, Some(next.page), next.view) {
            let preserved = tabs.len() > initial_count;
            self.workspace.tabs = tabs;
            self.workspace.active = at;
            self.showing_workspace_home = false;
            self.reveal_document_tab(hwnd);
            self.refresh_drafts();
            self.persist_tab_order(hwnd);
            if preserved {
                self.notify(hwnd, tr!("Gli spartiti rimossi con modifiche o originali mancanti restano aperti in schede separate.",
                    "Removed scores with edits or missing originals remain open in separate tabs.").into());
            }
        }
    }

    pub(super) fn add_documents(&mut self, hwnd: HWND, docs: Vec<ResumeSession>) {
        if docs.is_empty() || self.exporting.is_some() || self.annotation_job.is_some() || self.close_batch.is_some() { return; }
        self.remember_tab();
        let mut tabs = self.workspace.tabs.clone();
        let Some(at) = merge_tabs(&mut tabs, docs) else { return };
        if !self.showing_workspace_home && !self.workspace.tabs.is_empty() && at == self.workspace.active {
            self.workspace.tabs = tabs;
            self.refresh_drafts();
            self.checkpoint_workspace();
            repaint(hwnd);
            return;
        }
        let next = &tabs[at];
        if self.load_entries(hwnd, next.entries.clone(), next.concert, Some(next.page), next.view) {
            self.workspace.tabs = tabs;
            self.workspace.active = at;
            self.showing_workspace_home = false;
            self.reveal_document_tab(hwnd);
            self.refresh_drafts();
            self.checkpoint_workspace();
        }
    }

    pub(super) fn select_document(&mut self, hwnd: HWND, at: usize) {
        if !self.showing_workspace_home && at == self.workspace.active || self.exporting.is_some() || self.annotation_job.is_some() || self.close_batch.is_some() { return; }
        let Some(next) = self.workspace.tabs.get(at).cloned() else { return };
        self.remember_tab();
        if self.load_entries(hwnd, next.entries, next.concert, Some(next.page), next.view) {
            self.workspace.active = at;
            self.showing_workspace_home = false;
            self.reveal_document_tab(hwnd);
        }
    }

    pub(super) fn cycle_documents(&mut self, hwnd: HWND, backwards: bool) {
        let count = self.workspace.tabs.len();
        if count >= 2 && self.fullscreen.is_none() {
            let delta = if backwards { count - 1 } else { 1 };
            self.select_document(hwnd, (self.workspace.active + delta) % count);
        }
    }

    pub(super) fn discard_active_tab(&mut self, hwnd: HWND) -> bool {
        if self.workspace.tabs.len() < 2 { return false; }
        let old = self.workspace.active;
        let next = if old + 1 < self.workspace.tabs.len() { old + 1 } else { old - 1 };
        self.select_document(hwnd, next);
        if self.workspace.active != old {
            let closed = self.workspace.tabs.remove(old);
            if old < self.workspace.active { self.workspace.active -= 1; }
            self.reveal_document_tab(hwnd);
            self.persist_closed_tab(hwnd, &closed);
            repaint(hwnd);
        }
        true
    }

    fn tab_bar(&self, strip: chrome::Strip) -> TabBar {
        TabBar::new(strip.document_space(), |n| strip.document_px(n), self.workspace.tabs.len())
    }

    pub(super) fn document_hit(&self, layout: &Layout, point: POINT) -> Option<Hit> {
        self.document_hit_bounds(layout.strip?, point).map(|(hit, _)| hit)
    }

    fn document_hit_bounds(&self, strip: chrome::Strip, point: POINT) -> Option<(Hit, RECT)> {
        let bar = self.tab_bar(strip);
        if let Some(bounds) = bar.menu.filter(|&bounds| inside(bounds, point)) {
            return Some((Hit::Menu, bounds));
        }
        if !inside(bar.viewport, point) || bar.step <= 0 { return None; }
        let offset = self.workspace.tab_scroll.clamp(0, bar.max_scroll());
        let index = ((point.x - bar.viewport.left + offset) / bar.step) as usize;
        if index >= bar.count { return None; }
        let bounds = intersect(bar.bounds(index, offset), bar.viewport)?;
        inside(bounds, point).then_some((Hit::Tab(index), bounds))
    }

    pub(super) fn hover_document_tabs(&mut self, hwnd: HWND, point: Option<POINT>) {
        let next = point.filter(|p| p.y < 256).filter(|_| {
            !self.organizer_open() && !self.workspace.tabs.is_empty() && self.fullscreen.is_none() && self.workspace.pointer.is_none()
        }).and_then(|point| {
            let strip = Layout::new(hwnd, false).strip?;
            self.document_hit_bounds(strip, point)
        });
        let previous = self.workspace.hover;
        let coordinates = |target: Option<(Hit, RECT)>| target.map(|(hit, r)| (hit, r.left, r.top, r.right, r.bottom));
        if coordinates(next) == coordinates(previous) { return; }
        self.workspace.hover = next;
        for (_, bounds) in [previous, next].into_iter().flatten() {
            repaint_rect(hwnd, bounds);
        }
    }

    pub(super) fn reveal_document_tab(&mut self, hwnd: HWND) {
        let Some(strip) = Layout::new(hwnd, self.fullscreen.is_some()).strip else { return };
        let bar = self.tab_bar(strip);
        if bar.count == 0 || bar.step <= 0 {
            self.workspace.tab_scroll = 0;
            return;
        }
        let offset = self.workspace.tab_scroll.clamp(0, bar.max_scroll());
        let active = self.workspace.active.min(bar.count - 1);
        let bounds = bar.bounds(active, offset);
        let shift = if bounds.left < bar.viewport.left { bounds.left - bar.viewport.left }
            else if bounds.right > bar.viewport.right { bounds.right - bar.viewport.right } else { 0 };
        self.workspace.tab_scroll = (offset + shift).clamp(0, bar.max_scroll());
        repaint_rect(hwnd, strip.rect);
    }

    pub(super) fn document_tab_wheel(&mut self, hwnd: HWND, point: POINT, delta: i32, horizontal: bool) -> bool {
        let Some(strip) = Layout::new(hwnd, self.fullscreen.is_some()).strip else { return false };
        let bar = self.tab_bar(strip);
        if !inside(bar.viewport, point) { return false; }
        if self.organizer_open() { return true; }
        if self.workspace.pointer.is_none() {
            let shift = delta * strip.document_px(90) / 120 * if horizontal { 1 } else { -1 };
            self.workspace.tab_scroll = (self.workspace.tab_scroll + shift).clamp(0, bar.max_scroll());
            self.hover_document_tabs(hwnd, Some(point));
            repaint_rect(hwnd, strip.rect);
        }
        true
    }

    fn document_drag_target(layout: &Layout, strip: chrome::Strip, zoom_dock: bool) -> RECT {
        // A conservative bound on the center dock in overlay::utilities_panel. That dock
        // downscales on narrow windows; full layout scale reserves at least its full height.
        let dock_top = layout.viewport.bottom - layout.px(if zoom_dock { 138 } else { 64 });
        let bottom = dock_top - layout.px(23);
        let top_limit = strip.rect.bottom + layout.px(8);
        let size = strip.document_px(184)
            .min((layout.client.right - layout.client.left - layout.px(16)).max(0))
            .min((bottom - top_limit).max(0));
        let left = (layout.client.left + layout.client.right - size) / 2;
        RECT { left, right: left + size, top: bottom - size, bottom }
    }

    fn trash_distance(target: RECT, point: POINT) -> f32 {
        let radius = (target.right - target.left) as f32 * 0.5;
        if radius <= 0.0 { return f32::INFINITY; }
        let x = point.x as f32 - (target.left as f32 + radius);
        let y = point.y as f32 - (target.top as f32 + radius);
        x.hypot(y) / radius
    }

    fn trash_armed(target: RECT, point: POINT) -> bool {
        target.right - target.left >= 8 && Self::trash_distance(target, point) <= TRASH_DROP_DISTANCE
    }

    fn document_drag_preview(&self, layout: &Layout, strip: chrome::Strip, press: TabPointer) -> RECT {
        let bar = self.tab_bar(strip);
        let width = (bar.step - bar.gap).max(1);
        let height = (bar.viewport.bottom - bar.viewport.top).max(1);
        let left = (press.point.x - press.grab_x)
            .clamp(layout.client.left, (layout.client.right - width).max(layout.client.left));
        // A constant offset keeps both the pointer target and the chip readable.
        let top = (press.point.y - press.grab_y - strip.document_px(32))
            .clamp(layout.client.top, (layout.client.bottom - height).max(layout.client.top));
        RECT { left, right: left + width, top, bottom: top + height }
    }

    fn repaint_document_drag(&self, hwnd: HWND, layout: &Layout, strip: chrome::Strip,
        old: TabPointer, next: TabPointer, strip_changed: bool) {
        let target = Self::document_drag_target(layout, strip, self.overlay.zoom_slider);
        let bar = self.tab_bar(strip);
        let scroll = self.workspace.tab_scroll;
        if strip_changed || old.phase != next.phase
            || self.reorder_slot(strip, &bar, old.point, scroll) != self.reorder_slot(strip, &bar, next.point, scroll)
        {
            repaint_rect(hwnd, strip.rect);
        }
        let pad = |r: RECT| RECT { left: r.left - 4, right: r.right + 4, top: r.top - 4, bottom: r.bottom + 4 };
        if old.phase == TabPhase::Drag || next.phase == TabPhase::Drag {
            for press in [old, next].into_iter().filter(|_| old.point.x != next.point.x || old.point.y != next.point.y || old.phase != next.phase || old.lid != next.lid) {
                if press.phase == TabPhase::Drag {
                    repaint_rect(hwnd, pad(self.document_drag_preview(layout, strip, press)));
                }
            }
            if old.phase != next.phase || old.lid != next.lid
                || Self::trash_armed(target, old.point) != Self::trash_armed(target, next.point)
            {
                repaint_rect(hwnd, pad(target));
            }
        }
    }

    fn reorder_slot(&self, strip: chrome::Strip, bar: &TabBar, point: POINT, scroll: i32) -> Option<usize> {
        let padding = strip.document_px(10);
        inside(RECT { top: bar.viewport.top - padding, bottom: bar.viewport.bottom + padding,
            ..bar.viewport }, point).then(|| bar.destination(point.x, scroll.clamp(0, bar.max_scroll())))
    }

    pub(super) fn document_contact_active(&self, id: u32) -> bool {
        self.workspace.pointer.is_some_and(|press| press.id == id)
    }

    pub(super) fn cancel_document_contact(&mut self, hwnd: HWND, id: u32) {
        if self.document_contact_active(id) { self.cancel_document_drag(hwnd); }
    }

    pub(super) fn cancel_document_drag(&mut self, hwnd: HWND) -> bool {
        let Some(press) = self.workspace.pointer.take() else { return false };
        unsafe {
            let _ = KillTimer(Some(hwnd), TAB_TIMER);
            if press.id == MOUSE { let _ = ReleaseCapture(); }
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if let Some(strip) = layout.strip {
            self.repaint_document_drag(hwnd, &layout, strip, press, TabPointer { phase: TabPhase::Hold, ..press }, true);
        }
        true
    }

    pub(super) fn document_tab_timer(&mut self, hwnd: HWND) {
        let Some(old) = self.workspace.pointer else { return };
        let mut press = old;
        let Hit::Tab(index) = press.hit else { return };
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let Some(strip) = layout.strip else { self.cancel_document_drag(hwnd); return };
        let bar = self.tab_bar(strip);
        if index >= bar.count { self.cancel_document_drag(hwnd); return; }
        if press.id != MOUSE && press.phase == TabPhase::Hold && press.started.elapsed() >= TAB_HOLD_TIME {
            if self.tab_mutation_blocked() { return; }
            press.phase = TabPhase::Drag;
        }
        if press.phase != TabPhase::Drag { return; }
        if self.tab_mutation_blocked() { self.cancel_document_drag(hwnd); return; }
        let target = Self::document_drag_target(&layout, strip, self.overlay.zoom_slider);
        let padding = strip.document_px(12);
        let distance = Self::trash_distance(target, press.point);
        let near = distance < 1.60;
        // Distance changes the preview, not the lid's resting angle.
        let goal = if Self::trash_armed(target, press.point) { 1.0 } else { 0.0 };
        press.lid += (goal - press.lid).clamp(-0.15, 0.15);
        let previous = self.workspace.tab_scroll;
        if !near && press.point.y >= bar.viewport.top - padding && press.point.y < bar.viewport.bottom + padding {
            let edge = strip.document_px(28).max(1);
            let x = press.point.x;
            let left = (bar.viewport.left + edge - x).clamp(0, edge);
            let right = (x - (bar.viewport.right - edge)).clamp(0, edge);
            let push = if x < bar.viewport.left - edge || x >= bar.viewport.right + edge { 0 }
                else { (right - left) * strip.document_px(12) / edge };
            self.workspace.tab_scroll = (previous + push).clamp(0, bar.max_scroll());
        }
        self.workspace.pointer = Some(press);
        if old.phase != press.phase || old.lid != press.lid || previous != self.workspace.tab_scroll {
            self.repaint_document_drag(hwnd, &layout, strip, old, press, previous != self.workspace.tab_scroll);
        }
    }

    // Keep contextual actions tied to the exact tab pressed, even if the workspace
    // changes before release. Never activate a background tab merely to close it.
    pub(super) fn cancel_document_aux_contact(&mut self) {
        self.workspace.aux_press = None;
    }

    pub(super) fn document_aux_contact(&mut self, hwnd: HWND, msg: u32, point: POINT) -> bool {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let target = match self.document_hit(&layout, point) {
            Some(Hit::Tab(index)) => Some(index),
            _ => None,
        };
        match msg {
            WM_MBUTTONDOWN | WM_RBUTTONDOWN => {
                let Some(index) = target else { return false };
                if self.workspace.aux_press.is_none() && self.workspace.pointer.is_none()
                    && self.mouse_pan.is_none() && self.chrome_press.is_none()
                    && self.overlay.grab.is_none() && !self.ink.is_drawing()
                    && !self.tab_mutation_blocked()
                {
                    if let Some(tab) = self.workspace.tabs.get(index).cloned() {
                        self.workspace.aux_press = Some(AuxPress {
                            release: if msg == WM_MBUTTONDOWN { WM_MBUTTONUP } else { WM_RBUTTONUP },
                            index, tab,
                        });
                        unsafe { SetCapture(hwnd); }
                    }
                }
                true
            }
            WM_MBUTTONUP | WM_RBUTTONUP => {
                if !self.workspace.aux_press.as_ref().is_some_and(|press| press.release == msg) {
                    return false;
                }
                let press = self.workspace.aux_press.take().unwrap();
                unsafe { let _ = ReleaseCapture(); }
                if target == Some(press.index) && self.workspace.tabs.get(press.index) == Some(&press.tab)
                    && !self.tab_mutation_blocked()
                {
                    if msg == WM_MBUTTONUP {
                        self.chrome_menu = None;
                        self.close_tab(hwnd, press.index);
                    } else {
                        self.workspace.context_tab = Some((press.index, press.tab));
                        self.chrome_menu = Some(chrome::Menu::TabContext(press.index));
                    }
                    repaint(hwnd);
                }
                true
            }
            _ => false,
        }
    }

    fn context_tab_matches(&self, index: usize) -> bool {
        self.workspace.context_tab.as_ref().is_some_and(|(at, tab)|
            *at == index && self.workspace.tabs.get(index) == Some(tab))
    }

    pub(super) fn close_context_tab(&mut self, hwnd: HWND, index: usize) {
        if self.context_tab_matches(index) {
            self.close_tab(hwnd, index);
        }
        self.workspace.context_tab = None;
    }

    pub(super) fn document_contact(&mut self, hwnd: HWND, msg: u32, id: u32, point: POINT) -> bool {
        if self.organizer_open() || self.workspace.tabs.is_empty() || self.fullscreen.is_some() { return false; }
        let layout = Layout::new(hwnd, false);
        let Some(strip) = layout.strip else { return false };
        let bar = self.tab_bar(strip);
        match (msg, self.workspace.pointer) {
            (WM_POINTERDOWN, None) => {
                let Some(hit) = self.document_hit(&layout, point) else { return false };
                if self.workspace.aux_press.is_some() { return true; }
                if matches!(self.chrome_menu, Some(chrome::Menu::TabContext(_))) {
                    self.chrome_menu = None;
                    repaint(hwnd);
                }
                self.hover_document_tabs(hwnd, None);
                let scroll = self.workspace.tab_scroll.clamp(0, bar.max_scroll());
                self.workspace.tab_scroll = scroll;
                let grab_x = if let Hit::Tab(at) = hit { point.x - bar.bounds(at, scroll).left } else { 0 };
                self.workspace.pointer = Some(TabPointer { id, hit, point, origin: point,
                    start_scroll: scroll, started: Instant::now(), grab_x, grab_y: point.y - bar.viewport.top,
                    phase: TabPhase::Hold, lid: 0.0 });
                unsafe {
                    if id == MOUSE { SetCapture(hwnd); }
                    if id != MOUSE && matches!(hit, Hit::Tab(_)) { SetTimer(Some(hwnd), TAB_TIMER, 16, None); }
                }
                true
            }
            (WM_POINTERUPDATE, Some(old)) if old.id == id => {
                let mut press = old;
                let previous = self.workspace.tab_scroll;
                press.point = point;
                if matches!(press.hit, Hit::Tab(_)) {
                    let dx = point.x - press.origin.x;
                    let dy = point.y - press.origin.y;
                    let threshold = strip.document_px(7).max(3);
                    if press.phase == TabPhase::Hold && (dx.abs() >= threshold || dy.abs() >= threshold) {
                        if (id == MOUSE || press.started.elapsed() >= TAB_HOLD_TIME) && !self.tab_mutation_blocked() {
                            press.phase = TabPhase::Drag;
                            unsafe { SetTimer(Some(hwnd), TAB_TIMER, 16, None); }
                        } else {
                            press.phase = TabPhase::Scroll;
                            unsafe { let _ = KillTimer(Some(hwnd), TAB_TIMER); }
                        }
                    }
                    if press.phase == TabPhase::Scroll {
                        self.workspace.tab_scroll = (press.start_scroll - dx).clamp(0, bar.max_scroll());
                    }
                }
                self.workspace.pointer = Some(press);
                if press.phase != TabPhase::Hold { self.repaint_document_drag(hwnd, &layout, strip, old, press, previous != self.workspace.tab_scroll); }
                true
            }
            (WM_POINTERUP, Some(press)) if press.id == id => {
                self.cancel_document_drag(hwnd);
                match (press.phase, press.hit) {
                    (TabPhase::Drag, Hit::Tab(at)) if at < bar.count && !self.tab_mutation_blocked() => {
                        if Self::trash_armed(Self::document_drag_target(&layout, strip, self.overlay.zoom_slider), point) {
                            self.close_tab(hwnd, at);
                        } else {
                            if let Some(to) = self.reorder_slot(strip, &bar, point, self.workspace.tab_scroll) {
                                if to != at {
                                    let tab = self.workspace.tabs.remove(at);
                                    self.workspace.tabs.insert(to, tab);
                                    self.workspace.active = moved_index(self.workspace.active, at, to);
                                    self.persist_tab_order(hwnd);
                                }
                            }
                        }
                    }
                    (TabPhase::Hold, hit) if self.document_hit(&layout, point) == Some(hit) => {
                        match hit {
                            Hit::Tab(at) => {
                                self.chrome_menu = None;
                                self.select_document(hwnd, at);
                                self.reveal_document_tab(hwnd);
                            }
                            Hit::Menu => {
                                let open = self.chrome_menu != Some(chrome::Menu::Documents);
                                if open { self.workspace.menu_start = self.workspace.active; }
                                self.chrome_menu = open.then_some(chrome::Menu::Documents);
                            }
                        }
                        repaint(hwnd);
                    }
                    _ => {}
                }
                if id == MOUSE { self.hover_document_tabs(hwnd, Some(point)); }
                true
            }
            _ => false,
        }
    }

    fn draw_document_chip(&self, dc: HDC, strip: chrome::Strip, index: usize, bounds: RECT, drop_heat: Option<f32>) {
        let preview = drop_heat.is_some();
        let px = |n| strip.document_px(n);
        let active = !self.showing_workspace_home && self.workspace.active == index;
        let body = RECT { top: bounds.top + px(2), bottom: bounds.bottom - px(2), ..bounds };
        let disabled = self.organizer_open();
        let hovered = !disabled && !preview && self.workspace.pointer.is_none()
            && self.workspace.hover.is_some_and(|(hit, _)| hit == Hit::Tab(index));
        let background = if disabled {
            if active { SURFACE } else { PANEL }
        } else if active {
            blend_tab_color(PANEL, ACCENT, if hovered { 0.22 } else { 0.15 })
        } else if preview {
            PANEL
        } else if hovered {
            blend_tab_color(BACKGROUND, ACCENT, 0.19)
        } else {
            BACKGROUND
        };
        let color = if disabled { DISABLED_TEXT } else if active { ACCENT } else { TEXT };
        let (background, border, color) = drop_heat.map_or((background, ACCENT, color),
            |heat| drag_chip_colors(background, color, active, heat));
        if preview {
            rounded(dc, offset(body, px(1), px(2)), BACKGROUND, px(9));
            rounded(dc, body, border, px(9));
        }
        let body = if preview {
            RECT { left: body.left + 1, right: body.right - 1, top: body.top + 1, bottom: body.bottom - 1 }
        } else { body };
        rounded(dc, body, background, px(9));
        if active && !disabled && !preview {
            let marker = RECT { left: body.left + px(7), right: body.right - px(7),
                top: body.bottom - px(3).max(1), bottom: body.bottom - px(1).max(1) };
            rounded(dc, marker, ACCENT, px(2).max(1));
        }
        let glyph = if self.workspace.tabs[index].concert { Glyph::List } else { Glyph::FileText };
        icons::draw(dc, glyph, RECT { left: body.left + px(5), right: body.left + px(24), ..body }, px(13) as f32, color);
        let dirty = self.tab_is_dirty(index);
        let caption = if index == self.workspace.active && self.concert && !self.showing_workspace_home {
            self.current_score().map(|score| Cow::Borrowed(score.title.as_str()))
                .unwrap_or_else(|| label(&self.workspace.tabs[index]))
        } else { label(&self.workspace.tabs[index]) };
        text_left(dc, RECT { left: body.left + px(26), right: body.right - px(if dirty { 16 } else { 6 }), ..body },
            &caption, color, px(13));
        if dirty {
            let top = (body.top + body.bottom - px(6).max(1)) / 2;
            rounded(dc, RECT { left: body.right - px(12), right: body.right - px(6),
                top, bottom: top + px(6).max(1) }, color, px(6).max(1));
        }
    }

    pub(super) fn draw_documents(&self, dc: HDC, strip: chrome::Strip) {
        let px = |n| strip.document_px(n);
        let bar = self.tab_bar(strip);
        let scroll = self.workspace.tab_scroll.clamp(0, bar.max_scroll());
        let drag = self.workspace.pointer.filter(|p| p.phase == TabPhase::Drag).and_then(|press| {
            if let Hit::Tab(at) = press.hit { Some((at, press.point)) } else { None }
        });
        if bar.step > 0 {
            with_clip(dc, bar.viewport, || {
                let candidate = drag.and_then(|(_, point)| self.reorder_slot(strip, &bar, point, scroll));
                let first = (scroll / bar.step) as usize;
                let past_last = ((scroll + bar.viewport.right - bar.viewport.left) / bar.step + 1) as usize;
                for slot in first..bar.count.min(past_last) {
                    let index = if let (Some((from, _)), Some(to)) = (drag, candidate) { moved_index(slot, to, from) } else { slot };
                    let bounds = bar.bounds(slot, scroll);
                    if drag.is_some_and(|(from, _)| from == index) {
                        let marker = RECT { left: bounds.left, right: bounds.left + px(2).max(1),
                            top: bounds.top + px(4), bottom: bounds.bottom - px(4) };
                        rounded(dc, marker, ACCENT, px(2));
                    } else { self.draw_document_chip(dc, strip, index, bounds, None); }
                }
                if bar.max_scroll() > 0 {
                    let width = bar.viewport.right - bar.viewport.left;
                    let thumb = ((width as i64 * width as i64 / (width + bar.max_scroll()) as i64) as i32).max(px(12));
                    let left = bar.viewport.left + ((width - thumb) as i64 * scroll as i64 / bar.max_scroll() as i64) as i32;
                    rounded(dc, RECT { left, right: left + thumb, top: bar.viewport.bottom - px(1).max(1), bottom: bar.viewport.bottom },
                        MENU_BORDER, 1);
                }
            });
        }
        if let Some(bounds) = bar.menu {
            let disabled = self.organizer_open();
            let open = !disabled && self.chrome_menu == Some(chrome::Menu::Documents);
            let hovered = !disabled && self.workspace.pointer.is_none()
                && self.workspace.hover.is_some_and(|(hit, _)| hit == Hit::Menu);
            rounded(dc, bounds, if open || hovered { ACCENT } else { MENU_BORDER }, px(11));
            let stroke = px(1).max(1);
            rounded(dc, RECT { left: bounds.left + stroke, right: bounds.right - stroke,
                top: bounds.top + stroke, bottom: bounds.bottom - stroke },
                if open { SURFACE } else if hovered { blend_tab_color(BACKGROUND, ACCENT, 0.19) } else { BACKGROUND },
                px(9));
            let ink = if disabled { DISABLED_TEXT } else { ACCENT };
            text(dc, RECT { right: bounds.right - px(13), ..bounds }, &bar.count.to_string(), ink, px(13));
            icons::draw(dc, Glyph::ChevronDown, RECT { left: bounds.right - px(14), ..bounds }, px(10) as f32, ink);
        }
    }

    pub(super) fn draw_document_drag(&self, dc: HDC, layout: &Layout) {
        let Some(press) = self.workspace.pointer.filter(|p| p.phase == TabPhase::Drag) else { return };
        let (Some(strip), Hit::Tab(at)) = (layout.strip, press.hit) else { return };
        if at >= self.workspace.tabs.len() { return; }
        let target = Self::document_drag_target(layout, strip, self.overlay.zoom_slider);
        let preview = self.document_drag_preview(layout, strip, press);
        let heat = press.lid * press.lid * (3.0 - 2.0 * press.lid);
        let size = target.right - target.left;
        if size >= 8 {
            if let Some(canvas) = Canvas::new(dc) {
                canvas.ellipse(trash_disc(target, heat), canvas::argb(TRASH_PEN_RED, 255), 0, 0.0);
            }
            // Only the disc grows; the icon stays centered and the hit zone
            // stays fixed, so the drop cannot be triggered by its animation.
            draw_tab_trash(dc, target, strip.document_px(38).min(size * 2 / 5), heat, TRASH_LIGHT_INK);
        }
        self.draw_document_chip(dc, strip, at, preview, Some(heat));
    }

}

impl Reader {
    pub(super) fn tab_context_card(&self, layout: &Layout, strip: chrome::Strip, index: usize) -> Option<overlay::Card> {
        if !self.context_tab_matches(index) { return None; }
        let bar = self.tab_bar(strip);
        let anchor = bar.bounds(index, self.workspace.tab_scroll.clamp(0, bar.max_scroll()));
        if anchor.right <= bar.viewport.left || anchor.left >= bar.viewport.right { return None; }
        let px = |n| strip.document_px(n);
        let width = px(192);
        let x = anchor.left.max(bar.viewport.left).min(layout.client.right - width).max(layout.client.left);
        let y = strip.rect.bottom + px(3) - px((4.0 * (1.0 - self.overlay.popup_opacity)).round() as i32);
        let mut card = overlay::Card::new(x, y, width, px(64), px(100) as f32 / 100.0, None);
        card.opacity = self.overlay.popup_opacity;
        card.menu_item([8, 8, 176, 48], tr!("Chiudi scheda", "Close tab"),
            Glyph::X, Event::CloseTab(index), !self.tab_mutation_blocked());
        Some(card)
    }

    pub(super) fn document_card(&self, layout: &Layout, strip: chrome::Strip) -> Option<overlay::Card> {
        let count = self.workspace.tabs.len();
        if count == 0 { return None; }
        let area = strip.document_space();
        let px = |n| strip.document_px(n);
        let width = px(300).min(layout.client.right - layout.client.left);
        let x = (area.right - width).max(layout.client.left);
        let y = strip.rect.bottom + px(3) - px((4.0 * (1.0 - self.overlay.popup_opacity)).round() as i32);
        let max_rows = ((layout.client.bottom - y - px(28)) / px(53).max(1)).max(4) as usize;
        let paginated = count + 2 > max_rows;
        let per_page = if paginated { max_rows.saturating_sub(4).max(1) } else { count };
        let start = (self.workspace.menu_start.min(count - 1) / per_page) * per_page;
        let end = (start + per_page).min(count);
        let rows = end - start + 2 + if paginated { 2 } else { 0 };
        let mut card = overlay::Card::new(x, y, width, px(28 + 53 * rows as i32), px(100) as f32 / 100.0, None);
        card.opacity = self.overlay.popup_opacity;
        let mut row = 0;
        if paginated {
            card.menu_item([8, 8, 284, 48], tr!("Documenti precedenti", "Previous documents"),
                Glyph::ChevronLeft, Event::DocumentMenuStep(-(per_page as isize)), start > 0);
            row += 1;
        }
        let enabled = self.annotation_job.is_none() && self.exporting.is_none();
        for index in start..end {
            let tab = &self.workspace.tabs[index];
            card.menu_item([8, 8 + row * 53, 284, 48], &label(tab),
                if tab.concert { Glyph::List } else { Glyph::FileText }, Event::SelectDocument(index), enabled);
            if let Some(button) = card.buttons.last_mut() {
                button.active = !self.showing_workspace_home && index == self.workspace.active;
                if self.tab_is_dirty(index) {
                    // Draw beside the leading glyph so ellipsized titles never hide the dot.
                    card.labels.push(overlay::Label {
                        rect: RECT { left: button.rect.left + px(34), right: button.rect.left + px(45), ..button.rect },
                        text: "•".into(), size: 15, muted: false, dark: false, style: TextStyle::Regular,
                    });
                }
            }
            row += 1;
        }
        if paginated {
            card.menu_item([8, 8 + row * 53, 284, 48], tr!("Altri documenti", "More documents"),
                Glyph::ChevronRight, Event::DocumentMenuStep(per_page as isize), end < count);
            row += 1;
        }
        let separator = y + px(8 + row * 53 + 4);
        card.separators.push(RECT { left: x + px(14), right: x + width - px(14),
            top: separator, bottom: separator + px(1).max(1) });
        card.menu_item([8, 20 + row * 53, 284, 48], tr!("Apri PDF…", "Open PDF…"),
            Glyph::FolderOpen, Event::Command(Command::Open), enabled);
        card.menu_item([8, 20 + (row + 1) * 53, 284, 48],
            tr!("Chiudi scheda corrente", "Close current tab"), Glyph::X, Event::CloseDocument, self.can_close_current_document());
        Some(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editing_named_setlist_matches_by_id_and_preserves_pdf_page() {
        let a = ScoreEntry::Whole(PathBuf::from("a.pdf"));
        let b = ScoreEntry::Range { path: PathBuf::from("b.pdf"), start: 5, end: 9 };
        let mut old = document(vec![a.clone(), b.clone()], true);
        old.label = Some("Before".into());
        old.setlist_id = Some("identity".into());
        old.setlist_position = Some(data::SetlistPosition { entry: 1, pdf_page: 7 });
        let mut edited = document(vec![b.clone(), a.clone()], true);
        edited.label = Some("After".into());
        edited.setlist_id = old.setlist_id.clone();
        assert!(same(&old, &edited));
        assert_eq!(position_after_edit(&old, &edited.entries), Some(data::SetlistPosition { entry: 0, pdf_page: 7 }));
        edited.setlist_id = Some("another".into());
        assert!(!same(&old, &edited));
        assert_eq!(position_after_edit(&old, &[a]), Some(data::SetlistPosition { entry: 0, pdf_page: 0 }));
    }

    #[test]
    fn setlist_reordered_virtual_sheet_retains_identity_after_text_edit() {
        let real = ScoreEntry::new(PathBuf::from("one.pdf"), Some((2, 4)));
        let rest = ScoreEntry::placeholder("Pause".into(), "".into());
        let mut updated_rest = rest.clone();
        if let ScoreEntry::Placeholder { title, note, .. } = &mut updated_rest {
            *title = "Intermezzo".into();
            *note = "4 minutes".into();
        }
        let mut old = document(vec![real.clone(), rest], true);
        old.setlist_position = Some(data::SetlistPosition { entry: 1, pdf_page: 0 });
        let named = ScoreEntry::with_pdf(PathBuf::from("one.pdf"), Some((2,4)), "Movement 1");
        assert_eq!(position_after_edit(&old, &[updated_rest.clone(), named.clone()]),
            Some(data::SetlistPosition { entry: 0, pdf_page: 0 }));
        old.setlist_position = Some(data::SetlistPosition { entry: 0, pdf_page: 2 });
        assert_eq!(position_after_edit(&old, &[updated_rest, named]),
            Some(data::SetlistPosition { entry: 1, pdf_page: 2 }));
    }

    #[test]
    fn setlist_edited_ranges_keep_physical_page_and_occurrence() {
        let a = ScoreEntry::Range { path: PathBuf::from("a.pdf"), start: 2, end: 6 };
        let b = ScoreEntry::Range { path: PathBuf::from("a.pdf"), start: 7, end: 10 };
        let mut old = document(vec![a.clone(), a.clone(), b.clone()], true);
        old.setlist_position = Some(data::SetlistPosition { entry: 1, pdf_page: 4 });
        assert_eq!(position_after_edit(&old, &[a.clone(), b.clone(), a.clone()]),
            Some(data::SetlistPosition { entry: 2, pdf_page: 4 }));
        let edited = ScoreEntry::Range { path: PathBuf::from("a.pdf"), start: 4, end: 6 };
        assert_eq!(position_after_edit(&old, &[b, edited]),
            Some(data::SetlistPosition { entry: 1, pdf_page: 4 }));
    }

    #[test]
    fn home_resume_preview_uses_the_same_session_and_active_tab_as_resume() {
        let mut reader = Reader::default();
        assert_eq!(reader.home_resume_preview(), None);
        let first = document(vec![ScoreEntry::Whole(PathBuf::from("First.pdf"))], false);
        let mut second = document(vec![ScoreEntry::Whole(PathBuf::from("Second.pdf"))], true);
        second.label = Some("Evening rehearsal".into());
        let tabs = vec![first, second];
        reader.workspace.previous = Some(data::ResumeWorkspace { tabs: tabs.clone(), active: 9, restore_on_launch: false });
        assert_eq!(reader.home_resume_preview(), Some((2, "Evening rehearsal".to_owned())));
        reader.workspace.tabs = tabs;
        reader.workspace.active = 0;
        reader.showing_workspace_home = true;
        assert_eq!(reader.home_resume_preview(), Some((2, "First".to_owned())));
        reader.workspace.tabs.clear();
        assert_eq!(reader.home_resume_preview(), None);
    }

    #[test]
    fn home_keeps_open_tabs_and_closing_one_does_not_open_another() {
        let tabs = vec![
            document(vec![ScoreEntry::Whole(PathBuf::from("a.pdf"))], false),
            document(vec![ScoreEntry::Whole(PathBuf::from("b.pdf"))], false),
        ];
        let mut reader = Reader {
            workspace: Workspace { tabs: tabs.clone(), active: 1, ..Workspace::default() },
            ..Reader::default()
        };
        let client = RECT { right: 960, bottom: 680, ..RECT::default() };
        let strip = chrome::Strip::new(client, 1.0);
        let layout = Layout {
            client, viewport: RECT { top: strip.rect.bottom, ..client },
            strip: Some(strip), scale: 1.0, dpi: 1.0,
        };
        let close_enabled = |reader: &Reader, menu| {
            reader.chrome_card_for(&layout, menu).unwrap().buttons.iter()
                .find(|button| button.event == Event::CloseDocument).unwrap().enabled
        };
        assert!(close_enabled(&reader, chrome::Menu::File));
        assert!(close_enabled(&reader, chrome::Menu::Documents));
        reader.go_workspace_home(HWND::default());
        assert!(!close_enabled(&reader, chrome::Menu::File));
        assert!(!close_enabled(&reader, chrome::Menu::Documents));
        reader.close_document(HWND::default());
        assert_eq!(reader.home_document_count(), 2);
        assert_eq!(reader.workspace.tabs, tabs);
        reader.close_clean_tab(HWND::default(), 1);
        assert!(reader.showing_workspace_home);
        assert_eq!(reader.home_document_count(), 1);
        assert_eq!(reader.workspace.active, 0);
        reader.close_clean_tab(HWND::default(), 0);
        assert_eq!(reader.home_document_count(), 0);
    }

    #[test]
    fn closing_the_last_resumed_tab_disables_resume_without_clearing_recent_files() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.clone());
        let a = PathBuf::from("a.pdf");
        let b = PathBuf::from("b.pdf");
        let tabs = vec![
            document(vec![ScoreEntry::Whole(a.clone())], false),
            document(vec![ScoreEntry::Whole(b.clone())], false),
        ];
        let saved = data::ResumeWorkspace { tabs: tabs.clone(), active: 0, restore_on_launch: false };
        store.save_workspace(Some(&saved)).unwrap();
        let mut reader = Reader {
            store: Some(store.clone()),
            editing_saved_session: true,
            workspace: Workspace { tabs, previous: Some(saved), ..Workspace::default() },
            ..Reader::default()
        };
        reader.close_clean_tab(HWND::default(), 1);
        assert_eq!(store.resume_workspace().unwrap().unwrap().tabs.len(), 1);
        reader.recent.push(ReadingPosition { path: a, page: 0 });
        reader.close_clean_tab(HWND::default(), 0);
        assert!(store.resume_workspace().unwrap().is_none());
        assert!(reader.workspace.previous.is_none());
        assert_eq!(reader.recent.len(), 1);
    }

    #[test]
    fn a_closed_tab_cannot_reappear_from_an_older_saved_session() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.clone());
        let tab = |name| document(vec![ScoreEntry::Whole(PathBuf::from(name))], false);
        let a = tab("a.pdf");
        let b = tab("b.pdf");
        let c = tab("c.pdf");
        let saved = data::ResumeWorkspace { tabs: vec![a.clone(), b.clone(), c.clone()],
            active: 2, restore_on_launch: true };
        store.save_workspace(Some(&saved)).unwrap();
        let (requests, receive) = mpsc::channel();
        let mut reader = Reader {
            store: Some(store.clone()), requests: Some(requests),
            workspace: Workspace {
                tabs: vec![a.clone(), b.clone(), tab("unsaved-session.pdf")],
                previous: Some(saved), ..Workspace::default()
            },
            ..Reader::default()
        };

        // Both explicit close and the trash reach close_clean_tab after confirmation.
        reader.close_clean_tab(HWND::default(), 1);
        assert_eq!(reader.workspace.tabs, [a.clone(), tab("unsaved-session.pdf")]);
        let previous = store.resume_workspace().unwrap().unwrap();
        assert_eq!(previous.tabs, [a.clone(), c.clone()]);
        assert_eq!(previous.active, 1);
        assert!(previous.restore_on_launch);
        reader.close_clean_tab(HWND::default(), 0);
        assert!(matches!(receive.try_recv(), Ok(Request::Open(_, entries)) if entries[0].path()
            == std::path::Path::new("unsaved-session.pdf")));
        let previous = store.resume_workspace().unwrap().unwrap();
        assert_eq!(previous.tabs, [c.clone()]);
        assert_eq!(previous.active, 0);
        assert_eq!(reader.workspace.tabs, [tab("unsaved-session.pdf")]);
        reader.close_clean_tab(HWND::default(), 0);
        assert_eq!(reader.home_document_count(), 1); // The unrelated older tab stays.

        // Reopening then closing the last saved tab must disable Resume.
        reader.workspace.tabs.push(c);
        reader.close_clean_tab(HWND::default(), 0);
        assert_eq!(reader.home_document_count(), 0);
        assert!(store.resume_workspace().unwrap().is_none());
    }

    #[test]
    fn opening_pdf_into_saved_session_selects_or_appends_without_reloading_other_tabs() {
        let a = PathBuf::from(r"C:\Scores\A.pdf");
        let b = PathBuf::from(r"C:\Scores\B.pdf");
        let mut standalone = document(vec![ScoreEntry::Whole(a.clone())], false);
        standalone.page = 4;
        let mut setlist = document(vec![ScoreEntry::Whole(b.clone())], true);
        setlist.label = Some("Concert".into());
        let session = data::ResumeWorkspace {
            tabs: vec![standalone, setlist], active: 1, restore_on_launch: false,
        };
        let existing = with_opened_pdfs(session.clone(), &[PathBuf::from(r"c:\scores\a.PDF")]);
        assert_eq!((existing.tabs.len(), existing.active, existing.tabs[0].page), (2, 0, 4));
        let added = with_opened_pdfs(session, &[b.clone(), b.clone()]);
        assert_eq!((added.tabs.len(), added.active), (3, 2));
        assert!(added.tabs[1].concert);
        assert!(!added.tabs[2].concert);
        assert_eq!(added.tabs[2].entries[0].path(), b.as_path());
    }

    #[test]
    fn tab_bar_scrolls_without_squeezing_tabs_or_moving_the_menu() {
        let area = RECT { left: 10, right: 410, top: 4, bottom: 38 };
        let wide = TabBar::new(area, |n| n, 2);
        let crowded = TabBar::new(area, |n| n, 8);
        let narrow = TabBar::new(RECT { right: 55, ..area }, |n| n, 8);
        assert_eq!(wide.max_scroll(), 0);
        assert!(crowded.max_scroll() > 0);
        assert_eq!(crowded.step, 116);
        assert_eq!(crowded.bounds(7, crowded.max_scroll()).right, crowded.viewport.right);
        assert_eq!(crowded.menu.unwrap().left, wide.menu.unwrap().left);
        assert_eq!(crowded.destination(crowded.viewport.right - 1, crowded.max_scroll()), 7);
        assert_eq!(narrow.step, 0);
        assert!(narrow.menu.is_some());
        assert!(TabBar::new(area, |n| n, 0).menu.is_none());
    }

    #[test]
    fn moving_tabs_does_not_change_the_active_document() {
        assert_eq!((0..4).map(|i| moved_index(i, 0, 2)).collect::<Vec<_>>(), [2,0,1,3]);
        assert_eq!((0..4).map(|i| moved_index(i, 3, 1)).collect::<Vec<_>>(), [0,2,3,1]);
    }

    #[test]
    fn trash_disc_expands_in_place_and_dragged_tabs_end_light_gray() {
        let target = RECT { left: 30, top: 60, right: 214, bottom: 244 };
        let (closed, opening, open) = (trash_disc(target, 0.0), trash_disc(target, 0.5), trash_disc(target, 1.0));
        let center = |rect: RECT| (rect.left + rect.right, rect.top + rect.bottom);
        assert_eq!(center(closed), center(target));
        assert_eq!(center(open), center(target));
        assert!(closed.left > opening.left && opening.left > open.left);
        assert!(open.left >= target.left && open.right <= target.right);
        assert_eq!(drag_chip_colors(ACCENT, BACKGROUND, true, 0.0), (ACCENT, ACCENT, BACKGROUND));
        assert_eq!(drag_chip_colors(PANEL, ACCENT, false, 0.0), (PANEL, ACCENT, ACCENT));
        assert_eq!(drag_chip_colors(ACCENT, BACKGROUND, true, 1.0).0, TRASH_TAB_GRAY);
        assert_eq!(drag_chip_colors(blend_tab_color(PANEL, ACCENT, 0.15), ACCENT, true, 1.0),
            (TRASH_TAB_GRAY, TRASH_TAB_EDGE, COLORREF(0)));
        assert_eq!(drag_chip_colors(PANEL, ACCENT, false, 1.0), (TRASH_TAB_GRAY, TRASH_TAB_EDGE, COLORREF(0)));
    }

    #[test]
    fn mouse_auxiliary_buttons_close_the_exact_tab_through_the_safe_flow() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw auxiliary tab test"),
            WS_POPUP, 0, 0, 950, 620, None, None, None, None,
        ) }.unwrap();
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
        }
        let _window = HiddenWindow(hwnd);
        let mut reader = Reader::default();
        reader.workspace.tabs = ["a.pdf", "b.pdf", "c.pdf"].into_iter().map(|name|
            document(vec![ScoreEntry::Whole(PathBuf::from(name))], false)).collect();
        reader.workspace.active = 1;
        let layout = Layout::new(hwnd, false);
        let strip = layout.strip.unwrap();
        let center = |r: RECT| POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        let a = center(reader.tab_bar(strip).bounds(0, 0));
        let b = center(reader.tab_bar(strip).bounds(1, 0));
        let lp = |point: POINT| LPARAM(((point.y as u16 as usize) << 16 | point.x as u16 as usize) as isize);
        let mut request = MSG::default();
        let mut posted = || unsafe { PeekMessageW(&mut request, Some(hwnd), drafts::CLOSE, drafts::CLOSE, PM_REMOVE) }
            .as_bool().then_some(request.wParam.0);

        reader.handle(hwnd, WM_MBUTTONDOWN, WPARAM(0), lp(a));
        assert_eq!(posted(), None);
        reader.handle(hwnd, WM_MBUTTONUP, WPARAM(0), lp(b));
        assert_eq!(posted(), None); // Release on another tab cancels.

        reader.handle(hwnd, WM_MBUTTONDOWN, WPARAM(0), lp(a));
        reader.handle(hwnd, WM_MBUTTONUP, WPARAM(0), lp(a));
        assert_eq!(posted(), Some(2));
        assert_eq!(reader.workspace.active, 1);
        assert_eq!(reader.workspace.tabs.len(), 3); // Close remains async, including unsaved edits.

        reader.handle(hwnd, WM_RBUTTONDOWN, WPARAM(0), lp(b));
        reader.handle(hwnd, WM_RBUTTONUP, WPARAM(0), lp(b));
        assert_eq!(reader.chrome_menu, Some(chrome::Menu::TabContext(1)));
        assert!(reader.tab_context_card(&layout, strip, 1).is_some());
        assert_eq!(posted(), None);
        reader.event(hwnd, Event::CloseTab(1));
        assert_eq!(posted(), Some(3));

        reader.handle(hwnd, WM_RBUTTONDOWN, WPARAM(0), lp(a));
        reader.handle(hwnd, WM_RBUTTONUP, WPARAM(0), lp(a));
        reader.workspace.tabs.swap(0, 2);
        assert!(reader.tab_context_card(&layout, strip, 0).is_none());
        reader.event(hwnd, Event::CloseTab(0));
        assert_eq!(posted(), None); // A changed target must not close a different tab.
    }

    #[test]
    fn held_tab_reorders_and_trash_posts_a_close_for_that_tab() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw tab gesture test"),
            WS_POPUP, 0, 0, 950, 620, None, None, None, None,
        ) }.unwrap();
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
        }
        let _window = HiddenWindow(hwnd);
        let mut reader = Reader::default();
        reader.workspace.tabs = ["a.pdf", "b.pdf", "c.pdf"].into_iter().map(|name|
            document(vec![ScoreEntry::Whole(PathBuf::from(name))], false)).collect();
        reader.workspace.active = 1;

        let layout = Layout::new(hwnd, false);
        let strip = layout.strip.unwrap();
        let start = reader.tab_bar(strip).bounds(0, 0);
        let end = reader.tab_bar(strip).bounds(2, 0);
        let center = |r: RECT| POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        assert!(end.right <= reader.tab_bar(strip).viewport.right);
        let id = 19;
        assert!(reader.document_contact(hwnd, WM_POINTERDOWN, id, center(start)));
        reader.workspace.pointer.as_mut().unwrap().started -= TAB_HOLD_TIME;
        reader.document_tab_timer(hwnd);
        assert!(reader.workspace.pointer.is_some_and(|p| p.phase == TabPhase::Drag));
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, id, center(end)));
        assert!(reader.document_contact(hwnd, WM_POINTERUP, id, center(end)));
        assert_eq!(reader.workspace.tabs[2].entries[0].path(), std::path::Path::new("a.pdf"));
        assert_eq!(reader.workspace.active, 0);
        assert_eq!(reader.workspace.tabs[reader.workspace.active].entries[0].path(), std::path::Path::new("b.pdf"));

        assert!(reader.document_contact(hwnd, WM_POINTERDOWN, id, center(end)));
        reader.workspace.pointer.as_mut().unwrap().started -= TAB_HOLD_TIME;
        reader.document_tab_timer(hwnd);
        let zone = Reader::document_drag_target(&layout, strip, false);
        let trash = center(zone);
        let far = POINT { x: zone.right + strip.document_px(4), y: trash.y };
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, id, far));
        for _ in 0..8 { reader.document_tab_timer(hwnd); }
        assert_eq!(reader.workspace.pointer.unwrap().lid, 0.0);
        assert!(!Reader::trash_armed(zone, far));
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, id, trash));
        let preview = reader.document_drag_preview(&layout, strip, reader.workspace.pointer.unwrap());
        assert_eq!(reader.workspace.tabs.len(), 3); // Hover never closes a tab.
        reader.document_tab_timer(hwnd);
        assert!(reader.workspace.pointer.is_some_and(|p| p.lid > 0.0 && p.lid < 1.0));
        for _ in 0..8 { reader.document_tab_timer(hwnd); }
        assert_eq!(reader.workspace.pointer.unwrap().lid, 1.0);
        assert_eq!(reader.document_drag_preview(&layout, strip, reader.workspace.pointer.unwrap()), preview);
        assert!(preview.right > preview.left && preview.bottom <= trash.y);
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, id, far));
        for _ in 0..8 { reader.document_tab_timer(hwnd); }
        assert_eq!(reader.workspace.pointer.unwrap().lid, 0.0);
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, id, trash));
        assert!(reader.document_contact(hwnd, WM_POINTERUP, id, trash));
        assert_eq!(reader.workspace.tabs.len(), 3); // Never bypass the async unsaved-close flow.
        let mut request = MSG::default();
        assert!(unsafe { PeekMessageW(&mut request, Some(hwnd), drafts::CLOSE, drafts::CLOSE, PM_REMOVE) }.as_bool());
        assert_eq!(request.wParam.0, 4); // Exact reordered index, not the active document.

        let zone = Reader::document_drag_target(&layout, strip, false);
        let with_zoom = Reader::document_drag_target(&layout, strip, true);
        let toolbar_top = layout.viewport.bottom - layout.px(64);
        assert!(zone.bottom + layout.px(20) <= toolbar_top);
        assert!(with_zoom.bottom + layout.px(20) <= layout.viewport.bottom - layout.px(138));
        let widened_hit = POINT { x: trash.x + strip.document_px(65), y: trash.y };
        assert!(Reader::trash_armed(zone, widened_hit)); // Well beyond the old 38dp radius.
        assert!(Reader::trash_distance(zone, POINT { x: zone.right - 1, y: zone.top + 1 }) > 1.0);
        let threshold = strip.document_px(7).max(3);
        let start = center(start);
        assert!(reader.document_contact(hwnd, WM_POINTERDOWN, MOUSE, start));
        reader.workspace.pointer.as_mut().unwrap().started -= Duration::from_secs(2);
        reader.document_tab_timer(hwnd);
        assert!(reader.workspace.pointer.is_some_and(|p| p.phase == TabPhase::Hold)); // A stationary mouse never enters drag.
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, MOUSE, POINT { x: start.x + threshold, y: start.y }));
        assert!(reader.workspace.pointer.is_some_and(|p| p.phase == TabPhase::Drag)); // No wait or timer required.
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, MOUSE, widened_hit));
        assert!(reader.document_contact(hwnd, WM_POINTERUP, MOUSE, widened_hit));
        assert!(unsafe { PeekMessageW(&mut request, Some(hwnd), drafts::CLOSE, drafts::CLOSE, PM_REMOVE) }.as_bool());
        assert_eq!(request.wParam.0, 2);

        assert!(reader.document_contact(hwnd, WM_POINTERDOWN, id, start));
        assert!(reader.document_contact(hwnd, WM_POINTERUPDATE, id, POINT { x: start.x - threshold, y: start.y }));
        assert!(reader.workspace.pointer.is_some_and(|p| p.phase == TabPhase::Scroll)); // Same movement remains touch scrolling.
        reader.cancel_document_contact(hwnd, id);
    }

}
