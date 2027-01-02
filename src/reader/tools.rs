use super::*;
use crate::data::Style;
use crate::overlay::{Slider, SliderKind};

impl Reader {
    pub(super) fn commit_settings(&mut self, hwnd: HWND, settings: Settings) -> bool {
        if let Some(store) = &self.store
            && let Err(error) = store.save_settings(&settings)
        {
            self.notify(
                hwnd,
                trf!(
                    "Salvataggio preferenze non riuscito · {error}",
                    "Couldn’t save settings · {error}"
                ),
            );
            return false;
        }
        self.settings = settings;
        true
    }

    fn select_tool(&mut self, tool: Tool) {
        self.tool = tool;
    }

    pub(super) fn command(&mut self, hwnd: HWND, command: Command) {
        match command {
            Command::Tool(tool) => {
                self.select_tool(tool);
                if self.overlay.drawer && self.overlay.sheet == Some(Sheet::Style) {
                    if tool.has_options() {
                        self.drawer_tool = Some(tool);
                    } else {
                        self.close_drawer(hwnd);
                    }
                }
            }
            Command::Settings if self.total > 0 && self.tool.has_options() => {
                self.open_sheet(hwnd, Sheet::Style);
            }
            Command::Settings => {}
            Command::Undo => self.undo_ink(hwnd),
            Command::Redo => self.redo_ink(hwnd),
            Command::Fullscreen => {
                self.close_drawer(hwnd);
                self.toggle_fullscreen(hwnd);
            }
            Command::Open => request_file_picker(hwnd),
            Command::Library => post(hwnd, OPEN_LIBRARY),
            Command::Metronome | Command::Tuner if self.visible.is_none() => return,
            Command::Metronome | Command::Tuner => {
                let slot = usize::from(command == Command::Tuner);
                if !self.overlay.toggle_audio(slot) {
                    self.sound.stop(slot);
                    if slot == 0 {
                        self.tempo_taps.clear();
                    }
                }
                self.close_drawer(hwnd);
            }
            Command::ToolOptions(tool) if self.total > 0 => {
                self.select_tool(tool);
                self.open_sheet(hwnd, Sheet::Style);
            }
            Command::ToolOptions(_) | Command::Shapes | Command::Back => {}
        }
        repaint(hwnd);
    }

    pub(super) fn open_sheet(&mut self, hwnd: HWND, sheet: Sheet) {
        if self.total == 0 && matches!(sheet, Sheet::Page | Sheet::Bookmarks) {
            return;
        }
        self.chrome_menu = None;
        if sheet != Sheet::Bookmarks { self.stop_bookmark_spinner(hwnd); }
        if self.page_grid_open() && sheet != Sheet::Page {
            self.leave_page_grid();
            self.overlay.dismiss_drawer();
        } else if self.overlay.sheet != Some(sheet) && !self.overlay.drawer_closed() {
            self.pending_drawer = Some(sheet);
            self.overlay.close();
            self.animate(hwnd);
            return;
        }
        self.pending_drawer = None;
        self.bookmark_add_menu = false;
        self.drawer_tool = (sheet == Sheet::Style).then_some(self.tool);
        if sheet == Sheet::Page { self.hide_utilities(hwnd); }
        self.overlay.open(sheet);
        if sheet == Sheet::Page { self.start_page_grid(hwnd); }
        if sheet == Sheet::Bookmarks {
            self.load_bookmarks(hwnd);
        }
        self.animate(hwnd);
        repaint(hwnd);
    }

    pub(super) fn close_drawer(&mut self, hwnd: HWND) {
        self.stop_bookmark_spinner(hwnd);
        self.pending_drawer = None;
        self.bookmark_add_menu = false;
        if self.page_grid_open() { self.leave_page_grid(); }
        self.overlay.close();
        self.reveal_utilities(hwnd);
        self.animate(hwnd);
        repaint(hwnd);
    }

    pub(super) fn cancel_overlay(&mut self, hwnd: HWND, id: u32) {
        if self.overlay.grab.is_some_and(|grab| grab.id == id) {
            self.overlay.grab = None;
            self.bookmark_scroll_y = None;
            self.finish_slider(hwnd);
        }
    }

    pub(super) fn hide_utilities(&mut self, hwnd: HWND) {
        let _ = unsafe { KillTimer(Some(hwnd), UTILITIES_TIMER) };
        self.utilities_activity = None;
        if self.overlay.utilities {
            self.overlay.utilities = false;
            self.overlay.zoom_slider = false;
            self.repaint_utilities(hwnd);
            self.animate(hwnd);
        }
    }

    pub(super) fn reveal_utilities(&mut self, hwnd: HWND) {
        if self.visible.is_none() || self.page_grid_open() {
            return;
        }
        self.utilities_activity = Some(Instant::now());
        if !self.overlay.utilities {
            self.overlay.utilities = true;
            self.animate(hwnd);
            self.repaint_utilities(hwnd);
            unsafe {
                SetTimer(
                    Some(hwnd),
                    UTILITIES_TIMER,
                    UTILITIES_IDLE.as_millis() as u32,
                    None,
                )
            };
        }
    }

    pub(super) fn check_utilities_idle(&mut self, hwnd: HWND) {
        let remaining = self.utilities_activity.map_or(Duration::ZERO, |activity| {
            UTILITIES_IDLE.saturating_sub(activity.elapsed())
        });
        if remaining.is_zero() && self.overlay.grab.is_none() {
            self.hide_utilities(hwnd);
        } else {
            let interval = remaining.as_millis().max(200) as u32;
            unsafe { SetTimer(Some(hwnd), UTILITIES_TIMER, interval, None) };
        }
    }

    pub(super) fn repaint_utilities(&self, hwnd: HWND) {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let middle = (layout.viewport.left + layout.viewport.right) / 2;
        repaint_rect(
            hwnd,
            RECT {
                left: (middle - layout.px(336)).max(layout.viewport.left),
                right: (middle + layout.px(336)).min(layout.viewport.right),
                top: (layout.viewport.bottom - layout.px(141)).max(layout.viewport.top),
                bottom: layout.viewport.bottom,
            },
        );
    }

