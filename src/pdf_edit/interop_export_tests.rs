// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use pdfium_render::prelude::{PdfBitmapFormat, PdfRenderConfig};

const WIDTH: usize = 300;
const HEIGHT: usize = 240;

struct Fixture {
    _scratch: data::Scratch,
    saved: PathBuf,
    mutated: PathBuf,
    pdf: Document,
    ink: ObjectId,
}

impl Fixture {
    fn new(y: f32, rotation: i32) -> Self {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let original = scratch.0.join("blank.pdf");
        let saved = scratch.0.join("score-draw.pdf");
        let mutated = scratch.0.join("edited-elsewhere.pdf");
        let mut pdf = Document::with_version("1.4");
        let pages = pdf.new_object_id();
        let contents = pdf.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let page = pdf.add_object(dictionary! {
            "Type" => "Page", "Parent" => Object::Reference(pages),
            "Contents" => Object::Reference(contents), "Resources" => Dictionary::new(),
        });
        pdf.set_object(pages, dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 330.into(), 290.into()],
            "CropBox" => vec![17.into(), 24.into(), 317.into(), 264.into()],
            "Rotate" => rotation,
        });
        let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(pages) });
        pdf.trailer.set("Root", Object::Reference(catalog));
        pdf.save(&original).unwrap();
        let (source, _) = ScoreFile::open(&original).unwrap();
        let marks: Vec<Mark> = serde_json::from_value(serde_json::json!([{
            "kind":"stroke","style":{"color":0,"opacity":255,"width":0.065},"variable":true,
            "points":[{"x":0.22,"y":y,"pressure":0.05},
                      {"x":0.39,"y":y,"pressure":0.10},
                      {"x":0.55,"y":y,"pressure":1.0},
                      {"x":0.65,"y":y,"pressure":1.0}]
        }])).unwrap();
        let snapshots = [(store.page_path(&source, 0), Arc::new(PageMarks::original(marks)))].into_iter().collect();
        assert!(save_editable(&source, Some(&saved), &store, None, &snapshots).unwrap());
        let pdf = Document::load(&saved).unwrap();
        let (_, annots) = pdf.dereference(pdf.get_dictionary(page).unwrap().get(b"Annots").unwrap()).unwrap();
        let ink = annots.as_array().unwrap()[0].as_reference().unwrap();
        Self { _scratch: scratch, saved, mutated, pdf, ink }
    }

    fn rect(&self) -> Vec<f32> {
        self.pdf.get_dictionary(self.ink).unwrap().get(b"Rect").unwrap().as_array().unwrap()
            .iter().map(|value| value.as_float().unwrap()).collect()
    }

    fn translate_rect(&mut self, dx: f32, dy: f32) {
        let new_rect: Vec<Object> = self.rect().into_iter().enumerate()
            .map(|(i, v)| Object::Real(v + if i % 2 == 0 { dx } else { dy })).collect();
        self.pdf.get_dictionary_mut(self.ink).unwrap().set("Rect", new_rect);
    }

    fn save_mutation(&mut self) {
        self.pdf.save(&self.mutated).unwrap();
    }
}

#[derive(Debug)]
struct Mask {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
    pixels: usize,
}

fn render_mask(pdf: &Path) -> Mask {
    let _guard = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
    let engine = crate::pdf::open_engine().unwrap();
    let doc = engine.load_pdf_from_file(pdf, None).unwrap();
    let page = doc.pages().get(0).unwrap();
    let (render_width, render_height) = if page.width().value >= page.height().value {
        (WIDTH, HEIGHT)
    } else {
        (HEIGHT, WIDTH)
    };
    let config = PdfRenderConfig::new().set_fixed_size(render_width as i32, render_height as i32)
        .set_format(PdfBitmapFormat::BGRA).render_annotations(true);
    let bitmap = page.render_with_config(&config).unwrap();
    let bytes = bitmap.as_raw_bytes();
    let width = bitmap.width() as usize;
    let height = bitmap.height() as usize;
    let stride = bytes.len() / height;
    let mut mask = Mask { left: width, top: height, right: 0, bottom: 0, pixels: 0 };
    for y in 0..height {
        for x in 0..width {
            let at = y * stride + x * 4;
            if bytes[at..at + 3].iter().all(|v| *v < 125) {
                mask.left = mask.left.min(x);
                mask.right = mask.right.max(x);
                mask.top = mask.top.min(y);
                mask.bottom = mask.bottom.max(y);
                mask.pixels += 1;
            }
        }
    }
    assert!(mask.pixels > 0, "missing ink in {pdf:?}");
    mask
}

