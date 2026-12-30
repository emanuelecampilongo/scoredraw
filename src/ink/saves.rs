use super::{Mark, PageMarks};
use crate::data::{self, Revision};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const SAVE_RESULT: u32 = WM_APP + 7;

#[derive(Clone, Debug, Default)]
pub enum SaveStatus {
    #[default]
    Idle,
    Saving,
    Failed(String),
    Recovered(Vec<PathBuf>),
}

enum Job {
    Persist(PathBuf),
    Barrier(mpsc::Sender<SaveStatus>),
}

pub struct Saver {
    jobs: mpsc::Sender<Job>,
    ledger: Arc<Mutex<Ledger>>,
}

#[derive(Default)]
struct Ledger {
    sequence: u64,
    pages: HashMap<PathBuf, Entry>,
}

struct Entry {
    revision: Revision,
    admitted: std::collections::BTreeSet<lopdf::ObjectId>,
    pending: Option<Pending>,
    recovered: Option<Recovery>,
}

struct Recovery {
    path: PathBuf,
    marks: Arc<PageMarks>,
}

struct Pending {
    id: u64,
    marks: Arc<PageMarks>,
    error: Option<String>,
}

impl Saver {
    pub(crate) fn snapshots(&self) -> HashMap<PathBuf, Arc<PageMarks>> {
        lock(&self.ledger)
            .pages
            .iter()
            .filter_map(|(path, entry)| {
                entry
                    .pending
                    .as_ref()
                    .map(|pending| &pending.marks)
                    .or_else(|| entry.recovered.as_ref().map(|recovery| &recovery.marks))
                    .map(|marks| (path.clone(), Arc::clone(marks)))
            })
            .collect()
    }

