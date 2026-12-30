use crate::data::{RetainedPdf, ScoreFile};
use crate::ink::Mark;
use pdfium_render::prelude::{PdfPageAnnotationCommon, PdfPageContentRegenerationStrategy};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use pdfium_render::prelude::{PdfBitmapFormat, PdfColor, PdfDocument, PdfRenderConfig, Pdfium};
use std::error::Error;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

type PdfResult<T> = Result<T, Box<dyn Error>>;

// The runtime confines PDFium to one worker. Keep independently written fixture
// tests serialized as well; the dynamically linked engine is not thread safe.
#[cfg(test)]
pub(crate) static TEST_ENGINE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn open_engine() -> PdfResult<Pdfium> {
    let path = std::env::current_exe()?.with_file_name("pdfium.dll");
    let bindings = Pdfium::bind_to_library(&path);
    // Unit tests share the library binding, while TEST_ENGINE_LOCK serializes native calls.
    #[cfg(test)]
    if matches!(&bindings, Err(pdfium_render::prelude::PdfiumError::PdfiumLibraryBindingsAlreadyInitialized)) {
        return Ok(Pdfium::default());
    }
    let bindings = bindings.map_err(|error| {
        trf!(
            "Impossibile caricare PDFium da {}. {error}",
            "Couldn’t load PDFium from {}. {error}",
            path.display()
        )
    })?;
    Ok(Pdfium::new(bindings))
}

pub struct Frame {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

pub fn preview_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    const LONG_EDGE: u32 = 640;
    let edge = width.max(height);
    (edge >= 768).then(|| {
        (
            (width * LONG_EDGE / edge).max(1),
            (height * LONG_EDGE / edge).max(1),
        )
    })
}

pub struct Score<'a> {
    pub source: ScoreFile,
    pub(crate) retained: RetainedPdf,
    document: PdfDocument<'a>,
    pub first_page: u32,
    pub count: u32,
    owned_pdf_marks: OnceCell<HashMap<u32, crate::pdf_edit::EditablePage>>,
    imported_pages: RefCell<HashMap<u32, Arc<Vec<Mark>>>>,
}

impl<'a> Score<'a> {
    pub fn open(engine: &'a Pdfium, path: &Path, first_page: u32) -> PdfResult<Self> {
        Self::open_retained(engine, RetainedPdf::open(path)?, first_page)
    }

    pub(crate) fn open_retained(engine: &'a Pdfium, retained: RetainedPdf, first_page: u32) -> PdfResult<Self> {
        retained.verify()?;
        let document = engine.load_pdf_from_reader(std::io::BufReader::new(retained.reader()), None)?;
        let count = document.pages().len().try_into()?;
        retained.verify()?;
        let source = retained.source.clone();
        Ok(Self {
            source,
            retained,
            document,
            first_page,
            count,
            owned_pdf_marks: OnceCell::new(),
            imported_pages: RefCell::new(HashMap::new()),
        })
    }

    pub fn render(&self, global_page: u32, width: u32, height: u32) -> PdfResult<Frame> {
        self.render_page(global_page - self.first_page, width, height)
    }

    pub fn verify_revision(&self) -> std::io::Result<()> {
        self.retained.verify()
    }

    pub fn render_page(&self, pdf_page: u32, width: u32, height: u32) -> PdfResult<Frame> {
        let page = self.document.pages().get(pdf_page.try_into()?)?;
        self.raster_page(&page, width, height)
    }

