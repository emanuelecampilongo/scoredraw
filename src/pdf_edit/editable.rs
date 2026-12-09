
use super::*;
use crate::data::Style;

const NAME_PREFIX: &str = "ScoreDraw-mark-";
const MAX_MARK_JSON: usize = 16 * 1024 * 1024;
const MAX_POINTS: usize = 200_000;

/// The native annotation has an ordinary PDF appearance plus the original ScoreDraw geometry.
/// Reject malformed private data so the public PDF appearance stays available as a fallback.
fn decode_owned_mark(name: &str, payload: &str) -> Option<Mark> {
    if !name.starts_with(NAME_PREFIX) || payload.len() > MAX_MARK_JSON {
        return None;
    }
    let mark = serde_json::from_str::<Mark>(payload).ok()?;
    let geometry = serde_json::from_str::<Geometry>(payload).ok()?;
    geometry.valid().then_some(mark)
}

#[derive(Deserialize)]
struct Point {
    x: f32,
    y: f32,
    pressure: f32,
}

#[derive(Deserialize)]
struct Bounds {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Geometry {
    Stroke { style: Style, points: Vec<Point> },
    Shape { style: Style, staff: bool, bounds: Bounds },
}

impl Geometry {
    fn valid(&self) -> bool {
        let coordinate = |n: f32| (-0.001..=1.001).contains(&n);
        let style = match self {
            Self::Stroke { style, points } => {
                if points.is_empty() || points.len() > MAX_POINTS || !points.iter().all(|p|
                    coordinate(p.x) && coordinate(p.y) && (0.0..=1.0).contains(&p.pressure))
                {
                    return false;
                }
                style
            }
            Self::Shape { style, bounds: b, .. } => {
                if !coordinate(b.x) || !coordinate(b.y) || !(0.0..=1.001).contains(&b.w)
                    || !(0.0..=1.001).contains(&b.h) || !coordinate(b.x + b.w)
                    || !coordinate(b.y + b.h)
                {
                    return false;
                }
                style
            }
        };
        (0.0..=1.0).contains(&style.width)
    }

    fn style(&self) -> Style {
        match self {
            Self::Stroke { style, .. } | Self::Shape { style, .. } => *style,
        }
    }