fn assert_shift(before: &Mask, after: &Mask, dx: isize, dy: isize) {
    for (a, b, delta) in [(before.left, after.left, dx), (before.right, after.right, dx),
                          (before.top, after.top, dy), (before.bottom, after.bottom, dy)] {
        assert!((b as isize - a as isize - delta).abs() <= 2, "{before:?} -> {after:?}");
    }
    assert!(before.pixels.abs_diff(after.pixels) <= 35, "{before:?} -> {after:?}");
}

#[test]
fn rect_only_move_translates_custom_pressure_appearance_in_pdfium() {
    let mut fixture = Fixture::new(0.35, 0);
    let before = render_mask(&fixture.saved);
    fixture.translate_rect(36.0, -42.0);
    fixture.save_mutation();
    let after = render_mask(&fixture.mutated);
    assert_shift(&before, &after, 36, 42);
    let (shifted, _) = ScoreFile::open(&fixture.mutated).unwrap();
    assert!(editable::read_owned_from(shifted.open_checked().unwrap()).unwrap().is_empty(),
        "Rect-only move must not restore the old private geometry");
}

#[test]
fn rect_only_move_in_inherited_rotated_crop_uses_default_pdf_coordinates() {
    for (rotation, horizontal, vertical) in [(90, -26, 31), (270, 26, -31)] {
        let mut fixture = Fixture::new(0.35, rotation);
        let before = render_mask(&fixture.saved);
        fixture.translate_rect(31.0, -26.0);
        fixture.save_mutation();
        let after = render_mask(&fixture.mutated);
        assert_shift(&before, &after, horizontal, vertical);
    }
}

#[test]
fn rebuilt_fixed_width_ink_changes_appearance_even_if_rect_is_unchanged() {
    let mut fixture = Fixture::new(0.35, 0);
    let before = render_mask(&fixture.saved);
    // Model an editor rebuilding /AP from the standard /InkList + /BS/W,
    // without modifying the annotation rectangle or private ScoreDraw keys.
    let orig = fixture.pdf.get_dictionary(fixture.ink).unwrap();
    let path = orig.get(b"InkList").unwrap().as_array().unwrap()[0].as_array().unwrap();
    let width = orig.get(b"BS").unwrap().as_dict().unwrap().get(b"W").unwrap().as_float().unwrap();
    let mut content = format!("0 0 0 RG {width} w 1 J 1 j\n");
    for (i, pair) in path.chunks_exact(2).enumerate() {
        let op = if i == 0 { "m" } else { "l" };
        writeln!(content, "{} {} {op}", pair[0].as_float().unwrap(), pair[1].as_float().unwrap()).unwrap();
    }
    content.push_str("S\n");
    let bounds: Vec<_> = fixture.rect().into_iter().map(Object::Real).collect();
    let rebuilt = fixture.pdf.add_object(Stream::new(dictionary! {
        "Type" => "XObject", "Subtype" => "Form", "BBox" => bounds, "Resources" => Dictionary::new(),
    }, content.into_bytes()));
    fixture.pdf.get_dictionary_mut(fixture.ink).unwrap().set("AP", dictionary! { "N" => Object::Reference(rebuilt) });
    fixture.save_mutation();
    let after = render_mask(&fixture.mutated);
    assert!((before.left as isize - after.left as isize).abs() >= 3, "{before:?} -> {after:?}");
}

