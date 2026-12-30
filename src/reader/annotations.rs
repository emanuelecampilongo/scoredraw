use super::*;

pub(super) const SAVE: u32 = WM_APP + 36;
pub(super) const MENU: u32 = WM_APP + 37;
pub(super) const RESULT: u32 = WM_APP + 38;
pub(super) const DELETE: u32 = WM_APP + 39;
pub(super) const FLATTEN: u32 = WM_APP + 40;

pub(super) struct Saved {
    at: u64,
    source: PathBuf,
    copy: Option<PathBuf>,
    changed: bool,
    deleting: bool,
}

impl Reader {
    pub(super) fn can_save_annotations(&self) -> bool {
        self.can_finalize() && self.annotation_job.is_none() && self.close_batch.is_none()
    }

    pub(super) fn toggle_annotations(&mut self, hwnd: HWND) {
        if self.visible.is_none() { return; }
        self.annotations_hidden = !self.annotations_hidden;
        self.ink.set_hidden(self.annotations_hidden);
        self.page_surface = None;
        self.parked_motion_surface = None;
        self.prepared_neighbors.clear();
        // A pending page turn can carry a snapshot of the old annotation visibility.
        self.page_animation = None;
        self.page_drag = None;
        self.schedule_neighbor(hwnd);
        repaint(hwnd);
    }

    pub(super) fn receive_annotations(&mut self, hwnd: HWND) {
        let Some(rx) = &self.annotation_job else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(
                tr!("Salvataggio interrotto.", "Saving was interrupted.").into()
            ),
        };
        self.annotation_job = None;
        self.original_export = false;
        let close = std::mem::take(&mut self.close_after_export);
        match result {
            Ok(saved) => {
                if saved.copy.is_none() && saved.changed {
                    self.cleared_draft(&saved.source);
                    self.forget_published_pdfs(std::slice::from_ref(&saved.source));
                }
                if saved.changed && saved.copy.is_none() && self.session == saved.at
                    && self.scores.iter().any(|score| score.source.as_ref().is_some_and(|source| source.path == saved.source))
                {
                    let entries = self.scores.iter().map(|score| score.entry.clone()).collect();
                    self.reload_entries(hwnd, entries, self.selected);
                }
                let message = if let Some(copy) = saved.copy.as_ref() {
                    let name = copy.file_name().unwrap_or(copy.as_os_str()).to_string_lossy();
                    trf!("Copia salvata: {name}", "Copy saved: {name}")
                } else if saved.deleting {
                    tr!("Annotazioni di ScoreDraw eliminate dal PDF.", "ScoreDraw annotations removed from PDF.").into()
                } else if saved.changed {
                    tr!("Annotazioni modificabili salvate nel PDF.", "Editable annotations saved to the PDF.").into()
                } else {
                    tr!("Il PDF è già aggiornato.", "The PDF is already up to date.").into()
                };
                self.notify(hwnd, message);
                if let Some(target) = close { target.post(hwnd); }
            }
            Err(error) => {
                self.export_report = Some(trf!("Impossibile salvare il PDF: {error}", "Couldn't save the PDF: {error}"));
                post(hwnd, SHOW_EXPORT_REPORT);
            }
        }
        repaint(hwnd);
    }
}

pub(super) fn menu_dialog(hwnd: HWND, state: &RefCell<Reader>) {
    let mut app = state.borrow_mut();
    app.chrome_menu = Some(chrome::Menu::Annotations);
    repaint(hwnd);
}

pub(super) fn save_dialog(hwnd: HWND, state: &RefCell<Reader>, copy: bool) {
    let proposed = {
        let app = state.borrow();
        if !app.can_save_annotations() { return; }
        let Some(source) = app.current_score().and_then(|score| score.source.as_ref()) else { return };
        let stem = source.path.file_stem().unwrap_or_default().to_string_lossy();
        trf!("{stem} - annotato.pdf", "{stem} - annotated.pdf")
    };
    let destination = if copy {
        match tools::choose_destination(hwnd, Some(&proposed)) {
            Ok(Some(path)) => Some(path),
            Ok(None) => return,
            Err(error) => {
                state.borrow_mut().notify(hwnd, error.to_string());
                return;
            }
        }
    } else {
        None
    };
    start_write(hwnd, &mut state.borrow_mut(), destination, false);
}