    fn to_annotation(&self, doc: &mut Document, id: ObjectId, page: &PageGeometry,
        mark: &Mark, payload: &str) -> EditResult<Object> {
        let style = self.style();
        let rgb: [Object; 3] = [0, 8, 16].map(|shift| (((style.color >> shift) & 255) as f32 / 255.0).into());
        let [a, b, c, d, _, _] = page.matrix;
        let width = ((a.hypot(b)).min(c.hypot(d))
            * (page.area.right.min(page.area.bottom) as f32)
            * style.width).max(0.0);
        let mut dict = dictionary! {
            "Type" => "Annot",
            "C" => rgb.to_vec(),
            "CA" => f32::from(style.opacity) / 255.0,
            "F" => 4_i64, // Print; the annotation is visible and not locked.
            "P" => Object::Reference(id),
            "T" => text_string("ScoreDraw"),
            "SDMark" => text_string(payload),
        };
        let project = |x, y| page.project(x, y);
        let rect = match self {
            Self::Stroke { points, .. } => {
                let mut ink = Vec::with_capacity(points.len().saturating_mul(2).max(4));
                let mut limits = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
                for point in points {
                    let [x, y] = project(point.x, point.y);
                    limits[0] = limits[0].min(x);
                    limits[1] = limits[1].min(y);
                    limits[2] = limits[2].max(x);
                    limits[3] = limits[3].max(y);
                    ink.extend([Object::Real(x), Object::Real(y)]);
                }
                if ink.len() == 2 {
                    ink.extend_from_within(..);
                }
                dict.set("Subtype", "Ink");
                dict.set("InkList", vec![Object::Array(ink)]);
                dict.set("BS", dictionary! { "S" => "S", "W" => width.max(0.1) });
                let margin = width.mul_add(1.5, 1.0);
                [limits[0] - margin, limits[1] - margin, limits[2] + margin, limits[3] + margin]
            }
            Self::Shape { staff, bounds, .. } => {
                let [x, y] = project(bounds.x, bounds.y);
                let [right, bottom] = project(bounds.x + bounds.w, bounds.y + bounds.h);
                if *staff {
                    dict.set("Subtype", "Stamp");
                    dict.set("Name", "ScoreDrawStaff");
                } else {
                    dict.set("Subtype", "Square");
                    dict.set("IC", rgb.to_vec());
                    dict.set("BS", dictionary! { "S" => "S", "W" => 0_i64 });
                }
                [x.min(right) - 0.5, y.min(bottom) - 0.5, x.max(right) + 0.5, y.max(bottom) + 0.5]
            }
        };
        let rect = page.clip(rect);
        let bbox = rect.into_iter().map(Object::Real).collect::<Vec<_>>();
        let appearance = mark_form(page, bbox.clone(), std::slice::from_ref(mark))?;
        let appearance_id = doc.add_object(appearance);
        let annotation_id = doc.new_object_id();
        dict.set("NM", text_string(&format!("{NAME_PREFIX}{}", annotation_id.0)));
        // If another reader moves/resizes the annotation, preserve its public appearance
        // rather than resurrecting ScoreDraw's old coordinates from the private payload.
        dict.set("SDRect", bbox.clone());
        dict.set("Rect", bbox);
        dict.set("AP", dictionary! { "N" => Object::Reference(appearance_id) });
        doc.set_object(annotation_id, dict);
        Ok(Object::Reference(annotation_id))
    }
}

fn annotation_array(doc: &Document, id: ObjectId) -> EditResult<(Vec<Object>, Option<ObjectId>)> {
    let dictionary = doc.get_dictionary(id)?;
    let Ok(value) = dictionary.get(b"Annots") else { return Ok((Vec::new(), None)); };
    let (reference, value) = doc.dereference(value)?;
    if matches!(value, Object::Null) {
        return Ok((Vec::new(), reference));
    }
    Ok((value.as_array()?.clone(), reference))
}

fn owned_mark(doc: &Document, object: &Object) -> Option<(String, Mark)> {
    let dict = resolve(doc, object)?.as_dict().ok()?;
    let name = dict.get(b"NM").ok()?;
    let name = decode_text_string(resolve(doc, name)?).ok()?;
    if !name.starts_with(NAME_PREFIX) {
        return None;
    }
    let actual = resolve(doc, dict.get(b"Rect").ok()?)?.as_array().ok()?;
    let expected = resolve(doc, dict.get(b"SDRect").ok()?)?.as_array().ok()?;
    if actual.len() != 4 || expected.len() != 4 || !actual.iter().zip(expected).all(|(a, e)| {
        a.as_float().ok().zip(e.as_float().ok()).is_some_and(|(a, e)| (a - e).abs() <= 0.02)
    }) {
        return None;
    }
    let payload = resolve(doc, dict.get(b"SDMark").ok()?)?;
    if payload.as_str().ok()?.len() > MAX_MARK_JSON * 2 + 2 {
        return None;
    }
    let mark = decode_owned_mark(&name, &decode_text_string(payload).ok()?)?;
    Some((name, mark))
}

#[cfg(test)]
fn read_owned_named(source: &ScoreFile) -> EditResult<HashMap<u32, Vec<(String, Mark)>>> {
    read_owned_from(source.open_checked()?)
}

pub(crate) fn read_owned_from(input: impl std::io::Read) -> EditResult<HashMap<u32, Vec<(String, Mark)>>> {
    let doc = Document::load_from(input)?;
    let mut result = HashMap::new();
    for (page, id) in doc.get_pages() {
        let marks = annotation_array(&doc, id)?.0.iter().filter_map(|obj| owned_mark(&doc, obj)).collect::<Vec<_>>();
        if !marks.is_empty() {
            result.insert(page - 1, marks);
        }
    }
    Ok(result)
}

pub(super) fn write_pages(doc: &mut Document, source: &ScoreFile, store: &Store,
    snapshots: &Snapshots, flatten: bool) -> EditResult<bool> {
    let mut changed = false;
    let mut removed = HashSet::new();
    for (page, id) in doc.get_pages() {
        let path = store.page_path(source, page - 1);
        let disk_marks;
        let (old, annots_id) = annotation_array(doc, id)?;
        let mut embedded = Vec::new();
        let mut foreign = Vec::new();
        let mut owned = Vec::new();
        for object in old {
            if let Some((_, mark)) = owned_mark(doc, &object) {
                if let Ok(oid) = object.as_reference() {
                    owned.push(oid);
                }
                if let Some(dict) = resolve(doc, &object).and_then(|obj| obj.as_dict().ok())
                    && let Ok(ap) = dict.get(b"AP")
                {
                    if let Ok(oid) = ap.as_reference() {
                        owned.push(oid);
                    }
                    if let Some(ap) = resolve(doc, ap).and_then(|obj| obj.as_dict().ok())
                        && let Ok(oid) = ap.get(b"N").and_then(Object::as_reference)
                    {
                        owned.push(oid);
                    }
                }
                embedded.push(mark);
            } else {
                foreign.push(object);
            }
        }
        let marks = if let Some(marks) = snapshots.get(&path) {
            marks.as_slice()
        } else {
            let (marks, revision, _) = data::read_page::<Vec<Mark>>(&path)?;
            disk_marks = marks;
            if revision.is_some() {
                &disk_marks
            } else if flatten {
                &embedded
            } else {
                continue;
            }
        };
        let removed_embedded = !embedded.is_empty();
        if flatten {
            if !marks.is_empty() {
                append_layer(doc, id, marks)?;
            }
            if !removed_embedded {
                changed |= !marks.is_empty();
                continue;
            }
        } else {
            let payloads = marks.iter().map(serde_json::to_string).collect::<Result<Vec<_>, _>>()?;
            if !removed_embedded && payloads.is_empty() {
                // In-place bulk deletion must discard a local draft too. An atomic rewrite
                // gives the PDF a fresh file revision so those stale draft records cannot rebind.
                if snapshots.contains_key(&path) {
                    let (old_local, _, _) = data::read_page::<Vec<Mark>>(&path)?;
                    changed |= !old_local.is_empty();
                }
                continue;
            }
            if payloads.len() == embedded.len() {
                let old = embedded.iter().map(serde_json::to_string).collect::<Result<Vec<_>, _>>()?;
                if payloads == old {
                    continue;
                }
            }
            if !payloads.is_empty() {
                let page = PageGeometry::new(doc, id)?;
                for (mark, payload) in marks.iter().zip(payloads.iter()) {
                    let geometry = serde_json::from_str::<Geometry>(payload)?;
                    if payload.len() > MAX_MARK_JSON || !geometry.valid() {
                        return Err(tr!("Annotazioni non valide per il salvataggio nel PDF.",
                            "Annotations contain invalid geometry and can't be written to this PDF.").into());
                    }
                    foreign.push(geometry.to_annotation(doc, id, &page, mark, payload)?);
                }
            }
        }
        let page_dict = doc.get_dictionary_mut(id)?;
        if foreign.is_empty() {
            page_dict.remove(b"Annots");
        } else {
            page_dict.set("Annots", foreign);
        }
        removed.extend(owned);
        removed.extend(annots_id);
        changed = true;
    }
    // Remove only annotation objects that we replaced and that no longer have live references.
    // In particular, leave every foreign annotation, form widget and link untouched.
    if !removed.is_empty() {
        for reference in doc.traverse_objects(|_| {}) {
            removed.remove(&reference);
        }
        for reference in removed {
            doc.objects.remove(&reference);
        }
    }
    Ok(changed)
}


#[cfg(test)]
mod tests {
    use super::*;
    use pdfium_render::prelude::{PdfBitmapFormat, PdfRenderConfig};