    pub fn start(hwnd: Option<HWND>) -> io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let ledger = Arc::new(Mutex::new(Ledger::default()));
        let shared = ledger.clone();
        let window = hwnd.map(|window| window.0 as isize);
        std::thread::Builder::new()
            .name("salva-annotazioni".into())
            .spawn(move || {
                for job in queue {
                    match job {
                        Job::Persist(path) => {
                            persist(&shared, &path);
                            if let Some(window) = window {
                                let _ = unsafe {
                                    PostMessageW(Some(HWND(window as _)), SAVE_RESULT, WPARAM(0), LPARAM(0))
                                };
                            }
                        }
                        Job::Barrier(result) => {
                            // Every preceding job has returned, including its
                            // conflict recovery. Do not hold the ledger while sending.
                            let status = ledger_status(&lock(&shared));
                            let _ = result.send(status);
                        }
                    }
                }
            })?;
        Ok(Self { jobs, ledger })
    }

    #[cfg(test)]
    pub(super) fn load(&self, path: &Path) -> io::Result<(Vec<Mark>, Revision, bool)> {
        self.load_with_import(path, &[])
    }

    pub(super) fn load_with_import(&self, path: &Path, imported: &[Mark]) -> io::Result<(Vec<Mark>, Revision, bool)> {
        if let Some(entry) = lock(&self.ledger).pages.get(path) {
            if let Some(latest) = &entry.pending {
                return Ok((latest.marks.marks.clone(), entry.revision, false));
            }
            if let Some(recovery) = &entry.recovered {
                return Ok((recovery.marks.marks.clone(), entry.revision, false));
            }
        }
        let (mut draft, revision, recovered): (PageMarks, _, _) = data::read_page(path)?;
        let mut present: std::collections::BTreeSet<_> = draft.marks.iter().filter_map(Mark::external_id).collect();
        for mark in imported {
            if let Some(id) = mark.external_id() {
                draft.admitted.insert(id);
                if !draft.deleted.contains(&id) && present.insert(id) {
                    draft.marks.push(mark.clone());
                }
            } else if revision.is_none() {
                draft.marks.push(mark.clone());
            }
        }
        let mut ledger = lock(&self.ledger);
        let entry = ledger.pages.entry(path.to_owned()).or_insert(Entry {
            revision, admitted: Default::default(), pending: None, recovered: None,
        });
        entry.revision = revision;
        entry.admitted = draft.admitted;
        Ok((draft.marks, revision, recovered))
    }

    pub(super) fn submit(
        &self,
        path: PathBuf,
        revision: Revision,
        marks: Vec<Mark>,
    ) -> io::Result<()> {
        let mut ledger = lock(&self.ledger);
        ledger.sequence += 1;
        let id = ledger.sequence;
        let entry = ledger.pages.entry(path.clone()).or_insert(Entry {
            revision,
            admitted: Default::default(),
            pending: None,
            recovered: None,
        });
        let live = marks.iter().filter_map(Mark::external_id).collect();
        let deleted = entry.admitted.difference(&live).copied().collect();
        let draft = PageMarks { version: 1, marks, admitted: entry.admitted.clone(), deleted };
        let previous = entry.pending.replace(Pending {
            id,
            marks: Arc::new(draft),
            error: None,
        });
        if let Err(error) = self.send(path) {
            entry.pending = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn status(&self) -> SaveStatus {
        ledger_status(&lock(&self.ledger))
    }

    /// Enqueue after the last requested page save while edits are frozen.
    /// The receiving PDF worker (never the UI) waits for the result.
    pub(crate) fn barrier(&self) -> io::Result<mpsc::Receiver<SaveStatus>> {
        let (tx, rx) = mpsc::channel();
        self.jobs.send(Job::Barrier(tx)).map_err(|_| background_stopped())?;
        Ok(rx)
    }

    pub(crate) fn wait_for_barrier(barrier: Option<mpsc::Receiver<SaveStatus>>) -> io::Result<()> {
        let Some(barrier) = barrier else { return Ok(()) };
        let status = barrier.recv().map_err(|_| background_stopped())?;
        match status {
            SaveStatus::Idle => Ok(()),
            SaveStatus::Saving => Err(io::Error::other(tr!(
                "Le bozze sono ancora in salvataggio. Riprova; il PDF originale non è stato modificato.",
                "Drafts are still being saved. Try again; the original PDF has not been changed."
            ))),
            SaveStatus::Failed(error) => Err(io::Error::other(trf!(
                "Salvataggio delle bozze non riuscito: {error}. Il PDF originale non è stato modificato.",
                "Draft saving failed: {error}. The original PDF has not been changed."
            ))),
            SaveStatus::Recovered(paths) => {
                let paths = paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join("\r\n");
                Err(io::Error::other(trf!(
                    "Le modifiche in conflitto sono conservate nelle copie di recupero. Il PDF originale non è stato modificato.\r\n{paths}",
                    "Conflicting edits are preserved in recovery copies. The original PDF has not been changed.\r\n{paths}"
                )))
            }
        }
    }

    pub fn retry(&self) -> io::Result<()> {
        let mut ledger = lock(&self.ledger);
        for (path, entry) in &mut ledger.pages {
            if let Some(pending) = &mut entry.pending
                && pending.error.is_some()
            {
                self.send(path.clone())?;
                pending.error = None;
            }
        }
        Ok(())
    }

    fn send(&self, path: PathBuf) -> io::Result<()> {
        self.jobs.send(Job::Persist(path)).map_err(|_| background_stopped())
    }
}

fn background_stopped() -> io::Error {
    io::Error::other(tr!(
        "Il salvataggio in background è stato interrotto.",
        "Background saving stopped."
    ))
}

fn ledger_status(ledger: &Ledger) -> SaveStatus {
    let mut failed = None;
    for entry in ledger.pages.values() {
        if let Some(pending) = &entry.pending {
            if pending.error.is_none() {
                return SaveStatus::Saving;
            }
            failed = pending.error.as_deref();
        }
    }
    if let Some(failed) = failed {
        SaveStatus::Failed(failed.to_owned())
    } else {
        let mut paths: Vec<_> = ledger.pages.values()
            .filter_map(|entry| entry.recovered.as_ref())
            .map(|recovery| recovery.path.clone())
            .collect();
        if paths.is_empty() {
            SaveStatus::Idle
        } else {
            paths.sort_unstable();
            SaveStatus::Recovered(paths)
        }
    }
}

fn persist(shared: &Mutex<Ledger>, path: &Path) {
    let (id, revision, marks, recovery) = {
        let ledger = lock(shared);
        let Some(entry) = ledger.pages.get(path) else {
            return;
        };
        let Some(pending) = entry
            .pending
            .as_ref()
            .filter(|pending| pending.error.is_none())
        else {
            return;
        };
        (
            pending.id,
            entry.revision,
            pending.marks.clone(),
            entry
                .recovered
                .as_ref()
                .map(|recovery| recovery.path.clone()),
        )
    };
    let result = match recovery {
        Some(copy) => data::write_json(&copy, marks.as_ref()).map(|()| Saved::Recovery(copy)),
        None => persist_primary(path, revision, &marks),
    };
    let mut ledger = lock(shared);
    let Some(entry) = ledger.pages.get_mut(path) else {
        return;
    };
    match result {
        Ok(saved) => {
            match saved {
                Saved::Canonical(revision) => entry.revision = revision,
                Saved::Recovery(copy) => {
                    entry.recovered = Some(Recovery { path: copy, marks });
                }
            }
            if entry
                .pending
                .as_ref()
                .is_some_and(|pending| pending.id == id)
            {
                entry.pending = None;
            }
        }
        Err(error) => {
            if let Some(pending) = &mut entry.pending
                && pending.id == id
            {
                pending.error = Some(error.to_string());
            }
        }
    }
}

enum Saved {
    Canonical(Revision),
    Recovery(PathBuf),
}

fn persist_primary(path: &Path, revision: Revision, marks: &Arc<PageMarks>) -> io::Result<Saved> {
    let mut outcome = data::write_page(path, revision, marks.as_ref());
    for delay in [15, 40, 80] {
        if !outcome
            .as_ref()
            .is_err_and(|error| matches!(error.raw_os_error(), Some(32 | 33)))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(delay));
        outcome = data::write_page(path, revision, marks.as_ref());
    }
    match outcome {
        Ok(updated) => Ok(Saved::Canonical(updated)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            data::write_recovery(path, marks).map(Saved::Recovery)
        }
        Err(error) => Err(error),
    }
}