#[test]
fn crop_edge_translation_reveals_full_stroke_after_moving_inward() {
    let mut fixture = Fixture::new(0.004, 0);
    let before = render_mask(&fixture.saved);
    assert!(before.top < 2, "{before:?}");
    fixture.translate_rect(27.0, -50.0);
    fixture.save_mutation();
    let after = render_mask(&fixture.mutated);
    let interior = Fixture::new(0.35, 0);
    let full = render_mask(&interior.saved);
    // Initial display is clipped by the page, not by the appearance itself.
    assert!(full.pixels > before.pixels + 100, "{full:?} versus {before:?}");
    assert!(after.top >= 30 && after.bottom <= 75, "{after:?}");
    assert!(full.pixels.abs_diff(after.pixels) <= 35, "{full:?} versus {after:?}");
    assert!(full.bottom.abs_diff(full.top).abs_diff(after.bottom.abs_diff(after.top)) <= 2,
        "{full:?} versus {after:?}");
}
fn drawboard_style_appearance(
    pdf: &mut Document,
    rect: &[Object],
    states: &[(&str, Dictionary)],
    content: &str,
) -> ObjectId {
    let mut ext = Dictionary::new();
    for (name, state) in states {
        ext.set(*name, Object::Reference(pdf.add_object(state.clone())));
    }
    pdf.add_object(Stream::new(dictionary! {
        "Type" => "XObject", "Subtype" => "Form", "BBox" => rect.to_vec(),
        "Matrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()],
        "Resources" => dictionary! { "ExtGState" => ext },
    }, content.as_bytes().to_vec()))
}

