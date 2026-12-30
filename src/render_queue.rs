use crate::data::{RetainedPdf, ScoreEntry, ScoreFile};
use crate::pdf::{Frame, Score, open_engine, preview_dimensions};
use pdfium_render::prelude::Pdfium;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

mod thumbnail_cache;
use thumbnail_cache::ThumbnailCache;

pub const RENDER_RESULT: u32 = WM_APP + 1;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PageKey {
    pub session: u64,
    pub index: u32,
    pub width: u32,
    pub height: u32,
}

pub struct ScoreInfo {
    pub title: String,
    pub source: Option<ScoreFile>,
    pub(crate) retained: Option<RetainedPdf>,
    pub first_page: u32,
    pub count: u32,
    pub pdf_start: u32,
    pub pdf_count: u32,
    pub entry: ScoreEntry,
}

impl ScoreInfo {
    pub fn pdf_page(&self, index: u32) -> u32 {
        index - self.first_page + self.pdf_start
    }

    pub fn index(&self, page: u32) -> Option<u32> {
        let offset = page.checked_sub(self.pdf_start)?;
        (offset < self.count).then(|| self.first_page + offset)
    }
}

pub fn render_plan(current: PageKey, fit: PageKey, total: u32, scores: &[ScoreInfo], direction: i32) -> Vec<PageKey> {
    let at = |index| PageKey { index, ..fit };
    let mut pages = vec![current];
    let direction = if direction < 0 { -1 } else { 1 };
    let next_score = scores
        .iter()
        .find(|score| score.first_page > current.index)
        .is_some_and(|next| next.first_page - current.index == 2);
    let mut add_neighbor = |offset| {
        if let Some(index) = current.index.checked_add_signed(offset).filter(|index| *index < total) {
            let key = at(index);
            if !pages.contains(&key) { pages.push(key); }
        }
    };
    add_neighbor(direction);
    if next_score && direction > 0 {
        add_neighbor(2);
    }
    add_neighbor(-direction);
    add_neighbor(direction * 2);
    if next_score && direction < 0 {
        add_neighbor(2);
    }
    pages
}

pub enum Request {
    Open(u64, Vec<ScoreEntry>),
    Reopen(u64, Vec<ScoreEntry>, Vec<Option<RetainedPdf>>),
    Close(u64),
    Thumbnails(Vec<PageKey>),
    Appearance(PageKey, u64, Vec<crate::pdf_edit::AppearanceEdit>, Vec<u32>),
    Render {
        first_page_preview: bool,
        pages: Vec<PageKey>,
    },
}

pub enum Response {
    Opened(u64, Vec<ScoreInfo>, u32),
    OwnedAnnotations(PageKey, Arc<Vec<crate::ink::Mark>>),
    AppearanceRendered(PageKey, u64, Result<Arc<Frame>, String>),
    Preview(PageKey, Arc<Frame>),
    Rendered(PageKey, Arc<Frame>),
    Thumbnail(PageKey, Option<Arc<Frame>>),
    OpenError(u64, String),
    RenderError(PageKey, String),
    Unavailable(String),
}

pub fn spawn(hwnd: HWND, thumbnail_cache: PathBuf) -> std::io::Result<(Sender<Request>, Receiver<Response>)> {
    let (send_requests, receive_requests) = channel();
    let (send_results, receive_results) = channel();
    // HWND is used by the worker solely to post an asynchronous notification.
    let window_address = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("render-pdf".into())
        .spawn(move || {
            let notify = |response| {
                if send_results.send(response).is_ok() {
                    let hwnd = HWND(window_address as _);
                    let _ =
                        unsafe { PostMessageW(Some(hwnd), RENDER_RESULT, WPARAM(0), LPARAM(0)) };
                }
            };
            // All PDFium calls and document handles stay on this thread.
            let engine = match open_engine() {
                Ok(engine) => engine,
                Err(error) => {
                    notify(Response::Unavailable(error.to_string()));
                    return;
                }
            };
            work(&engine, receive_requests, Some(ThumbnailCache::new(thumbnail_cache)), notify);
        })?;
    Ok((send_requests, receive_results))
}

enum WorkerScore<'a> {
    Pdf(Score<'a>, u32),
    Placeholder { first_page: u32, title: String, note: String },
}

impl WorkerScore<'_> {
    fn first_page(&self) -> u32 {
        match self { Self::Pdf(score, _) => score.first_page, Self::Placeholder { first_page, .. } => *first_page }
    }
}