    pub fn render_editable(&self, pdf_page: u32, width: u32, height: u32)
        -> PdfResult<(Frame, Option<Arc<Vec<Mark>>>)> {
        let mut page = self.document.pages().get(pdf_page.try_into()?)?;
        use pdfium_render::prelude::PdfPageAnnotationType::{Ink, Square};
        // Only pages with likely editable annotations trigger a full-file parse.
        if self.owned_pdf_marks.get().is_none()
            && page.annotations().iter().any(|a| matches!(a.annotation_type(), Ink | Square)
                || a.name().is_some_and(|s| s.starts_with("ScoreDraw-mark-")))
        {
            self.owned_pdf_marks.get_or_init(|| {
                crate::pdf_edit::read_editable_from(self.retained.reader()).unwrap_or_default()
            });
        }
        if !self.imported_pages.borrow().contains_key(&pdf_page)
            && let Some(known) = self.owned_pdf_marks.get().and_then(|marks| marks.get(&pdf_page))
        {
            let count = page.annotations().len() as usize;
            let aligned = count == known.count && known.marks.iter().all(|(index, name, mark)| {
                let Ok(annotation) = page.annotations().get(*index as _) else { return false; };
                if let Some(name) = name { return annotation.name().as_ref() == Some(name); }
                mark.external_id().is_some() && match mark {
                    Mark::Stroke { .. } => annotation.annotation_type() == Ink,
                    Mark::Shape { .. } => annotation.annotation_type() == Square,
                }
            });
            if aligned {
                page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
                for (index, _, _) in known.marks.iter().rev() {
                    let annotation = page.annotations_mut().get(*index as _)?;
                    page.annotations_mut().delete_annotation(annotation)?;
                }
                let allow_proxies = !known.proxies.is_empty()
                    && self.source.path.metadata().is_ok_and(|info| info.len() <= crate::pdf_edit::MAX_APPEARANCE_PREVIEW_BYTES);
                self.imported_pages.borrow_mut().insert(pdf_page,
                    Arc::new(known.marks.iter().map(|(_, _, mark)| mark.clone())
                        .chain(known.proxies.iter().filter(|(index, mark)| {
                            allow_proxies
                                && (*index < count) && mark.appearance_info().is_some()
                        }).map(|(_, mark)| mark.clone())).collect()));
            }
        }

        let marks = self.imported_pages.borrow().get(&pdf_page).cloned();
        Ok((self.raster_page(&page, width, height)?, marks))
    }

    pub(crate) fn build_appearance_view(&self, engine: &'a Pdfium, page: u32,
        edits: &[crate::pdf_edit::AppearanceEdit]) -> PdfResult<PdfDocument<'a>> {
        self.retained.verify()?;
        let bytes = crate::pdf_edit::appearance_preview_from(self.retained.reader(), page, edits)?;
        self.retained.verify()?;
        Ok(engine.load_pdf_from_byte_vec(bytes, None)?)
    }

    pub(crate) fn render_appearance_view(&self, document: &PdfDocument<'_>, page: u32,
        width: u32, height: u32) -> PdfResult<Frame> {
        self.raster_page(&document.pages().get(page.try_into()?)?, width, height)
    }

    fn raster_page(&self, page: &pdfium_render::prelude::PdfPage<'_>, width: u32, height: u32)
        -> PdfResult<Frame> {
        let page_width = page.width().value;
        let page_height = page.height().value;
        let scale = (width as f32 / page_width).min(height as f32 / page_height);
        let width = ((page_width * scale).round() as u32).clamp(1, width) as i32;
        let height = ((page_height * scale).round() as u32).clamp(1, height) as i32;
        let config = PdfRenderConfig::new()
            .set_fixed_size(width, height)
            .set_format(PdfBitmapFormat::BGRA)
            .set_reverse_byte_order(false)
            .set_clear_color(PdfColor::WHITE);
        let bitmap = page.render_with_config(&config)?;
        let width = bitmap.width();
        let height = bitmap.height();
        let pixels = bitmap.as_raw_bytes();
        if width <= 0 || height <= 0 || pixels.len() != width as usize * height as usize * 4 {
            return Err(tr!(
                "Il motore PDF ha restituito un'immagine non valida.",
                "The PDF engine returned an invalid image."
            )
            .into());
        }
        self.verify_revision()?;
        Ok(Frame {
            width,
            height,
            pixels,
        })
    }
}