    pub(super) fn overlay_input(&mut self, hwnd: HWND, msg: u32, id: u32, at: POINT) -> bool {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        match msg {
            WM_POINTERDOWN => {
                if let Some(grab) = self.overlay.grab {
                    return grab.id == id;
                }
                let cards = self.cards(&layout);
                let Some(card) = cards.iter().rev().find(|card| (!card.dock || self.overlay.utilities) && card.opacity > 0.04 && inside(card.rect, at)) else {
                    if self.chrome_menu.take().is_some() {
                        // Give the radial menu this same contact, but do not pass it
                        // through to the score (which could leave an accidental mark).
                        if self.page_grid_open() || !self.radial_input(hwnd, msg, id, at) {
                            self.overlay.grab = Some(overlay::Grab::dismiss(id, at));
                        }
                        repaint(hwnd);
                        return true;
                    }
                    if self.bookmark_add_menu {
                        // A click outside the popup dismisses it without marking the score.
                        self.close_bookmark_add_menu(hwnd);
                        self.overlay.grab = Some(overlay::Grab::dismiss(id, at));
                        repaint(hwnd);
                        return true;
                    }
                    return false;
                };
                if self.chrome_menu.is_some()
                    && self.chrome_cards_for(&layout, self.chrome_menu).all(|menu| !inside(menu.rect, at))
                {
                    // The click belongs to the underlying toolbar or panel. Keep its
                    // normal grab so release executes the command without a second click.
                    self.chrome_menu = None;
                    repaint(hwnd);
                }
                if !card.interactive {
                    self.overlay.grab = Some(overlay::Grab::dismiss(id, at));
                    return true;
                }
                let mut grab = card.grab(id, at);
                if let Some(bar) = card.bookmark_bar && inside(bar.track, at) {
                    let offset = bar.grab(at.y);
                    grab = overlay::Grab::dismiss(id, at);
                    grab.bookmark_bar = Some((bar, offset));
                    if !(bar.thumb.top..bar.thumb.bottom).contains(&at.y) {
                        self.set_bookmark_scroll(hwnd, bar.scroll(at.y, offset));
                    }
                } else if let Some(bar) = card.favorite_bar && inside(bar.track, at) {
                    let offset = bar.grab(at.y);
                    grab = overlay::Grab::dismiss(id, at);
                    grab.favorite_bar = Some((bar, offset));
                    if !(bar.thumb.top..bar.thumb.bottom).contains(&at.y) {
                        self.set_favorite_scroll(bar.scroll(at.y, offset));
                    }
                } else if card.favorite_clip.is_some_and(|clip| inside(clip, at)) {
                    grab.favorite_scroll = Some((self.overlay.favorite_scroll, card.scale));
                }

                self.overlay.grab = Some(grab);
                if let Some(slider) = grab.slider {
                    self.slider_original =
                        (slider.kind != SliderKind::Zoom).then_some(self.settings);
                    self.preview_slider(hwnd, slider, at.x);
                }
            }
            WM_POINTERUPDATE if self.overlay.grab.is_some_and(|grab| grab.id == id) => {
                if let Some(grab) = self.overlay.grab {
                    let dy = at.y - grab.origin.y;
                    if let Some((bar, offset)) = grab.bookmark_bar {
                        self.set_bookmark_scroll(hwnd, bar.scroll(at.y, offset));
                    } else if let Some((bar, offset)) = grab.favorite_bar {
                        self.set_favorite_scroll(bar.scroll(at.y, offset));
                    } else if let Some((start, scale)) = grab.favorite_scroll
                        && (dy.abs() >= layout.px(5) || self.bookmark_scroll_y.is_some())
                    {
                        self.set_favorite_scroll(start - dy as f32 / scale);
                        self.bookmark_scroll_y = Some(at.y);
                    }
                    match grab.event {
                        Some(Event::BookmarkSelect(_))
                            if dy.abs() > layout.px(24) || self.bookmark_scroll_y.is_some() =>
                        {
                            let origin = self.bookmark_scroll_y.unwrap_or(grab.origin.y);
                            let step = (origin - at.y) / layout.px(38).max(1);
                            if step != 0 {
                                self.close_bookmark_add_menu(hwnd);
                                self.scroll_bookmarks(hwnd, step);
                                self.bookmark_scroll_y = Some(at.y);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(slider) = self.overlay.grab.and_then(|grab| grab.slider) {
                    self.preview_slider(hwnd, slider, at.x);
                } else {
                    self.overlay.move_to(id, at, layout.viewport);
                    if self.overlay.audio_visible() {
                        self.animate(hwnd);
                    }
                }
            }
            WM_POINTERUP if self.overlay.grab.is_some_and(|grab| grab.id == id) => {
                let grab = self.overlay.grab.take();
                let swiped = self.bookmark_scroll_y.take().is_some();
                if let Some(slider) = grab.and_then(|grab| grab.slider) {
                    self.preview_slider(hwnd, slider, at.x);
                    self.finish_slider(hwnd);
                } else if !swiped
                    && let Some(event) = grab.and_then(|grab| grab.event)
                    && self
                        .cards(&layout)
                        .iter()
                        .rev()
                        .find(|card| inside(card.rect, at))
                        .is_some_and(|card| {
                            card.grab(id, at).event == Some(event)
                        })
                {
                    self.chrome_menu = None;
                    self.event(hwnd, event);
                }
            }
            _ => return false,
        }
        if self.overlay.utilities {
            self.utilities_activity = Some(Instant::now());
        }
        repaint(hwnd);
        true
    }

    pub(super) fn cards(&self, layout: &Layout) -> Vec<overlay::Card> {
        if self.page_grid_open() { return self.chrome_cards_for(layout, self.chrome_menu).collect(); }
        let page_indicator = self.current_score().map_or_else(String::new, |s| {
            format!("{} / {}", s.pdf_page(self.selected) + 1, s.pdf_count)
        });
        let indices = if !self.overlay.drawer_closed() && self.overlay.sheet == Some(Sheet::Bookmarks) {
            self.visible_bookmarks()
        } else {
            Vec::new()
        };
        let selected_bookmark = self.overlay.selected_bookmark
            .and_then(|index| self.bookmarks.as_ref()?.entries.get(index).map(|entry| (index, entry)));
        let selected_visible = selected_bookmark
            .and_then(|(selected, _)| indices.iter().position(|&index| index == selected));
        let (offset, row_count) = if self.bookmark_add_menu {
            let count = overlay::bookmark_menu_rows(layout.viewport, layout.scale);
            (overlay::bookmark_menu_start(indices.len(), self.overlay.bookmark_offset, selected_visible, count), count)
        } else {
            let count = overlay::bookmark_rows(layout.viewport, layout.scale);
            (self.overlay.bookmark_offset.min(indices.len().saturating_sub(count)), count)
        };
        let rows: Vec<_> = self
            .bookmarks
            .as_ref()
            .map(|bookmarks| {
                indices
                    .iter()
                    .copied()
                    .skip(offset)
                    .take(row_count)
                    .map(|index| {
                        let entry = &bookmarks.entries[index];
                        overlay::BookmarkRow {
                            title: &entry.title,
                            detail: entry
                                .page
                                .map_or_else(String::new, |page| page.to_string()),
                            index,
                            depth: entry.depth,
                            branch: bookmarks
                                .entries
                                .get(index + 1)
                                .is_some_and(|next| next.depth > entry.depth),
                            collapsed: self.collapsed_bookmarks.contains(&index),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let chrome = self.chrome_card(layout);
        let drawer_tool = self.drawer_tool.unwrap_or(self.tool);
        let mut cards = self.overlay.cards(
            layout.viewport,
            layout.scale,
            &overlay::Model {
                fullscreen: self.fullscreen.is_some(),
                popup: chrome.as_ref().map(|card| card.rect).or_else(|| self.chrome_visual.and_then(|menu| self.chrome_card_for(layout, menu)).map(|card| card.rect)),
                zoom: self.view.zoom(),
                tap: self.settings.tap_turn,
                language: self.settings.language,
                startup_behavior: self.settings.startup_behavior,
                page_loaded: self.reader_chrome_visible(),
                page_indicator,
                undo: self.can_undo(),
                redo: self.can_redo(),
                can_turn: [self.selected > 0, self.selected + 1 < self.total],
                concert_navigation: self.concert.then(|| {
                    [self.score_destination(-1).is_some(), self.score_destination(1).is_some()]
                }),
                can_add_bookmark: self.bookmark_loading.is_none() && self.bookmarks.is_some() && !self.original_export,
                bpm: self.settings.bpm,
                beats: self.settings.beats,
                tuning_hz: self.settings.tuning_hz,
                compact_pitch: &self.sound.compact_pitch,
                running: [self.sound.running(0), self.sound.running(1)],
                audio_status: [self.sound.status(0), self.sound.status(1)],
                pitch: self.sound.pitch,
                pulse: self.sound.pulse(),
                tool: drawer_tool,
                style: drawer_tool.style(&self.settings),
                favorites: drawer_tool.favorite_group().map(|tool| self.favorites.styles(tool)),
                bookmarks: &rows,
                bookmark_visible_count: indices.len(),
                bookmark_offset: offset,
                bookmark_row_count: row_count,
                selected_bookmark: selected_bookmark.map(|(index, _)| index),
                selected_bookmark_title: selected_bookmark.map(|(_, entry)| entry.title.as_str()),
                bookmark_status: &self.bookmark_status,
                bookmark_loading: self.bookmark_loading.is_some(),
                bookmark_add_menu: self.bookmark_add_menu,
                can_add_bookmark_child: !self.original_export && self.overlay.selected_bookmark
                    .and_then(|index| self.bookmarks.as_ref()?.entries.get(index))
                    .is_some_and(|entry| entry.depth < 127),
            },
        );
        // The dock remains visible during a switch, but its old-page targets don't act.
        if self.visible.is_none() {
            for card in &mut cards {
                if card.dock { card.interactive = false; }
            }
        }
        // Defer the notice while another menu or drawer is active. The notice
        // is the foremost card otherwise, so floating controls cannot obscure its text.
        cards.extend(self.chrome_cards_for(layout, self.chrome_menu));
        if self.store_update_available
            && !self.performing()
            && self.overlay.drawer_closed()
            && self.chrome_menu.is_none()
            && self.chrome_visual.is_none()
            && let Some(banner) = overlay::Card::store_update(layout.viewport, layout.scale)
        {
            cards.push(banner);
        }
        cards
    }

    pub(super) fn event(&mut self, hwnd: HWND, event: Event) {
        match event {
            Event::Command(command) => self.command(hwnd, command),
            Event::Sheet(sheet) => self.open_sheet(hwnd, sheet),
            Event::OrganizePages => self.start_organizer(hwnd),
            Event::Annotations => {
                self.chrome_menu = Some(chrome::Menu::Annotations);
                repaint(hwnd);
            },
            Event::SavePdf(copy) => {
                let _ = unsafe { PostMessageW(Some(hwnd), annotations::SAVE, WPARAM(usize::from(copy)), LPARAM(0)) };
            }
            Event::ToggleAnnotations => self.toggle_annotations(hwnd),
            Event::FlattenAnnotations => post(hwnd, annotations::FLATTEN),
            Event::DeleteAnnotations => post(hwnd, annotations::DELETE),
            Event::CloseDrawer => self.close_drawer(hwnd),
            Event::SelectDocument(index) => self.select_document(hwnd, index),
            Event::DocumentMenuStep(offset) => {
                self.workspace.menu_start = self.workspace.menu_start.saturating_add_signed(offset);
                self.chrome_menu = Some(chrome::Menu::Documents);
            }
            Event::ResetZoom => {
                self.overlay.zoom_slider = false;
                self.close_drawer(hwnd);
                self.reset_view(hwnd);
            }
            Event::ToggleZoom => self.overlay.zoom_slider = !self.overlay.zoom_slider,
            Event::ZoomStep(step) => self.zoom_step(hwnd, step),
            Event::Turn(step) => self.turn(hwnd, step),
            Event::ScoreTurn(step) => {
                if let Some(page) = self.score_destination(step) {
                    self.go_to(hwnd, page);
                }
            }
            Event::UserManual => {
                let result = unsafe {
                    windows::Win32::UI::Shell::ShellExecuteW(
                        Some(hwnd),
                        w!("open"),
                        w!("https://github.com/emanuelecampilongo/scoredraw/blob/main/docs/user-guide/README.md"),
                        None,
                        None,
                        SW_SHOWNORMAL,
                    )
                };
                if result.0 as isize <= 32 {
                    self.notify(hwnd, trf!("Impossibile aprire il manuale utente.", "Couldn't open the user manual."));
                }
            }
            Event::About => post(hwnd, SHOW_ABOUT),
            Event::DeleteShape => self.delete_shape(hwnd),
            Event::ToggleTap => {
                let settings = Settings {
                    tap_turn: !self.settings.tap_turn,
                    ..self.settings
                };
                self.commit_settings(hwnd, settings);
            }
            Event::StartupBehavior(startup_behavior) => {
                if startup_behavior != self.settings.startup_behavior {
                    self.commit_settings(hwnd, Settings { startup_behavior, ..self.settings });
                }
            }
            Event::Language(language) => {
                if self.settings.language != language {
                    let settings = Settings {
                        language,
                        ..self.settings
                    };
                    if self.commit_settings(hwnd, settings) {
                        crate::language::apply(language);
                    }
                }
            }
            Event::BookmarkSelect(index) => {
                self.overlay.selected_bookmark = Some(index);
                self.close_bookmark_add_menu(hwnd);
                self.go_to_bookmark(hwnd);
            }
            Event::BookmarkAddMenu => {
                if self.bookmark_add_menu {
                    self.close_bookmark_add_menu(hwnd);
                } else if self.bookmark_loading.is_none() && self.bookmarks.is_some() && !self.original_export {
                    // Reveal an existing selected child if its parent was collapsed,
                    // while keeping unrelated branches in their previous state.
                    if let Some((index, bookmarks)) = self.overlay.selected_bookmark.zip(self.bookmarks.as_ref())
                        && let Some(entry) = bookmarks.entries.get(index)
                    {
                        let mut depth = entry.depth;
                        for (parent, entry) in bookmarks.entries[..index].iter().enumerate().rev() {
                            if entry.depth < depth {
                                self.collapsed_bookmarks.remove(&parent);
                                depth = entry.depth;
                                if depth == 0 { break; }
                            }
                        }
                    }
                    self.bookmark_add_menu = true;
                }
            }
            Event::BookmarkAdd(_) | Event::BookmarkEdit(_) => {
                self.close_bookmark_add_menu(hwnd);
                self.bookmark_edit = Some(event);
                post(hwnd, EDIT_BOOKMARK);
            }
            Event::BookmarkDelete(index) => {
                self.close_bookmark_add_menu(hwnd);
                if let Some(mut bookmarks) = self.bookmarks.clone()
                    && index < bookmarks.entries.len()
                {
                    bookmarks.remove(index);
                    self.save_bookmark_structure(hwnd, bookmarks, None);
                }
            }
            Event::BookmarkCollapse(index) => {
                self.close_bookmark_add_menu(hwnd);
                if !self.collapsed_bookmarks.remove(&index) {
                    self.collapsed_bookmarks.insert(index);
                }
                self.scroll_bookmarks(hwnd, 0);
            }
            Event::Finalize => post(hwnd, EXPORT_PDF),
            Event::DefaultPdf => {
                let _ = unsafe { PostMessageW(Some(hwnd), DEFAULT_PDF, WPARAM(1), LPARAM(0)) };
            }
            Event::DesktopShortcut => match shortcut::create() {
                Ok(path) => self.notify(hwnd, trf!(
                    "Collegamento sul desktop · {}", "Desktop shortcut · {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )),
                Err(error) => self.notify(hwnd, trf!(
                    "Impossibile creare il collegamento · {error}",
                    "Couldn’t create the shortcut · {error}"
                )),
            },
            Event::OpenStore => drafts::CloseTarget::StoreUpdate.post(hwnd),
            Event::DismissStoreUpdate => self.store_update_available = false,
            Event::AddFavorite => self.save_favorite(hwnd, None),
            Event::DeleteFavorite(index) => self.save_favorite(hwnd, Some(index)),
            Event::LoadFavorite(index) => {
                if let Some(group) = self.tool.favorite_group()
                    && let Some(&style) = self.favorites.styles(group).get(index)
                {
                    let mut settings = self.settings;
                    if let Some(current) = Self::style_mut(&mut settings, self.tool) {
                        *current = style;
                        self.commit_settings(hwnd, settings);
                    }
                }
            }
            Event::ShowHome => self.go_workspace_home(hwnd),
            Event::CloseDocument => self.close_document(hwnd),
            Event::CloseTab(index) => self.close_context_tab(hwnd, index),
            Event::CustomColor => post(hwnd, OPEN_PREFERENCES),
            Event::Feedback => post(hwnd, SHOW_FEEDBACK),
            Event::AudioToggle(slot) => {
                self.sound.toggle(slot, self.settings);
                unsafe { SetTimer(Some(hwnd), AUDIO_TIMER, 33, None) };
            }
            Event::AudioClose(slot) => {
                self.overlay.close_audio(slot);
                self.sound.stop(slot);
                self.animate(hwnd);
                if slot == 0 {
                    self.tempo_taps.clear();
                }
            }
            Event::AudioCompact(slot) => {
                self.overlay.toggle_compact(slot);
                self.animate(hwnd);
            }
            Event::TapTempo => self.tap_tempo(hwnd, Instant::now()),
            Event::EditTuning => post(hwnd, EDIT_TUNING),
            Event::Bpm(delta) => {
                self.tempo_taps.clear();
                self.adjust_tempo(
                    hwnd,
                    self.settings
                        .bpm
                        .saturating_add_signed(delta)
                        .clamp(30, 300),
                    self.settings.beats,
                );
            }
            Event::Beats(delta) => {
                self.adjust_tempo(
                    hwnd,
                    self.settings.bpm,
                    self.settings
                        .beats
                        .saturating_add_signed(delta)
                        .clamp(1, 12),
                );
            }
            Event::Color(_) | Event::Width(_) | Event::Opacity(_) => self.update_style(hwnd, event),
            Event::Advanced => post(hwnd, OPEN_SETTINGS),
        }
        repaint(hwnd);
    }

    fn set_favorite_scroll(&mut self, scroll: f32) {
        let count = self.tool.favorite_group().map_or(0, |tool| self.favorites.styles(tool).len());
        self.overlay.favorite_scroll = scroll.clamp(0.0, overlay::favorite_max_scroll(count));
    }

    pub(super) fn favorite_wheel(&mut self, hwnd: HWND, point: POINT, delta: i32) -> bool {
        if !self.overlay.drawer || self.overlay.sheet != Some(Sheet::Style) {
            return false;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        if !self.cards(&layout).iter().any(|card| card.favorite_clip.is_some_and(|clip| inside(clip, point))) {
            return false;
        }
        self.set_favorite_scroll(self.overlay.favorite_scroll - delta as f32 * 0.42);
        repaint(hwnd);
        true
    }

    fn save_favorite(&mut self, hwnd: HWND, delete: Option<usize>) {
        let Some(group) = self.tool.favorite_group() else { return };
        let mut favorites = self.favorites.clone();
        let styles = favorites.styles_mut(group);
        if let Some(index) = delete {
            if index >= styles.len() { return }
            styles.remove(index);
        } else {
            styles.push(self.tool.style(&self.settings));
        }
        let last = overlay::favorite_max_scroll(styles.len());
        if let Some(store) = &self.store
            && let Err(error) = store.save_favorites(&favorites)
        {
            self.notify(hwnd, trf!("Impossibile salvare i preferiti · {error}", "Could not save favorites · {error}"));
            return;
        }
        self.favorites = favorites;
        self.overlay.favorite_scroll = if delete.is_some() {
            self.overlay.favorite_scroll.min(last)
        } else {
            last
        };
    }

    fn tap_tempo(&mut self, hwnd: HWND, now: Instant) {
        if let Some(last) = self.tempo_taps.back() {
            let gap = now.duration_since(*last);
            if gap < Duration::from_millis(180) {
                return;
            }
            if gap > Duration::from_secs(2) {
                self.tempo_taps.clear();
            }
        }
        self.tempo_taps.push_back(now);
        if self.tempo_taps.len() > 5 {
            self.tempo_taps.pop_front();
        }
        if let Some(first) = self.tempo_taps.front()
            && self.tempo_taps.len() > 1
        {
            let bpm = (60.0 * (self.tempo_taps.len() - 1) as f64 / now.duration_since(*first).as_secs_f64())
                .round() as u16;
            let bpm = bpm.clamp(30, 300);
            if bpm != self.settings.bpm {
                self.adjust_tempo(hwnd, bpm, self.settings.beats);
            }
        }
    }

    fn adjust_tempo(&mut self, hwnd: HWND, bpm: u16, beats: u8) {
        let settings = Settings {
            bpm,
            beats,
            ..self.settings
        };
        if self.commit_settings(hwnd, settings) && self.sound.running(0) {
            self.sound.refresh_tempo(settings);
        }
    }

    fn update_style(&mut self, hwnd: HWND, event: Event) {
        let mut settings = self.settings;
        let Some(style) = Self::style_mut(&mut settings, self.tool) else {
            return;
        };
        match event {
            Event::Color(color) => style.color = color,
            Event::Width(delta) => {
                style.width = (style.width + delta as f32 * 0.0005).clamp(0.0005, 0.06)
            }
            Event::Opacity(delta) => {
                style.opacity = (i32::from(style.opacity) + delta * 13).clamp(0, 255) as u8
            }
            _ => return,
        }
        self.commit_settings(hwnd, settings);
    }

    fn style_mut(settings: &mut Settings, tool: Tool) -> Option<&mut Style> {
        match tool {
            Tool::Pen => Some(&mut settings.pen),
            Tool::Highlighter => Some(&mut settings.highlighter),
            Tool::Staff => Some(&mut settings.staff),
            Tool::Rectangle => Some(&mut settings.rectangle),
            _ => None,
        }
    }

    fn preview_slider(&mut self, hwnd: HWND, slider: Slider, x: i32) {
        let ratio = slider.position(x);
        match slider.kind {
            SliderKind::Zoom => self.zoom_to(hwnd, 1.0 + (300.0 * ratio).round() / 100.0),
            SliderKind::Width | SliderKind::Opacity => {
                if let Some(style) = Self::style_mut(&mut self.settings, self.tool) {
                    if slider.kind == SliderKind::Width {
                        style.width = overlay::width_from_ratio(ratio);
                    } else {
                        style.opacity = (255.0 * ratio).round() as u8;
                    }
                }
            }
            SliderKind::Bpm | SliderKind::Beats => {
                if slider.kind == SliderKind::Bpm {
                    self.tempo_taps.clear();
                    self.settings.bpm = (30.0 + 270.0 * ratio).round() as u16;
                } else {
                    self.settings.beats = (1.0 + 11.0 * ratio).round() as u8;
                }
                if self.sound.running(0) {
                    self.sound.refresh_tempo(self.settings);
                }
            }
        }
    }

    fn finish_slider(&mut self, hwnd: HWND) {
        if let Some(original) = self.slider_original.take() {
            let edited = std::mem::replace(&mut self.settings, original);
            self.commit_settings(hwnd, edited);
            if self.sound.running(0) {
                self.sound.refresh_tempo(self.settings);
            }
        }
    }

    fn zoom_to(&mut self, hwnd: HWND, level: f32) {
        let viewport = Layout::new(hwnd, self.fullscreen.is_some()).viewport;
        let center = viewport_center(viewport);
        self.transform_view(hwnd, center, center, level / self.view.zoom());
    }

    pub(super) fn current_score(&self) -> Option<&ScoreInfo> {
        self.scores.iter().rev().find(|score| {
            self.selected >= score.first_page && self.selected - score.first_page < score.count
        })
    }

    pub(super) fn score_destination(&self, step: i32) -> Option<u32> {
        if !self.concert { return None; }
        let current = self.scores.iter().rposition(|score| score.first_page <= self.selected)?;
        let next = current.checked_add_signed(step as isize)?;
        self.scores.get(next).map(|score| score.first_page)
    }

    fn go_to_bookmark(&mut self, hwnd: HWND) {
        let Some(entry) = self
            .overlay
            .selected_bookmark
            .and_then(|index| self.bookmarks.as_ref()?.entries.get(index))
        else {
            return;
        };
        let Some(score) = self.current_score() else {
            return;
        };
        if let Some(page) = entry.page.and_then(|page| score.index(page.checked_sub(1)?)) {
            self.go_to(hwnd, page);
        } else {
            self.notify(
                hwnd,
                tr!(
                    "Questo segnalibro non ha una destinazione interna.",
                    "This bookmark doesn’t point to a page in this PDF."
                )
                .into(),
            );
        }
    }

    fn bookmark_spinner_visible(&self) -> bool {
        self.bookmark_loading.is_some() && self.overlay.drawer && self.overlay.sheet == Some(Sheet::Bookmarks)
    }

    fn sync_bookmark_spinner(&mut self, hwnd: HWND) {
        if self.bookmark_spinner_visible() {
            if self.bookmark_loading_since.is_none() &&
                unsafe { SetTimer(Some(hwnd), BOOKMARK_LOADING_TIMER, 85, None) } != 0
            {
                self.bookmark_loading_since = Some(Instant::now());
            }
        } else {
            self.stop_bookmark_spinner(hwnd);
        }
    }

    fn stop_bookmark_spinner(&mut self, hwnd: HWND) {
        if self.bookmark_loading_since.take().is_some() {
            let _ = unsafe { KillTimer(Some(hwnd), BOOKMARK_LOADING_TIMER) };
        }
    }

    pub(super) fn tick_bookmark_loading(&mut self, hwnd: HWND) {
        if !self.bookmark_spinner_visible() {
            self.stop_bookmark_spinner(hwnd);
            return;
        }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        for rect in self.cards(&layout).iter().filter_map(|card| card.bookmark_spinner) {
            if let Some(bounds) = intersect(rect, layout.viewport) {
                repaint_rect(hwnd, bounds);
            }
        }
    }

    pub(super) fn reset_bookmark_state(&mut self, hwnd: HWND) {
        // Drop the receiver before changing the source or starting another worker.
        // Old notifications are harmless: only the current receiver can supply a result.
        self.bookmark_loading = None;
        self.stop_bookmark_spinner(hwnd);
        self.bookmark_source = None;
        self.bookmarks = None;
        self.bookmark_add_menu = false;
        self.collapsed_bookmarks.clear();
        self.overlay.selected_bookmark = None;
        self.overlay.bookmark_offset = 0;
        self.bookmark_wheel_delta = 0;
        self.bookmark_status.clear();
    }

    pub(super) fn sync_bookmarks_for_score(&mut self, hwnd: HWND) {
        if self.overlay.drawer && self.overlay.sheet == Some(Sheet::Bookmarks)
            || self.current_score().is_some_and(|score| score.source.is_none())
        {
            self.load_bookmarks(hwnd);
        } else if self.bookmark_source.as_ref() != self.current_score().and_then(|score| score.source.as_ref()) {
            self.reset_bookmark_state(hwnd);
        }
    }

    pub(super) fn load_bookmarks(&mut self, hwnd: HWND) {
        let Some(source) = self.current_score().and_then(|score| score.source.clone()) else {
            self.reset_bookmark_state(hwnd);
            self.bookmark_status = tr!("Nessun PDF per questo segnaposto.", "No PDF for this placeholder.").into();
            return;
        };
        if self.bookmark_source.as_ref() == Some(&source) {
            // A hidden drawer keeps its useful in-flight read but no animation timer.
            self.sync_bookmark_spinner(hwnd);
            return;
        }
        self.reset_bookmark_state(hwnd);
        let Some(store) = self.store.clone() else {
            self.bookmark_status = tr!("Segnalibri non disponibili", "Bookmarks unavailable").into();
            return;
        };
        self.bookmark_source = Some(source.clone());
        self.bookmark_status = tr!("Lettura dei segnalibri\u{2026}", "Reading bookmarks\u{2026}").into();
        match background(hwnd, "leggi-segnalibri", move || {
            Bookmarks::read(&source, &store).map_err(|error| error.to_string())
        }) {
            Ok(rx) => {
                self.bookmark_loading = Some(rx);
                self.sync_bookmark_spinner(hwnd);
            }
            Err(error) => {
                self.bookmark_source = None;
                self.bookmark_status = error.to_string();
            }
        }
    }

    fn visible_bookmarks(&self) -> Vec<usize> {
        let mut visible = Vec::new();
        let mut collapsed: Option<usize> = None;
        if let Some(bookmarks) = &self.bookmarks {
            for (index, item) in bookmarks.entries.iter().enumerate() {
                if collapsed.is_some_and(|depth| item.depth > depth) {
                    continue;
                }
                visible.push(index);
                collapsed = self
                    .collapsed_bookmarks
                    .contains(&index)
                    .then_some(item.depth);
            }
        }
        visible
    }

    fn close_bookmark_add_menu(&mut self, hwnd: HWND) {
        if !self.bookmark_add_menu { return; }
        self.bookmark_add_menu = false;
        let visible = self.visible_bookmarks();
        let selection = self.overlay.selected_bookmark
            .and_then(|selected| visible.iter().position(|&index| index == selected));
        self.overlay.bookmark_offset = overlay::bookmark_menu_start(
            visible.len(), self.overlay.bookmark_offset, selection, self.bookmark_capacity(hwnd));
    }

    fn bookmark_capacity(&self, hwnd: HWND) -> usize {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        overlay::bookmark_rows(layout.viewport, layout.scale)
    }

    fn set_bookmark_scroll(&mut self, hwnd: HWND, scroll: f32) {
        let max = self.visible_bookmarks().len().saturating_sub(self.bookmark_capacity(hwnd));
        self.overlay.bookmark_offset = ((scroll / overlay::BOOKMARK_ROW_STEP as f32).round().max(0.0) as usize).min(max);
    }

    fn scroll_bookmarks(&mut self, hwnd: HWND, step: i32) {
        let max = self.visible_bookmarks().len().saturating_sub(self.bookmark_capacity(hwnd));
        self.overlay.bookmark_offset = self.overlay.bookmark_offset.min(max)
            .saturating_add_signed(step as isize).min(max);
    }

    pub(super) fn bookmark_wheel(&mut self, hwnd: HWND, point: POINT, delta: i32) -> bool {
        if self.overlay.drawer && self.overlay.sheet == Some(Sheet::Bookmarks)
            && self.cards(&Layout::new(hwnd, self.fullscreen.is_some()))
                .iter().any(|card| (card.drawer || card.buttons.iter().any(|button| matches!(button.event, Event::BookmarkAdd(_)))) && inside(card.rect, point))
        {
            self.bookmark_wheel_delta += delta;
            let step = self.bookmark_wheel_delta / 60;
            self.bookmark_wheel_delta %= 60;
            if step != 0 {
                self.close_bookmark_add_menu(hwnd);
                self.scroll_bookmarks(hwnd, -step);
                repaint(hwnd);
            }
            return true;
        }
        false
    }

    fn save_bookmark_structure(&mut self, hwnd: HWND, bookmarks: Bookmarks, next: Option<usize>) {
        if self.save_bookmarks(hwnd, bookmarks) {
            self.collapsed_bookmarks.clear();
            self.overlay.selected_bookmark = next;
            self.scroll_bookmarks(hwnd, 0);
            if let Some(index) = next {
                let rows = self.bookmark_capacity(hwnd);
                self.overlay.bookmark_offset = overlay::bookmark_menu_start(
                    self.visible_bookmarks().len(), self.overlay.bookmark_offset, Some(index), rows);
            }
        }
    }

    fn save_bookmarks(&mut self, hwnd: HWND, bookmarks: Bookmarks) -> bool {
        if self.current_score().is_some_and(|score| score.source.is_none()) { return false; }
        if self.original_export {
            self.notify(
                hwnd,
                tr!(
                    "Attendi che ScoreDraw finisca di aggiornare il PDF.",
                    "Wait for ScoreDraw to finish updating the PDF."
                )
                .into(),
            );
            return false;
        }
        if self.bookmarks.as_ref() == Some(&bookmarks) { return true; }
        let Some((store, source)) = self.store.as_ref().zip(self.bookmark_source.clone()) else {
            return false;
        };
        let current = self.current_score().filter(|score| score.source.as_ref() == Some(&source));
        let valid = current.and_then(|score| score.retained.as_ref())
            .map_or_else(|| source.open_checked().map(drop), |held| held.verify());
        match valid.and_then(|_| crate::data::write_json(&store.bookmarks_path(&source), &bookmarks)) {
            Ok(()) => {
                self.bookmark_status = trf!(
                    "{} · bozza salvata",
                    "{} · draft saved",
                    bookmark_count(bookmarks.entries.len())
                );
                self.bookmarks = Some(bookmarks);
                self.mark_document_dirty(hwnd, source);
                true
            }
            Err(error) => {
                self.notify(
                    hwnd,
                    trf!(
                        "Salvataggio segnalibri non riuscito · {error}",
                        "Couldn’t save bookmarks · {error}"
                    ),
                );
                false
            }
        }
    }

    fn poll_bookmark_result(&mut self, hwnd: HWND) {
        if self.bookmark_loading.is_some()
            && self.bookmark_source.as_ref() != self.current_score().and_then(|score| score.source.as_ref())
        {
            self.reset_bookmark_state(hwnd);
            return;
        }
        if let Some(rx) = &self.bookmark_loading
            && let Some(result) = try_result(rx)
        {
            self.bookmark_loading = None;
            self.stop_bookmark_spinner(hwnd);
            match result {
                Ok(bookmarks) => {
                    self.bookmark_status = bookmark_count(bookmarks.entries.len());
                    self.bookmarks = Some(bookmarks);
                }
                Err(error) => {
                    self.bookmark_source = None;
                    self.bookmarks = None;
                    self.bookmark_status = trf!(
                        "Segnalibri non disponibili \u{00b7} {error}",
                        "Bookmarks unavailable \u{00b7} {error}"
                    );
                }
            }
        }
    }

    pub(super) fn pdf_edit_result(&mut self, hwnd: HWND) {
        self.poll_bookmark_result(hwnd);
        if let Some(rx) = &self.exporting
            && let Some(result) = try_result(rx)
        {
            self.exporting = None;
            self.original_export = false;
            match result {
                Ok(result) => {
                    let close = self.close_after_export.filter(|_| result.failed.is_empty());
                    if result.target.is_original() {
                        for path in &result.written { self.cleared_draft(path); }
                        self.forget_published_pdfs(&result.written);
                    }
                    if result.target.is_original()
                        && close.is_none()
                        && self
                            .scores
                            .iter()
                            .any(|score| score.source.as_ref().is_some_and(|source| result.written.contains(&source.path)))
                    {
                        let files = self
                            .scores
                            .iter()
                            .map(|score| score.entry.clone())
                            .collect();
                        self.reload_entries(hwnd, files, self.selected);
                    }
                    if !result.failed.is_empty() {
                        self.export_report = Some(result.failure_report());
                        post(hwnd, SHOW_EXPORT_REPORT);
                    } else if let Some(target) = close {
                        target.post(hwnd);
                    } else {
                        self.notify(hwnd, result.success_message());
                    }
                }
                Err(error) => {
                    self.export_report = Some(trf!(
                        "Incorporazione non riuscita: {error}",
                        "Couldn't update the PDF: {error}"
                    ));
                    post(hwnd, SHOW_EXPORT_REPORT);
                }
            }
            self.close_after_export = None;
        }
        repaint(hwnd);
    }

    pub(super) fn notify(&mut self, hwnd: HWND, message: String) {
        let now = Instant::now();
        if let Some(toast) = self.toast.as_mut().filter(|toast| toast.opacity(now) > 0) {
            if toast.interrupted.is_none() {
                toast.interrupted = Some((now, toast.opacity(now)));
            }
            toast.queued = Some(message);
        } else {
            self.toast = Some(Toast::new(message, now));
        }
        let _ = unsafe { SetTimer(Some(hwnd), TOAST_TIMER, 16, None) };
        self.repaint_toast(hwnd);
    }

    pub(super) fn tick_toast(&mut self, hwnd: HWND) {
        let now = Instant::now();
        let mut next = None;
        if let Some(toast) = self.toast.as_mut() {
            if let Some(delay) = toast.next_tick(now) {
                let _ = unsafe { SetTimer(Some(hwnd), TOAST_TIMER, delay, None) };
                self.repaint_toast(hwnd);
                return;
            }
            next = toast.queued.take().map(|message| Toast::new(message, now));
        }
        self.toast = next;
        if self.toast.is_some() {
            let _ = unsafe { SetTimer(Some(hwnd), TOAST_TIMER, 16, None) };
        } else {
            let _ = unsafe { KillTimer(Some(hwnd), TOAST_TIMER) };
        }
        self.repaint_toast(hwnd);
    }

    fn repaint_toast(&self, hwnd: HWND) {
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        let v = layout.viewport;
        let bottom = v.bottom - layout.px(148);
        let half_width = layout.px(262);
        let mid = v.left + (v.right - v.left) / 2;
        repaint_rect(hwnd, RECT { left: v.left.max(mid - half_width), right: v.right.min(mid + half_width),
            top: v.top.max(bottom - layout.px(124)), bottom: bottom + 1 });
    }

    pub(super) fn repaint_audio(&self, hwnd: HWND, layout: &Layout) {
        if self.overlay.audio_visible() {
            for card in self
                .cards(layout)
                .into_iter()
                .filter(|card| card.floating.is_some())
            {
                repaint_rect(hwnd, card.rect);
            }
        }
    }

    pub(super) fn hover_overlays(&mut self, hwnd: HWND, point: Option<POINT>) {
        let previous = std::mem::replace(&mut self.overlay_hover, point);
        if previous == point { return; }
        let layout = Layout::new(hwnd, self.fullscreen.is_some());
        for card in self.cards(&layout) {
            let button = |at| card.grab(MOUSE, at).event;
            if previous.and_then(button) != point.and_then(button) {
                repaint_rect(hwnd, card.rect);
            }
        }
    }

    pub(super) fn draw_overlays(&self, dc: HDC, layout: &Layout, damage: RECT) {
        let mut cards = self.cards(layout);
        if self.chrome_menu.is_none() { cards.extend(self.chrome_cards_for(layout, self.chrome_visual)); }
        for card in cards {
            let damage = if card.drawer {
                let Some(clip) = intersect(layout.viewport, damage) else { continue };
                clip
            } else { damage };
            let Some(affected) = intersect(card.rect, damage) else { continue };
            if card.opacity <= 0.0 {
                continue;
            }
            with_clip(dc, affected, || {
            let w = affected.right - affected.left;
            let h = affected.bottom - affected.top;
            let native = canvas::native::current(dc).filter(|_| card.opacity < 1.0);
            if let Some(context) = &native {
                context.push_opacity(affected, card.opacity);
            }
            let mut scratch = self.blend_buffer.borrow_mut();
            let background = if card.opacity < 1.0 && native.is_none() {
                if scratch.as_ref().is_none_or(|surface| surface.width < w || surface.height < h) {
                    let (width, height) = scratch.as_ref().map_or((w, h), |surface| {
                        (w.max(surface.width), h.max(surface.height))
                    });
                    *scratch = Surface::new(dc, width, height);
                }
                scratch.as_ref().inspect(|surface| {
                    unsafe {
                        let _ = BitBlt(surface.dc, 0, 0, w, h, Some(dc), affected.left, affected.top, SRCCOPY);
                    }
                })
            } else { None };
            let px = |n: f32| (n * card.scale).round() as i32;
            rounded(dc, card.rect, PANEL, px(28.0));
            if let Some(spinner) = card.bookmark_spinner
                && intersect(spinner, affected).is_some()
            {
                let elapsed = self.bookmark_loading_since.map_or(Duration::ZERO, |start| start.elapsed());
                browse::draw_grid_loading(dc, spinner, ACCENT, elapsed);
            }
            if let Some(section) = card.section {
                rounded(dc, section, BACKGROUND, px(20.0));
            }
            for separator in card.separators {
                rounded(dc, separator, MENU_BORDER, px(2.0));
            }
            for control in card.buttons {
                if intersect(control.rect, affected).is_none() {
                    continue;
                }
                let clip = if control.event.is_favorite_row() {
                    card.favorite_clip.unwrap_or(card.rect)
                } else {
                    card.rect
                };
                let hot = control.enabled && self.overlay_hover.is_some_and(|at| inside(clip, at) && inside(control.rect, at));
                with_clip(dc, clip, || {
                if matches!(control.event, Event::BookmarkSelect(_)) {
                    if hot || control.active {
                        rounded(dc, control.rect, if control.active { blend_color(PANEL, ACCENT, if hot { 28 } else { 17 }) } else { SURFACE }, px(8.0));
                    }
                    if control.active {
                        // A slim selection marker matches the page navigator and the setlist.
                        rounded(dc, RECT { left: control.rect.left + px(3.0), right: control.rect.left + px(6.0),
                            top: control.rect.top + px(7.0), bottom: control.rect.bottom - px(7.0) },
                            ACCENT, px(3.0));
                    }
                    text_left(dc, RECT { left: control.rect.left + px(11.0), right: control.rect.right - px(45.0), ..control.rect },
                        &control.text, if control.active { ACCENT } else { TEXT }, px(14.0));
                } else if matches!(control.event, Event::BookmarkAdd(_)) {
                    if control.enabled {
                        rounded(dc, control.rect, if hot { blend_color(SURFACE, ACCENT, 15) } else { SURFACE }, px(10.0));
                    }
                    text_left(dc, RECT { left: control.rect.left + px(11.0), right: control.rect.right - px(8.0), ..control.rect },
                        &control.text, if control.enabled { TEXT } else { DISABLED_TEXT }, px(14.0));
                } else if matches!(control.event, Event::BookmarkCollapse(_)) {
                    if let Some(icon) = control.icon {
                        icons::draw(dc, icon, control.rect, 16.0 * card.scale, if hot { ACCENT } else { MUTED });
                    }
                } else if let Some(color) = control.color {
                    if control.active || hot {
                        rounded(dc, control.rect, if hot { TEXT } else { ACCENT }, px(19.0));
                    }
                    let margin = if control.active || hot { px(3.0).max(2) } else { px(2.0).max(1) };
                    let rect = RECT {
                        left: control.rect.left + margin,
                        top: control.rect.top + margin,
                        right: control.rect.right - margin,
                        bottom: control.rect.bottom - margin,
                    };
                    rounded(dc, rect, color, px(15.0));
                } else if let Some(icon) = control.icon {
                    if control.text.is_empty() {
                        if hot || control.enabled && control.active && matches!(control.event, Event::BookmarkAddMenu) {
                            rounded(dc, control.rect, blend_color(SURFACE, ACCENT, if control.active { 24 } else { 15 }), px(19.0));
                            icons::draw(dc, icon, control.rect, 20.0 * card.scale, if control.active { ACCENT } else { TEXT });
                        } else {
                            icon_button(dc, control.rect, icon, control.enabled, card.scale);
                        }
                    } else {
                        let current_document = control.active && matches!(control.event, Event::SelectDocument(_));
                        let foreground = if current_document { ACCENT } else if control.enabled { TEXT } else { MUTED };
                        if current_document {
                            rounded(dc, control.rect, blend_color(SURFACE, ACCENT, if hot { 30 } else { 18 }), px(16.0));
                            rounded(dc, RECT { left: control.rect.left + px(4.0), right: control.rect.left + px(7.0),
                                top: control.rect.top + px(7.0), bottom: control.rect.bottom - px(7.0) }, ACCENT, px(3.0));
                            icons::draw(dc, Glyph::Check, RECT { left: control.rect.right - px(32.0),
                                right: control.rect.right - px(8.0), ..control.rect }, 16.0 * card.scale, foreground);
                        } else if control.enabled {
                            rounded(dc, control.rect, if hot { blend_color(SURFACE, ACCENT, 15) } else { SURFACE }, px(16.0));
                        }
                        let glyph = RECT {
                            left: control.rect.left + px(11.0),
                            right: control.rect.left + px(35.0),
                            ..control.rect
                        };
                        icons::draw(dc, icon, glyph, 18.0 * card.scale, foreground);
                        text_left(
                            dc,
                            RECT {
                                left: control.rect.left + px(46.0),
                                right: control.rect.right - px(if current_document { 38.0 } else { 8.0 }),
                                ..control.rect
                            },
                            &control.text,
                            if control.enabled { foreground } else { DISABLED_TEXT },
                            px(14.0),
                        );
                    }
                } else if !control.enabled {
                    text(dc, control.rect, &control.text, DISABLED_TEXT, px(14.0));
                } else {
                    // A filled green button is a primary action, not an ordinary active selection.
                    let primary=control.active && overlay_primary_action(control.event);
                    let selected=control.active && !primary;
                    if selected {
                        rounded(dc, control.rect, blend_color(SURFACE,ACCENT,if hot { 30 } else { 18 }), px(19.0));
                        rounded(dc, RECT { left:control.rect.left+px(5.0), right:control.rect.left+px(8.0),
                            top:control.rect.top+px(7.0), bottom:control.rect.bottom-px(7.0) }, ACCENT,px(3.0));
                        text(dc,control.rect,&control.text,ACCENT,px(14.0));
                    } else if hot {
                        let (fill,ink)=if primary {(blend_color(ACCENT,TEXT,25),BACKGROUND)} else {(blend_color(SURFACE,ACCENT,15),TEXT)};
                        rounded(dc,control.rect,fill,px(19.0));
                        text(dc,control.rect,&control.text,ink,px(14.0));
                    } else {
                        button(dc,control.rect,&control.text,primary,card.scale);
                    }
                }
                });
            }
            for (index, label) in card.labels.into_iter().enumerate() {
                if intersect(label.rect, affected).is_none() {
                    continue;
                }
                let clip = if index >= card.favorite_labels_start {
                    card.favorite_clip.unwrap_or(card.rect)
                } else {
                    card.rect
                };
                with_clip(dc, clip, || text_style(
                    dc,
                    label.rect,
                    &label.text,
                    if label.dark { BACKGROUND } else if label.muted { MUTED } else { TEXT },
                    px(label.size as f32),
                    label.style,
                ));
            }
            with_clip(dc, card.favorite_clip.unwrap_or(card.rect), || for (rect, style) in card.strokes {
                rounded(dc, rect, COLORREF(0x00dedede), px(8.0));
                if let Some(canvas) = Canvas::new(dc)
                    && let Some(path) = canvas::Path::new()
                {
                    let y = (rect.top + rect.bottom) as f32 / 2.0;
                    path.line(((rect.left + px(12.0)) as f32, y), ((rect.right - px(12.0)) as f32, y));
                    canvas.stroke_path(&path,
                        canvas::argb(COLORREF(style.color), style.opacity),
                        (style.width * 220.0).clamp(1.0, 14.0) * card.scale);
                }
            });
            if let Some(bar) = card.favorite_bar.or(card.bookmark_bar) {
                draw_scrollbar(dc, bar, card.scale);
            }
            if let Some((rect, meter)) = card.meter {
                draw_meter(dc, rect, meter, card.scale);
            }
            for slider in card.sliders {
                draw_slider(dc, slider, card.scale);
            }
            if let Some(background) = background {
                let w = affected.right - affected.left;
                let h = affected.bottom - affected.top;
                unsafe {
                    let _ = AlphaBlend(dc, affected.left, affected.top, w, h, background.dc, 0, 0, w, h,
                        BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: ((1.0 - card.opacity) * 255.0).round() as u8, ..Default::default() });
                }
            }
            if let Some(context) = native {
                context.pop_opacity();
            }
            });
        }
        if let Some(toast) = &self.toast {
            draw_toast(dc, layout, damage, &toast.message, toast.opacity(Instant::now()));
        }
    }
}

// Explicit semantic roles for overlay controls: only a start/open action can
// receive a full primary fill. Active controls and favorites are selections.
fn overlay_primary_action(event: Event) -> bool {
    matches!(event, Event::AudioToggle(_) | Event::OpenStore)
}

// Every normal toast has one three-second lifetime, including fades.
const TOAST_HOLD: Duration = Duration::from_millis(2560);
const TOAST_FADE_IN: Duration = Duration::from_millis(180);
const TOAST_FADE_OUT: Duration = Duration::from_millis(260);
const TOAST_REPLACE: Duration = Duration::from_millis(140);

pub(super) struct Toast {
    message: String,
    started: Instant,
    interrupted: Option<(Instant, u8)>,
    queued: Option<String>,
}

impl Toast {
    fn new(message: String, started: Instant) -> Self {
        Self { message, started, interrupted: None, queued: None }
    }

    fn opacity(&self, now: Instant) -> u8 {
        let ease = |elapsed: Duration, duration: Duration| {
            let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let elapsed = now.saturating_duration_since(self.started);
        let opacity = if let Some((at, from)) = self.interrupted {
            f32::from(from) * (1.0 - ease(now.saturating_duration_since(at), TOAST_REPLACE))
        } else if elapsed < TOAST_FADE_IN {
            255.0 * ease(elapsed, TOAST_FADE_IN)
        } else {
            255.0 * (1.0 - ease(elapsed.saturating_sub(TOAST_FADE_IN + TOAST_HOLD), TOAST_FADE_OUT))
        };
        opacity.round() as u8
    }

    fn next_tick(&self, now: Instant) -> Option<u32> {
        if let Some((at, _)) = self.interrupted {
            return (now.saturating_duration_since(at) < TOAST_REPLACE).then_some(16);
        }
        let elapsed = now.saturating_duration_since(self.started);
        let fade_out = TOAST_FADE_IN + TOAST_HOLD;
        if elapsed < TOAST_FADE_IN { Some(16) }
        else if elapsed < fade_out { Some((fade_out - elapsed).as_millis().max(1) as u32) }
        else if elapsed < fade_out + TOAST_FADE_OUT { Some(16) }
        else { None }
    }
}

const TOAST_FILL: COLORREF = COLORREF(0x00E1E7E4); // #E4E7E1
const TOAST_BORDER: COLORREF = COLORREF(0x00707972); // #727970
const TOAST_TEXT: COLORREF = COLORREF(0x00202823); // #232820
const TOAST_OPACITY: u8 = 224;

fn draw_toast(dc: HDC, layout: &Layout, damage: RECT, message: &str, opacity: u8) {
    if opacity == 0 { return; }
    let v = layout.viewport;
    let size = layout.px(14).max(1);
    let padx = layout.px(18);
    let pady = layout.px(10);
    let line_height = layout.px(20).max(1);
    let limit = layout.px(520).min(v.right - v.left - layout.px(28)) - 2 * padx;
    let bottom = v.bottom - layout.px(148);
    let max_lines = ((bottom - v.top - layout.px(12) - 2 * pady) / line_height).min(5);
    if limit <= 0 || max_lines <= 0 { return; }
    let native = canvas::native::current(dc);
    let prior = native.is_none().then(|| unsafe { SelectObject(dc, text_font(size).into()) });
    let measure = |line: &str| {
        if let Some(width) = native.as_ref().and_then(|context| context.text_width(line, size)) {
            return width + layout.px(3).max(1);
        }
        let wide = line.encode_utf16().collect::<Vec<_>>();
        let mut extent = SIZE::default();
        if unsafe { GetTextExtentPoint32W(dc, &wide, &mut extent) }.as_bool() { extent.cx }
        else { wide.len() as i32 * size }
    };
    let mut lines = Vec::new();
    for paragraph in message.lines() {
        if measure(paragraph) <= limit {
            lines.push(paragraph.to_owned());
            continue;
        }
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let next = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
            if !line.is_empty() && measure(&next) > limit {
                lines.push(std::mem::take(&mut line));
                line.push_str(word);
            } else {
                line = next;
            }
        }
        lines.push(line);
    }
    if lines.len() > max_lines as usize {
        let tail = lines.drain(max_lines as usize - 1..).collect::<Vec<_>>().join(" ");
        lines.push(tail);
    }
    let width = lines.iter().map(|line| measure(line)).max().unwrap_or(0).min(limit) + 2 * padx;
    if let Some(prior) = prior { unsafe { SelectObject(dc, prior); } }
    if lines.is_empty() { return; }
    let left = v.left + (v.right - v.left - width) / 2;
    let top = bottom - line_height * lines.len() as i32 - 2 * pady;
    let area = RECT { left, top, right: left + width, bottom };
    let Some(clip) = intersect(area, damage) else { return };
    with_clip(dc, clip, || {
        let layer = native.as_ref().filter(|_| opacity < 255);
        if let Some(context) = layer {
            context.push_opacity(clip, f32::from(opacity) / 255.0);
        }
        let w = clip.right - clip.left;
        let h = clip.bottom - clip.top;
        let background = if opacity < 255 && layer.is_none() {
            let Some(surface) = Surface::new(dc, w, h) else { return };
            if unsafe { BitBlt(surface.dc, 0, 0, w, h, Some(dc), clip.left, clip.top, SRCCOPY) }.is_err() { return; }
            Some(surface)
        } else { None };
        let radius = layout.px(18);
        let edge = (1.4 * layout.scale).max(1.0);
        let painted = Canvas::new(dc).is_some_and(|canvas|
            canvas.bordered_round_rectangle(area, radius, canvas::argb(TOAST_FILL, TOAST_OPACITY),
                canvas::argb(TOAST_BORDER, 255), edge));
        if !painted {
            let inset = edge.ceil() as i32;
            rounded(dc, area, TOAST_BORDER, radius);
            rounded(dc, RECT { left: area.left + inset, top: area.top + inset,
                right: area.right - inset, bottom: area.bottom - inset },
                TOAST_FILL, radius.saturating_sub(2 * inset));
        }
        for (i, line) in lines.iter().enumerate() {
            let top = area.top + pady + line_height * i as i32;
            text(dc, RECT { left: area.left + padx, top, right: area.right - padx,
                bottom: top + line_height }, line, TOAST_TEXT, size);
        }
        if let Some(context) = layer {
            context.pop_opacity();
        } else if let Some(background) = background {
            unsafe {
                let _ = AlphaBlend(dc, clip.left, clip.top, w, h, background.dc, 0, 0, w, h,
                    BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255 - opacity, ..Default::default() });
            }
        }
    });
}

fn draw_slider(dc: HDC, slider: Slider, scale: f32) {
    let (left, right, y) = slider.track();
    let thumb = left + ((right - left) as f32 * slider.ratio).round() as i32;
    let half = (3.0 * scale).round().max(1.0) as i32;
    let track = RECT {
        left,
        top: y - half,
        right,
        bottom: y + half,
    };
    rounded(dc, track, SURFACE, half * 2);
    rounded(
        dc,
        RECT {
            right: thumb,
            ..track
        },
        ACCENT,
        half * 2,
    );
    let head = (10.0 * scale).round().max(3.0) as i32;
    circle(
        dc,
        RECT {
            left: thumb - head,
            top: y - head,
            right: thumb + head,
            bottom: y + head,
        },
        ACCENT,
        BACKGROUND,
        (1.5 * scale).max(1.0),
    );
}

fn draw_meter(dc: HDC, rect: RECT, meter: overlay::Meter, scale: f32) {
    let w = (rect.right - rect.left) as f32;
    let h = (rect.bottom - rect.top) as f32;
    let center = (rect.left as f32 + w / 2.0, rect.bottom as f32 - 6.0);
    let Some(canvas) = Canvas::new(dc) else {
        return;
    };
    match meter {
        overlay::Meter::Pitch(cents) => {
            let radius = (w / 2.0 - 11.0).min((h - 22.0 * scale).max(1.0));
            let point =
                |angle: f32, r: f32| (center.0 + angle.sin() * r, center.1 - angle.cos() * r);
            for i in -5..=5 {
                let angle = i as f32 * 0.2;
                if let Some(path) = canvas::Path::new() {
                    path.line(
                        point(angle, radius),
                        point(angle, radius - (if i == 0 { 12.0 } else { 8.0 }) * scale),
                    );
                    canvas.stroke_path(
                        &path,
                        canvas::argb(if i == 0 { ACCENT } else { TEXT }, 255),
                        (if i == 0 { 2.6 } else { 1.6 } * scale).max(1.0),
                    );
                }
            }
            for (angle, caption) in [(-1.12, "−50"), (0.0, "0"), (1.12, "+50")] {
                let (x, y) = point(angle, radius + 9.0 * scale);
                let half_width = (20.0 * scale) as i32;
                let half_height = (8.0 * scale) as i32;
                text(
                    dc,
                    RECT {
                        left: x as i32 - half_width,
                        right: x as i32 + half_width,
                        top: y as i32 - half_height,
                        bottom: y as i32 + half_height,
                    },
                    caption,
                    if angle == 0.0 { ACCENT } else { TEXT },
                    (12.0 * scale).round() as i32,
                );
            }
            if let Some(cents) = cents
                && let Some(path) = canvas::Path::new()
            {
                let angle = (cents / 50.0).clamp(-1.0, 1.0);
                path.line(center, point(angle, radius - 3.0));
                canvas.stroke_path(
                    &path,
                    canvas::argb(if cents.abs() <= 3.0 { ACCENT } else { ALERT }, 255),
                    3.0,
                );
            }
        }
        overlay::Meter::Pulse { beats, flash } => {
            let beats = beats.clamp(1, 12);
            let gap = (w / f32::from(beats + 1)).min(34.0);
            let radius = (gap * 0.31).min(10.0);
            for index in 0..beats {
                let x = center.0 + (f32::from(index) - f32::from(beats - 1) / 2.0) * gap;
                let y = rect.top as f32 + h / 2.0;
                let color = flash
                    .filter(|(beat, _)| *beat == index)
                    .map_or(SURFACE, |(_, _)| if index == 0 { ALERT } else { ACCENT });
                let alpha = flash
                    .filter(|(beat, _)| *beat == index)
                    .map_or(255, |(_, strength)| (130.0 + 125.0 * strength) as u8);
                canvas.ellipse(
                    RECT {
                        left: (x - radius) as i32,
                        top: (y - radius) as i32,
                        right: (x + radius) as i32,
                        bottom: (y + radius) as i32,
                    },
                    canvas::argb(color, alpha),
                    canvas::argb(MENU_BORDER, 255),
                    1.2,
                );
            }
        }
    }
}

pub(super) fn show_about(owner: HWND) {
    use crate::dialog::{
        ABOUT_APP_SITE, ABOUT_AUTHOR_SITE, ABOUT_COPY_VERSION, ABOUT_SOURCE, ABOUT_VERSION_LABEL, Control, EditField,
    };
    const VERSION_FIELD: EditField = EditField { id: ABOUT_VERSION_LABEL, bounds: [16, 28, 104, 22] };
    unsafe extern "system" fn command(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
        if msg == WM_ERASEBKGND {
            crate::dialog::field_background(hwnd, HDC(wp.0 as _), &[VERSION_FIELD]);
            return 1;
        }
        if msg == WM_LBUTTONDOWN && crate::dialog::field_focus(hwnd, lp, &[VERSION_FIELD]) {
            return 1;
        }
        if msg == WM_INITDIALOG {
            if let Ok(close) = unsafe { GetDlgItem(Some(hwnd), 1) } {
                let _ = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(close)) };
                return 0; // Initial focus belongs to Close, not to the small Copy action.
            }
            return 1;
        }
        if msg == WM_CLOSE || msg == WM_COMMAND && matches!(wp.0 as u16, 1 | 2) {
            let _ = unsafe { EndDialog(hwnd, 0) };
            return 1;
        }
        if msg != WM_COMMAND { return 0; }
        let url = match wp.0 as u16 {
            ABOUT_APP_SITE => tr!(
                "https://emanuelecampilongo.com/software/scoredraw/",
                "https://emanuelecampilongo.com/en/software/scoredraw/"
            ),
            ABOUT_SOURCE => "https://github.com/emanuelecampilongo/scoredraw",
            ABOUT_AUTHOR_SITE => "https://emanuelecampilongo.com",
            ABOUT_COPY_VERSION => {
                let version = startup::version_label().trim_start_matches('v');
                let copied = crate::dialog::copy_text(hwnd, version).is_ok();
                notify_copy(hwnd, CopyNotice::Version, copied);
                return 1;
            }
            13 => { show_licenses(hwnd); return 1; }
            _ => return 0,
        };
        unsafe {
            windows::Win32::UI::Shell::ShellExecuteW(Some(hwnd), w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL);
        }
        1
    }
    let version = format!("{} {}", tr!("Versione", "Version"), startup::version_label().trim_start_matches('v'));
    let controls = [
        Control::heading(101, [16, 14, 150, 13], "ScoreDraw"),
        VERSION_FIELD.control(&version, ES_READONLY as u32),
        Control::button(ABOUT_COPY_VERSION, [124, 29, 22, 20], tr!("Copia numero di versione", "Copy version number")),
        Control::button(ABOUT_APP_SITE, [172, 14, 31, 25], tr!("Sito di ScoreDraw", "ScoreDraw website")),
        Control::button(ABOUT_SOURCE, [208, 14, 31, 25], tr!("Codice sorgente su GitHub", "Source code on GitHub")),
        Control::label(102, [16, 65, 150, 14], tr!("Sviluppato da Emanuele Campilongo", "Developed by Emanuele Campilongo")),
        Control::button(ABOUT_AUTHOR_SITE, [172, 57, 31, 25], tr!("Sito dell’autore", "Author's website")),
        Control::button(13, [16, 103, 117, 25], tr!("Crediti e licenze", "Credits and licenses")),
        Control::button(1, [168, 103, 71, 25], tr!("Chiudi", "Close")),
    ];
    if let Err(error) = crate::dialog::show(owner, tr!("Informazioni su ScoreDraw", "About ScoreDraw"),
        [255, 143], &controls, Some(command), LPARAM(0))
    {
        show_startup_error(&error);
    }
}

fn show_licenses(hwnd: HWND) {
    let license = include_str!("../../LICENSE")
        .lines()
        .collect::<Vec<_>>()
        .join("\r\n");
    let notices = include_str!("../../THIRD_PARTY_NOTICES.md")
        .lines()
        .filter(|line| !line.starts_with("~~~~"))
        .map(|line| line.trim_start_matches('#').trim_start())
        .collect::<Vec<_>>()
        .join("\r\n");
    let content = trf!(
        "ScoreDraw\r\nCopyright (c) 2026 Emanuele Campilongo\r\nGNU General Public License, versione 3\r\n\r\n{license}\r\n\r\n{notices}",
        "ScoreDraw\r\nCopyright (c) 2026 Emanuele Campilongo\r\nGNU General Public License, version 3\r\n\r\n{license}\r\n\r\n{notices}"
    );
    let _ = crate::dialog::reading(
        hwnd,
        tr!("Crediti e licenze", "Credits and licenses"),
        &content,
    );
}

pub(super) fn show_feedback(hwnd: HWND) {
    const ADDRESS: &str = "info@emanuelecampilongo.com";

    if let Err(error) = crate::dialog::feedback(hwnd, ADDRESS) {
        show_startup_error(&error);
    }
}

fn background<T: Send + 'static>(
    hwnd: HWND,
    name: &str,
    job: impl FnOnce() -> std::result::Result<T, String> + Send + 'static,
) -> std::io::Result<mpsc::Receiver<std::result::Result<T, String>>> {
    let (tx, rx) = mpsc::channel();
    let window = hwnd.0 as isize;
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                .unwrap_or_else(|_| {
                    Err(tr!(
                        "Il PDF contiene dati che non è stato possibile elaborare.",
                        "The PDF contains data that couldn’t be processed."
                    )
                    .into())
                });
            if tx.send(result).is_ok() {
                post(HWND(window as _), PDF_EDIT_RESULT);
            }
        })?;
    Ok(rx)
}

fn bookmark_count(count: usize) -> String {
    match count {
        0 => tr!("Nessun segnalibro", "No bookmarks").into(),
        1 => tr!("1 segnalibro", "1 bookmark").into(),
        _ => trf!("{count} segnalibri", "{count} bookmarks"),
    }
}

fn try_result<T>(
    rx: &mpsc::Receiver<std::result::Result<T, String>>,
) -> Option<std::result::Result<T, String>> {
    match rx.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Disconnected) => Some(Err(tr!(
            "L’operazione si è interrotta.",
            "The operation stopped."
        )
        .into())),
        Err(mpsc::TryRecvError::Empty) => None,
    }
}

pub(super) struct Finalized {
    target: ExportTarget,
    written: Vec<PathBuf>,
    unchanged: usize,
    failed: Vec<(PathBuf, String)>,
}

enum ExportTarget {
    Original,
    Copy(PathBuf),
    Folder(PathBuf),
}

impl ExportTarget {
    fn is_original(&self) -> bool {
        matches!(self, Self::Original)
    }

    fn write_pdf(
        &self,
        source: &ScoreFile,
        store: &Store,
        snapshots: &pdf_edit::Snapshots,
    ) -> std::result::Result<Option<PathBuf>, Box<dyn std::error::Error>> {
        let bookmarks = Bookmarks::draft(source, store)?;
        let bookmarks = bookmarks.as_ref();
        match self {
            Self::Original => {
                let changed = pdf_edit::finalize_original(source, store, bookmarks, snapshots)?;
                Ok(changed.then(|| source.path.clone()))
            }
            Self::Copy(path) => {
                pdf_edit::export(source, path, store, bookmarks, Some(snapshots))?;
                Ok(Some(path.clone()))
            }
            Self::Folder(path) => {
                pdf_edit::export_to_folder(source, path, store, bookmarks, snapshots).map(Some)
            }
        }
    }
}

impl Finalized {
    fn success_message(&self) -> String {
        match &self.target {
            ExportTarget::Copy(path) => {
                trf!("Copia salvata · {}", "Copy saved · {}", path.display())
            }
            ExportTarget::Original if self.written.is_empty() => {
                tr!("Nessuna modifica da incorporare", "No changes to embed").into()
            }
            ExportTarget::Original if self.written.len() == 1 => {
                tr!("PDF originale aggiornato", "Original PDF updated").into()
            }
            ExportTarget::Original => trf!(
                "{} PDF originali aggiornati",
                "{} original PDFs updated",
                self.written.len()
            ),
            ExportTarget::Folder(_) => trf!(
                "{} copie PDF salvate",
                "{} PDF copies saved",
                self.written.len()
            ),
        }
    }

    fn failure_report(&self) -> String {
        let total = self.written.len() + self.unchanged + self.failed.len();
        let mut report = trf!(
            "Completati {} PDF su {total}.\r\n",
            "Updated {} of {total} PDFs.\r\n",
            self.written.len()
        );
        if self.unchanged > 0 {
            report.push_str(&trf!(
                "PDF senza modifiche da incorporare: {}.\r\n",
                "PDFs with no changes to embed: {}.\r\n",
                self.unchanged
            ));
        }
        for (path, error) in &self.failed {
            report.push_str(&format!("\r\n{}\r\n{error}\r\n", path.display()));
        }
        report
    }
}

pub(super) fn export_dialog(hwnd: HWND, state: &RefCell<Reader>, store: &Store) {
    export_scope_dialog(hwnd, state, store, true);
}

pub(super) fn export_annotations_dialog(hwnd: HWND, state: &RefCell<Reader>, store: &Store) {
    export_scope_dialog(hwnd, state, store, false);
}

fn export_scope_dialog(hwnd: HWND, state: &RefCell<Reader>, store: &Store, allow_setlist: bool) {
    let (source, setlist) = {
        let mut app = state.borrow_mut();
        if app.exporting.is_some() || app.annotation_job.is_some() {
            app.notify(
                hwnd,
                tr!(
                    "Incorporazione già in corso…",
                    "PDF update already running…"
                )
                .into(),
            );
            return;
        }
        if !app.can_finalize() {
            return;
        }
        let Some(source) = app.current_score().and_then(|score| score.source.clone()) else {
            return;
        };
        app.ink.cancel_contact();
        if !app.save_ink(hwnd) {
            return;
        }
        let setlist: Vec<_> = if allow_setlist && app.concert {
            let mut seen = std::collections::HashSet::new();
            app.scores
                .iter()
                .filter_map(|score| score.source.as_ref())
                .filter(|source| seen.insert(&source.path))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        (source, setlist)
    };
    let choices = || -> Result<_> {
        let sources = if setlist.len() > 1 {
            match crate::dialog::permanent_scope(hwnd, setlist.len())? {
                Some(true) => setlist,
                Some(false) => vec![source],
                None => return Ok(None),
            }
        } else {
            vec![source]
        };
        let target = match crate::dialog::permanent_target(hwnd, sources.len())? {
            Some(true) => ExportTarget::Original,
            Some(false) if sources.len() > 1 => {
                let Some(folder) = choose_destination(hwnd, None)? else {
                    return Ok(None);
                };
                ExportTarget::Folder(folder.canonicalize().map_err(Error::from)?)
            }
            Some(false) => {
                let stem = sources[0]
                    .path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy();
                let Some(file) = choose_destination(hwnd, Some(&format!("{stem} - annotato.pdf")))?
                else {
                    return Ok(None);
                };
                ExportTarget::Copy(file)
            }
            None => return Ok(None),
        };
        Ok(Some((sources, target)))
    };
    let (sources, target) = match choices() {
        Ok(Some(selection)) => selection,
        Ok(None) => return,
        Err(error) => {
            show_startup_error(&error);
            return;
        }
    };
    let mut app = state.borrow_mut();
    let store = store.clone();
    let original = target.is_original();
    let barrier = if original {
        match app.saver.as_ref().map(Saver::barrier).transpose() {
            Ok(barrier) => barrier,
            Err(error) => { app.notify(hwnd, error.to_string()); return; }
        }
    } else { None };
    let snapshots = if original { HashMap::new() }
        else { app.saver.as_ref().map(Saver::snapshots).unwrap_or_default() };
    match background(hwnd, "scrivi-pdf", move || {
        Saver::wait_for_barrier(barrier).map_err(|error| error.to_string())?;
        let mut result = Finalized {
            target,
            written: Vec::new(),
            unchanged: 0,
            failed: Vec::new(),
        };
        for source in sources {
            let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                result.target.write_pdf(&source, &store, &snapshots)
            }));
            match written {
                Ok(Ok(Some(path))) => result.written.push(path),
                Ok(Ok(None)) => result.unchanged += 1,
                Ok(Err(error)) => result.failed.push((source.path, error.to_string())),
                Err(_) => result.failed.push((
                    source.path,
                    tr!(
                        "Il PDF contiene dati che non è stato possibile elaborare.",
                        "The PDF contains data that couldn’t be processed."
                    )
                    .into(),
                )),
            }
        }
        Ok(result)
    }) {
        Ok(rx) => {
            app.original_export = original;
            app.exporting = Some(rx);
            app.close_drawer(hwnd);
            app.notify(
                hwnd,
                tr!("Incorporazione nel PDF…", "Updating the PDF…").into(),
            );
        }
        Err(error) => app.notify(hwnd, error.to_string()),
    }
}

pub(super) fn choose_destination(hwnd: HWND, file: Option<&str>) -> Result<Option<PathBuf>> {
    use windows::Win32::UI::Shell::{FOS_PICKFOLDERS, IFileDialog};

    unsafe {
        let save: IFileSaveDialog;
        let folder: IFileOpenDialog;
        let picker: &IFileDialog = if let Some(file) = file {
            save = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            save.SetOptions(save.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)?;
            save.SetFileTypes(&[COMDLG_FILTERSPEC {
                pszName: trw!("Documento PDF", "PDF document"),
                pszSpec: w!("*.pdf"),
            }])?;
            save.SetDefaultExtension(w!("pdf"))?;
            save.SetFileName(&HSTRING::from(file))?;
            &save
        } else {
            folder = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            folder.SetOptions(folder.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS)?;
            folder.SetTitle(trw!(
                "Cartella per le copie annotate",
                "Folder for annotated copies"
            ))?;
            &folder
        };
        if let Err(error) = picker.Show(Some(hwnd)) {
            return if error.code().0 == 0x800704c7u32 as i32 {
                Ok(None)
            } else {
                Err(error)
            };
        }
        let raw = picker.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(Some(path.into()))
    }
}

pub(super) fn bookmark_dialog(hwnd: HWND, state: &RefCell<Reader>) {
    let (event, caption, title, original_page, maximum) = {
        let mut app = state.borrow_mut();
        let Some(event) = app.bookmark_edit.take() else {
            return;
        };
        let Some(bookmarks) = &app.bookmarks else {
            return;
        };
        let Some(score) = app.current_score().filter(|score| score.source.is_some()) else {
            return;
        };
        let (caption, title, page) = if let Event::BookmarkEdit(index) = event {
            let Some(entry) = bookmarks.entries.get(index) else {
                return;
            };
            (
                tr!("Modifica segnalibro", "Edit bookmark"),
                entry.title.clone(),
                entry.page,
            )
        } else {
            let page = score.pdf_page(app.selected) + 1;
            (
                tr!("Nuovo segnalibro", "New bookmark"),
                trf!("Pagina {page}", "Page {page}"),
                Some(page),
            )
        };
        (event, caption, title, page, score.pdf_count)
    };
    let page = original_page.map_or_else(String::new, |page| page.to_string());
    match crate::dialog::bookmark_fields(hwnd, caption, &title, &page) {
        Ok(Some((value, target))) => {
            let mut app = state.borrow_mut();
            let target = if target.is_empty() {
                original_page
            } else {
                let page = target
                    .parse::<u32>()
                    .ok()
                    .filter(|page| (1..=maximum).contains(page));
                if page.is_none() {
                    app.notify(
                        hwnd,
                        trf!(
                            "Scegli una pagina da 1 a {maximum}.",
                            "Choose a page from 1 to {maximum}."
                        ),
                    );
                    return;
                }
                page
            };
            let Some(mut bookmarks) = app.bookmarks.clone() else {
                return;
            };
            match (event, target) {
                (Event::BookmarkEdit(index), target) => {
                    let Some(entry) = bookmarks.entries.get_mut(index) else {
                        return;
                    };
                    entry.title = value;
                    if let Some(page) = target.filter(|_| target != original_page) {
                        bookmarks.retarget(index, page);
                    }
                    app.save_bookmarks(hwnd, bookmarks);
                }
                (Event::BookmarkAdd(position), Some(page)) => {
                    if let Some(index) = bookmarks.insert(position, value, page) {
                        app.save_bookmark_structure(hwnd, bookmarks, Some(index));
                    }
                }
                _ => return,
            }
            repaint(hwnd);
        }
        Ok(None) => {}
        Err(error) => show_startup_error(&error),
    }
}

pub(super) fn settings_dialog(hwnd: HWND, state: &RefCell<Reader>) {
    let initial = state.borrow().settings;
    let result = crate::dialog::settings(hwnd, crate::dialog::SettingsOptions {
        language: initial.language,
        startup_behavior: initial.startup_behavior,
        close_session_behavior: initial.close_session_behavior,
        tap_turn: initial.tap_turn,
        recent_open_last_page: initial.recent_open_last_page,
    });
    let mut app = state.borrow_mut();
    let (choice, action) = match result {
        Ok(Some(choices)) => choices,
        Ok(None) => return,
        Err(error) => {
            app.notify(hwnd, trf!("Impossibile aprire le preferenze: {error}",
                "Couldn't open settings: {error}"));
            // Preserve a usable settings UI if the native dialog cannot be created.
            app.open_sheet(hwnd, Sheet::Preferences);
            repaint(hwnd);
            return;
        }
    };
    let changed = choice.language != initial.language
        || choice.startup_behavior != initial.startup_behavior
        || choice.close_session_behavior != initial.close_session_behavior
        || choice.tap_turn != initial.tap_turn
        || choice.recent_open_last_page != initial.recent_open_last_page;
    let updated = Settings {
        language: choice.language,
        startup_behavior: choice.startup_behavior,
        close_session_behavior: choice.close_session_behavior,
        tap_turn: choice.tap_turn,
        recent_open_last_page: choice.recent_open_last_page,
        ..app.settings
    };
    if changed && !app.commit_settings(hwnd, updated) {
        return;
    }
    if choice.language != initial.language {
        crate::language::apply(choice.language);
    }
    match action {
        crate::dialog::SettingsAction::None => {}
        crate::dialog::SettingsAction::DefaultPdf => app.event(hwnd, Event::DefaultPdf),
        crate::dialog::SettingsAction::DesktopShortcut => app.event(hwnd, Event::DesktopShortcut),
    }
    repaint(hwnd);
}


#[cfg(test)]
mod toast_tests {
    use super::*;