    #[test]
    fn native_marks_round_trip_with_fidelity_and_leave_foreign_annotations_alone() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let original = scratch.0.join("sample.pdf");
        let copy = scratch.0.join("editable.pdf");
        let flat = scratch.0.join("flat.pdf");

        let mut doc = Document::with_version("1.3");
        let pages = doc.new_object_id();
        let contents = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let link = doc.add_object(dictionary! {
            "Subtype" => "Link", "Type" => "Annot",
            "Rect" => vec![12.into(), 25.into(), 48.into(), 65.into()],
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "A" => dictionary! { "S" => "URI", "URI" => text_string("https://example.test/") },
        });
        let annots = doc.add_object(vec![Object::Reference(link)]);
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => Object::Reference(pages),
            "Contents" => Object::Reference(contents), "Annots" => Object::Reference(annots),
        });
        doc.set_object(pages, dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 600.into()],
            "CropBox" => vec![10.into(), 20.into(), 290.into(), 580.into()], "Rotate" => 90,
        });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(pages) });
        doc.trailer.set("Root", Object::Reference(catalog));
        doc.save(&original).unwrap();
        let (source, _) = ScoreFile::open(&original).unwrap();
        let ink = serde_json::json!([
            {"kind":"stroke","style":{"color":15,"opacity":128,"width":0.012},"variable":true,
                "points":[{"x":0.2,"y":0.2,"pressure":0.3},{"x":0.5,"y":0.6,"pressure":0.9}]},
            {"kind":"shape","style":{"color":16711680,"opacity":90,"width":0.002},"staff":true,
                "bounds":{"x":0.18,"y":0.32,"w":0.25,"h":0.2}},
            {"kind":"shape","style":{"color":24000,"opacity":121,"width":0.0},"staff":false,
                "bounds":{"x":0.68,"y":0.52,"w":0.2,"h":0.27}}
        ]);
        let parsed: Vec<Mark> = serde_json::from_value(ink).unwrap();
        let path = store.page_path(&source, 0);
        let snapshots: Snapshots = [(path, Arc::new(parsed.clone()))].into_iter().collect();
        assert!(save_editable(&source, Some(&copy), &store, None, &snapshots).unwrap());
        source.open_checked().unwrap(); // Saving a copy must not replace the original.
        let (native, _) = ScoreFile::open(&copy).unwrap();
        let read = read_owned_named(&native).unwrap();
        assert_eq!(read[&0].len(), parsed.len());
        assert_eq!(
            read[&0].iter().map(|(_, m)| serde_json::to_string(m).unwrap()).collect::<Vec<_>>(),
            parsed.iter().map(|m| serde_json::to_string(m).unwrap()).collect::<Vec<_>>(),
        );

        let edited = Document::load(&copy).unwrap();
        assert_eq!(edited.version, "1.4");
        assert_eq!(edited.get_page_contents(page), vec![contents]);
        let records = annotation_array(&edited, page).unwrap().0;
        assert_eq!(records.len(), 4);
        assert_eq!(records[0].as_reference().unwrap(), link);
        assert!(edited.get_dictionary(link).unwrap().has(b"A"));
        for (record, subtype) in records[1..].iter().zip([b"Ink".as_slice(), b"Stamp", b"Square"]) {
            let item = resolve(&edited, record).unwrap().as_dict().unwrap();
            assert_eq!(item.get(b"Subtype").unwrap().as_name().unwrap(), subtype);
            let normal = item.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap();
            assert!(resolve(&edited, normal).unwrap().as_stream().is_ok());
        }

        // Exercise PDFium as another reader (without ScoreDraw's native-payload rehydration).
        let _pdfium = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
        let engine = crate::pdf::open_engine().unwrap();
        let rendered_doc = engine.load_pdf_from_file(&copy, None).unwrap();
        let rendered_page = rendered_doc.pages().get(0).unwrap();
        let render = || PdfRenderConfig::new().set_fixed_size(640, 320)
            .set_format(PdfBitmapFormat::BGRA);
        let with_annots = rendered_page.render_with_config(&render().render_annotations(true)).unwrap();
        let without_annots = rendered_page.render_with_config(&render().render_annotations(false)).unwrap();
        assert_ne!(with_annots.as_raw_bytes(), without_annots.as_raw_bytes());
        drop((with_annots, without_annots));
        drop(rendered_page);
        drop(rendered_doc);

        // A position edited elsewhere must stay a visible PDF annotation, not rehydrate
        // from stale private coordinates.
        let moved_pdf = scratch.0.join("moved.pdf");
        let mut moved = Document::load(&copy).unwrap();
        let moved_annotation = records[1].as_reference().unwrap();
        moved.get_dictionary_mut(moved_annotation).unwrap().set("Rect",
            vec![60.into(), 60.into(), 85.into(), 90.into()]);
        moved.save(&moved_pdf).unwrap();
        let (moved_source, _) = ScoreFile::open(&moved_pdf).unwrap();
        assert_eq!(read_owned_named(&moved_source).unwrap()[&0].len(), 2);

        let identical: Snapshots = [(store.page_path(&native, 0), Arc::new(parsed))]
            .into_iter().collect();
        assert!(!save_editable(&native, None, &store, None, &identical).unwrap());
        export(&native, &flat, &store, None, Some(&Snapshots::new())).unwrap();
        let baked = Document::load(&flat).unwrap();
        assert_eq!(annotation_array(&baked, page).unwrap().0.len(), 1);
        assert!(baked.get_page_contents(page).len() > 1);
        let cleared: Snapshots = [(store.page_path(&native, 0), Arc::new(Vec::new()))]
            .into_iter().collect();
        assert!(save_editable(&native, None, &store, None, &cleared).unwrap());
        let stripped = Document::load(&copy).unwrap();
        let after = annotation_array(&stripped, page).unwrap().0;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].as_reference().unwrap(), link);
        for record in &records[1..] {
            assert!(stripped.get_object(record.as_reference().unwrap()).is_err());
        }
    }

    #[test]
    fn deleted_original_can_be_reopened_and_saved_without_touching_its_replacement() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let original = scratch.0.join("score.pdf");
        let removed = scratch.0.join("removed.pdf");
        let recovered = scratch.0.join("recovered.pdf");
        let mut doc = Document::with_version("1.5");
        let pages = doc.new_object_id();
        let contents = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => Object::Reference(pages),
            "Contents" => Object::Reference(contents),
        });
        doc.set_object(pages, dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 600.into()],
        });
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => Object::Reference(pages) });
        doc.trailer.set("Root", Object::Reference(catalog));
        doc.save(&original).unwrap();
        let expected = std::fs::read(&original).unwrap();
        let held = data::RetainedPdf::open(&original).unwrap();

        // Move then unlink: even filesystems with Windows delete-pending semantics
        // can create a different file under the old path after the move.
        std::fs::rename(&original, &removed).unwrap();
        std::fs::remove_file(&removed).unwrap();
        assert!(!held.matches_path());
        assert!(super::super::save_retained_copy(&held, &original, &store, None).is_err());
        std::fs::write(&original, b"Replacement").unwrap();
        assert!(!held.matches_path());

        {
            let _pdfium = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
            let engine = crate::pdf::open_engine().unwrap();
            let reopened = crate::pdf::Score::open_retained(&engine, held.clone(), 0).unwrap();
            assert_eq!(reopened.count, 1);
            assert!(reopened.render_page(0, 100, 100).is_ok());
        }
        let clean_copy = scratch.0.join("clean.pdf");
        super::super::save_retained_copy(&held, &clean_copy, &store, None).unwrap();
        assert_eq!(std::fs::read(&clean_copy).unwrap(), expected);

        let marks: Vec<Mark> = serde_json::from_value(serde_json::json!([
            {"kind":"stroke","style":{"color":15,"opacity":128,"width":0.012},"variable":false,
              "points":[{"x":0.2,"y":0.2,"pressure":1.0},{"x":0.5,"y":0.6,"pressure":1.0}]}
        ])).unwrap();
        let draft = store.page_path(&held.source, 0);
        data::write_page(&draft, None, &marks).unwrap();
        super::super::save_retained_copy(&held, &recovered, &store, None).unwrap();
        assert!(super::super::save_retained_copy(&held, &recovered, &store, None).is_err());
        assert_eq!(std::fs::read(&original).unwrap(), b"Replacement");
        let (created, _) = ScoreFile::open(&recovered).unwrap();
        let embedded = read_owned_named(&created).unwrap();
        assert_eq!(serde_json::to_value(&embedded[&0][0].1).unwrap(), serde_json::to_value(&marks[0]).unwrap());
    }

    #[test]
    fn invalid_private_geometry_does_not_claim_foreign_annotations() {
        assert!(decode_owned_mark("external-123", "{}").is_none());
        assert!(decode_owned_mark("ScoreDraw-mark-123", "{}").is_none());
        let out_of_bounds = r#"{"kind":"stroke","style":{"color":0,"opacity":128,"width":0.01},
            "variable":true,"points":[{"x":99,"y":0.55,"pressure":0.3}]}"#;
        assert!(decode_owned_mark("ScoreDraw-mark-123", out_of_bounds).is_none());
    }
}