#[test]
fn drawboard_style_pen_admitted_but_complex_appearances_preserved() {
    // All coordinates, path lengths, metadata and source bytes are synthetic.
    let mut fixture = Fixture::new(0.35, 0);
    let page = *fixture.pdf.get_pages().get(&1).unwrap();
    let blue: Vec<Object> = vec![0.18_f32.into(), 0.27_f32.into(), 1.into()];
    let yellow: Vec<Object> = vec![1.into(), 0.88_f32.into(), 0.23_f32.into()];
    let pen_rect: Vec<Object> = vec![69.into(), 169.into(), 132.into(), 195.into()];
    let pen_ap = drawboard_style_appearance(
        &mut fixture.pdf, &pen_rect, &[("GS0", dictionary! { "CA" => 0.8_f32, "ca" => 0 })],
        "1 J 1 j 10 M 2 w 0 0 0 rg\n0.18 0.27 1 RG\n/GS0 gs\nq\n70.0005 170 m\n104 194 l\n131 180 l\nB*\nQ\n",
    );
    let pen = fixture.pdf.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Ink", "P" => Object::Reference(page),
        "F" => 4, "Rect" => pen_rect, "NM" => text_string("synthetic-pen"), "Subj" => text_string("Pen"),
        "C" => blue.clone(), "IC" => vec![0.into(), 0.into(), 0.into()], "CA" => 0.8_f32, "ca" => 0,
        "BS" => dictionary! { "S" => "S", "W" => 2, "CustomBorderStyle" => text_string("None") },
        "BE" => dictionary! { "S" => "S", "I" => 0 }, "BM" => "Normal",
        "Rotation" => 0, "FillOpacity" => 0, "HatchPatternName" => text_string("None"),
        "HatchColor" => vec![0.into(), 0.into(), 0.into()], "HatchRotation" => 0, "HatchTileSize" => 0,
        "AP" => dictionary! { "N" => Object::Reference(pen_ap) },
        "InkList" => vec![Object::Array(vec![70.into(), 170.into(), 104.into(), 194.into(), 131.into(), 180.into()])],
    });
    let highlight_rect: Vec<Object> = vec![151.into(), 104.into(), 218.into(), 130.into()];
    let highlight_ap = drawboard_style_appearance(
        &mut fixture.pdf, &highlight_rect, &[("GS0", dictionary! { "BM" => "Multiply", "CA" => 0.5_f32, "ca" => 0.5_f32 })],
        "10 M 0 w 1 0.88 0.23 rg\n1 0.88 0.23 RG\n/GS0 gs\nq\n151 104 m\n218 107 l\n217 130 l\n151 126 l\nh\nB*\nQ\n",
    );
    let highlight = fixture.pdf.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Ink", "P" => Object::Reference(page),
        "F" => 4, "Rect" => highlight_rect, "NM" => text_string("synthetic-highlighter"), "Subj" => text_string("Highlighter"),
        "C" => yellow, "CA" => 0.5_f32, "ca" => 0, "BM" => "Normal",
        "BS" => dictionary! { "S" => "S", "W" => 20, "CustomBorderStyle" => text_string("None") },
        "AP" => dictionary! { "N" => Object::Reference(highlight_ap) },
        "InkList" => vec![Object::Array(vec![161.into(), 115.into(), 208.into(), 119.into()])],
    });
    let square_rect: Vec<Object> = vec![155.into(), 58.into(), 225.into(), 95.into()];
    let square_ap = drawboard_style_appearance(
        &mut fixture.pdf, &square_rect, &[("GS0", dictionary! { "ca" => 0 }),
            ("GS1", dictionary! { "CA" => 0, "ca" => 0.3_f32 })],
        "10 M 3 w 0 0 0 rg\n0.18 0.27 1 RG\n/GS0 gs\nq\n156.5 59.5 m\n223.5 59.5 l\n223.5 93.5 l\n156.5 93.5 l\nh\nB*\nQ\n10 M 0 w 0.18 0.27 1 rg\n0 0 0 RG\n/GS1 gs\nq\n158 61 m\n222 61 l\n222 92 l\n158 92 l\nh\nf*\nQ\n",
    );
    let square = fixture.pdf.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Square", "P" => Object::Reference(page),
        "F" => 4, "Rect" => square_rect, "NM" => text_string("synthetic-rectangle"), "Subj" => text_string("Rectangle"),
        "C" => blue.clone(), "IC" => blue, "CA" => 1, "ca" => 0.3_f32, "FillOpacity" => 0.3_f32, "BM" => "Normal",
        "BS" => dictionary! { "S" => "S", "W" => 3, "CustomBorderStyle" => text_string("Undefined") },
        "AP" => dictionary! { "N" => Object::Reference(square_ap) },
    });
    let records = vec![Object::Reference(pen), Object::Reference(highlight), Object::Reference(square)];
    fixture.pdf.get_dictionary_mut(page).unwrap().set("Annots", records.clone());
    fixture.save_mutation();

    let (source, _) = ScoreFile::open(&fixture.mutated).unwrap();
    let plan = read_editable_from(source.open_checked().unwrap()).unwrap();
    let first = &plan[&0];
    assert_eq!(first.count, 3);
    assert_eq!(first.marks.iter().filter_map(|(_, _, mark)| mark.external_id())
        .collect::<Vec<_>>(), Vec::<ObjectId>::new(), "AP-backed marks stay in PDFium");
    assert_eq!(first.proxies.iter().filter_map(|(_,mark)| mark.external_id()).collect::<Vec<_>>(), vec![pen, highlight, square]);

    // A copy using the normal exporter does not rewrite either complex appearance.
    let copy = fixture._scratch.0.join("saved-copy.pdf");
    let store = Store::at(fixture._scratch.0.join("no-edits"));
    assert!(!save_editable(&source, Some(&copy), &store, None, &Snapshots::new()).unwrap());
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&fixture.mutated).unwrap());
    let saved = Document::load(copy).unwrap();
    for (id, ap) in [(highlight, highlight_ap), (square, square_ap)] {
        assert_eq!(saved.get_dictionary(id).unwrap(), fixture.pdf.get_dictionary(id).unwrap());
        assert_eq!(saved.get_object(ap).unwrap(), fixture.pdf.get_object(ap).unwrap());
    }
    // Move the highlight onto the pen. Render preview using the same worker
    // entry point and compare every pixel with the PDF saved and reopened.
    let moved_position = [53.0/300.0,63.0/240.0]; // PDF left=70, top=201 with the inherited CropBox.
    let edits = [AppearanceEdit {id: highlight,origin: Some(moved_position)}];
    let mut draft = PageMarks::original(first.proxies.iter().map(|(_,m)| m.clone()).collect());
    draft.admitted.extend([pen,highlight,square]);
    let mut encoded = serde_json::to_value(&draft.marks[1]).unwrap();
    encoded["bounds"]["x"] = moved_position[0].into();
    encoded["bounds"]["y"] = moved_position[1].into();
    draft.marks[1] = serde_json::from_value(encoded).unwrap();
    let moved_file = fixture._scratch.0.join("moved.pdf");
    let snapshots = [(store.page_path(&source,0),Arc::new(draft.clone()))].into_iter().collect();
    assert!(save_editable(&source,Some(&moved_file),&store,None,&snapshots).unwrap());
    let moved = Document::load(&moved_file).unwrap();
    assert_eq!(moved.get_dictionary(page).unwrap().get(b"Annots").unwrap().as_array().unwrap(),&records);
    for id in [pen_ap,highlight_ap,square_ap] {
        assert_eq!(moved.get_object(id).unwrap(),fixture.pdf.get_object(id).unwrap());
    }
    let inklist = |doc: &Document| -> [f32;2] {
        let coords = doc.get_dictionary(highlight).unwrap().get(b"InkList").unwrap()
            .as_array().unwrap()[0].as_array().unwrap();
        [coords[0].as_float().unwrap(),coords[1].as_float().unwrap()]
    };
    let [x,y] = inklist(&moved);
    assert!((x-80.0).abs()<0.02 && (y-186.0).abs()<0.02);

    {
        let _guard = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
        let engine = crate::pdf::open_engine().unwrap();
        let score = crate::pdf::Score::open(&engine,&fixture.mutated,0).unwrap();
        let original = score.render_page(0,480,360).unwrap();
        let (editable, selected) = score.render_editable(0,480,360).unwrap();
        assert_eq!(selected.unwrap().len(),3);
        assert_eq!(original.pixels,editable.pixels);
        let scratch = score.build_appearance_view(&engine,0,&edits).unwrap();
        let preview = score.render_appearance_view(&scratch,0,480,360).unwrap();
        let reopened = crate::pdf::Score::open(&engine,&moved_file,0).unwrap();
        let final_frame = reopened.render_page(0,480,360).unwrap();
        assert_ne!(original.pixels,preview.pixels);
        assert_eq!(preview.pixels,final_frame.pixels, "same APs and z-order in preview and re-opened PDF");
    }

    draft.marks.retain(|m| m.external_id() != Some(square));
    draft.deleted.insert(square);
    let deleted = fixture._scratch.0.join("deleted.pdf");
    let snapshots = [(store.page_path(&source,0),Arc::new(draft))].into_iter().collect();
    assert!(save_editable(&source,Some(&deleted),&store,None,&snapshots).unwrap());
    let (fresh,_) = ScoreFile::open(&deleted).unwrap();
    let reimport = read_editable_from(fresh.open_checked().unwrap()).unwrap();
    assert_eq!(reimport[&0].proxies.iter().filter_map(|(_,m)| m.external_id()).collect::<Vec<_>>(),vec![pen,highlight]);

}