    #[test]
    fn bookmark_scrollbar_reaches_all_rows_and_adapts_to_resize() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw bookmark scroll QA"),
            WS_POPUP, 0, 0, 1000, 650, None, None, None, None,
        ) }.unwrap();
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
        }
        let _window = HiddenWindow(hwnd);
        let mut bookmarks = Bookmarks::default();
        for index in 0..21 {
            bookmarks.insert(pdf_edit::BookmarkPosition::Last, format!("Bookmark {}", index + 1), index + 1).unwrap();
        }
        let mut reader = Reader { bookmarks: Some(bookmarks), bookmark_status: "21 bookmarks".into(), total: 25, ..Reader::default() };
        reader.overlay.open(Sheet::Bookmarks);
        for _ in 0..5 { std::thread::sleep(Duration::from_millis(55)); reader.overlay.tick(); }
        let layout = Layout::new(hwnd, false);
        let expected = overlay::bookmark_rows(layout.viewport, layout.scale);
        let cards = reader.cards(&layout);
        let drawer = cards.iter().find(|card| card.bookmark_bar.is_some()).unwrap();
        let indices = |card: &overlay::Card| card.buttons.iter().filter_map(|button|
            if let Event::BookmarkSelect(index) = button.event { Some(index) } else { None }).collect::<Vec<_>>();
        assert_eq!(indices(drawer), (0..expected).collect::<Vec<_>>());
        let bar = drawer.bookmark_bar.unwrap();
        let x = (bar.track.left + bar.track.right) / 2;
        let y = (bar.thumb.top + bar.thumb.bottom) / 2;
        assert!(reader.overlay_input(hwnd, WM_POINTERDOWN, MOUSE, POINT { x, y }));
        assert!(reader.overlay_input(hwnd, WM_POINTERUPDATE, MOUSE, POINT { x, y: bar.track.bottom - 1 }));
        assert!(reader.overlay_input(hwnd, WM_POINTERUP, MOUSE, POINT { x, y: bar.track.bottom - 1 }));
        let cards = reader.cards(&layout);
        let drawer = cards.iter().find(|card| card.bookmark_bar.is_some()).unwrap();
        assert_eq!(indices(drawer), (21-expected..21).collect::<Vec<_>>());
        // Resize while at the end. A stale larger offset must not hide rows.
        unsafe { SetWindowPos(hwnd, None, 0, 0, 1000, 950, SWP_NOMOVE | SWP_NOZORDER).unwrap(); }
        let tall = Layout::new(hwnd, false);
        let tall_count = overlay::bookmark_rows(tall.viewport, tall.scale);
        assert!(tall_count > expected);
        let cards = reader.cards(&tall);
        let drawer = cards.iter().find(|card| card.bookmark_bar.is_some()).unwrap();
        assert_eq!(indices(drawer), (21-tall_count..21).collect::<Vec<_>>());
        // Wheel scrolling goes back from the displayed, clamped bottom.
        let point = POINT { x: drawer.rect.left + 30, y: drawer.rect.top + 180 };
        assert!(reader.bookmark_wheel(hwnd, point, 120));
        let cards = reader.cards(&tall);
        let drawer = cards.iter().find(|card| card.bookmark_bar.is_some()).unwrap();
        assert!(indices(drawer)[0] < 21-tall_count);
        // Add popup must always keep the selected row visible, even outside the current slice.
        reader.overlay.selected_bookmark = Some(20);
        reader.bookmark_add_menu = true;
        let cards = reader.cards(&tall);
        assert!(cards.iter().any(|card| card.buttons.iter().any(|button| button.event == Event::BookmarkSelect(20) && button.active)));
    }

    #[test]
    fn bookmark_spinner_lifetime_tracks_visible_reading_and_drops_stale_sources() {
        let hwnd = unsafe { CreateWindowExW(
            WINDOW_EX_STYLE::default(), w!("STATIC"), w!("ScoreDraw bookmark reading test"),
            WS_POPUP, 0, 0, 950, 620, None, None, None, None,
        ) }.unwrap();
        struct HiddenWindow(HWND);
        impl Drop for HiddenWindow {
            fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } }
        }
        let _window = HiddenWindow(hwnd);
        let scratch = crate::data::Scratch::new();
        let info = |index, name: &str| {
            let path = scratch.0.join(name);
            std::fs::write(&path, name).unwrap();
            let source = crate::data::ScoreFile::open(&path).unwrap().0;
            ScoreInfo { title: name.into(), source: Some(source), retained: None,
                first_page: index, count: 1, pdf_start: 0, pdf_count: 1,
                entry: ScoreEntry::Whole(path) }
        };
        let mut reader = Reader {
            scores: vec![info(0, "a.pdf"), info(1, "b.pdf")],
            total: 2,
            ..Reader::default()
        };
        reader.overlay.open(Sheet::Bookmarks);
        let (tx, rx) = mpsc::channel();
        reader.bookmark_source = reader.scores[0].source.clone();
        reader.bookmark_loading = Some(rx);
        reader.sync_bookmark_spinner(hwnd);
        assert!(reader.bookmark_spinner_visible() && reader.bookmark_loading_since.is_some());
        reader.overlay.close();
        reader.sync_bookmark_spinner(hwnd);
        assert!(!reader.bookmark_spinner_visible());
        assert!(reader.bookmark_loading.is_some() && reader.bookmark_loading_since.is_none());
        reader.overlay.open(Sheet::Bookmarks);
        reader.sync_bookmark_spinner(hwnd);
        assert!(reader.bookmark_loading_since.is_some());
        tx.send(Ok(Bookmarks::default())).unwrap();
        reader.poll_bookmark_result(hwnd);
        assert!(reader.bookmark_loading.is_none() && reader.bookmark_loading_since.is_none());
        assert!(reader.bookmarks.as_ref().is_some_and(|bookmarks| bookmarks.entries.is_empty()));
        assert_eq!(reader.bookmark_status, bookmark_count(0));

        // A replaced source must drop its receiver even when a new read cannot
        // start (no store). An old result must never repopulate the new panel.
        let (stale_tx, stale_rx) = mpsc::channel();
        reader.bookmark_loading = Some(stale_rx);
        reader.sync_bookmark_spinner(hwnd);
        reader.selected = 1;
        reader.sync_bookmarks_for_score(hwnd);
        assert!(stale_tx.send(Ok(Bookmarks::default())).is_err());
        assert!(reader.bookmark_loading.is_none() && reader.bookmark_loading_since.is_none());
        assert!(reader.bookmarks.is_none() && reader.bookmark_source.is_none());

        // Error on the current read also stops the animation and retains the error;
        // it must not appear as an empty successful list.
        let (tx, rx) = mpsc::channel();
        reader.bookmark_source = reader.scores[1].source.clone();
        reader.bookmark_loading = Some(rx);
        reader.sync_bookmark_spinner(hwnd);
        tx.send(Err("synthetic read failure".into())).unwrap();
        reader.poll_bookmark_result(hwnd);
        assert!(reader.bookmark_loading.is_none() && reader.bookmark_loading_since.is_none());
        assert!(reader.bookmarks.is_none() && reader.bookmark_source.is_none());
        assert!(reader.bookmark_status.contains("synthetic read failure"));
    }

    #[test]
    #[ignore="manual native UI preview"]
    fn render_bookmark_loading_preview() {
        let folder = PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        crate::language::apply(crate::language::LanguagePreference::English);
        let (_tx, rx) = mpsc::channel();
        let mut reader = Reader { total: 24, bookmark_loading: Some(rx), ..Reader::default() };
        reader.overlay.open(Sheet::Bookmarks);
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(55));
            reader.overlay.tick();
        }
        for width in [1000, 460] {
            let area = RECT { left: 0, top: 0, right: width, bottom: 560 };
            let layout = Layout { client: area, viewport: area, strip: None, scale: 1.0, dpi: 1.0 };
            let cards = reader.cards(&layout);
            let drawer = cards.iter().find(|card| card.bookmark_spinner.is_some()).unwrap();
            let spinner = drawer.bookmark_spinner.unwrap();
            assert!(((spinner.left + spinner.right) - (drawer.rect.left + drawer.rect.right)).abs() <= 2);
            assert!(drawer.buttons.iter().filter(|button| matches!(button.event,
                Event::BookmarkAddMenu | Event::BookmarkEdit(_) | Event::BookmarkDelete(_))).all(|button| !button.enabled));
            assert!(drawer.labels.iter().any(|label| label.rect.top > spinner.bottom &&
                label.style == crate::canvas::TextStyle::Regular && label.text.contains("Reading bookmarks")));
            for phase in [0u64, 340] {
                reader.bookmark_loading_since = Some(Instant::now() - Duration::from_millis(phase));
                crate::reader::render_qa_preview(&folder.join(format!("bookmark-loading-{width}-{phase}.bmp")), width, 560, |dc| {
                    fill(dc, area, COLORREF(0x00f6f7f8));
                    reader.draw_overlays(dc, &layout, area);
                });
            }
        }
    }

    #[test]
    #[ignore="manual native UI preview"]
    fn render_style_steppers_preview() {
        let folder = PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        crate::language::apply(crate::language::LanguagePreference::English);
        let mut reader = Reader { total: 24, tool: Tool::Pen, drawer_tool: Some(Tool::Pen), ..Reader::default() };
        reader.settings.pen.width = 0.06;
        reader.settings.pen.opacity = 255;
        reader.overlay.open(Sheet::Style);
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(55));
            reader.overlay.tick();
        }
        let area = RECT { left: 0, top: 0, right: 650, bottom: 620 };
        let layout = Layout { client: area, viewport: area, strip: None, scale: 1.0, dpi: 1.0 };
        let cards = reader.cards(&layout);
        let drawer = cards.iter().find(|card| card.drawer).unwrap();
        let minus = drawer.buttons.iter().find(|button| button.event == Event::Width(-1)).unwrap();
        let plus = drawer.buttons.iter().find(|button| button.event == Event::Width(1)).unwrap();
        assert!(minus.enabled && !plus.enabled);
        let center = |rect: RECT| POINT { x: (rect.left + rect.right) / 2, y: (rect.top + rect.bottom) / 2 };
        for (name, hover) in [("normal", None), ("hover", Some(center(minus.rect))),
            ("disabled-hover", Some(center(plus.rect)))] {
            reader.overlay_hover = hover;
            crate::reader::render_qa_preview(&folder.join(format!("style-steppers-{name}.bmp")), 650, 620, |dc| {
                fill(dc, area, COLORREF(0x00f6f7f8));
                reader.draw_overlays(dc, &layout, area);
            });
        }
    }

    #[test]
    #[ignore="manual native UI preview"]
    fn render_bookmark_menu_preview() {
        use crate::pdf_edit::BookmarkPosition;
        let folder = PathBuf::from(std::env::var_os("SCOREDRAW_QA_PREVIEW_DIR").expect("preview folder"));
        crate::language::apply(crate::language::LanguagePreference::English);
        let mut bookmarks = Bookmarks::default();
        for (title, page, position) in [
            ("Overture", 1, BookmarkPosition::Last),
            ("First scene", 3, BookmarkPosition::Last),
            ("Introduction", 5, BookmarkPosition::Child(1)),
            ("Solo", 9, BookmarkPosition::Child(1)),
            ("Intermission", 15, BookmarkPosition::Last),
            ("Finale", 20, BookmarkPosition::Last),
        ] {
            bookmarks.insert(position, title.into(), page).unwrap();
        }
        let mut reader = Reader {
            bookmarks: Some(bookmarks),
            bookmark_status: "6 bookmarks".into(),
            bookmark_add_menu: true,
            total: 24,
            ..Reader::default()
        };
        reader.overlay.open(Sheet::Bookmarks);
        reader.overlay.selected_bookmark = Some(3);
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(55));
            reader.overlay.tick();
        }
        for width in [1000, 460] {
            let area = RECT { left: 0, top: 0, right: width, bottom: 560 };
            let layout = Layout { client: area, viewport: area, strip: None, scale: 1.0, dpi: 1.0 };
            let cards = reader.cards(&layout);
            let drawer = cards.iter().find(|card| card.buttons.iter().any(|button| button.event == Event::BookmarkAddMenu)).unwrap();
            let popup = cards.iter().find(|card| card.buttons.iter().any(|button| matches!(button.event, Event::BookmarkAdd(_)))).unwrap();
            let selected = drawer.buttons.iter().find(|button| button.event == Event::BookmarkSelect(3)).unwrap();
            assert!(selected.active);
            assert!(popup.rect.left >= drawer.rect.right || popup.rect.top >= selected.rect.bottom);
            assert_eq!(popup.buttons.iter().filter(|button| matches!(button.event, Event::BookmarkAdd(_))).count(), 4);
            crate::reader::render_qa_preview(&folder.join(format!("bookmark-menu-{width}.bmp")), width, 560, |dc| {
                fill(dc, area, COLORREF(0x00f6f7f8));
                reader.draw_overlays(dc, &layout, area);
            });
        }
    }

    #[test]
    fn overlay_primary_fill_is_reserved_for_main_actions() {
        assert!(overlay_primary_action(Event::AudioToggle(0)));
        assert!(overlay_primary_action(Event::OpenStore));
        assert!(!overlay_primary_action(Event::ToggleZoom));
        assert!(!overlay_primary_action(Event::LoadFavorite(0)));
        assert!(!overlay_primary_action(Event::Language(crate::language::LanguagePreference::English)));
    }

    #[test]
    fn every_toast_has_the_same_three_second_lifetime() {
        assert_eq!(TOAST_FADE_IN + TOAST_HOLD + TOAST_FADE_OUT, Duration::from_secs(3));
        let now=Instant::now();
        for message in ["Saved".to_owned(), "long message ".repeat(100)] {
            let toast=Toast::new(message, now);
            assert_eq!(toast.next_tick(now+Duration::from_millis(180)),Some(2560));
            assert_eq!(toast.next_tick(now+Duration::from_millis(3000)),None);
        }
    }

    #[test]
    fn toast_fades_in_holds_fades_out_and_fades_before_replacement() {
        let now = Instant::now();
        let mut toast = Toast::new("Saved".into(), now);
        let at = |ms| now + Duration::from_millis(ms);
        assert_eq!(toast.opacity(now), 0);
        assert_eq!(toast.opacity(at(90)), 128);
        assert_eq!(toast.opacity(at(180)), 255);
        assert_eq!(toast.next_tick(at(180)), Some(2560));
        assert_eq!(toast.opacity(at(2870)), 128);
        assert_eq!(toast.opacity(at(3000)), 0);
        assert_eq!(toast.next_tick(at(3000)), None);
        toast.interrupted = Some((at(90), toast.opacity(at(90))));
        assert_eq!(toast.opacity(at(160)), 64);
        assert_eq!(toast.opacity(at(230)), 0);
        assert_eq!(toast.next_tick(at(230)), None);
    }

    #[test]
    fn short_toast_is_compact_and_tints_the_page_without_hiding_it() {
        let _canvas = canvas::Startup::new().unwrap();
        let screen = unsafe { GetDC(None) };
        let surface = Surface::new(screen, 800, 500).unwrap();
        let bounds = RECT { right: 800, bottom: 500, ..RECT::default() };
        let white = COLORREF(0x00ff_ffff);
        fill(surface.dc, bounds, white);
        let layout = Layout { client: bounds, viewport: bounds, strip: None, scale: 1.0, dpi: 1.0 };
        draw_toast(surface.dc, &layout, bounds, "Saved", 255);
        assert_eq!(unsafe { GetPixel(surface.dc, 40, 319) }, white);
        let tinted = unsafe { GetPixel(surface.dc, 400, 318) };
        assert_ne!(tinted, white);
        assert_ne!(tinted, TOAST_FILL);
        let red = |pixel: COLORREF| pixel.0 & 255;
        assert!(red(tinted) > red(TOAST_FILL), "white paper must show through");
        let edge = unsafe { GetPixel(surface.dc, 400, 313) };
        assert!(red(edge) < red(tinted) - 25, "thin perimeter must stand out on the page");
        fill(surface.dc, bounds, BACKGROUND);
        draw_toast(surface.dc, &layout, bounds, "Saved", 255);
        let on_dark = unsafe { GetPixel(surface.dc, 400, 318) };
        assert!(red(on_dark) < red(TOAST_FILL) && red(on_dark) > 160,
            "the home background must show through without compromising contrast");
        fill(surface.dc, bounds, BACKGROUND);
        draw_toast(surface.dc, &layout, bounds, "Saved", 128);
        let half = unsafe { GetPixel(surface.dc, 400, 318) };
        assert!(red(BACKGROUND) < red(half) && red(half) < red(on_dark));
        fill(surface.dc, bounds, BACKGROUND);
        draw_toast(surface.dc, &layout, bounds, "Saved", 0);
        assert_eq!(unsafe { GetPixel(surface.dc, 400, 318) }, BACKGROUND);
        drop(surface);
        unsafe { ReleaseDC(None, screen); }
    }
}