use crate::overlay::SWATCHES;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FileBasicInfo, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
};

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReadingPosition {
    pub path: PathBuf,
    pub page: u32,
}

impl ReadingPosition {
    pub fn move_to_front(self, recent: &mut Vec<Self>) {
        recent.retain(|entry| entry.path != self.path);
        recent.insert(0, self);
        recent.truncate(50);
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Setlist {
    pub id: String,
    pub name: String,
    pub scores: Vec<ScoreEntry>,
}

pub(crate) struct SetlistCatalog {
    pub lists: Vec<Setlist>,
    pub unavailable: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ScoreEntry {
    // These two explicit object variants come first: the legacy Range object
    // must not silently consume a named PDF and discard its alias.
    Placeholder {
        placeholder: String, title: String,
        #[serde(default)] note: String,
    },
    NamedPdf {
        path: PathBuf, alias: String,
        #[serde(default, skip_serializing_if = "Option::is_none")] range: Option<(u32, u32)>,
    },
    Whole(PathBuf),
    Range { path: PathBuf, start: u32, end: u32 },
}

impl ScoreEntry {
    pub fn pdf_path(&self) -> Option<&Path> {
        match self {
            Self::Whole(path) | Self::Range { path, .. } | Self::NamedPdf { path, .. } => Some(path),
            Self::Placeholder { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path { self.pdf_path().expect("test PDF") }

    pub fn placeholder(title: String, note: String) -> Self {
        Self::Placeholder { placeholder: unique_name(), title, note }
    }

    pub fn placeholder_id(&self) -> Option<&str> {
        match self { Self::Placeholder { placeholder, .. } => Some(placeholder), _ => None }
    }

    pub fn alias(&self) -> Option<&str> {
        match self { Self::NamedPdf { alias, .. } => Some(alias), _ => None }
    }

    pub fn display_title(&self) -> String {
        match self {
            Self::Placeholder { title, .. } => title.clone(),
            Self::NamedPdf { alias, .. } if !alias.trim().is_empty() => alias.clone(),
            _ => self.pdf_path().map_or_else(String::new, |path|
                path.file_stem().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()),
        }
    }

    pub fn range(&self) -> Option<(u32, u32)> {
        match self {
            Self::Whole(_) | Self::Placeholder { .. } => None,
            Self::NamedPdf { range, .. } => *range,
            Self::Range { start, end, .. } => Some((*start, *end)),
        }
    }

    pub fn new(path: PathBuf, range: Option<(u32, u32)>) -> Self {
        match range {
            Some((start, end)) => Self::Range { path, start, end },
            None => Self::Whole(path),
        }
    }

    pub fn with_pdf(path: PathBuf, range: Option<(u32, u32)>, alias: &str) -> Self {
        let alias = alias.trim();
        if alias.is_empty() { Self::new(path, range) }
        else { Self::NamedPdf { path, range, alias: alias.into() } }
    }
}

impl Setlist {
    pub fn new(name: String) -> Self {
        Self {
            id: unique_name(),
            name,
            scores: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupBehavior {
    #[default]
    Home,
    Restore,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseSessionBehavior {
    #[default]
    Ask,
    Keep,
    Forget,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ResumeSession {
    pub entries: Vec<ScoreEntry>,
    pub page: u32,
    pub concert: bool,
    #[serde(default)]
    pub view: crate::view::View,
    #[serde(default)]
    pub label: Option<String>,
    /// A named library setlist keeps its identity even when renamed or reordered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setlist_id: Option<String>,
    /// The physical PDF page and entry slot, independent of global setlist offsets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setlist_position: Option<SetlistPosition>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SetlistPosition {
    pub entry: usize,
    pub pdf_page: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ResumeWorkspace {
    pub tabs: Vec<ResumeSession>,
    pub active: usize,
    pub restore_on_launch: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SessionFile { Workspace(ResumeWorkspace), Legacy(ResumeSession) }

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub language: crate::language::LanguagePreference,
    pub tap_turn: bool,
    pub pdf_default_prompt_seen: bool,
    pub startup_behavior: StartupBehavior,
    pub close_session_behavior: CloseSessionBehavior,
    pub recent_open_last_page: bool,
    pub bpm: u16,
    pub beats: u8,
    pub tuning_hz: u16,
    pub pen: Style,
    pub highlighter: Style,
    pub rectangle: Style,
    pub staff: Style,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Favorites {
    pen: Vec<Style>,
    highlighter: Vec<Style>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FavoriteTool {
    Pen,
    Highlighter,
}

impl Favorites {
    pub fn styles(&self, tool: FavoriteTool) -> &[Style] {
        match tool {
            FavoriteTool::Pen => &self.pen,
            FavoriteTool::Highlighter => &self.highlighter,
        }
    }

    pub fn styles_mut(&mut self, tool: FavoriteTool) -> &mut Vec<Style> {
        match tool {
            FavoriteTool::Pen => &mut self.pen,
            FavoriteTool::Highlighter => &mut self.highlighter,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Style {
    pub color: u32,
    pub opacity: u8,
    pub width: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Default::default(),
            tap_turn: false,
            pdf_default_prompt_seen: false,
            startup_behavior: StartupBehavior::default(),
            close_session_behavior: CloseSessionBehavior::default(),
            recent_open_last_page: true,
            bpm: 96,
            beats: 4,
            tuning_hz: 440,
            pen: Style {
                color: SWATCHES[0],
                opacity: 255,
                width: 0.003,
            },
            highlighter: Style {
                color: SWATCHES[8],
                opacity: 128,
                width: 0.030,
            },
            rectangle: Style {
                color: SWATCHES[2],
                opacity: 204,
                width: 0.0,
            },
            staff: Style {
                color: 0x00BA_A79A, // #9AA7BA in Win32 COLORREF order.
                opacity: 255,
                width: 0.0015,
            },
        }
    }
}

#[cfg(test)]
#[test]
fn default_staff_color_is_light_blue_gray_without_overriding_saved_style() {
    let prefs: Settings = serde_json::from_str("{}").unwrap();
    assert_eq!(prefs.staff.color.to_le_bytes()[..3], [0x9A, 0xA7, 0xBA]);
    let saved: Settings = serde_json::from_str(
        r#"{"staff":{"color":3156776,"opacity":127,"width":0.0015}}"#,
    )
    .unwrap();
    assert_eq!(saved.staff.color, 3156776);
    assert_eq!(saved.staff.opacity, 127);
}

impl Store {
    #[cfg(test)]
    pub(crate) fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn open() -> io::Result<Self> {
        let root = std::env::var_os("SCOREDRAW_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("ScoreDraw"))
            })
            .ok_or_else(|| {
                io::Error::other(tr!(
                    "La cartella dei dati di ScoreDraw non è disponibile.",
                    "The ScoreDraw data folder is unavailable."
                ))
            })?;
        Ok(Self { root })
    }

    pub fn settings(&self) -> io::Result<Settings> {
        let mut settings: Settings = read_or_default(&self.root.join("settings.json"))?;
        settings.tuning_hz = settings.tuning_hz.clamp(400, 480);
        Ok(settings)
    }

    pub fn thumbnail_cache(&self) -> PathBuf {
        self.root.join("thumbnails-v1")
    }

    pub fn favorites(&self) -> io::Result<Favorites> {
        read_or_default(&self.root.join("tool-favorites.json"))
    }

    pub fn save_favorites(&self, favorites: &Favorites) -> io::Result<()> {
        write_json(&self.root.join("tool-favorites.json"), favorites)
    }

    pub fn resume_workspace(&self) -> io::Result<Option<ResumeWorkspace>> {
        let saved: Option<SessionFile> = read_or_default(&self.root.join("resume-session.json"))?;
        Ok(saved.map(|saved| match saved {
            SessionFile::Workspace(workspace) => workspace,
            SessionFile::Legacy(tab) => ResumeWorkspace { tabs: vec![tab], active: 0, restore_on_launch: true },
        }))
    }

    pub fn save_workspace(&self, workspace: Option<&ResumeWorkspace>) -> io::Result<()> {
        write_json(&self.root.join("resume-session.json"), &workspace)
    }

    pub fn recovery_workspace(&self) -> io::Result<Option<ResumeWorkspace>> {
        read_or_default(&self.root.join("recovery-session.json"))
    }

    pub fn save_recovery_workspace(&self, workspace: Option<&ResumeWorkspace>) -> io::Result<()> {
        write_json(&self.root.join("recovery-session.json"), &workspace)
    }

    pub fn save_settings(&self, settings: &Settings) -> io::Result<()> {
        write_json(&self.root.join("settings.json"), settings)
    }

    pub fn recent(&self) -> io::Result<Vec<ReadingPosition>> {
        read_or_default(&self.root.join("recent.json"))
    }

    pub fn save_recent(&self, recent: &[ReadingPosition]) -> io::Result<()> {
        write_json(&self.root.join("recent.json"), recent)
    }

    // Callers that need to reason about every saved page range must fail
    // closed when a single setlist cannot be inspected.
    pub fn setlists(&self) -> io::Result<Vec<Setlist>> {
        let catalog = self.setlist_catalog()?;
        if !catalog.unavailable.is_empty() {
            return Err(io::Error::other(catalog.unavailable.join("\n")));
        }
        Ok(catalog.lists)
    }

    // Browsing, unlike changing PDF page structure, can safely expose the
    // independently valid setlists. Report unreadable files without modifying them.
    pub(crate) fn setlist_catalog(&self) -> io::Result<SetlistCatalog> {
        let mut catalog = SetlistCatalog { lists: Vec::new(), unavailable: Vec::new() };
        let folder = self.root.join("setlists");
        let files = match fs::read_dir(&folder) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(catalog),
            Err(error) => return Err(error),
        };
        for entry in files {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) => {
                    catalog.unavailable.push(format!("{}: {error}", folder.display()));
                    continue;
                }
            };
            if path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("json")) {
                match self.read_setlist(&path) {
                    Ok(list) => catalog.lists.push(list),
                    Err(error) => catalog.unavailable.push(format!("{}: {error}", path.display())),
                }
            }
        }
        catalog.lists.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        catalog.unavailable.sort();
        Ok(catalog)
    }

    fn read_setlist(&self, path: &Path) -> io::Result<Setlist> {
        let list: Setlist = serde_json::from_slice(&fs::read(path)?)?;
        if self.setlist_path(&list.id)?.as_path() != path {
            return Err(io::Error::other(tr!(
                "Identificativo scaletta incongruente.",
                "Setlist ID mismatch."
            )));
        }
        Ok(list)
    }

    pub fn save_setlist(&self, list: &Setlist) -> io::Result<()> {
        let path = self.setlist_path(&list.id)?;
        if path.try_exists()? {
            // A setlist might have become corrupt while its editor was open.
            // Never replace an unreadable or mismatched record implicitly.
            self.read_setlist(&path)?;
        }
        write_json(&path, list)
    }

    pub fn delete_setlist(&self, id: &str) -> io::Result<()> {
        let path = self.setlist_path(id)?;
        self.read_setlist(&path)?;
        fs::remove_file(path)
    }

    fn setlist_path(&self, id: &str) -> io::Result<PathBuf> {
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
            return Err(io::Error::other(tr!(
                "Identificativo scaletta non valido.",
                "Invalid setlist ID."
            )));
        }
        Ok(self.root.join("setlists").join(format!("{id}.json")))
    }

    pub fn page_path(&self, document: &ScoreFile, page: u32) -> PathBuf {
        self.annotation_directory(document)
            .join(format!("{page}.json"))
    }

    pub(crate) fn annotation_directory(&self, document: &ScoreFile) -> PathBuf {
        let legacy = self.legacy_annotation_directory(document);
        let Some(content) = &document.content else { return legacy; };
        let current = self.draft_identity_directory(document).join(hex_digest(content.digest));
        // Older drafts are associated only when their original stamp still matches.
        // On a metadata error, keep the inaccessible path rather than silently
        // selecting an unrelated revision's directory.
        if !current.try_exists().unwrap_or(true) && legacy.try_exists().unwrap_or(true) {
            legacy
        } else {
            current
        }
    }

    pub(crate) fn annotation_directory_checked(&self, document: &ScoreFile) -> io::Result<PathBuf> {
        let legacy = self.legacy_annotation_directory(document);
        let Some(content) = &document.content else { return Ok(legacy) };
        let current = self.draft_identity_directory(document).join(hex_digest(content.digest));
        if !current.try_exists()? && legacy.try_exists()? {
            Ok(legacy)
        } else {
            Ok(current)
        }
    }

    fn draft_identity_directory(&self, document: &ScoreFile) -> PathBuf {
        let stamp = document.stamp;
        let mut digest = Sha256::new();
        digest.update(stamp.volume.to_le_bytes());
        digest.update(stamp.id);
        digest.update(stamp.revision.created.to_le_bytes());
        self.root.join("markup-by-content").join(format!("{:x}", digest.finalize()))
    }

    pub(crate) fn open_draft_source(&self, path: &Path) -> io::Result<ScoreFile> {
        let (source, mut file) = ScoreFile::open_metadata(path)?;
        if self.draft_identity_directory(&source).try_exists()? {
            source.with_content(&mut file)
        } else {
            Ok(source)
        }
    }

    fn legacy_annotation_directory(&self, document: &ScoreFile) -> PathBuf {
        let stamp = document.stamp;
        let mut digest = Sha256::new();
        digest.update(stamp.volume.to_le_bytes());
        digest.update(stamp.id);
        digest.update(stamp.revision.created.to_le_bytes());
        digest.update(stamp.revision.written.to_le_bytes());
        digest.update(stamp.revision.changed.to_le_bytes());
        digest.update(stamp.revision.bytes.to_le_bytes());
        // Legacy sidecars only identify a path and cannot establish which PDF they belong to.
        self.root
            .join("markup-by-file")
            .join(format!("{:x}", digest.finalize()))
    }

    pub fn publish_pdf(
        &self,
        source: &ScoreFile,
        write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    ) -> io::Result<()> {
        let root = self.annotation_directory_checked(source)?;
        fs::create_dir_all(&root)?;
        let _lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(root.join("incorporazione.lock"))?;
        let _original = source.open_checked()?;
        staged_write(&source.path, write, |stage| {
            source.open_checked()?;
            fs::rename(stage, &source.path)
        })
    }

    pub fn bookmarks_path(&self, document: &ScoreFile) -> PathBuf {
        self.annotation_directory(document).join("bookmarks.json")
    }

    pub(crate) fn bookmarks_path_checked(&self, document: &ScoreFile) -> io::Result<PathBuf> {
        Ok(self.annotation_directory_checked(document)?.join("bookmarks.json"))
    }
}

#[derive(Clone, Debug)]
pub struct ScoreFile {
    pub path: PathBuf,
    stamp: FileStamp,
    content: Option<Arc<VerifiedContent>>,
}

#[derive(Debug)]
struct VerifiedContent {
    digest: [u8; 32],
    // Shared by active tabs, the renderer and save operations for this open file.
    verified: Mutex<FileRevision>,
}

impl PartialEq for ScoreFile {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.stamp == other.stamp
    }
}
impl Eq for ScoreFile {}

impl ScoreFile {
    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        if !self.stamp.same_file(other.stamp) { return false; }
        match (&self.content, &other.content) {
            (Some(left), Some(right)) => left.digest == right.digest,
            _ => self.stamp == other.stamp,
        }
    }

    fn open_metadata(path: &Path) -> io::Result<(Self, fs::File)> {
        let path = path.canonicalize()?;
        let file = fs::File::open(&path)?;
        let stamp = FileStamp::read(&file)?;
        Ok((Self { path, stamp, content: None }, file))
    }

    #[cfg(test)]
    pub fn open(path: &Path) -> io::Result<(Self, fs::File)> {
        let (source, mut file) = Self::open_metadata(path)?;
        Ok((source.with_content(&mut file)?, file))
    }

    fn with_content(mut self, file: &mut fs::File) -> io::Result<Self> {
        // This runs once on the render worker, before PDFium reads the document.
        // Retry if metadata changes while reading; do not keep an unverified digest.
        for _ in 0..2 {
            let before = FileStamp::read(file)?;
            let digest = hash_pdf(file)?;
            let after = FileStamp::read(file)?;
            if before == after {
                self.stamp = after;
                self.content = Some(Arc::new(VerifiedContent {
                    digest,
                    verified: Mutex::new(after.revision),
                }));
                return Ok(self);
            }
        }
        Err(pdf_changed())
    }

    pub fn open_checked(&self) -> io::Result<fs::File> {
        // Keep the bytes stable while reading for bookmarks or export. Atomic replacements
        // may still occur, so publishing also checks that the path still points to this file.
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(&self.path)?;
        let now = FileStamp::read(&file)?;
        if !self.stamp.same_file(now) {
            return Err(pdf_changed());
        }
        self.verify_observed(&mut file, now.revision)?;
        Ok(file)
    }

    fn verify_observed(&self, file: &mut fs::File, now: FileRevision) -> io::Result<()> {
        let Some(content) = &self.content else {
            return if self.stamp.revision == now { Ok(()) } else { Err(pdf_changed()) };
        };
        let mut verified = content.verified.lock().map_err(|_| io::Error::other("PDF revision lock is poisoned"))?;
        if *verified == now { return Ok(()); }
        if now.created != self.stamp.revision.created || now.bytes != self.stamp.revision.bytes {
            return Err(pdf_changed());
        }
        // ChangeTime can also change when the PDF bytes do not. A same-size edit
        // with its old write date restored must still fail.
        if hash_pdf(file)? != content.digest || FileRevision::read(file)? != now {
            return Err(pdf_changed());
        }
        *verified = now;
        Ok(())
    }

    #[cfg(test)]
    pub fn verify_revision(&self, file: &fs::File) -> io::Result<()> {
        let mut file = file.try_clone()?;
        let now = FileStamp::read(&file)?;
        if !self.stamp.same_file(now) { return Err(pdf_changed()); }
        self.verify_observed(&mut file, now.revision)
    }

    pub(crate) fn thumbnail_key(&self, page: u32, width: u32, height: u32) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(self.stamp.volume.to_le_bytes());
        hash.update(self.stamp.id);
        hash.update(self.stamp.revision.created.to_le_bytes());
        hash.update(self.stamp.revision.written.to_le_bytes());
        hash.update(self.stamp.revision.changed.to_le_bytes());
        hash.update(self.stamp.revision.bytes.to_le_bytes());
        hash.update(page.to_le_bytes());
        hash.update(width.to_le_bytes());
        hash.update(height.to_le_bytes());
        hash.finalize().into()
    }
}

/// An open document survives deletion or atomic replacement while ScoreDraw runs.
#[derive(Clone, Debug)]
pub(crate) struct RetainedPdf {
    pub source: ScoreFile,
    file: Arc<Mutex<fs::File>>,
}

impl RetainedPdf {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let mut file = OpenOptions::new().read(true)
            .share_mode(FILE_SHARE_READ.0 | windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .open(&path)?;
        let stamp = FileStamp::read(&file)?;
        let source = ScoreFile { path, stamp, content: None }.with_content(&mut file)?;
        Ok(Self { source, file: Arc::new(Mutex::new(file)) })
    }

    pub fn matches_path(&self) -> bool { self.source.open_checked().is_ok() }

    pub fn verify(&self) -> io::Result<()> { self.version().map(drop) }

    pub(super) fn version(&self) -> io::Result<(i64, u64)> {
        let mut file = self.file.lock().map_err(|_| io::Error::other("PDF read lock is poisoned"))?;
        let now = FileRevision::read(&file)?;
        self.source.verify_observed(&mut file, now)?;
        Ok((now.changed, now.bytes))
    }

    pub fn reader(&self) -> RetainedPdfReader {
        RetainedPdfReader { source: self.clone(), offset: 0 }
    }
}

pub(crate) struct RetainedPdfReader {
    source: RetainedPdf,
    offset: u64,
}

impl io::Read for RetainedPdfReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let mut file = self.source.file.lock().map_err(|_| io::Error::other("PDF read lock is poisoned"))?;
        file.seek(io::SeekFrom::Start(self.offset))?;
        let n = file.read(output)?;
        self.offset += n as u64;
        Ok(n)
    }
}

impl io::Seek for RetainedPdfReader {
    fn seek(&mut self, from: io::SeekFrom) -> io::Result<u64> {
        self.offset = match from {
            io::SeekFrom::Start(position) => Some(position),
            io::SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
            io::SeekFrom::End(delta) => self.source.source.stamp.revision.bytes.checked_add_signed(delta),
        }.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid PDF read position"))?;
        Ok(self.offset)
    }
}

fn hash_pdf(file: &mut fs::File) -> io::Result<[u8; 32]> {
    let old_position = file.stream_position()?;
    file.rewind()?;
    let result = (|| {
        let mut digest = Sha256::new();
        let mut buffer = vec![0_u8; 256 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            digest.update(&buffer[..count]);
        }
        Ok(digest.finalize().into())
    })();
    let reset = file.seek(io::SeekFrom::Start(old_position));
    result.and_then(|digest| reset.map(|_| digest))
}

fn hex_digest(digest: [u8; 32]) -> String {
    use std::fmt::Write as _;
    let mut name = String::with_capacity(digest.len() * 2);
    for byte in digest { let _ = write!(name, "{byte:02x}"); }
    name
}

fn pdf_changed() -> io::Error {
    io::Error::other(tr!(
        "Il PDF è cambiato. Riaprilo prima di continuare.",
        "The PDF has changed. Reopen it before continuing."
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    volume: u64,
    id: [u8; 16],
    revision: FileRevision,
}

impl FileStamp {
    fn same_file(self, other: Self) -> bool {
        self.volume == other.volume && self.id == other.id
            && self.revision.created == other.revision.created
    }

    fn read(file: &fs::File) -> io::Result<Self> {
        let handle = HANDLE(file.as_raw_handle());
        let mut info = FILE_ID_INFO::default();
        let (volume, id) = if unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        }
        .is_ok()
        {
            (info.VolumeSerialNumber, info.FileId.Identifier)
        } else {
            let mut legacy = BY_HANDLE_FILE_INFORMATION::default();
            unsafe { GetFileInformationByHandle(handle, &mut legacy) }.map_err(io::Error::other)?;
            let index = (u64::from(legacy.nFileIndexHigh) << 32) | u64::from(legacy.nFileIndexLow);
            let mut id = [0; 16];
            id[..8].copy_from_slice(&index.to_le_bytes());
            (u64::from(legacy.dwVolumeSerialNumber), id)
        };
        if id == [0; 16] {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr!(
                    "Non è possibile identificare questo file.",
                    "This file cannot be uniquely identified."
                ),
            ));
        }
        Ok(Self {
            volume,
            id,
            revision: FileRevision::read(file)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileRevision {
    created: i64,
    written: i64,
    changed: i64,
    bytes: u64,
}

impl FileRevision {
    fn read(file: &fs::File) -> io::Result<Self> {
        let mut basic = FILE_BASIC_INFO::default();
        unsafe {
            GetFileInformationByHandleEx(
                HANDLE(file.as_raw_handle()),
                FileBasicInfo,
                (&raw mut basic).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .map_err(io::Error::other)?;
        Ok(Self {
            created: basic.CreationTime,
            written: basic.LastWriteTime,
            changed: basic.ChangeTime,
            bytes: file.metadata()?.len(),
        })
    }
}

pub fn read_or_default<T: DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error),
    }
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<()> {
    atomic_write(path, |file| Ok(serde_json::to_writer(file, value)?))
}

pub type Revision = Option<[u8; 32]>;

pub fn read_page<T: DeserializeOwned + Default>(path: &Path) -> io::Result<(T, Revision, bool)> {
    let Some(bytes) = read_optional(path)? else {
        return Ok((T::default(), None, false));
    };
    let version = Some(Sha256::digest(&bytes).into());
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok((value, version, false)),
        Err(error) => {
            let backup = read_optional(&path.with_extension("bak"))?;
            if let Some(backup) = backup
                && let Ok(value) = serde_json::from_slice(&backup)
            {
                Ok((value, version, true))
            } else {
                Err(error.into())
            }
        }
    }
}

pub fn write_page<T: Serialize + DeserializeOwned>(
    path: &Path,
    expected: Revision,
    value: &T,
) -> io::Result<Revision> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::other(tr!(
            "Cartella delle annotazioni non valida.",
            "Invalid annotations folder."
        ))
    })?;
    fs::create_dir_all(parent)?;
    // Keep the same lock file across writes. Windows closes the exclusive handle if the process exits.
    let _lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path.with_extension("lock"))?;
    let current = read_optional(path)?;
    let actual = current
        .as_deref()
        .map(|content| Sha256::digest(content).into());
    if actual != expected {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            tr!(
                "Questa pagina è stata salvata da un’altra istanza di ScoreDraw.",
                "This page was saved by another instance of ScoreDraw."
            ),
        ));
    }
    if let Some(bytes) = current.as_deref()
        && serde_json::from_slice::<T>(bytes).is_ok()
    {
        atomic_write(&path.with_extension("bak"), |file| file.write_all(bytes))?;
    }
    let bytes = serde_json::to_vec(value)?;
    atomic_write(path, |file| file.write_all(&bytes))?;
    Ok(Some(Sha256::digest(&bytes).into()))
}