#[test]
fn default_square_resize_preserves_native_identity_and_metadata_and_rejects_stale_edits() {
    let mut fixture = Fixture::new(0.5, 90);
    let page = fixture.pdf.get_pages()[&1];
    let square = fixture.pdf.add_object(dictionary! {
        "Type"=>"Annot", "Subtype"=>"Square", "P"=>Object::Reference(page),"F"=>4,
        "Rect"=>vec![50.into(),60.into(),100.into(),100.into()],"IC"=>vec![0.4.into(),0.2.into(),0.into()],
        "BS"=>dictionary! {"W"=>0,"S"=>"S"},"NM"=>text_string("native-id"),
        "T"=>text_string("Fixture author"),"Contents"=>text_string("Keep this content"),
        "M"=>text_string("D:20260101000000Z"),"PrivateFixture"=>text_string("retain")
    });
    fixture.pdf.get_dictionary_mut(page).unwrap().set("Annots",vec![Object::Reference(square)]);
    fixture.save_mutation();
    let before = std::fs::read(&fixture.mutated).unwrap();
    let store = Store::at(fixture._scratch.0.join("state-square"));
    let (source,_) = ScoreFile::open(&fixture.mutated).unwrap();
    let plan = read_editable_from(source.open_checked().unwrap()).unwrap();
    let mut draft = PageMarks::original(plan[&0].marks.iter().map(|(_,_,m)| m.clone()).collect());
    draft.admitted.insert(square);
    assert_eq!(draft.marks[0].external_id(),Some(square));
    let mut m = serde_json::to_value(&draft.marks[0]).unwrap();
    m["bounds"] = serde_json::json!({"x":0.18,"y":0.24,"w":0.23,"h":0.2});
    draft.marks[0] = serde_json::from_value(m).unwrap();
    let path = store.page_path(&source,0);
    let out = fixture._scratch.0.join("square-resized.pdf");
    let snapshot = HashMap::from([(path.clone(),Arc::new(draft.clone()))]);
    assert!(save_editable(&source,Some(&out),&store,None,&snapshot).unwrap());
    assert_eq!(std::fs::read(&fixture.mutated).unwrap(),before);
    let saved = Document::load(&out).unwrap();
    let mut former = fixture.pdf.get_dictionary(square).unwrap().clone();
    let mut current = saved.get_dictionary(square).unwrap().clone();
    assert_ne!(former.remove(b"Rect"), current.remove(b"Rect"));
    assert_eq!(former,current);
    let fresh = read_editable_from(std::fs::File::open(&out).unwrap()).unwrap();
    assert_eq!(fresh[&0].marks[0].2.external_id(),Some(square));
    draft.admitted.insert((u32::MAX,0));
    let snapshot = HashMap::from([(path,Arc::new(draft))]);
    assert!(save_editable(&source,None,&store,None,&snapshot).is_err());
    assert_eq!(std::fs::read(&fixture.mutated).unwrap(),before);
    assert!(appearance_preview_from(source.open_checked().unwrap(),0,&[AppearanceEdit { id:(u32::MAX,0),origin:None }]).is_err());
}

