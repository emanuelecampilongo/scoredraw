use super::*;
use std::io;
use std::fs;

pub(super) const CLOSE: u32 = WM_APP + 45;
pub(super) const BATCH_DONE: u32 = WM_APP + 46;

fn documents(store: &Store, tabs: &[ResumeSession],
    retained: Option<&HashMap<String, data::RetainedPdf>>) -> HashMap<String, ScoreFile>
{
    let mut dirty = HashMap::new();
    let mut checked = std::collections::HashSet::new();
    for entry in tabs.iter().flat_map(|tab| &tab.entries) {
        let Some(path) = entry.pdf_path() else { continue };
        let key = sessions::path_key(path);
        if !checked.insert(key.clone()) { continue; }
        let file = match retained.and_then(|files| files.get(&key)) {
            // The open tab already knows its revision. In particular, never
            // rehash all open PDFs on every tab insertion.
            Some(held) => held.source.clone(),
            None => match store.open_draft_source(path) {
                Ok(file) => file,
                Err(_) => continue,
            },
        };
        if has_sidecar(store, &file) { dirty.insert(key, file); }
    }
    dirty
}

fn has_sidecar(store: &Store, file: &ScoreFile) -> bool {
    // An unreadable draft is not proof of a clean document. Closing will
    // retry the strict read and fail instead of silently abandoning it.
    sidecars(store, file).map_or(true, |paths| !paths.is_empty())
}

fn sidecars(store: &Store, source: &ScoreFile) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(store.annotation_directory_checked(source)?) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let is_ink = path.extension().is_some_and(|ext| ext == "json")
            && path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| stem.parse::<u32>().is_ok());
        let is_bookmarks = entry.file_name() == "bookmarks.json";
        if is_ink || is_bookmarks {
            if !entry.file_type()?.is_file() {
                return Err(io::Error::other(trf!(
                    "Bozza non leggibile: {}.",
                    "Unreadable draft: {}.",
                    path.display()
                )));
            }
            paths.push(path);
        }
    }
    Ok(paths)
}