pub fn write_recovery<T: Serialize + ?Sized>(path: &Path, value: &T) -> io::Result<PathBuf> {
    let filename = path
        .file_stem()
        .and_then(|part| part.to_str())
        .unwrap_or("pagina");
    let recovery = path.with_file_name(format!("{filename}.recupero-{}.json", unique_name()));
    write_json(&recovery, value)?;
    Ok(recovery)
}

pub(crate) fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn atomic_write(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    staged_write(path, write, |stage| fs::rename(stage, path))
}

pub(crate) fn atomic_write_new(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    staged_write(path, write, |stage| rename_new(stage, path))
}

pub(crate) fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::HSTRING;

    // Rust canonicalize supplies a verbatim Windows path (including UNC), so
    // raw Win32 calls also work for deeply nested draft and backup directories.
    // Resolve only the parent: the destination must not already exist.
    fn full_path(path: &Path) -> io::Result<PathBuf> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = path.file_name().ok_or_else(|| io::Error::other("Missing filename"))?;
        Ok(fs::canonicalize(parent)?.join(name))
    }
    let source = full_path(source)?;
    let destination = full_path(destination)?;
    unsafe {
        MoveFileExW(
            &HSTRING::from(source.as_os_str()),
            &HSTRING::from(destination.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
        .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))
    }
}