pub(super) fn delete_dialog(hwnd: HWND, state: &RefCell<Reader>) {
    {
        let app = state.borrow();
        if !app.can_save_annotations() { return; }
    }
    use crate::dialog::Control;
    unsafe extern "system" fn choose_scope(hwnd: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
        let id = wp.0 as u16;
        if msg == WM_CLOSE || msg == WM_COMMAND && (1..=3).contains(&id) {
            let _ = unsafe { EndDialog(hwnd, if msg == WM_CLOSE { 2 } else { id as isize }) };
            1
        } else {
            0
        }
    }
    let controls = [
        Control::label(101, [13, 12, 340, 37],
            tr!("Pagina corrente: segni modificabili. Intero PDF: solo gli appunti di ScoreDraw.",
                "Current page removes editable marks. Entire PDF removes ScoreDraw marks only.")),
        Control::button(1, [13, 55, 108, 27], tr!("Pagina corrente", "Current page")),
        Control::button(3, [126, 55, 118, 27], tr!("Intero PDF…", "Entire PDF…")),
        Control::button(2, [250, 55, 90, 27], tr!("Annulla", "Cancel")),
    ];
    let scope = match crate::dialog::show(
        hwnd, tr!("Elimina annotazioni", "Delete annotations"),
        [356, 94], &controls, Some(choose_scope), LPARAM(0),
    ) {
        Ok(scope) => scope,
        Err(error) => { state.borrow_mut().notify(hwnd, error.to_string()); return; }
    };
    if scope == 1 {
        let mut app = state.borrow_mut();
        if app.can_save_annotations() && app.ink.clear_marks() {
            app.save_ink(hwnd);
            app.notify(hwnd,
                tr!("Annotazioni rimosse dalla pagina. Salva per aggiornare il PDF.",
                    "Page annotations removed. Save to update the PDF.").into());
        }
    } else if scope == 3 && crate::dialog::message(
        hwnd,
        tr!("Elimina annotazioni", "Delete annotations"),
        tr!("Eliminare tutti gli appunti di ScoreDraw dal PDF corrente? Il file verrà aggiornato. Questa operazione non si può annullare.",
            "Delete every ScoreDraw mark in the current PDF? The file will be updated. This cannot be undone."),
        MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
    ) == IDYES {
        start_write(hwnd, &mut state.borrow_mut(), None, true);
    }
}

fn start_write(hwnd: HWND, app: &mut Reader, destination: Option<PathBuf>, deleting: bool) {
    if !app.can_save_annotations() { return; }
    let Some((score, store)) = app.current_score().zip(app.store.as_ref()) else { return };
    let Some(source) = score.source.clone() else { return };
    let (source, count, store, at) = (source, score.pdf_count, store.clone(), app.session);
    app.ink.cancel_contact();
    if !app.save_ink(hwnd) { return; }
    let in_place = destination.is_none();
    let barrier = if in_place {
        match app.saver.as_ref().map(Saver::barrier).transpose() {
            Ok(barrier) => barrier,
            Err(error) => { app.notify(hwnd, error.to_string()); return; }
        }
    } else { None };
    // A copy can include in-memory/recovered marks. Rewriting the original
    // must use only the settled, conflict-free persisted drafts.
    let mut snapshots = if in_place { HashMap::new() }
        else { app.saver.as_ref().map(Saver::snapshots).unwrap_or_default() };
    let source_path = source.path.clone();
    let (tx, rx) = mpsc::channel();
    let hwnd_address = hwnd.0 as isize;
    let result = std::thread::Builder::new().name("save-pdf-annotations".into()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Saver::wait_for_barrier(barrier).map_err(|error| error.to_string())?;
            if deleting {
                for page in 0..count {
                    let path = store.page_path(&source, page);
                    // Bulk deletion keeps foreign edits. Never derive their new snapshot
                    // from an older backup without first recovering the damaged draft.
                    let (mut draft, _) = pdf_edit::checked_page_draft(&path, page + 1)
                        .map_err(|error| error.to_string())?;
                    draft.marks.retain(|mark| mark.external_id().is_some());
                    snapshots.insert(path, Arc::new(draft));
                }
            }
            // Editable Save must carry local bookmark changes too: publishing creates
            // a new document revision and otherwise strands revision-keyed drafts.
            let bookmarks = Bookmarks::draft(&source, &store).map_err(|error| error.to_string())?;
            let changed = pdf_edit::save_editable(
                &source, destination.as_deref(), &store, bookmarks.as_ref(), &snapshots
            ).map_err(|error| error.to_string())?;
            Ok(Saved { at, source: source_path, copy: destination, changed, deleting })
        })).unwrap_or_else(|_| Err(
            tr!("Dati PDF non elaborabili.", "The PDF data couldn't be processed.").into()
        ));
        if tx.send(result).is_ok() { post(HWND(hwnd_address as _), RESULT); }
    });
    match result {
        Ok(_) => {
            app.annotation_job = Some(rx);
            // While updating the original, freeze edits so a new draft cannot be
            // written against the revision that is about to be replaced.
            app.original_export = in_place;
            app.notify(hwnd, tr!("Salvataggio del PDF…", "Saving PDF…").into());
        }
        Err(error) => app.notify(hwnd, error.to_string()),
    }
}