// Move drafts aside rather than deleting them. Restore moved pages if the batch fails.
fn retire(mut paths: Vec<PathBuf>) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    paths.sort_unstable();
    paths.dedup();
    let uid = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    // Acquire the same exclusive lock that the page writer uses. Gather every
    // path (including backups) before moving anything.
    let mut locks = Vec::new();
    let mut all = Vec::new();
    for page in paths {
        locks.push(fs::OpenOptions::new().write(true).create(true).truncate(false)
            .share_mode(0).open(page.with_extension("lock"))?);
        let backup = page.with_extension("bak");
        match fs::symlink_metadata(&backup) {
            Ok(meta) if meta.is_file() => all.push(backup),
            Ok(_) => return Err(io::Error::other(trf!(
                "Backup non leggibile: {}.",
                "Unreadable backup: {}.",
                backup.display()
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        all.push(page);
    }
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for path in all {
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        let target = path.with_extension(format!("{ext}.{uid}.discarded"));
        if let Err(error) = data::rename_new(&path, &target) {
            // Recover as many moved drafts as possible. Never overwrite an
            // original that appeared after the move; report every retained copy.
            let mut rollback_errors = Vec::new();
            for (original, backup) in moved.into_iter().rev() {
                if let Err(rollback) = data::rename_new(&backup, &original) {
                    rollback_errors.push(format!("{}: {rollback}", backup.display()));
                }
            }
            if rollback_errors.is_empty() {
                return Err(io::Error::other(format!("{}: {error}", path.display())));
            }
            let recovery = rollback_errors.join("\r\n");
            return Err(io::Error::other(trf!(
                "{}: {error}\r\nRipristino parziale. Copie di recupero:\r\n{recovery}",
                "{}: {error}\r\nPartial rollback. Recovery copies:\r\n{recovery}",
                path.display()
            )));
        }
        moved.push((path, target));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum CloseTarget { Window, StoreUpdate, Tab(usize) }

impl CloseTarget {
    pub(super) fn from_message(wp: WPARAM) -> Self {
        match wp.0 { 0 | 1 => Self::Window, usize::MAX => Self::StoreUpdate, n => Self::Tab(n - 2) }
    }

    pub(super) fn is_window(self) -> bool { !matches!(self, Self::Tab(_)) }

    pub(super) fn post(self, hwnd: HWND) {
        let wparam = match self { Self::Window => 1, Self::StoreUpdate => usize::MAX, Self::Tab(n) => n + 2 };
        let _ = unsafe { PostMessageW(Some(hwnd), CLOSE, WPARAM(wparam), LPARAM(0)) };
    }
}

pub(super) struct Detached {
    pub path: PathBuf,
    pub retained: Option<crate::data::RetainedPdf>,
}

pub(super) fn choose_recovery_copies(hwnd: HWND, detached: &[Detached])
    -> std::result::Result<Option<Vec<(crate::data::RetainedPdf, PathBuf)>>, String>
{
    let mut copies = Vec::new();
    for item in detached {
        let Some(retained) = &item.retained else {
            return Err(trf!(
                "Non è più disponibile l’originale di {}. Ripristina il PDF e riprova. La scheda non è stata chiusa.",
                "The original for {} is no longer available. Restore the PDF and try again. The tab was not closed.",
                item.path.display()
            ));
        };
        retained.verify().map_err(|e| e.to_string())?;
        let stem = item.path.file_stem().unwrap_or_default().to_string_lossy();
        let name = trf!("{stem} - recuperato.pdf", "{stem} - recovered.pdf");
        match tools::choose_destination(hwnd, Some(&name)).map_err(|e| e.to_string())? {
            Some(destination) => copies.push((retained.clone(), destination)),
            None => return Ok(None),
        }
    }
    Ok(Some(copies))
}

pub(super) type DetachedPaths = Vec<(PathBuf, Option<PathBuf>)>;

pub(super) fn replace_detached_entries(mut session: crate::data::ResumeWorkspace,
    detached: &[(PathBuf, Option<PathBuf>)]) -> Option<crate::data::ResumeWorkspace>
{
    let mut next_active = session.active;
    let mut original_index = 0;
    session.tabs.retain_mut(|tab| {
        let before = tab.entries.len();
        tab.entries.retain_mut(|entry| {
            let Some(path) = entry.pdf_path() else { return true };
            let key = sessions::path_key(path);
            match detached.iter().find(|(old, _)| sessions::path_key(old) == key) {
                Some((_, Some(destination))) => {
                    *entry = ScoreEntry::with_pdf(destination.clone(), entry.range(), entry.alias().unwrap_or(""));
                    true
                }
                Some((_, None)) => false,
                None => true,
            }
        });
        if before != tab.entries.len() { tab.page = 0; tab.setlist_position = None; }
        let keep = !tab.entries.is_empty();
        if !keep && original_index < session.active { next_active = next_active.saturating_sub(1); }
        original_index += 1;
        keep
    });
    session.active = next_active.min(session.tabs.len().saturating_sub(1));
    (!session.tabs.is_empty()).then_some(session)
}

#[derive(Clone, Copy)]
pub(super) struct SessionOnClose {
    pub keep: bool,
    pub remember: bool,
}

pub(super) struct Batch {
    pub target: CloseTarget,
    pub session: SessionOnClose,
    pub detached: DetachedPaths,
    pub result: mpsc::Receiver<BatchOutcome>,
}

#[derive(Default)]
pub(super) struct BatchOutcome {
    completed: Vec<ScoreFile>,
    published: Vec<PathBuf>,
    copies: Vec<PathBuf>,
    error: Option<String>,
}

impl BatchOutcome {
    fn failure_report(&self) -> Option<String> {
        let error = self.error.as_ref()?;
        let mut report = tr!(
            "Chiusura interrotta. Le schede restano aperte.",
            "Closing was stopped. The tabs remain open."
        ).to_owned();
        if !self.published.is_empty() {
            report.push_str(tr!("\r\n\r\nPDF originali aggiornati:", "\r\n\r\nUpdated original PDFs:"));
            for path in &self.published {
                report.push_str(&format!("\r\n{}", path.display()));
            }
        }
        if !self.copies.is_empty() {
            report.push_str(tr!("\r\n\r\nCopie salvate:", "\r\n\r\nSaved copies:"));
            for path in &self.copies {
                report.push_str(&format!("\r\n{}", path.display()));
            }
        }
        let unchanged: Vec<_> = self.completed.iter().filter(|file| !self.published.contains(&file.path)).collect();
        if !unchanged.is_empty() {
            report.push_str(tr!("\r\n\r\nBozze completate senza riscrivere il PDF:", "\r\n\r\nDrafts completed without rewriting the PDF:"));
            for file in unchanged {
                report.push_str(&format!("\r\n{}", file.path.display()));
            }
        }
        report.push_str(tr!("\r\n\r\nOperazione non completata:\r\n", "\r\n\r\nUncompleted operation:\r\n"));
        report.push_str(error);
        Some(report)
    }
}

impl Reader {
    pub(super) fn tab_is_dirty(&self, index: usize) -> bool {
        self.workspace.tabs.get(index).is_some_and(|tab|
            tab.entries.iter().filter_map(ScoreEntry::pdf_path).any(|path| self.dirty_documents.contains_key(&sessions::path_key(path))))
    }

    pub(super) fn refresh_drafts(&mut self) {
        if let Some(store) = &self.store {
            for (key, file) in documents(store, &self.workspace.tabs, Some(&self.retained_pdfs)) {
                if self.retained_pdfs.get(&key).is_none_or(|held| held.source.same_revision(&file)) {
                    self.dirty_documents.entry(key).or_insert(file);
                }
            }
        }
    }

    pub(super) fn mark_pdf_dirty(&mut self, hwnd: HWND) {
        if !self.ink.has_unsaved() { return; }
        // While an adjacent frame loads, visible may still be the prior page.
        // Drafts belong to its underlying PDF, never to the incoming virtual page.
        let page = self.visible.as_ref().filter(|(key,_)| key.session == self.session).map_or(self.selected, |(key,_)| key.index);
        let Some(source) = self.scores.iter().rev().find(|score| page >= score.first_page && page - score.first_page < score.count)
            .and_then(|score| score.source.clone()) else { return };
        self.mark_document_dirty(hwnd, source);
    }

    pub(super) fn mark_document_dirty(&mut self, hwnd: HWND, file: ScoreFile) {
        let key = sessions::path_key(&file.path);
        if self.dirty_documents.get(&key) == Some(&file) { return; }
        for (alias, held) in &self.retained_pdfs {
            if held.source.same_revision(&file) { self.dirty_documents.insert(alias.clone(), file.clone()); }
        }
        self.dirty_documents.insert(key, file);
        if let Some(strip) = Layout::new(hwnd, self.fullscreen.is_some()).strip { repaint_rect(hwnd, strip.rect); }
        self.checkpoint_workspace();
    }

    pub(super) fn cleared_draft(&mut self, path: &std::path::Path) {
        let key = sessions::path_key(path);
        self.dirty_documents.retain(|candidate, file| candidate != &key && sessions::path_key(&file.path) != key);
    }

    pub(super) fn checkpoint_workspace(&mut self) {
        if self.workspace.tabs.is_empty() { return; }
        let snapshot = self.workspace_snapshot();
        if snapshot == self.live_checkpoint { return; }
        if let Some(store) = &self.store && store.save_recovery_workspace(snapshot.as_ref()).is_ok() {
            self.live_checkpoint = snapshot;
        }
    }

    pub(super) fn close_plan(&mut self, hwnd: HWND, target: CloseTarget) -> Option<Vec<ScoreFile>> {
        let window = target.is_window();
        let CloseTarget::Tab(at) = target else { return self.collect_close_plan(hwnd, target, window); };
        self.workspace.tabs.get(at)?;
        self.collect_close_plan(hwnd, target, window)
    }

    fn collect_close_plan(&mut self, hwnd: HWND, target: CloseTarget, window: bool) -> Option<Vec<ScoreFile>> {
        if self.annotation_job.is_some() || self.exporting.is_some() || self.close_batch.is_some() {
            if window && self.close_batch.is_none() { self.close_after_export = Some(target); }
            return None;
        }
        self.ink.cancel_contact();
        if !self.save_ink(hwnd) { return None; }
        match self.save_status() {
            SaveStatus::Saving => {
                if window { self.close_after_save = Some(target); }
                else if let CloseTarget::Tab(at) = target { self.close_document_after_save = Some(at); }
                return None;
            }
            SaveStatus::Failed(error) => {
                if crate::dialog::message(hwnd, "ScoreDraw", &error, MB_RETRYCANCEL | MB_ICONWARNING) == IDRETRY
                    && self.retry_save(hwnd)
                {
                    if window { self.close_after_save = Some(target); }
                    else if let CloseTarget::Tab(at) = target { self.close_document_after_save = Some(at); }
                }
                return None;
            }
            SaveStatus::Recovered(paths) => {
                self.show_recovery(hwnd, &paths);
                return None;
            }
            SaveStatus::Idle => {}
        }
        let mut files: Vec<ScoreFile> = Vec::new();
        for (index, tab) in self.workspace.tabs.iter().enumerate() {
            if matches!(target, CloseTarget::Tab(at) if at != index) { continue; }
            let mut checked = std::collections::HashSet::new();
            for entry in &tab.entries {
                let Some(path) = entry.pdf_path() else { continue };
                let key = sessions::path_key(path);
                if !checked.insert(key.clone()) { continue; }
                let dirty = self.dirty_documents.get(&key);
                let retained = self.retained_pdfs.get(&key).map(|held| &held.source);
                let Some(file) = retained.or(dirty) else { continue; };
                if files.iter().any(|listed| listed.same_revision(file)) { continue; }
                // A shared draft belongs to the underlying PDF revision, even if a
                // setlist and a separate tab refer to it through different paths.
                let still_open = !window && self.workspace.tabs.iter().enumerate()
                    .any(|(i, other)| i != index && other.entries.iter().any(|e| {
                        let Some(path) = e.pdf_path() else { return false };
                        let other_key = sessions::path_key(path);
                        let other_file = self.retained_pdfs.get(&other_key).map(|held| &held.source)
                            .or_else(|| self.dirty_documents.get(&other_key));
                        other_file.is_some_and(|other| other.same_revision(file))
                            || (other_file.is_none() && other_key == key)
                    }));
                if !still_open
                    && (dirty.is_some_and(|d| d.same_revision(file))
                        || retained.is_some() && self.store.as_ref().is_some_and(|store| has_sidecar(store, file)))
                {
                    files.push(file.clone());
                }
            }
        }
        Some(files)
    }

    pub(super) fn detached_for_close(&self, target: CloseTarget) -> Vec<Detached> {
        let mut detached: Vec<Detached> = Vec::new();
        for (index, tab) in self.workspace.tabs.iter().enumerate() {
            if matches!(target, CloseTarget::Tab(at) if at != index) { continue; }
            for entry in &tab.entries {
                let Some(path) = entry.pdf_path() else { continue };
                let key = sessions::path_key(path);
                let retained = self.retained_pdfs.get(&key);
                let missing = retained.map_or_else(
                    || std::fs::metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
                    |retained| !retained.matches_path(),
                );
                if missing && !detached.iter().any(|d| sessions::path_key(&d.path) == key) {
                    detached.push(Detached { path: path.to_path_buf(), retained: retained.cloned() });
                }
            }
        }
        detached
    }

    pub(super) fn begin_close_batch(&mut self, hwnd: HWND, target: CloseTarget, files: Vec<ScoreFile>,
            save: bool, copies: Vec<(crate::data::RetainedPdf, PathBuf)>, session: SessionOnClose) {
        let Some(store) = self.store.clone() else { return };
        let detached: DetachedPaths = self.detached_for_close(target).into_iter().map(|item| {
            let destination = item.retained.as_ref().and_then(|retained|
                copies.iter().find(|(held, _)| held.source == retained.source).map(|(_, path)| path.clone()));
            (item.path, destination)
        }).collect();
        let (tx, rx) = mpsc::channel();
        let window_address = hwnd.0 as isize;
        if let Err(error) = std::thread::Builder::new().name("close-pdf-drafts".into()).spawn(move || {
            let outcome = run_close_batch(&store, files, save, copies);
            if tx.send(outcome).is_ok() { post(HWND(window_address as _), BATCH_DONE); }
        }) {
            self.show_error(hwnd, &error.to_string());
            return;
        }
        self.close_batch = Some(Batch { target, session, detached, result: rx });
        self.original_export = true;
        self.notify(hwnd, if save { tr!("Salvataggio dei PDF in corso…", "Saving PDFs…") }
            else { tr!("Chiusura delle bozze…", "Discarding drafts…") }.into());
    }

    pub(super) fn finish_close_batch(&mut self, hwnd: HWND) {
        let Some(batch) = self.close_batch.as_ref() else { return };
        let outcome = match batch.result.try_recv() {
            Ok(outcome) => outcome,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => BatchOutcome {
                error: Some(tr!("Operazione interrotta.", "The operation stopped.").into()),
                ..Default::default()
            },
        };
        let batch = self.close_batch.take().unwrap();
        self.original_export = false;
        let reload = self.scores.iter().any(|score| score.source.as_ref().is_some_and(|source| outcome.published.contains(&source.path)));
        self.forget_published_pdfs(&outcome.published);
        for file in &outcome.completed { self.cleared_draft(&file.path); }
        if let Some(report) = outcome.failure_report() {
            if reload {
                let entries = self.scores.iter().map(|score| score.entry.clone()).collect();
                self.reload_entries(hwnd, entries, self.selected);
            }
            // Use the reader's styled report, outside the mutable Reader borrow.
            self.export_report = Some(report);
            post(hwnd, SHOW_EXPORT_REPORT);
        } else {
            match batch.target {
                CloseTarget::Window | CloseTarget::StoreUpdate => { self.finish_close_with_recovery(hwnd, batch.target, &batch.detached, batch.session); return; }
                CloseTarget::Tab(index) => self.close_clean_tab(hwnd, index),
            }
        }
        self.checkpoint_workspace();
        repaint(hwnd);
    }
}

fn run_close_batch(store: &Store, files: Vec<ScoreFile>, save: bool,
    copies: Vec<(data::RetainedPdf, PathBuf)>) -> BatchOutcome
{
    let mut outcome = BatchOutcome::default();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> std::result::Result<(), String> {
        if !save {
            let mut paths = Vec::new();
            for file in &files {
                paths.extend(sidecars(store, file).map_err(|e| format!("{}: {e}", file.path.display()))?);
            }
            retire(paths).map_err(|e| e.to_string())?;
            outcome.completed = files;
        } else {
            let has_copy = |file: &ScoreFile| copies.iter().any(|(held, _)| held.source.same_revision(file));
            for (retained, destination) in &copies {
                let file = &retained.source;
                let bookmarks = Bookmarks::draft(file, store).map_err(|e| format!("{}: {e}", file.path.display()))?;
                pdf_edit::save_retained_copy(retained, destination, store, bookmarks.as_ref())
                    .map_err(|e| format!("{}: {e}", destination.display()))?;
                outcome.copies.push(destination.clone());
            }
            for file in files.iter().filter(|file| !has_copy(file)).cloned() {
                let changed = commit_close_draft(store, &file)
                    .map_err(|e| format!("{}: {e}", file.path.display()))?;
                if changed { outcome.published.push(file.path.clone()); }
                outcome.completed.push(file);
            }
            // Do not discard any recovered source drafts if another save in this batch failed.
            let mut paths = Vec::new();
            for file in files.iter().filter(|file| has_copy(file)) {
                paths.extend(sidecars(store, file).map_err(|e| format!("{}: {e}", file.path.display()))?);
            }
            retire(paths).map_err(|e| e.to_string())?;
            outcome.completed.extend(files.into_iter().filter(has_copy));
        }
        Ok(())
    })).unwrap_or_else(|_| Err(tr!("Elaborazione del PDF interrotta.", "PDF processing stopped.").into()));
    outcome.error = result.err();
    outcome
}

fn commit_close_draft(store: &Store, file: &ScoreFile) -> std::result::Result<bool, String> {
    let paths = sidecars(store, file).map_err(|e| e.to_string())?;
    let bookmarks = Bookmarks::draft(file, store).map_err(|e| e.to_string())?;
    let changed = pdf_edit::save_editable(file, None, store, bookmarks.as_ref(), &HashMap::new())
        .map_err(|e| e.to_string())?;
    if !changed { retire(paths).map_err(|e| e.to_string())?; }
    Ok(changed)
}

pub(super) fn has_interrupted_drafts(store: &Store, session: &crate::data::ResumeWorkspace) -> bool {
    !documents(store, &session.tabs, None).is_empty()
}


#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pdf(path: &std::path::Path) {
        use lopdf::{Document, Object, dictionary};
        let mut pdf = Document::with_version("1.5");
        let pages = pdf.new_object_id();
        let page = pdf.add_object(dictionary! { "Type" => "Page", "Parent" => Object::Reference(pages) });
        pdf.set_object(pages, dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 700.into()],
        });
        let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(pages) });
        pdf.trailer.set("Root", Object::Reference(catalog));
        pdf.save(path).unwrap();
    }

    #[test]
    fn close_save_keeps_a_damaged_page_and_its_backup_until_recovery() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let path = scratch.0.join("score.pdf");
        minimal_pdf(&path);
        let file = ScoreFile::open(&path).unwrap().0;
        let draft = store.page_path(&file, 0);
        let backup = draft.with_extension("bak");
        fs::create_dir_all(draft.parent().unwrap()).unwrap();
        fs::write(&draft, b"[broken").unwrap();
        fs::write(&backup, b"[]").unwrap();
        let original = fs::read(&path).unwrap();

        let outcome = run_close_batch(&store, vec![file.clone()], true, Vec::new());
        let error = outcome.error.unwrap();
        assert!(error.contains("page 1 ") || error.contains("pagina 1 "));
        assert!(outcome.completed.is_empty());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&draft).unwrap(), b"[broken");
        assert_eq!(fs::read(&backup).unwrap(), b"[]");

        let (marks, revision, recovered) = data::read_page::<Vec<crate::ink::Mark>>(&draft).unwrap();
        assert!(recovered);
        data::write_page(&draft, revision, &marks).unwrap();
        let retry = run_close_batch(&store, vec![file], true, Vec::new());
        assert!(retry.error.is_none());
        assert_eq!(retry.completed.len(), 1);
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn unreadable_draft_is_not_clean_and_cannot_be_committed_or_discarded() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let path = scratch.0.join("score.pdf");
        minimal_pdf(&path);
        let file = ScoreFile::open(&path).unwrap().0;
        let draft = store.bookmarks_path(&file);
        fs::create_dir_all(&draft).unwrap();
        let original = fs::read(&path).unwrap();
        assert!(has_sidecar(&store, &file));
        assert!(sidecars(&store, &file).is_err());
        assert!(Bookmarks::draft(&file, &store).is_err());
        for save in [false, true] {
            let outcome = run_close_batch(&store, vec![file.clone()], save, Vec::new());
            assert!(outcome.error.is_some());
            assert!(outcome.completed.is_empty());
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(draft.is_dir());
        }
    }

    #[test]
    fn batch_reports_partial_success_and_does_not_clear_failed_or_unattempted_drafts() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let paths = ["first.pdf", "second.pdf", "third.pdf"].map(|name| scratch.0.join(name));
        for path in &paths { minimal_pdf(path); }
        let files = paths.each_ref().map(|path| ScoreFile::open(path).unwrap().0);
        let mut bookmarks = Bookmarks::default();
        bookmarks.insert(pdf_edit::BookmarkPosition::Last, "Entrance".into(), 1);
        for file in &files { data::write_json(&store.bookmarks_path(file), &bookmarks).unwrap(); }
        fs::write(store.bookmarks_path(&files[1]), b"{corrupt").unwrap();
        let second_before = fs::read(&paths[1]).unwrap();
        let third_before = fs::read(&paths[2]).unwrap();

        let outcome = run_close_batch(&store, files.to_vec(), true, Vec::new());
        assert_eq!(outcome.completed, vec![files[0].clone()]);
        assert_eq!(outcome.published, vec![files[0].path.clone()]);
        let report = outcome.failure_report().unwrap();
        assert!(report.contains("first.pdf") && report.contains("second.pdf"));
        let first = ScoreFile::open(&paths[0]).unwrap().0;
        assert_eq!(Bookmarks::read(&first, &store).unwrap().entries[0].title, "Entrance");
        assert_eq!(fs::read(&paths[1]).unwrap(), second_before);
        assert_eq!(fs::read(&paths[2]).unwrap(), third_before);
        assert_eq!(fs::read(store.bookmarks_path(&files[1])).unwrap(), b"{corrupt");
        assert_eq!(Bookmarks::draft(&files[2], &store).unwrap().unwrap(), bookmarks);
    }

    #[test]
    fn batch_reports_recovered_copy_even_when_later_original_fails_and_keeps_copy_draft() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let lost = scratch.0.join("lost.pdf");
        let moved = scratch.0.join("moved.pdf");
        let destination = scratch.0.join("recovered.pdf");
        let failed = scratch.0.join("failed.pdf");
        minimal_pdf(&lost);
        minimal_pdf(&failed);
        let retained = data::RetainedPdf::open(&lost).unwrap();
        let file = ScoreFile::open(&failed).unwrap().0;
        let mut bookmarks = Bookmarks::default();
        bookmarks.insert(pdf_edit::BookmarkPosition::Last, "Recovered entrance".into(), 1);
        data::write_json(&store.bookmarks_path(&retained.source), &bookmarks).unwrap();
        data::write_json(&store.bookmarks_path(&file), &bookmarks).unwrap();
        fs::write(store.bookmarks_path(&file), b"{corrupt").unwrap();
        fs::rename(&lost, &moved).unwrap();
        fs::write(&lost, b"Replacement").unwrap();

        let outcome = run_close_batch(&store, vec![retained.source.clone(), file.clone()], true,
            vec![(retained.clone(), destination.clone())]);
        assert!(outcome.completed.is_empty() && outcome.published.is_empty());
        assert_eq!(outcome.copies, vec![destination.clone()]);
        assert!(outcome.failure_report().unwrap().contains("recovered.pdf"));
        let saved = ScoreFile::open(&destination).unwrap().0;
        assert_eq!(Bookmarks::read(&saved, &store).unwrap().entries[0].title, "Recovered entrance");
        assert_eq!(fs::read(&lost).unwrap(), b"Replacement");
        assert_eq!(Bookmarks::draft(&retained.source, &store).unwrap().unwrap(), bookmarks);
        assert!(store.bookmarks_path(&file).is_file());
    }

    #[test]
    fn retiring_drafts_rolls_back_every_prior_move_if_a_later_file_is_locked() {
        use std::os::windows::fs::OpenOptionsExt;
        let scratch = data::Scratch::new();
        let first = scratch.0.join("0.json");
        let second = scratch.0.join("1.json");
        fs::write(&first, b"primary").unwrap();
        fs::write(first.with_extension("bak"), b"backup").unwrap();
        fs::write(&second, b"locked").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&second).unwrap();
        assert!(retire(vec![first.clone(), second.clone()]).is_err());
        drop(held);
        assert_eq!(fs::read(&first).unwrap(), b"primary");
        assert_eq!(fs::read(first.with_extension("bak")).unwrap(), b"backup");
        assert_eq!(fs::read(&second).unwrap(), b"locked");
        // No move may overwrite an already existing file.
        assert!(data::rename_new(&first, &second).is_err());
        assert_eq!(fs::read(&first).unwrap(), b"primary");
        assert_eq!(fs::read(&second).unwrap(), b"locked");
    }

    #[test]
    fn unavailable_clean_tab_prompts_and_window_resume_uses_only_valid_paths() {
        let scratch = crate::data::Scratch::new();
        let original = scratch.0.join("original.pdf");
        let replacement_path = scratch.0.join("replacement.pdf");
        let recovered = scratch.0.join("recovered.pdf");
        let other = scratch.0.join("other.pdf");
        fs::write(&original, b"Original").unwrap();
        fs::write(&other, b"Other").unwrap();
        let held = crate::data::RetainedPdf::open(&original).unwrap();
        let first = sessions::document(vec![ScoreEntry::new(original.clone(), Some((2, 4)))], false);
        let second = sessions::document(vec![ScoreEntry::Whole(other.clone())], false);
        let mut reader = Reader::default();
        reader.workspace.tabs = vec![first.clone(), second.clone()];
        reader.workspace.active = 1;
        reader.retained_pdfs.insert(sessions::path_key(&original), held);
        assert!(reader.detached_for_close(CloseTarget::Window).is_empty());
        fs::rename(&original, &replacement_path).unwrap();
        fs::write(&original, b"Replacement").unwrap();
        assert!(reader.detached_for_close(CloseTarget::Tab(1)).is_empty());
        let lost = reader.detached_for_close(CloseTarget::Tab(0));
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].path, original);
        assert!(lost[0].retained.is_some());
        assert_eq!(reader.workspace.tabs.len(), 2);

        let previous = crate::data::ResumeWorkspace {
            tabs: vec![first, second], active: 1, restore_on_launch: false,
        };
        let saved = replace_detached_entries(previous.clone(), &[(original.clone(), Some(recovered.clone()))]).unwrap();
        assert_eq!((saved.tabs.len(), saved.active), (2, 1));
        assert_eq!(saved.tabs[0].entries[0], ScoreEntry::new(recovered, Some((2, 4))));
        let discarded = replace_detached_entries(previous, &[(original, None)]).unwrap();
        assert_eq!((discarded.tabs.len(), discarded.active), (1, 0));
        assert_eq!(discarded.tabs[0].entries[0].path(), &other);
    }

    #[test]
    fn setlist_close_lists_only_dirty_sources_once_and_keeps_shared_drafts() {
        let scratch = crate::data::Scratch::new();
        let a = scratch.0.join("a.pdf");
        let b = scratch.0.join("b.pdf");
        let clean = scratch.0.join("clean.pdf");
        for path in [&a, &b, &clean] { fs::write(path, b"synthetic score").unwrap(); }
        let (first, _) = ScoreFile::open(&a).unwrap();
        let (second, _) = ScoreFile::open(&b).unwrap();
        let mut reader = Reader::default();
        reader.workspace.tabs = vec![
            sessions::document([a.clone(), b.clone(), a.clone(), clean]
                .into_iter().map(ScoreEntry::Whole).collect(), true),
            sessions::document(vec![ScoreEntry::Whole(b.clone())], false),
        ];
        reader.dirty_documents.insert(sessions::path_key(&a), first.clone());
        reader.dirty_documents.insert(sessions::path_key(&b), second.clone());
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Tab(0)), Some(vec![first.clone()]));
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Window), Some(vec![first, second]));
    }

    #[test]
    fn closing_a_pdf_alias_keeps_the_shared_revision_draft() {
        let scratch = crate::data::Scratch::new();
        let a = scratch.0.join("original.pdf");
        let alias = scratch.0.join("second-path.pdf");
        fs::write(&a, b"synthetic score").unwrap();
        fs::hard_link(&a, &alias).unwrap();
        let first = crate::data::RetainedPdf::open(&a).unwrap();
        let second = crate::data::RetainedPdf::open(&alias).unwrap();
        assert_ne!(first.source, second.source);
        assert!(first.source.same_revision(&second.source));
        let mut reader = Reader::default();
        reader.workspace.tabs = vec![
            sessions::document(vec![ScoreEntry::Whole(a.clone())], false),
            sessions::document(vec![ScoreEntry::Whole(alias.clone())], true),
        ];
        for (path, held) in [(&a, &first), (&alias, &second)] {
            reader.dirty_documents.insert(sessions::path_key(path), held.source.clone());
            reader.retained_pdfs.insert(sessions::path_key(path), held.clone());
        }
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Tab(0)), Some(vec![]));
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Tab(1)), Some(vec![]));
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Window), Some(vec![first.source]));
    }

    #[test]
    fn same_filename_and_bytes_never_share_an_annotation_draft() {
        let scratch = crate::data::Scratch::new();
        let store = Store::at(scratch.0.join("data"));
        let one = scratch.0.join("one").join("score.pdf");
        let two = scratch.0.join("two").join("score.pdf");
        for path in [&one, &two] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"identical source bytes").unwrap();
        }
        let (first, _) = ScoreFile::open(&one).unwrap();
        let (second, _) = ScoreFile::open(&two).unwrap();
        let first_page = store.page_path(&first, 0);
        let second_page = store.page_path(&second, 0);
        fs::create_dir_all(first_page.parent().unwrap()).unwrap();
        fs::write(&first_page, "[]").unwrap();
        let saved = crate::data::ResumeWorkspace {
            tabs: vec![sessions::document(vec![ScoreEntry::Whole(one.clone())], false)],
            active: 0,
            restore_on_launch: false,
        };
        let merged = sessions::with_opened_pdfs(saved, &[two.clone()]);
        assert_eq!((merged.tabs.len(), merged.active), (2, 1));
        assert_ne!(first_page, second_page);
        assert!(first_page.is_file());
        assert!(!second_page.exists());
        let dirty = documents(&store, &merged.tabs, None);
        assert_eq!(dirty.len(), 1);
        assert_eq!(dirty.get(&sessions::path_key(&one)), Some(&first));
        assert!(!dirty.contains_key(&sessions::path_key(&two)));
    }

    #[test]
    fn bookmark_only_drafts_reopen_stay_shared_and_commit_or_discard_without_ink() {
        use lopdf::{Document, Object, dictionary};
        let scratch = crate::data::Scratch::new();
        let store = Store::at(scratch.0.join("data"));
        let path = scratch.0.join("score.pdf");
        let mut pdf = Document::with_version("1.5");
        let pages = pdf.new_object_id();
        let page = pdf.add_object(dictionary! { "Type" => "Page", "Parent" => Object::Reference(pages) });
        pdf.set_object(pages, dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 700.into()],
        });
        let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(pages) });
        pdf.trailer.set("Root", Object::Reference(catalog));
        pdf.save(&path).unwrap();

        let original = ScoreFile::open(&path).unwrap().0;
        let mut bookmark = Bookmarks::default();
        bookmark.insert(pdf_edit::BookmarkPosition::Last, "Entrance".to_owned(), 1);
        crate::data::write_json(&store.bookmarks_path(&original), &bookmark).unwrap();
        assert_eq!(sidecars(&store, &original).unwrap(), [store.bookmarks_path(&original)]);
        let tab = sessions::document(vec![ScoreEntry::Whole(path.clone())], false);
        let shared = sessions::document(vec![ScoreEntry::Whole(path.clone())], true);
        let mut reader = Reader { store: Some(store.clone()), ..Reader::default() };
        reader.workspace.tabs = vec![tab.clone(), shared];
        let earlier = crate::data::ResumeWorkspace { tabs: vec![tab.clone()], active: 0, restore_on_launch: false };
        assert!(has_interrupted_drafts(&store, &earlier));
        reader.refresh_drafts();
        assert!(reader.tab_is_dirty(0) && reader.tab_is_dirty(1));
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Tab(0)), Some(Vec::new()));
        assert_eq!(reader.close_plan(HWND::default(), CloseTarget::Window), Some(vec![original.clone()]));
        // Cancelling leaves the revision-bound draft unchanged; it also remains readable on return.
        assert_eq!(Bookmarks::read(&original, &store).unwrap(), bookmark);

        assert!(commit_close_draft(&store, &original).unwrap());
        assert!(!store.bookmarks_path(&original).exists());
        let published = ScoreFile::open(&path).unwrap().0;
        let native = Bookmarks::read(&published, &store).unwrap();
        assert_eq!(native.entries[0].title, "Entrance");

        let mut deleted = native.clone();
        deleted.remove(0);
        assert!(deleted.entries.is_empty());
        crate::data::write_json(&store.bookmarks_path(&published), &deleted).unwrap();
        assert!(has_interrupted_drafts(&store, &earlier));
        assert!(Bookmarks::read(&published, &store).unwrap().entries.is_empty());
        let before_discard = fs::read(&path).unwrap();
        retire(sidecars(&store, &published).unwrap()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before_discard);
        assert_eq!(Bookmarks::read(&published, &store).unwrap(), native);
        assert!(!has_interrupted_drafts(&store, &earlier));

        crate::data::write_json(&store.bookmarks_path(&published), &deleted).unwrap();
        assert!(commit_close_draft(&store, &published).unwrap());
        let without_bookmarks = ScoreFile::open(&path).unwrap().0;
        assert!(Bookmarks::read(&without_bookmarks, &store).unwrap().entries.is_empty());
        assert!(!store.bookmarks_path(&published).exists());
    }

    #[test]
    fn discarded_drafts_no_longer_trigger_recovery_and_never_change_pdf() {
        let scratch = crate::data::Scratch::new();
        let store = Store::at(scratch.0.join("data"));
        let path = scratch.0.join("score.pdf");
        fs::write(&path, b"source bytes").unwrap();
        let (file, _) = ScoreFile::open(&path).unwrap();
        let page = store.page_path(&file, 0);
        fs::create_dir_all(page.parent().unwrap()).unwrap();
        fs::write(&page, b"[]").unwrap();
        fs::write(store.bookmarks_path(&file), b"[]").unwrap();
        let session = crate::data::ResumeWorkspace {
            tabs: vec![sessions::document(vec![ScoreEntry::Whole(path.clone())], false)],
            active: 0,
            restore_on_launch: false,
        };
        assert!(has_interrupted_drafts(&store, &session));
        retire(sidecars(&store, &file).unwrap()).unwrap();
        assert!(!has_interrupted_drafts(&store, &session));
        assert_eq!(fs::read(path).unwrap(), b"source bytes");
        assert!(!store.bookmarks_path(&file).is_file());
    }
}