fn work(engine: &Pdfium, inbox: Receiver<Request>, cache: Option<ThumbnailCache>, notify: impl Fn(Response)) {
    let mut pending: VecDeque<(PageKey, bool)> = VecDeque::new();
    let mut thumbnails = VecDeque::new();
    let mut session = 0;
    let mut scores = Vec::new();
    let mut appearances = std::collections::HashMap::<u32, (u64, Vec<crate::pdf_edit::AppearanceEdit>)>::new();
    let mut scratch = None;

    loop {
        let request = if pending.is_empty() && thumbnails.is_empty() {
            match inbox.recv() {
                Ok(request) => Some(request),
                Err(_) => return,
            }
        } else {
            match inbox.try_recv() {
                Ok(request) => Some(request),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            }
        };
        match request {
            Some(Request::Close(epoch)) => {
                pending.clear();
                thumbnails.clear();
                session = epoch;
                scores.clear();
                appearances.clear();
                scratch = None;
            }
            Some(request @ (Request::Open(..) | Request::Reopen(..))) => {
                let (epoch, files, retained) = match request {
                    Request::Open(epoch, files) => (epoch, files, Vec::new()),
                    Request::Reopen(epoch, files, retained) => (epoch, files, retained),
                    _ => unreachable!(),
                };
                pending.clear();
                thumbnails.clear();
                session = epoch;
                scores.clear();
                appearances.clear();
                scratch = None;
                match open_scores(engine, files, retained) {
                    Ok((new_scores, info, page_count)) => {
                        scores = new_scores;
                        notify(Response::Opened(epoch, info, page_count));
                    }
                    Err(error) => notify(Response::OpenError(epoch, error)),
                }
            }
            Some(Request::Render {
                first_page_preview,
                pages,
            }) => {
                pending = pages.into_iter().map(|key| (key, false)).collect();
                if first_page_preview && let Some(&(first, _)) = pending.front() {
                    pending.push_front((first, true));
                }
            }
            Some(Request::Appearance(key, revision, edits, aliases)) => {
                if key.session != session { continue; }
                for alias in aliases { appearances.insert(alias, (revision, edits.clone())); }
                pending.retain(|(old,_)| *old != key);
                pending.push_front((key, false));
            }
            Some(Request::Thumbnails(pages)) => thumbnails = pages.into(),
            None => {
                let Some((key, preview, thumbnail)) = pending
                    .pop_front()
                    .map(|(key, preview)| (key, preview, false))
                    .or_else(|| thumbnails.pop_front().map(|key| (key, false, true)))
                else {
                    continue;
                };
                if key.session != session {
                    continue;
                }
                if let Some(item) = scores.iter().rev().find(|score: &&WorkerScore<'_>| score.first_page() <= key.index) {
                    let WorkerScore::Pdf(score, pdf_start) = item else {
                        let WorkerScore::Placeholder { first_page, title, note } = item else { unreachable!() };
                        if *first_page != key.index { continue; }
                        // A virtual page is never passed to PDFium or the disk cache and
                        // cannot emit an annotation response. It follows the same page epoch.
                        let (width, height) = if preview {
                            let Some(dimensions) = preview_dimensions(key.width, key.height) else { continue };
                            dimensions
                        } else { (key.width, key.height) };
                        let frame = crate::reader::placeholder_frame(title, note, width, height).map(Arc::new);
                        match (thumbnail, preview, frame) {
                            (true, _, frame) => notify(Response::Thumbnail(key, frame)),
                            (_, true, Some(frame)) => notify(Response::Preview(key, frame)),
                            (_, true, None) => {},
                            (_, false, Some(frame)) => notify(Response::Rendered(key, frame)),
                            _ => notify(Response::RenderError(key, tr!("Segnaposto non disponibile.", "Placeholder unavailable.").into())),
                        }
                        continue;
                    };
                    let pdf_page = key.index - score.first_page + pdf_start;
                    if thumbnail {
                        let digest = score.source.thumbnail_key(pdf_page, key.width, key.height);
                        if let Some(frame) = cache.as_ref().and_then(|cache| cache.read(digest, key))
                            && score.verify_revision().is_ok()
                        {
                            notify(Response::Thumbnail(key, Some(Arc::new(frame))));
                            continue;
                        }
                        let frame = score.render_page(pdf_page, key.width, key.height).ok().map(Arc::new);
                        notify(Response::Thumbnail(key, frame.clone()));
                        if let (Some(cache), Some(frame)) = (&cache, frame) {
                            cache.write(digest, &frame);
                        }
                        continue;
                    }
                    if let Some((revision, edits)) = appearances.get(&key.index) {
                        let frame = if edits.is_empty() {
                            if scratch.as_ref().is_some_and(|(index,_,_)| *index == key.index) { scratch = None; }
                            score.render_editable(pdf_page, key.width, key.height).map(|(frame,_)| frame)
                        } else {
                            if scratch.as_ref().is_none_or(|(index, old, _)| *index != key.index || *old != *revision) {
                                match score.build_appearance_view(engine, pdf_page, edits) {
                                    Ok(document) => scratch = Some((key.index,*revision,document)),
                                    Err(error) => {
                                        notify(Response::AppearanceRendered(key, *revision, Err(error.to_string())));
                                        continue;
                                    }
                                }
                            }
                            let (_,_,document) = scratch.as_ref().expect("appearance view built");
                            score.render_appearance_view(document,pdf_page,key.width,key.height)
                        };
                        notify(Response::AppearanceRendered(key, *revision, frame.map(Arc::new).map_err(|error| error.to_string())));
                        continue;
                    }
                    if preview {
                        if let Some((width, height)) = preview_dimensions(key.width, key.height)
                            && let Ok((frame, marks)) = score.render_editable(pdf_page, width, height)
                        {
                            if let Some(marks) = marks { notify(Response::OwnedAnnotations(key, marks)); }
                            notify(Response::Preview(key, Arc::new(frame)));
                        }
                        continue;
                    }
                    match score.render_editable(pdf_page, key.width, key.height) {
                        Ok((frame, marks)) => {
                            if let Some(marks) = marks { notify(Response::OwnedAnnotations(key, marks)); }
                            notify(Response::Rendered(key, Arc::new(frame)));
                        }
                        Err(error) => notify(Response::RenderError(key, error.to_string())),
                    }
                }
            }
        }
    }
}