pub fn measure(report: &Path, files: impl IntoIterator<Item = PathBuf>) -> PdfResult<()> {
    let start = Instant::now();
    let engine = open_engine()?;
    let engine_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut out = String::from("file\toperazione\tpagina\tmillisecondi\n");
    writeln!(out, "-\tinizializzazione motore\t-\t{engine_ms:.2}")?;
    for path in files {
        let start = Instant::now();
        let score = Score::open(&engine, &path, 0)?;
        let file = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        writeln!(
            out,
            "{file}\tapertura\t-\t{:.2}",
            start.elapsed().as_secs_f64() * 1000.0
        )?;
        if score.count > 0
            && let Some((width, height)) = preview_dimensions(1824, 2736)
        {
            let start = Instant::now();
            let _frame = score.render(0, width, height)?;
            writeln!(
                out,
                "{file}\tanteprima\t1\t{:.2}",
                start.elapsed().as_secs_f64() * 1000.0
            )?;
        }
        for index in 0..score.count.min(12) {
            let start = Instant::now();
            let _frame = score.render(index, 1824, 2736)?;
            writeln!(
                out,
                "{file}\trasterizzazione\t{}\t{:.2}",
                index + 1,
                start.elapsed().as_secs_f64() * 1000.0
            )?;
        }
    }
    std::fs::write(report, out)?;
    Ok(())
}


#[cfg(test)]
mod annotation_tests {
    use super::*;
    use crate::data::{Scratch, Store};
    use crate::ink::{Ink, Saver};
    use lopdf::{Document, Object, dictionary};

    #[test]
    fn embedded_marks_are_rendered_by_other_readers_and_editable_here_without_duplication() {
        let scratch = Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let original = scratch.0.join("clean.pdf");
        let copy = scratch.0.join("annotated.pdf");
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! { "Type" => "Page", "Parent" => Object::Reference(pages),
            "MediaBox" => vec![0.into(), 0.into(), 220.into(), 300.into()] });
        doc.set_object(pages, dictionary! { "Type" => "Pages", "Count" => 1,
            "Kids" => vec![Object::Reference(page)] });
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(pages) });
        doc.trailer.set("Root", Object::Reference(root));
        doc.save(&original).unwrap();
        let (source, _) = ScoreFile::open(&original).unwrap();
        let marks: Vec<Mark> = serde_json::from_value(serde_json::json!([
            {"kind":"stroke","style":{"color":255,"opacity":186,"width":0.04},"variable":true,
                "points":[{"x":0.2,"y":0.2,"pressure":0.35},{"x":0.7,"y":0.65,"pressure":0.9}]}
        ])).unwrap();
        let snapshots = [(store.page_path(&source, 0), Arc::new(crate::ink::PageMarks::original(marks)))].into_iter().collect();
        assert!(crate::pdf_edit::save_editable(&source, Some(&copy), &store, None, &snapshots).unwrap());
        let before = std::fs::read(&copy).unwrap();

        let _pdfium = TEST_ENGINE_LOCK.lock().unwrap();
        let engine = open_engine().unwrap();
        let clean = Score::open(&engine, &original, 0).unwrap();
        let native = Score::open(&engine, &copy, 0).unwrap();
        let full = native.render_page(0, 330, 450).unwrap();
        let blank = clean.render_page(0, 330, 450).unwrap();
        assert_ne!(full.pixels, blank.pixels, "the native mark must have a visible PDF appearance");
        let (base, imported) = native.render_editable(0, 330, 450).unwrap();
        let imported = imported.unwrap();
        assert_eq!(base.pixels, blank.pixels, "ScoreDraw must not rasterize its edit layer twice");
        let (_, imported_at_new_zoom) = native.render_editable(0, 660, 900).unwrap();
        assert!(Arc::ptr_eq(&imported, &imported_at_new_zoom.unwrap()));
        assert_eq!(std::fs::read(&copy).unwrap(), before, "viewing must not mutate the underlying file");

        let saver = Saver::start(None).unwrap();
        let path = store.page_path(&native.source, 0);
        let mut ink = Ink::default();
        ink.bind_with_import(Some(path.clone()), &saver, &imported).unwrap();
        assert_eq!(ink.layer_version().count, 1);
        assert!(ink.clear_marks());
        assert_eq!(ink.layer_version().count, 0);
        ink.undo();
        assert_eq!(ink.layer_version().count, 1);
        ink.set_hidden(true);
        assert_eq!(ink.layer_version().count, 0);
        ink.set_hidden(false);
        assert_eq!(ink.layer_version().count, 1);
        assert!(ink.clear_marks());
        ink.save(&saver).unwrap();
        let mut reopen = Ink::default();
        reopen.bind_with_import(Some(path), &saver, &imported).unwrap();
        assert_eq!(reopen.layer_version().count, 0, "an empty saved draft must override old embedded marks");
    }
}