fn staged_write(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    publish: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::other(tr!(
            "Cartella di destinazione non valida.",
            "Invalid destination folder."
        ))
    })?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!("{}.tmp", unique_name()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        write(&mut file)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        publish(&temp)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn unique_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let process = std::process::id();
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{time:x}-{process:x}-{next:x}")
}

#[cfg(test)]
pub(crate) struct Scratch(pub PathBuf);

#[cfg(test)]
impl Scratch {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!("scoredraw-test-{}", unique_name()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_new_preserves_long_paths_and_never_overwrites() {
        let scratch = Scratch::new();
        let directory = scratch.0.join("a".repeat(130)).join("b".repeat(130));
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("source.json");
        let destination = directory.join("destination.json");
        fs::write(&source, b"draft").unwrap();
        fs::write(&destination, b"existing").unwrap();
        assert!(rename_new(&source, &destination).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"draft");
        assert_eq!(fs::read(&destination).unwrap(), b"existing");
        let target = directory.join("retired.json");
        rename_new(&source, &target).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&target).unwrap(), b"draft");
    }

    #[test]
    fn replacing_or_recreating_a_pdf_does_not_reuse_its_local_edits() {
        use std::os::windows::ffi::OsStrExt;

        let scratch = Scratch::new();
        let path = scratch.0.join("score.pdf");
        let store = Store::at(scratch.0.join("store"));
        fs::write(&path, b"first").unwrap();
        let (original, file) = ScoreFile::open(&path).unwrap();
        let mut legacy_key = Sha256::new();
        for unit in original.path.as_os_str().encode_wide() {
            legacy_key.update(unit.to_le_bytes());
        }
        let legacy = store
            .root
            .join("markup")
            .join(format!("{:x}", legacy_key.finalize()));
        write_json(&legacy.join("0.json"), &[0]).unwrap();
        let original_page = store.page_path(&original, 0);
        assert!(!original_page.exists());
        write_json(&original_page, &[1]).unwrap();
        write_json(&store.bookmarks_path(&original), &["First"]).unwrap();
        assert_eq!(ScoreFile::open(&path).unwrap().0, original);

        let modified = file.metadata().unwrap().modified().unwrap();
        atomic_write(&path, |replacement| {
            replacement.write_all(b"other")?;
            replacement.set_times(fs::FileTimes::new().set_modified(modified))
        })
        .unwrap();
        let (replacement, file) = ScoreFile::open(&path).unwrap();
        assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
        assert_ne!(original.stamp.id, replacement.stamp.id);
        assert!(original.open_checked().is_err());
        // A save still queued for the original must never reach the replacement.
        write_json(&original_page, &[2]).unwrap();
        assert!(!store.page_path(&replacement, 0).exists());
        assert!(!store.bookmarks_path(&replacement).exists());

        write_json(&store.page_path(&replacement, 0), &[3]).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"other").unwrap();
        let (recreated, _) = ScoreFile::open(&path).unwrap();
        assert!(!store.page_path(&recreated, 0).exists());
        assert!(legacy.join("0.json").exists());
    }

    #[test]
    fn overwriting_the_same_file_starts_a_new_annotation_revision() {
        let scratch = Scratch::new();
        let path = scratch.0.join("score.pdf");
        let store = Store::at(scratch.0.join("store"));
        fs::write(&path, b"first").unwrap();
        let (original, file) = ScoreFile::open(&path).unwrap();
        write_json(&store.page_path(&original, 0), &[1]).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let editor = OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
        (&editor).write_all(b"other").unwrap();
        editor.set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
        drop(editor);
        let (updated, _) = ScoreFile::open(&path).unwrap();
        assert_eq!(original.stamp.id, updated.stamp.id);
        assert_eq!(original.stamp.revision.written, updated.stamp.revision.written);
        assert_eq!(original.stamp.revision.bytes, updated.stamp.revision.bytes);
        assert!(original.verify_revision(&file).is_err());
        assert!(original.open_checked().is_err());
        assert!(!original.same_revision(&updated));
        assert!(!store.page_path(&updated, 0).exists());
    }

    #[test]
    fn metadata_only_change_keeps_pdf_access_and_drafts_after_restart() {
        let scratch = Scratch::new();
        let path = scratch.0.join("score.pdf");
        let store = Store::at(scratch.0.join("store"));
        fs::write(&path, b"unchanged").unwrap();
        let held = RetainedPdf::open(&path).unwrap();
        write_json(&store.page_path(&held.source, 0), &[1]).unwrap();
        write_json(&store.bookmarks_path(&held.source), &["Cue"]).unwrap();

        // NTFS updates ChangeTime when an application changes access metadata.
        let yesterday = SystemTime::now() - std::time::Duration::from_secs(86_400);
        let editor = OpenOptions::new().write(true).open(&path).unwrap();
        editor.set_times(fs::FileTimes::new().set_accessed(yesterday)).unwrap();
        drop(editor);
        let (observed, _) = ScoreFile::open_metadata(&path).unwrap();
        assert_ne!(observed.stamp.revision.changed, held.source.stamp.revision.changed);
        assert_eq!(observed.stamp.revision.written, held.source.stamp.revision.written);

        let mut checked = held.source.open_checked().unwrap();
        let mut bytes = Vec::new();
        checked.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"unchanged");
        held.verify().unwrap();
        assert!(held.matches_path());

        let reopened = store.open_draft_source(&path).unwrap();
        assert!(held.source.same_revision(&reopened));
        assert_eq!(read_or_default::<Vec<u8>>(&store.page_path(&reopened, 0)).unwrap(), vec![1]);
        assert_eq!(read_or_default::<Vec<String>>(&store.bookmarks_path(&reopened)).unwrap(), vec!["Cue"]);

        drop(checked);
        fs::remove_file(&path).unwrap();
        assert!(!held.matches_path());
        held.verify().unwrap(); // The retained original can still be recovered as a copy.
    }

    #[test]
    fn startup_defaults_to_home_and_resume_keeps_score_ranges_and_position() {
        let scratch = Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let prefs: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(prefs.startup_behavior, StartupBehavior::Home);
        assert_eq!(prefs.close_session_behavior, CloseSessionBehavior::Ask);
        let explicit: Settings = serde_json::from_str(r#"{"close_session_behavior":"forget"}"#).unwrap();
        assert_eq!(explicit.close_session_behavior, CloseSessionBehavior::Forget);
        for legacy_value in ["ask", "restore", "close_documents"] {
            let legacy: Settings =
                serde_json::from_value(serde_json::json!({ "close_behavior": legacy_value, "bpm": 110 })).unwrap();
            assert_eq!(legacy.startup_behavior, StartupBehavior::Home);
            assert_eq!(legacy.bpm, 110);
        }
        let restart: Settings = serde_json::from_str(r#"{"startup_behavior":"restore"}"#).unwrap();
        assert_eq!(restart.startup_behavior, StartupBehavior::Restore);
        assert!(prefs.recent_open_last_page);
        assert!(store.resume_workspace().unwrap().is_none());
        let session = ResumeSession {
            entries: vec![ScoreEntry::new(PathBuf::from("act.pdf"), Some((5, 11)))],
            page: 3,
            concert: true,
            view: crate::view::View::default(),
            label: Some("Act I".into()),
            setlist_id: Some("test-setlist".into()),
            setlist_position: Some(SetlistPosition { entry: 0, pdf_page: 7 }),
        };
        let work = ResumeWorkspace { tabs: vec![session.clone(), session.clone()], active: 1, restore_on_launch: false };
        store.save_workspace(Some(&work)).unwrap();
        assert_eq!(store.resume_workspace().unwrap().as_ref(), Some(&work));
        assert!(store.recovery_workspace().unwrap().is_none());
        store.save_recovery_workspace(Some(&work)).unwrap();
        store.save_workspace(None).unwrap();
        assert!(store.resume_workspace().unwrap().is_none());
        assert_eq!(store.recovery_workspace().unwrap(), Some(work));
        store.save_recovery_workspace(None).unwrap();
        assert!(store.recovery_workspace().unwrap().is_none());
        write_json(&store.root.join("resume-session.json"), &session).unwrap();
        assert_eq!(store.resume_workspace().unwrap().unwrap().tabs, vec![session]);
        store.save_workspace(None).unwrap();
        assert!(store.resume_workspace().unwrap().is_none());
    }

    #[test]
    fn creating_a_new_pdf_never_replaces_an_existing_file() {
        let scratch = Scratch::new();
        let destination = scratch.0.join("spartito.pdf");
        atomic_write_new(&destination, |file| file.write_all(b"prima copia")).unwrap();
        let error =
            atomic_write_new(&destination, |file| file.write_all(b"seconda copia")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&destination).unwrap(), b"prima copia");
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
    }

    #[test]
    fn favorites_start_empty_and_store_independent_style_snapshots() {
        let scratch = Scratch::new();
        let store = Store::at(scratch.0.clone());
        let mut favorites = store.favorites().unwrap();
        assert!(favorites.styles(FavoriteTool::Pen).is_empty());
        assert!(favorites.styles(FavoriteTool::Highlighter).is_empty());
        let mut settings = Settings::default();
        for color in 0..7 {
            settings.pen.color = color;
            favorites.styles_mut(FavoriteTool::Pen).push(settings.pen);
        }
        favorites.styles_mut(FavoriteTool::Highlighter).push(settings.highlighter);
        favorites.styles_mut(FavoriteTool::Pen).remove(1);
        store.save_favorites(&favorites).unwrap();
        let saved = store.favorites().unwrap();
        let colors: Vec<_> = saved.styles(FavoriteTool::Pen).iter().map(|style| style.color).collect();
        assert_eq!(colors, [0, 2, 3, 4, 5, 6]);
        assert_eq!(saved.styles(FavoriteTool::Highlighter), [settings.highlighter]);
    }

    #[test]
    fn rejects_stale_revision_and_recovers_previous_valid_page() {
        let scratch = Scratch::new();
        let path = scratch.0.join("page.json");
        let initial = write_page(&path, None, &vec![10]).unwrap();
        let current = write_page(&path, initial, &vec![20]).unwrap();
        assert_ne!(initial, current);
        assert_eq!(
            write_page(&path, initial, &vec![30]).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::write(&path, "incomplete").unwrap();
        let (restored, revision, recovered) = read_page::<Vec<i32>>(&path).unwrap();
        assert!(recovered);
        assert_eq!(restored, [10]);
        write_page(&path, revision, &vec![40]).unwrap();
        assert_eq!(read_page::<Vec<i32>>(&path).unwrap().0, [40]);
        assert_eq!(
            read_page::<Vec<i32>>(&path.with_extension("bak"))
                .unwrap()
                .0,
            [10]
        );
    }

    #[test]
    fn remembers_the_latest_physical_page_and_bounds_history() {
        let scratch = Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let mut recent = Vec::new();
        for page in 0..51 {
            ReadingPosition {
                path: PathBuf::from(format!("score-{page}.pdf")),
                page,
            }.move_to_front(&mut recent);
        }
        ReadingPosition {
            path: PathBuf::from("score-2.pdf"),
            page: 13,
        }.move_to_front(&mut recent);
        store.save_recent(&recent).unwrap();
        let recent = store.recent().unwrap();
        assert_eq!(recent.len(), 50);
        assert_eq!(recent[0].path, PathBuf::from("score-2.pdf"));
        assert_eq!(recent[0].page, 13);
        assert_eq!(recent[1].page, 50);
        assert!(recent.iter().skip(1).all(|entry| entry.page != 2));
    }

    #[test]
    fn setlist_entry_metadata_roundtrips_with_legacy_files() {
        let scratch = Scratch::new();
        let store = Store::at(scratch.0.clone());
        let legacy: ScoreEntry = serde_json::from_str(r#""score.pdf""#).unwrap();
        let range: ScoreEntry = serde_json::from_str(r#"{"path":"score.pdf","start":2,"end":5}"#).unwrap();
        let first = ScoreEntry::with_pdf(PathBuf::from("score.pdf"), Some((2,5)), "First title");
        let second = ScoreEntry::with_pdf(PathBuf::from("score.pdf"), None, "A different alias");
        let rest = ScoreEntry::placeholder("Intermezzo".into(), "Four minutes".into());
        let mut list = Setlist::new("Programme".into());
        list.scores = vec![legacy.clone(), range.clone(), first.clone(), rest.clone(), second.clone()];
        store.save_setlist(&list).unwrap();
        let loaded = store.setlists().unwrap().remove(0);
        assert_eq!(loaded.scores, list.scores);
        assert_eq!(legacy.display_title(), "score");
        assert_eq!(range.range(), Some((2,5)));
        assert_eq!(first.display_title(), "First title");
        assert_eq!(first.range(), Some((2,5)));
        assert_eq!(second.display_title(), "A different alias");
        assert_eq!(first.pdf_path(), second.pdf_path());
        assert_eq!(rest.pdf_path(), None);
        assert_eq!(rest.range(), None);
        assert_eq!(loaded.scores[3].placeholder_id(), rest.placeholder_id());
        assert_eq!(ScoreEntry::with_pdf(PathBuf::from("score.pdf"), None, "  "), legacy);
    }

    #[test]
    fn browses_healthy_setlists_but_never_ignores_corruption_for_structure_changes() {
        let scratch = Scratch::new();
        let store = Store::at(scratch.0.clone());
        let mut good = Setlist::new("Healthy".into());
        good.scores.push(ScoreEntry::new(PathBuf::from("score.pdf"), Some((2, 4))));
        store.save_setlist(&good).unwrap();

        let damaged = store.setlist_path("aaaa").unwrap();
        fs::write(&damaged, b"{truncated").unwrap();
        let mismatch = store.setlist_path("bbbb").unwrap();
        let wrong = Setlist { id: "cccc".into(), name: "Wrong ID".into(), scores: Vec::new() };
        write_json(&mismatch, &wrong).unwrap();
        let mismatch_before = fs::read(&mismatch).unwrap();

        let catalog = store.setlist_catalog().unwrap();
        assert_eq!(catalog.lists.len(), 1);
        assert_eq!(catalog.lists[0].scores, good.scores);
        assert_eq!(catalog.unavailable.len(), 2);
        for name in ["aaaa.json", "bbbb.json"] {
            assert!(catalog.unavailable.iter().any(|issue| issue.contains(name)));
        }
        // PDF page reorganization depends on the strict full catalog.
        assert!(store.setlists().is_err());

        good.name = "Renamed healthy list".into();
        store.save_setlist(&good).unwrap();
        assert_eq!(store.setlist_catalog().unwrap().lists[0].name, good.name);
        let replacement = Setlist { id: "aaaa".into(), name: "Replacement".into(), scores: Vec::new() };
        assert!(store.save_setlist(&replacement).is_err());
        assert!(store.delete_setlist("bbbb").is_err());
        assert_eq!(fs::read(&damaged).unwrap(), b"{truncated");
        assert_eq!(fs::read(&mismatch).unwrap(), mismatch_before);
    }

    #[test]
    fn saves_order_and_preserves_links_when_deleting_a_setlist() {
        let scratch = Scratch::new();
        let first = scratch.0.join("prima.pdf");
        let second = scratch.0.join("seconda.pdf");
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        let store = Store {
            root: scratch.0.join("store"),
        };
        let mut setlist = Setlist::new(tr!("Concerto", "Concert").into());
        let copy = store.root.join("scores").join("legacy").join("seconda.pdf");
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::copy(&second, &copy).unwrap();
        let whole = ScoreEntry::Whole(first.clone());
        let ranged = ScoreEntry::new(first.clone(), Some((2, 4)));
        let legacy = ScoreEntry::Whole(copy.clone());
        setlist.scores = vec![whole.clone(), legacy.clone(), ranged.clone()];
        store.save_setlist(&setlist).unwrap();
        setlist.scores.reverse();
        store.save_setlist(&setlist).unwrap();
        assert_eq!(
            store.setlists().unwrap()[0].scores,
            [ranged, legacy, whole]
        );
        store.delete_setlist(&setlist.id).unwrap();
        assert!(store.setlists().unwrap().is_empty());
        assert_eq!(fs::read_to_string(first).unwrap(), "first");
        assert_eq!(fs::read_to_string(second).unwrap(), "second");
        assert_eq!(fs::read_to_string(copy).unwrap(), "second");
    }
}