fn open_scores(
    engine: &Pdfium,
    files: Vec<ScoreEntry>,
    retained: Vec<Option<RetainedPdf>>,
) -> Result<(Vec<WorkerScore<'_>>, Vec<ScoreInfo>, u32), String> {
    let mut scores = Vec::new();
    let mut info = Vec::new();
    let mut page_count = 0u32;
    let mut retained = retained.into_iter();
    for entry in files {
        let original = retained.next().flatten();
        if let ScoreEntry::Placeholder { title, note, .. } = &entry {
            scores.push(WorkerScore::Placeholder { first_page: page_count, title: title.clone(), note: note.clone() });
            info.push(ScoreInfo { title: title.clone(), source: None, retained: None,
                first_page: page_count, count: 1, pdf_start: 0, pdf_count: 1, entry });
            page_count = page_count.checked_add(1).ok_or(tr!("Troppe pagine nella scaletta.", "Too many pages in the setlist."))?;
            continue;
        }
        let file = entry.pdf_path().ok_or(tr!("PDF non disponibile.", "PDF unavailable."))?;
        let score = match original {
            Some(original) => Score::open_retained(engine, original, page_count),
            None => Score::open(engine, file, page_count),
        }.map_err(|error| format!("{}: {error}", file.display()))?;
        if score.count == 0 {
            return Err(trf!(
                "{} è privo di pagine.",
                "{} has no pages.",
                file.display()
            ));
        }
        let (start, end) = entry.range().unwrap_or((1, score.count));
        if start == 0 || start > end || end > score.count {
            return Err(trf!(
                "{}: intervallo {}–{} fuori dalle pagine 1–{}.",
                "{}: range {}–{} outside pages 1–{}.",
                file.display(), start, end, score.count
            ));
        }
        let count = end - start + 1;
        let mut title = entry.display_title();
        if entry.range().is_some() {
            title.push_str(&format!(" · {start}–{end}"));
        }
        info.push(ScoreInfo {
            title,
            source: Some(score.source.clone()),
            retained: Some(score.retained.clone()),
            first_page: page_count,
            count,
            pdf_start: start - 1,
            pdf_count: score.count,
            entry,
        });
        page_count = page_count.checked_add(count).ok_or(tr!(
            "Troppe pagine nella scaletta.",
            "Too many pages in the setlist."
        ))?;
        scores.push(WorkerScore::Pdf(score, start - 1));
    }
    Ok((scores, info, page_count))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Scratch, Store};
    use lopdf::{Dictionary, Document, Object, Stream, dictionary};
    use std::time::{Duration, Instant};

    #[test]
    fn virtual_sheet_renders_once_between_real_pages_with_aliases() {
        let scratch = Scratch::new();
        let path = scratch.0.join("score.pdf");
        let mut pdf = Document::with_version("1.4");
        let parent = pdf.new_object_id();
        let stream = pdf.add_object(Stream::new(Dictionary::new(), b"0.3 g 0 0 200 300 re f".to_vec()));
        let page = pdf.add_object(dictionary! { "Type" => "Page", "Parent" => Object::Reference(parent),
            "Contents" => Object::Reference(stream), "Resources" => Dictionary::new() });
        pdf.set_object(parent, dictionary! { "Type" => "Pages", "Count" => 1,
            "Kids" => vec![Object::Reference(page)], "MediaBox" => vec![0.into(),0.into(),200.into(),300.into()] });
        let root = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(parent) });
        pdf.trailer.set("Root", Object::Reference(root));
        pdf.save(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let rest = ScoreEntry::placeholder("Intermezzo".into(), "Four minutes".into());
        let (requests, inbox) = channel();
        let (outbox, responses) = channel();
        let worker = std::thread::spawn(move || {
            let _guard = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
            let engine = open_engine().unwrap();
            work(&engine, inbox, None, |response| outbox.send(response).unwrap());
        });
        requests.send(Request::Open(42, vec![
            ScoreEntry::with_pdf(path.clone(), None, "Act one"),
            rest.clone(),
            ScoreEntry::with_pdf(path.clone(), None, "Act two"),
        ])).unwrap();
        let timeout = Duration::from_secs(10);
        let Response::Opened(42, scores, 3) = responses.recv_timeout(timeout).unwrap() else { panic!("Mixed setlist not opened"); };
        assert_eq!(scores[0].title, "Act one");
        assert_eq!(scores[1].title, "Intermezzo");
        assert_eq!(scores[2].title, "Act two");
        assert_eq!(scores[1].entry, rest);
        assert!(scores[1].source.is_none() && scores[1].retained.is_none());
        assert_eq!(scores[0].source, scores[2].source);
        assert_eq!(scores[1].count, 1);
        assert_eq!(scores[2].first_page, 2);
        let key = |index| PageKey { session: 42, index, width: 900, height: 1200 };
        requests.send(Request::Render { first_page_preview: false, pages: vec![key(0), key(1), key(2)] }).unwrap();
        for index in 0..3 {
            let Response::Rendered(actual, frame) = responses.recv_timeout(timeout).unwrap() else { panic!("Unexpected response when reading mixed setlist"); };
            assert_eq!(actual, key(index));
            let color = frame.pixels[0];
            if index == 1 {
                // Both border and title/note ink must be present in the virtual raster.
                assert!(color > 200 && frame.pixels.chunks_exact(4).any(|p| p[0] < 160));
                assert!(frame.pixels.chunks_exact(4).all(|p| p[3] == 255));
            } else { assert!(color < 150); }
        }
        let thumbnail = PageKey { width: 150, height: 200, ..key(1) };
        requests.send(Request::Thumbnails(vec![thumbnail])).unwrap();
        let Response::Thumbnail(actual, Some(frame)) = responses.recv_timeout(timeout).unwrap() else { panic!("Virtual thumbnail missing"); };
        assert_eq!(actual, thumbnail);
        assert!(frame.pixels.chunks_exact(4).any(|p| p[0] < 160));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(requests);
        worker.join().unwrap();
    }


    #[test]
    fn appearance_edits_are_revisioned_and_other_pages_keep_the_normal_render_path() {
        let scratch = Scratch::new();
        let path = scratch.0.join("long-appearance.pdf");
        let mut pdf = Document::with_version("1.7");
        let parent = pdf.new_object_id();
        let bg = pdf.add_object(Stream::new(Dictionary::new(), b"0.3 0.6 0.8 rg 0 0 220 300 re f".to_vec()));
        let ap = pdf.add_object(Stream::new(dictionary! {
            "Subtype"=>"Form","BBox"=>vec![0.into(),0.into(),40.into(),30.into()],
            "Resources"=>dictionary! {"ExtGState"=>dictionary! {"G"=>dictionary! {"ca"=>0.5,"BM"=>"Multiply"}}},
        }, b"q /G gs 1 1 0 rg 0 0 40 30 re f Q".to_vec()));
        let annot = pdf.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Square","F"=>4,
            "Rect"=>vec![30.into(),130.into(),70.into(),160.into()],"AP"=>dictionary! {"N"=>Object::Reference(ap)}});
        let mut pages = Vec::new();
        for index in 0..100 {
            let mut page = dictionary! {"Type"=>"Page","Parent"=>Object::Reference(parent),"Contents"=>Object::Reference(bg)};
            if index == 0 { page.set("Annots",vec![Object::Reference(annot)]); }
            pages.push(Object::Reference(pdf.add_object(page)));
        }
        pdf.set_object(parent,dictionary! {"Type"=>"Pages","Count"=>100,"Kids"=>pages,
            "MediaBox"=>vec![0.into(),0.into(),220.into(),300.into()]});
        let catalog = pdf.add_object(dictionary! {"Type"=>"Catalog","Pages"=>Object::Reference(parent)});
        pdf.trailer.set("Root",Object::Reference(catalog));
        pdf.save(&path).unwrap();
        let (send, inbox) = channel();
        let (out, responses) = channel();
        let worker = std::thread::spawn(move || {
            let _guard = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
            let engine = open_engine().unwrap();
            work(&engine, inbox, None, |item| out.send(item).unwrap());
        });
        let until = Duration::from_secs(10);
        let key = PageKey {session: 1,index: 0,width: 330,height: 450};
        let other = PageKey {index: 99,..key};
        let alias = PageKey {index: 100,..key};
        let zoom = PageKey {width: 660,height: 900,..key};
        send.send(Request::Open(1,vec![ScoreEntry::new(path.clone(),None), ScoreEntry::new(path,None)])).unwrap();
        assert!(matches!(responses.recv_timeout(until).unwrap(), Response::Opened(1,_,200)));
        send.send(Request::Render { first_page_preview: false, pages: vec![key] }).unwrap();
        let Response::OwnedAnnotations(_, marks) = responses.recv_timeout(until).unwrap() else { panic!("proxy not selected"); };
        assert_eq!(marks[0].external_id(),Some(annot));
        assert!(marks[0].appearance_info().is_some());
        let Response::Rendered(_, original) = responses.recv_timeout(until).unwrap() else { panic!("original"); };
        use crate::pdf_edit::AppearanceEdit;
        let start = Instant::now();
        send.send(Request::Appearance(key,1,vec![AppearanceEdit {id: annot,origin: Some([0.6,0.2])}],vec![key.index,alias.index])).unwrap();
        let Response::AppearanceRendered(_,1,Ok(moved)) = responses.recv_timeout(until).unwrap() else { panic!("move"); };
        let move_elapsed = start.elapsed();
        assert_ne!(original.pixels,moved.pixels);
        let start = Instant::now();
        send.send(Request::Render {first_page_preview:false,pages:vec![other,zoom,alias]}).unwrap();
        assert!(matches!(responses.recv_timeout(until).unwrap(),Response::Rendered(k,_) if k == other));
        let other_elapsed = start.elapsed();
        assert!(matches!(responses.recv_timeout(until).unwrap(),Response::AppearanceRendered(k,1,Ok(_)) if k == zoom));
        let zoom_elapsed = start.elapsed()-other_elapsed;
        let Response::AppearanceRendered(k,1,Ok(duplicated)) = responses.recv_timeout(until).unwrap() else { panic!("alias preview"); };
        assert_eq!(k,alias); assert_eq!(duplicated.pixels,moved.pixels);
        send.send(Request::Appearance(key,2,vec![AppearanceEdit {id: annot,origin: None}],vec![key.index,alias.index])).unwrap();
        let Response::AppearanceRendered(_,2,Ok(deleted)) = responses.recv_timeout(until).unwrap() else { panic!("delete"); };
        assert_ne!(deleted.pixels,moved.pixels);
        send.send(Request::Appearance(key,3,vec![],vec![key.index,alias.index])).unwrap();
        let Response::AppearanceRendered(_,3,Ok(undone)) = responses.recv_timeout(until).unwrap() else { panic!("undo"); };
        assert_eq!(original.pixels,undone.pixels);
        drop(send);
        worker.join().unwrap();
        eprintln!("100-page vector proxy: move {move_elapsed:?}; unrelated page {other_elapsed:?}; cached proxy zoom {zoom_elapsed:?}");
    }


    #[test]
    fn renders_the_first_physical_page_of_the_next_range() {
        let scratch = Scratch::new();
        let path = scratch.0.join("scan.pdf");
        let mut pdf = Document::with_version("1.4");
        let parent = pdf.new_object_id();
        let mut pages = Vec::new();
        for tone in [40u8, 100, 180] {
            // Uncompressed scan-sized images exercise decoding and rasterization.
            let image = pdf.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Image",
                    "Width" => 2200, "Height" => 3000, "BitsPerComponent" => 8,
                    "ColorSpace" => "DeviceGray",
                },
                vec![tone; 2200 * 3000],
            ));
            let contents = pdf.add_object(Stream::new(
                Dictionary::new(),
                b"q 220 0 0 300 0 0 cm /Scan Do Q".to_vec(),
            ));
            pages.push(Object::Reference(pdf.add_object(dictionary! {
                "Type" => "Page", "Parent" => Object::Reference(parent),
                "Contents" => Object::Reference(contents),
                "Resources" => dictionary! {
                    "XObject" => dictionary! { "Scan" => Object::Reference(image) },
                },
            })));
        }
        pdf.set_object(parent, dictionary! {
            "Type" => "Pages", "Count" => 3, "Kids" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 220.into(), 300.into()],
        });
        let catalog = pdf.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => Object::Reference(parent),
        });
        pdf.trailer.set("Root", Object::Reference(catalog));
        pdf.save(&path).unwrap();

        let (requests, inbox) = channel();
        let (outbox, responses) = channel();
        let worker = std::thread::spawn(move || {
            let _pdfium = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
            let engine = open_engine().unwrap();
            work(&engine, inbox, None, |response| outbox.send(response).unwrap());
        });
        requests
            .send(Request::Open(
                1,
                vec![
                    ScoreEntry::new(path.clone(), Some((2, 3))),
                    ScoreEntry::new(path, Some((2, 2))),
                ],
            ))
            .unwrap();
        let timeout = Duration::from_secs(10);
        let Response::Opened(1, scores, 3) = responses.recv_timeout(timeout).unwrap() else {
            panic!("Could not open ranged scores");
        };
        assert_eq!(scores[0].pdf_page(0), 1);
        assert_eq!(scores[0].index(0), None);
        assert_eq!(scores[1].index(1), Some(2));
        let store = Store::at(scratch.0.join("state"));
        assert_eq!(
            store.page_path(scores[0].source.as_ref().unwrap(), scores[0].pdf_page(0)),
            store.page_path(scores[1].source.as_ref().unwrap(), scores[1].pdf_page(2)),
        );
        let turn = |index| PageKey {
            session: 1,
            index,
            width: 1600,
            height: 2200,
        };
        let entering = render_plan(turn(0), turn(0), 3, &scores, 1);
        assert_eq!(entering, [turn(0), turn(1), turn(2)]);
        let leaving = render_plan(turn(2), turn(2), 3, &scores, -1);
        assert_eq!(leaving, [turn(2), turn(1), turn(0)]);
        let started = Instant::now();
        let receive = |index, tone| {
            let Response::Rendered(key, frame) = responses.recv_timeout(timeout).unwrap() else {
                panic!("Could not render ranged page");
            };
            assert_eq!(key, turn(index));
            assert_eq!(frame.pixels[frame.pixels.len() / 2], tone);
        };
        requests
            .send(Request::Render {
                first_page_preview: false,
                pages: entering,
            })
            .unwrap();
        receive(0, 100);
        receive(1, 180);
        receive(2, 100);
        eprintln!("Scan-sized boundary renders: {:?}", started.elapsed());
        let thumbnail = PageKey { width: 160, height: 220, ..turn(2) };
        requests.send(Request::Thumbnails(vec![thumbnail])).unwrap();
        let Response::Thumbnail(key, Some(frame)) = responses.recv_timeout(timeout).unwrap() else {
            panic!("Could not render the ranged thumbnail");
        };
        assert_eq!(key, thumbnail);
        assert_eq!(frame.pixels[frame.pixels.len() / 2], 100);
        requests
            .send(Request::Render {
                first_page_preview: false,
                pages: leaving.into_iter().skip(1).collect(),
            })
            .unwrap();
        receive(1, 180);
        drop(requests);
        worker.join().unwrap();
    }
}