#[test]
fn corrupt_recovered_draft_is_not_silently_embedded_in_pdf() {
    let fixture = Fixture::new(0.5,0);
    let store = Store::at(fixture._scratch.0.join("recovery-state"));
    let (source,_) = ScoreFile::open(&fixture.saved).unwrap();
    let before = std::fs::read(&fixture.saved).unwrap();
    let path = store.page_path(&source,0);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path,b"not valid json").unwrap();
    let empty = PageMarks::original(Vec::new());
    assert!(serde_json::to_value(&empty).unwrap().is_array());
    std::fs::write(path.with_extension("bak"),serde_json::to_vec(&empty).unwrap()).unwrap();
    assert!(checked_page_draft(&path, 1).is_err());
    assert!(save_editable(&source,None,&store,None,&Snapshots::new()).is_err());
    assert_eq!(std::fs::read(&fixture.saved).unwrap(),before);
}
#[test]
fn page_organizer_duplicates_rotates_moves_and_reopens_external_appearance_with_distinct_identity() {
    let mut fixture = Fixture::new(0.5, 0);
    let page = fixture.pdf.get_pages()[&1];
    let ap = fixture.pdf.add_object(Stream::new(dictionary! {"Subtype"=>"Form","BBox"=>vec![0.into(),0.into(),20.into(),40.into()]},
        b"q 0.1 0.3 0.7 rg 0 0 20 40 re f Q".to_vec()));
    let square = fixture.pdf.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Square","F"=>4,
        "Rect"=>vec![60.into(),80.into(),80.into(),120.into()],"AP"=>dictionary! {"N"=>Object::Reference(ap)},
        "P"=>Object::Reference(page),"NM"=>text_string("native-id"),"Contents"=>text_string("Preserve me")});
    fixture.pdf.get_dictionary_mut(page).unwrap().set("Annots",vec![Object::Reference(square)]);
    fixture.save_mutation();
    let store = Store::at(fixture._scratch.0.join("structure-state"));
    let (source,_) = ScoreFile::open(&fixture.mutated).unwrap();
    let mut plan = page_structure::Plan::new(1);
    plan.select(0,false,false);
    plan.duplicate();
    plan.rotate(90);
    plan.move_selected(0);
    assert!(page_structure::save_structure(&source,&store,&plan,&Snapshots::new()).unwrap());
    let doc = Document::load(&fixture.mutated).unwrap();
    let pages = doc.get_pages();
    assert_eq!(pages.len(),2);
    assert_eq!(pages[&2],page);
    let copied = doc.get_dictionary(pages[&1]).unwrap().get(b"Annots").unwrap().as_array().unwrap()[0].as_reference().unwrap();
    assert_ne!(copied,square);
    assert_eq!(doc.get_dictionary(copied).unwrap().get(b"P").unwrap().as_reference().unwrap(),pages[&1]);
    let mut original_dict = doc.get_dictionary(square).unwrap().clone();
    let mut copied_dict = doc.get_dictionary(copied).unwrap().clone();
    original_dict.remove(b"P"); copied_dict.remove(b"P");
    assert_eq!(original_dict,copied_dict);
    assert_eq!(doc.get_object(ap).unwrap(),fixture.pdf.get_object(ap).unwrap());
    let known = read_editable_from(std::fs::File::open(&fixture.mutated).unwrap()).unwrap();
    assert_eq!(known[&0].proxies[0].1.external_id(),Some(copied));
    assert_eq!(known[&1].proxies[0].1.external_id(),Some(square));
    assert_ne!(known[&0].proxies[0].1.appearance_info(),known[&1].proxies[0].1.appearance_info());
}