fn lock(ledger: &Mutex<Ledger>) -> MutexGuard<'_, Ledger> {
    ledger.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recovery_paths(saver: &Saver) -> Vec<PathBuf> {
        let started = std::time::Instant::now();
        loop {
            match saver.status() {
                SaveStatus::Saving => {
                    assert!(started.elapsed().as_secs() < 5);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                SaveStatus::Recovered(paths) => return paths,
                status => panic!("{status:?}"),
            }
        }
    }

    #[test]
    fn barrier_waits_for_page_writes_and_blocks_original_publication_after_conflict() {
        let scratch = data::Scratch::new();
        let path = scratch.0.join("0.json");
        let saver = Saver::start(None).unwrap();
        let mark = Mark::Stroke {
            external: None,
            style: data::Settings::default().pen,
            variable: true,
            points: Arc::new(Vec::new()),
        };
        saver.submit(path.clone(), None, vec![mark.clone()]).unwrap();
        let barrier = saver.barrier().unwrap();
        // Receiver readiness is bounded in the test. The app waits only on
        // a background thread, and the FIFO worker never waits for the UI.
        assert!(matches!(barrier.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), SaveStatus::Idle));
        let (_, previous, _) = data::read_page::<Vec<Mark>>(&path).unwrap();
        assert!(previous.is_some());

        // Simulate a different writer since this page was loaded.
        let other_writer = vec![mark.clone(), mark.clone()];
        data::write_page(&path, previous, &other_writer).unwrap();
        saver.submit(path.clone(), previous, vec![mark]).unwrap();
        let barrier = saver.barrier().unwrap();
        let source = scratch.0.join("original.pdf");
        std::fs::write(&source, b"Original bytes").unwrap();
        let guarded_write = || -> io::Result<()> {
            Saver::wait_for_barrier(Some(barrier))?;
            std::fs::write(&source, b"Would overwrite original after conflict")
        };
        assert!(guarded_write().is_err());
        assert_eq!(std::fs::read(&source).unwrap(), b"Original bytes");
        assert_eq!(data::read_page::<Vec<Mark>>(&path).unwrap().0.len(), 2);
        let copies = recovery_paths(&saver);
        assert_eq!(copies.len(), 1);
        assert_eq!(data::read_page::<Vec<Mark>>(&copies[0]).unwrap().0.len(), 1);
        // Save-as/exports to a separate destination can still use snapshots.
        assert_eq!(saver.snapshots().get(&path).unwrap().marks.len(), 1);
    }

    #[test]
    fn barrier_rejects_failed_page_io_without_losing_pending_marks() {
        let scratch = data::Scratch::new();
        let path = scratch.0.join("0.json");
        // Force actual FS failure while preserving a place for the lock file.
        std::fs::create_dir(&path).unwrap();
        let saver = Saver::start(None).unwrap();
        let mark = Mark::Stroke {
            external: None,
            style: data::Settings::default().pen,
            variable: true,
            points: Arc::new(Vec::new()),
        };
        saver.submit(path.clone(), None, vec![mark]).unwrap();
        let status = saver.barrier().unwrap().recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(matches!(status, SaveStatus::Failed(_)));
        assert!(Saver::wait_for_barrier(Some(saver.barrier().unwrap())).is_err());
        assert_eq!(saver.snapshots().get(&path).unwrap().marks.len(), 1);
        assert!(path.is_dir());
    }
    #[test]
    fn legacy_draft_merges_external_and_persists_only_admitted_deletions() {
        let scratch = data::Scratch::new();
        let path = scratch.0.join("page.json");
        data::write_json(&path, &Vec::<Mark>::new()).unwrap();
        let saver = Saver::start(None).unwrap();
        let mark = Mark::external_stroke((3, 0), data::Settings::default().pen, vec![[0.1, 0.1], [0.2, 0.2]]);
        let (imported, revision, _) = saver.load_with_import(&path, &[mark.clone()]).unwrap();
        assert_eq!(imported[0].external_id(), Some((3, 0)));
        saver.submit(path.clone(), revision, Vec::new()).unwrap();
        let start = std::time::Instant::now();
        while matches!(saver.status(), SaveStatus::Saving) {
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (draft, _, _) = data::read_page::<PageMarks>(&path).unwrap();
        assert_eq!(draft.admitted, [(3, 0)].into_iter().collect());
        assert_eq!(draft.deleted, [(3, 0)].into_iter().collect());
        let next = Saver::start(None).unwrap();
        let (reopened, _, _) = next.load_with_import(&path, &[mark]).unwrap();
        assert!(reopened.is_empty());
    }


    #[test]
    fn retains_conflicting_edits_when_revisiting_a_page_and_reuses_the_copy() {
        let scratch = data::Scratch::new();
        let path = scratch.0.join("0.json");
        data::write_json(&path, &Vec::<Mark>::new()).unwrap();
        let saver = Saver::start(None).unwrap();
        let mark = Mark::Stroke {
            external: None,
            style: data::Settings::default().pen,
            variable: true,
            points: Arc::new(Vec::new()),
        };
        saver
            .submit(path.clone(), None, vec![mark.clone()])
            .unwrap();
        let copies = recovery_paths(&saver);
        assert_eq!(copies.len(), 1);
        assert_ne!(path, copies[0]);
        assert_eq!(saver.load(&path).unwrap().0.len(), 1);

        saver
            .submit(path.clone(), None, vec![mark.clone(), mark])
            .unwrap();
        assert_eq!(recovery_paths(&saver), copies);
        assert_eq!(saver.load(&path).unwrap().0.len(), 2);
        assert_eq!(data::read_page::<PageMarks>(&copies[0]).unwrap().0.marks.len(), 2);
        assert!(data::read_page::<Vec<Mark>>(&path).unwrap().0.is_empty());

        let another = scratch.0.join("1.json");
        data::write_json(&another, &Vec::<Mark>::new()).unwrap();
        saver.submit(another, None, Vec::new()).unwrap();
        let both = recovery_paths(&saver);
        assert_eq!(both.len(), 2);
        assert!(both.contains(&copies[0]));
    }
}