#[test]
fn returned_native_ink_uses_only_verified_public_geometry() {
    let mut fixture = Fixture::new(0.35, 0);
    let id = fixture.ink;
    let form = fixture.pdf.get_dictionary(id).unwrap().get(b"AP").unwrap().as_dict().unwrap()
        .get(b"N").unwrap().as_reference().unwrap();
    fixture.pdf.get_object_mut(form).unwrap().as_stream_mut().unwrap().dict
        .set("Matrix", vec![1.into(),0.into(),0.into(),1.into(),24.into(),0.into()]);
    fixture.pdf.get_dictionary_mut(id).unwrap().set("M",text_string("D:20250101000000Z"));
    // Even at the original position the revised form must not become native again.
    fixture.save_mutation();
    let load = |path: &Path| editable::read_editable_from(File::open(path).unwrap()).unwrap();
    let imported = load(&fixture.mutated);
    assert!(imported[&0].marks.is_empty());
    assert_eq!(imported[&0].proxies[0].1.external_id(), Some(id));
    fixture.translate_rect(24.,0.);
    let dict = fixture.pdf.get_dictionary_mut(id).unwrap();
    dict.set("SDMark",text_string("not a usable private payload"));
    let line = &mut dict.get_mut(b"InkList").unwrap().as_array_mut().unwrap()[0];
    for x in line.as_array_mut().unwrap().iter_mut().step_by(2) {
        *x = Object::Real(x.as_float().unwrap()+24.);
    }
    fixture.save_mutation();
    assert_eq!(load(&fixture.mutated)[&0].proxies.len(), 1);
    fixture.translate_rect(100.,0.);
    fixture.save_mutation();
    assert!(load(&fixture.mutated).is_empty());
}
