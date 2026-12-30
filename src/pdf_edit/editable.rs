
use super::*;
use crate::data::Style;
#[path = "external.rs"]
mod external;
#[path = "appearance_proxy.rs"]
mod proxy;
pub(crate) use proxy::AppearanceEdit;

const NAME_PREFIX: &str = "ScoreDraw-mark-";
const MAX_MARK_JSON: usize = 16 * 1024 * 1024;
const MAX_POINTS: usize = 200_000;

/// The native annotation has an ordinary PDF appearance plus the original ScoreDraw geometry.
/// Reject malformed private data so the public PDF appearance stays available as a fallback.
fn decode_owned_mark(name: &str, payload: &str) -> Option<Mark> {
    if !name.starts_with(NAME_PREFIX) || payload.len() > MAX_MARK_JSON {
        return None;
    }
    let mut mark = serde_json::from_str::<Mark>(payload).ok()?;
    mark.forget_external();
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
        // CropBox clips display, but keep the complete stroke appearance for later moves.
        let rect = if matches!(self, Self::Stroke { .. }) { rect } else { page.clip(rect) };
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
    if dict.has(b"F") && resolve(doc, dict.get(b"F").ok()?)?.as_i64().ok()? & !4 != 0 { return None; }
    let name = dict.get(b"NM").ok()?;
    let name = decode_text_string(resolve(doc, name)?).ok()?;
    if !name.starts_with(NAME_PREFIX) || proxy::revised_form(doc, dict) {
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

#[cfg(test)]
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

pub(crate) struct EditablePage {
    pub(crate) count: usize,
    pub(crate) marks: Vec<(usize, Option<String>, Mark)>,
    pub(crate) proxies: Vec<(usize, Mark)>,
}

// Membership is derived from the verified PDF, never from draft-supplied IDs.
#[derive(Default)]
struct Relations {
    blocked: HashSet<ObjectId>,
    groups: HashMap<ObjectId, Vec<ObjectId>>,
}

impl Relations {
    fn members(&self, id: ObjectId) -> impl Iterator<Item = ObjectId> + '_ {
        std::iter::once(id).chain(self.groups.get(&id).into_iter().flat_map(|ids| ids[1..].iter().copied()))
    }
}

fn external_exclusions(doc: &Document) -> EditResult<Relations> {
    let mut relations = Relations::default();
    let mut pages = HashMap::new();
    let mut invalid_members = HashSet::new();
    for (_, page) in doc.get_pages() {
        for object in annotation_array(doc, page)?.0 {
            let (oid, value) = doc.dereference(&object)?;
            if let Some(id) = oid {
                if pages.insert(id, page).is_some() || object.as_reference().ok() != Some(id) {
                    invalid_members.insert(id);
                }
            }
            let Ok(dict) = value.as_dict() else { continue };
            if (dict.has(b"RT") && !dict.has(b"IRT")) || dict.has(b"GroupNesting") {
                relations.blocked.extend(oid);
            }
            for key in [b"IRT".as_slice(), b"Parent", b"Popup"] {
                let Ok(relation) = dict.get(key) else { continue };
                let (target, _) = doc.dereference(relation)?;
                relations.blocked.extend(oid);
                relations.blocked.extend(target);
                if key == b"IRT" && let (Some(child), Some(root)) = (oid, target)
                    && relation.as_reference().ok() == Some(root)
                    && dict.get(b"RT").and_then(Object::as_name).ok() == Some(b"Group")
                {
                    relations.groups.entry(root).or_insert_with(|| vec![root]).push(child);
                } else {
                    invalid_members.extend(oid);
                    invalid_members.extend(target);
                }
            }
        }
    }
    // A nested root, a cycle, a reply or a shared member invalidates the entire set.
    let roots: HashSet<_> = relations.groups.keys().copied().collect();
    relations.groups.retain(|root, members| {
        let Some(page) = pages.get(root) else { return false };
        members.len() <= 128 && members.iter().all(|id| {
            !invalid_members.contains(id) && pages.get(id) == Some(page)
        }) && members[1..].iter().all(|id| !roots.contains(id))
            && doc.get_dictionary(*root).is_ok_and(|d| !d.has(b"IRT") && !d.has(b"RT"))
    });
    relations.blocked.extend(invalid_members);
    Ok(relations)
}

fn external_marks(doc: &Document, objects: &[Object], id: ObjectId, excluded: &Relations) -> HashMap<ObjectId, Mark> {
    let Ok(page) = PageGeometry::new(doc, id) else { return HashMap::new(); };
    objects.iter().filter_map(|obj| {
        let oid = obj.as_reference().ok()?;
        if let Some(members) = excluded.groups.get(&oid) {
            return Some((oid, proxy::group(doc, members, id, &page)?));
        }
        if excluded.blocked.contains(&oid) { return None; }
        // Reject reference aliases; only direct, unique annotation dictionaries
        // can be safely changed in place. If /P exists, it must be this page.
        let dict = doc.objects.get(&oid)?.as_dict().ok()?;
        if dict.get(b"P").is_ok_and(|parent| parent.as_reference().ok() != Some(id)) { return None; }
        let equivalent = external::decode(doc, obj, &page);
        let mark = proxy::admit(doc, obj, &page).map(|p| p.keep_appearance_hit_geometry(equivalent.as_ref())).or(equivalent)?;
        Some((oid, mark))
    }).collect()
}


pub(crate) fn read_editable_from(input: impl std::io::Read) -> EditResult<HashMap<u32, EditablePage>> {
    let doc = Document::load_from(input)?;
    let excluded = external_exclusions(&doc).ok();
    let mut result = HashMap::new();
    for (page, id) in doc.get_pages() {
        let objects = annotation_array(&doc, id)?.0;
        if objects.is_empty() { continue; }
        let mut external = excluded.as_ref().map_or_else(HashMap::new, |excluded| external_marks(&doc, &objects, id, excluded));
        let mut proxies = Vec::new();
        let marks = objects.iter().enumerate().filter_map(|(index, obj)| {
            if let Some((name, mark)) = owned_mark(&doc, obj) {
                Some((index, Some(name), mark))
            } else {
                let mark = external.remove(&obj.as_reference().ok()?)?;
                if mark.appearance_info().is_some() { proxies.push((index, mark)); None }
                else { Some((index, None, mark)) }
            }
        }).collect::<Vec<_>>();
        if !marks.is_empty() || !proxies.is_empty() { result.insert(page - 1, EditablePage {count: objects.len(), marks, proxies}); }
    }
    Ok(result)
}



pub(crate) const MAX_APPEARANCE_PREVIEW_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn appearance_preview_from(mut input: impl std::io::Read, page: u32,
    edits: &[AppearanceEdit]) -> EditResult<Vec<u8>> {
    let mut buffer = Vec::new();
    use std::io::Read;
    (&mut input).take(MAX_APPEARANCE_PREVIEW_BYTES + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > MAX_APPEARANCE_PREVIEW_BYTES { return Err("PDF too large for appearance edit preview".into()); }
    let mut doc = Document::load_mem(&buffer)?;
    drop(buffer);
    let id = *doc.get_pages().get(&(page+1)).ok_or("Missing page")?;
    let geometry = PageGeometry::new(&doc, id)?;
    let records = annotation_array(&doc, id)?.0;
    let excluded = external_exclusions(&doc).ok();
    let excluded = excluded.ok_or("Cannot verify external annotation relationships")?;
    let known = external_marks(&doc, &records, id, &excluded);
    let mut unique = HashSet::new();
    if edits.iter().any(|edit| !unique.insert(edit.id) || !known.get(&edit.id).is_some_and(|mark| mark.appearance_info().is_some())) { return Err("Unverified external appearance edit".into()); }
    let removed: HashSet<_> = edits.iter().filter(|e| e.origin.is_none())
        .filter_map(|e| excluded.groups.get(&e.id)).flatten().copied().collect();
    let mut entries = Vec::with_capacity(records.len());
    for object in records {
        if object.as_reference().is_ok_and(|id| removed.contains(&id)) { continue; }
        if owned_mark(&doc, &object).is_some() { continue; }
        if let Ok(oid) = object.as_reference() && let Some(mark) = known.get(&oid) {
            if mark.appearance_info().is_none() {
                continue;
            }
            if let Some(edit) = edits.iter().find(|edit| edit.id == oid) {
                let Some(origin) = edit.origin else { continue; };
                proxy::translate(&mut doc, excluded.members(oid), &geometry, mark, origin)?;
            }
        }
        entries.push(object);
    }
    doc.get_dictionary_mut(id)?.set("Annots", entries);
    struct BoundedPreview(Vec<u8>);
    impl io::Write for BoundedPreview {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.0.len().saturating_add(data.len()) > MAX_APPEARANCE_PREVIEW_BYTES as usize {
                return Err(io::Error::other("PDF appearance preview exceeds its memory budget"));
            }
            self.0.write(data)
        }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    let mut output = BoundedPreview(Vec::new());
    doc.save_to(&mut output)?;
    Ok(output.0)
}



pub(super) fn write_pages(doc: &mut Document, source: &ScoreFile, store: &Store,
    snapshots: &Snapshots, flatten: bool) -> EditResult<bool> {
    let mut changed = false;
    let mut removed = HashSet::new();
    let mut excluded = None;
    for (page, id) in doc.get_pages() {
        let path = store.page_path(source, page - 1);
        let disk;
        let (old, annots_id) = annotation_array(doc, id)?;
        let mut embedded = Vec::new();
        let mut owned = HashSet::new();
        for object in &old {
            if let Some((_, mark)) = owned_mark(doc, object) {
                if let Ok(oid) = object.as_reference() {
                    owned.insert(oid);
                }
                if let Some(dict) = resolve(doc, object).and_then(|obj| obj.as_dict().ok())
                    && let Ok(ap) = dict.get(b"AP")
                {
                    if let Ok(oid) = ap.as_reference() { removed.insert(oid); }
                    if let Some(ap) = resolve(doc, ap).and_then(|obj| obj.as_dict().ok())
                        && let Ok(oid) = ap.get(b"N").and_then(Object::as_reference)
                    {
                        removed.insert(oid);
                    }
                }
                embedded.push(mark);
            }
        }
        let fallback;
        let draft = if let Some(draft) = snapshots.get(&path) {
            draft.as_ref()
        } else {
            let (value, revision) = checked_page_draft(&path, page)?;
            disk = value;
            if revision.is_some() {
                &disk
            } else if flatten {
                fallback = PageMarks::original(embedded.clone());
                &fallback
            } else {
                continue;
            }
        };
        let local: Vec<_> = draft.marks.iter().filter(|mark| mark.external_id().is_none()).cloned().collect();
        let payloads = local.iter().map(serde_json::to_string).collect::<Result<Vec<_>, _>>()?;
        let native_payloads = embedded.iter().map(serde_json::to_string).collect::<Result<Vec<_>, _>>()?;
        let replace_local = if flatten { !embedded.is_empty() || !local.is_empty() } else { payloads != native_payloads };
        let mut external = if draft.admitted.is_empty() { HashMap::new() } else {
            if excluded.is_none() { excluded = Some(external_exclusions(doc)?); }
            external_marks(doc, &old, id, excluded.as_ref().unwrap())
        };
        if draft.admitted.iter().any(|id| !external.contains_key(id)) { return Err("External annotation identity cannot be verified in the original PDF".into()); }
        let mut edits = HashMap::new();
        for mark in &draft.marks {
            if let Some(oid) = mark.external_id() && draft.admitted.contains(&oid) && !draft.deleted.contains(&oid) {
                if edits.insert(oid, mark).is_some() { return Err("Duplicate external annotation identity in draft".into()); }
            }
        }
        let removed_group: HashSet<_> = draft.deleted.iter()
            .filter_map(|id| excluded.as_ref()?.groups.get(id)).flatten().copied().collect();
        let mut annotations = Vec::with_capacity(old.len() + local.len());
        let mut page_changed = replace_local;
        let flattened = if flatten { local.clone() } else { Vec::new() };
        for object in old {
            if object.as_reference().is_ok_and(|id| removed_group.contains(&id)) {
                page_changed = true;
                continue;
            }
            if replace_local && owned_mark(doc, &object).is_some() { continue; }
            if let Ok(oid) = object.as_reference()
                && draft.admitted.contains(&oid)
                && let Some(original) = external.remove(&oid)
            {
                if draft.deleted.contains(&oid) {
                    page_changed = true;
                    continue;
                }
                if let Some(edit) = edits.remove(&oid)
                    && serde_json::to_string(&original)? != serde_json::to_string(edit)?
                {
                    if let Some((kind, _)) = original.appearance_info() {
                        let (edited_kind, origin) = edit.appearance_info().ok_or("Invalid PDF appearance edit")?;
                        if kind != edited_kind { return Err("External appearance subtype changed in draft".into()); }
                        let geometry = PageGeometry::new(doc, id)?;
                        proxy::translate(doc, excluded.as_ref().unwrap().members(oid), &geometry, &original, origin)?;
                        annotations.push(object);
                        page_changed = true;
                        continue;
                    }
                    // A simple foreign stroke is only deleted as a whole; changing its
                    // drawing geometry is not a supported operation. A default square
                    // can move/resize while retaining the external dictionary and identity.
                    let geometry = PageGeometry::new(doc, id)?;
                    external::resize_rectangle(doc, oid, &geometry, &original, edit)?;
                    annotations.push(object);
                    page_changed = true;
                    continue;
                }
            }
            annotations.push(object);
        }
        if flatten && !flattened.is_empty() { append_layer(doc, id, &flattened)?; }
        if !flatten && replace_local {
            for mark in &local { annotations.push(write_mark(doc, id, mark)?); }
        }
        if !page_changed {
            if snapshots.contains_key(&path) && draft.marks.is_empty() {
                let (old_local, _) = checked_page_draft(&path, page)?;
                changed |= !old_local.marks.is_empty();
            }
            continue;
        }
        let page_dict = doc.get_dictionary_mut(id)?;
        if annotations.is_empty() { page_dict.remove(b"Annots"); }
        else { page_dict.set("Annots", annotations); }
        if replace_local { removed.extend(owned); }
        removed.extend(annots_id);
        changed = true;
    }
    // Only prune our own annotations/appearance streams and obsolete Annots arrays.
    // External objects, even removed entries, are deliberately never rewritten or pruned.
    if !removed.is_empty() {
        for reference in doc.traverse_objects(|_| {}) { removed.remove(&reference); }
        for reference in removed { doc.objects.remove(&reference); }
    }
    Ok(changed)
}

fn write_mark(doc: &mut Document, id: ObjectId, mark: &Mark) -> EditResult<Object> {
    let payload = serde_json::to_string(mark)?;
    let geometry = serde_json::from_str::<Geometry>(&payload)?;
    if payload.len() > MAX_MARK_JSON || !geometry.valid() {
        return Err(tr!("Annotazioni non valide per il salvataggio nel PDF.",
            "Annotations contain invalid geometry and can't be written to this PDF.").into());
    }
    let page = PageGeometry::new(doc, id)?;
    geometry.to_annotation(doc, id, &page, mark, &payload)
}


#[cfg(test)]
mod tests {
    use super::*;
    use pdfium_render::prelude::{PdfBitmapFormat, PdfRenderConfig};

    fn ink_group() -> (Document, ObjectId, ObjectId, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let parent = doc.new_object_id();
        let ap = doc.add_object(Stream::new(dictionary! {
            "Subtype"=>"Form", "BBox"=>vec![0.into(),0.into(),20.into(),20.into()],
        }, b"q 0 0 m 20 20 l S Q".to_vec()));
        let mut stroke = |x: i64| doc.add_object(dictionary! {
            "Type"=>"Annot", "Subtype"=>"Ink", "F"=>4,
            "Rect"=>vec![x.into(),10.into(),(x+20).into(),30.into()],
            "InkList"=>vec![Object::Array(vec![x.into(),10.into(),(x+20).into(),30.into()])],
            "AP"=>dictionary! {"N"=>Object::Reference(ap)}
        });
        let root = stroke(10);
        let child = stroke(60);
        let member = doc.get_dictionary_mut(child).unwrap();
        member.set("IRT", Object::Reference(root));
        member.set("RT", "Group");
        let page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>Object::Reference(parent),
            "Annots"=>vec![Object::Reference(child),Object::Reference(root)]});
        doc.set_object(parent,dictionary! {"Type"=>"Pages","Count"=>1,
            "Kids"=>vec![Object::Reference(page)],
            "MediaBox"=>vec![0.into(),0.into(),100.into(),100.into()]});
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>Object::Reference(parent)});
        doc.trailer.set("Root",Object::Reference(catalog));
        (doc, page, root, child)
    }

    #[test]
    fn child_first_group_moves_and_deletes_as_one_or_not_at_all() {
        let (mut doc, page, root, child) = ink_group();
        let relations = external_exclusions(&doc).unwrap();
        let objects = annotation_array(&doc, page).unwrap().0;
        let known = external_marks(&doc, &objects, page, &relations);
        assert_eq!(known.len(), 1);
        let mark = &known[&root];
        let geometry = PageGeometry::new(&doc, page).unwrap();
        let (_, [x,y]) = mark.appearance_info().unwrap();
        let before = doc.get_dictionary(root).unwrap().clone();
        assert!(proxy::translate(&mut doc, relations.members(root), &geometry, mark, [x+0.3,y]).is_err());
        assert_eq!(doc.get_dictionary(root).unwrap(), &before);
        let mut input = Vec::new();
        doc.save_to(&mut input).unwrap();
        let preview = |id, origin| appearance_preview_from(input.as_slice(), 0, &[AppearanceEdit {id, origin}]);
        assert!(preview(child, None).is_err());
        let moved = Document::load_mem(&preview(root, Some([x+0.1,y])).unwrap()).unwrap();
        assert_eq!(annotation_array(&moved, page).unwrap().0, objects);
        for (id, left) in [(root, 20.0), (child, 70.0)] {
            let d = moved.get_dictionary(id).unwrap();
            let rect = d.get(b"Rect").unwrap().as_array().unwrap();
            assert!((rect[0].as_float().unwrap()-left).abs() < 0.001);
            assert_eq!(d.get(b"AP").unwrap(), doc.get_dictionary(id).unwrap().get(b"AP").unwrap());
        }
        let deleted = Document::load_mem(&preview(root, None).unwrap()).unwrap();
        assert!(annotation_array(&deleted, page).unwrap().0.is_empty());
    }

    #[test]
    fn malformed_or_ambiguous_groups_stay_read_only() {
        for case in 0..12 {
            let (mut doc, page, root, child) = ink_group();
            match case {
                0 => { doc.get_dictionary_mut(child).unwrap().remove(b"RT"); }
                1 => doc.get_dictionary_mut(child).unwrap().set("RT", "R"),
                2 => doc.get_dictionary_mut(child).unwrap().set("F", 128),
                3 => { doc.get_dictionary_mut(root).unwrap().remove(b"AP"); }
                4 => doc.get_dictionary_mut(root).unwrap().set("Popup", Object::Reference(child)),
                5 => doc.get_dictionary_mut(child).unwrap().set("P", Object::Reference(root)),
                6 => doc.get_dictionary_mut(page).unwrap().set("Annots", vec![
                    Object::Reference(root),Object::Reference(child),Object::Reference(child)]),
                7 => {
                    let d = doc.get_dictionary_mut(root).unwrap();
                    d.set("IRT",Object::Reference(child));
                    d.set("RT","Group");
                }
                8 => doc.get_dictionary_mut(root).unwrap().set("GroupNesting", vec![text_string("Group")]),
                9 => doc.get_dictionary_mut(child).unwrap().set("Subtype","Text"),
                10 => {
                    let parent = doc.get_dictionary(page).unwrap().get(b"Parent").unwrap().as_reference().unwrap();
                    let other = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>Object::Reference(parent),
                        "Annots"=>vec![Object::Reference(child)]});
                    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(root)]);
                    let pages = doc.get_dictionary_mut(parent).unwrap();
                    pages.set("Count", 2);
                    pages.set("Kids", vec![Object::Reference(page), Object::Reference(other)]);
                }
                _ => {
                    let reply = doc.add_object(dictionary! {"Subtype"=>"Text","IRT"=>Object::Reference(child)});
                    doc.get_dictionary_mut(page).unwrap().set("Annots", vec![Object::Reference(root),
                        Object::Reference(child),Object::Reference(reply)]);
                }
            }
            let relations = external_exclusions(&doc).unwrap();
            let objects = annotation_array(&doc, page).unwrap().0;
            assert!(external_marks(&doc, &objects, page, &relations).is_empty(), "case {case}");
        }
    }

    #[test]
    fn shared_or_cross_page_linked_foreign_annotations_are_not_admitted() {
        let mut doc = Document::with_version("1.7");
        let parent = doc.new_object_id();
        let ink = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Ink","F"=>4,
            "Rect"=>vec![10.into(),10.into(),90.into(),90.into()],"C"=>vec![1.into(),0.into(),0.into()],
            "BS"=>dictionary! {"S"=>"S","W"=>2},
            "InkList"=>vec![Object::Array(vec![20.into(),20.into(),80.into(),80.into()])]});
        let replied_to = doc.add_object(doc.get_dictionary(ink).unwrap().clone());
        let reply = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Text","IRT"=>Object::Reference(replied_to)});
        let page1 = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>Object::Reference(parent),
            "Annots"=>vec![Object::Reference(ink),Object::Reference(replied_to)]});
        let page2 = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>Object::Reference(parent),
            "Annots"=>vec![Object::Reference(ink),Object::Reference(reply)]});
        doc.set_object(parent,dictionary! {"Type"=>"Pages","Count"=>2,
            "Kids"=>vec![Object::Reference(page1),Object::Reference(page2)],
            "MediaBox"=>vec![0.into(),0.into(),100.into(),100.into()]});
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>Object::Reference(parent)});
        doc.trailer.set("Root",Object::Reference(catalog));
        let excluded = external_exclusions(&doc).unwrap();
        assert!(excluded.blocked.contains(&ink));
        assert!(excluded.blocked.contains(&replied_to));
        assert!(excluded.blocked.contains(&reply));
        assert!(external_marks(&doc,&annotation_array(&doc,page1).unwrap().0,page1,&excluded).is_empty());
        assert!(external_marks(&doc,&annotation_array(&doc,page2).unwrap().0,page2,&excluded).is_empty());
    }


    #[test]
    fn external_default_and_local_appearance_round_trip_with_explicit_tombstone() {
        let scratch = data::Scratch::new();
        let store = Store::at(scratch.0.join("state"));
        let original = scratch.0.join("foreign.pdf");
        let unchanged = scratch.0.join("unchanged.pdf");
        let edited = scratch.0.join("edited.pdf");
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let catalog = doc.add_object(dictionary! {"Type"=>"Catalog", "Pages"=>Object::Reference(pages)});
        let ap = doc.add_object(Stream::new(dictionary! {
            "Subtype"=>"Form", "BBox"=>vec![0.into(),0.into(),100.into(),100.into()],
        }, b"q 0.2 0.4 0.6 rg 0 0 100 100 re f Q".to_vec()));
        let square = doc.add_object(dictionary! {"Type"=>"Annot", "Subtype"=>"Square", "F"=>4,
            "Rect"=>vec![30.into(),40.into(),90.into(),75.into()],
            "IC"=>vec![0.2.into(),0.4.into(),0.6.into()], "BS"=>dictionary! {"S"=>"S","W"=>0},
            "AP"=>dictionary! {"N"=>Object::Reference(ap)}, "Contents"=>text_string("external metadata")});
        let ink = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Ink","F"=>4,
            "Rect"=>vec![110.into(),120.into(),210.into(),185.into()], "C"=>vec![1.into(),0.into(),0.into()], "CA"=>0.5,
            "BS"=>dictionary! {"S"=>"S","W"=>4},
            "InkList"=>vec![Object::Array(vec![120.into(),130.into(),195.into(),175.into()])]});
        let mut bad_ap = doc.get_dictionary(square).unwrap().clone();
        bad_ap.set("Rect", vec![95.into(),40.into(),110.into(),75.into()]);
        bad_ap.set("IC", vec![1.into(),0.into(),0.into()]);
        let bad_ap = doc.add_object(bad_ap);
        let mut locked = doc.get_dictionary(ink).unwrap().clone();
        locked.set("F", 128);
        let locked = doc.add_object(locked);
        let highlight = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Highlight",
            "Rect"=>vec![21.into(),31.into(),65.into(),40.into()]});
        let annots = [square,ink,bad_ap,locked,highlight].into_iter().map(Object::Reference).collect::<Vec<_>>();
        let page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>Object::Reference(pages), "Annots"=>annots,
            "CropBox"=>vec![20.into(),30.into(),260.into(),230.into()],"Rotate"=>90});
        doc.set_object(pages,dictionary! {"Type"=>"Pages","Count"=>1,"Kids"=>vec![Object::Reference(page)],
            "MediaBox"=>vec![0.into(),0.into(),300.into(),270.into()]});
        doc.trailer.set("Root", Object::Reference(catalog));
        doc.save(&original).unwrap();
        let (source, _) = ScoreFile::open(&original).unwrap();
        let loaded = read_editable_from(source.open_checked().unwrap()).unwrap();
        let plan = &loaded[&0];
        let marks = &plan.marks;
        assert_eq!(marks.iter().map(|(_,_,m)| m.external_id()).collect::<Vec<_>>(), vec![Some(ink)]);
        assert_eq!(marks[0].2.opacity(), 128);
        assert_eq!(plan.proxies.iter().filter_map(|(_,m)| m.external_id()).collect::<Vec<_>>(), vec![square,bad_ap]);
        let coords = serde_json::to_value(&marks[0].2).unwrap();
        let expected = PageGeometry::new(&doc,page).unwrap().unproject(120.0,130.0).unwrap();
        assert!((coords["points"][0]["x"].as_f64().unwrap() - f64::from(expected[0])).abs() < 1e-6);
        assert!((coords["points"][0]["y"].as_f64().unwrap() - f64::from(expected[1])).abs() < 1e-6);
        {
            let _guard = crate::pdf::TEST_ENGINE_LOCK.lock().unwrap();
            let engine = crate::pdf::open_engine().unwrap();
            let score = crate::pdf::Score::open(&engine, &original, 0).unwrap();
            let base = score.render_page(0, 360, 460).unwrap();
            let (after, imported) = score.render_editable(0, 360, 460).unwrap();
            let imported = imported.unwrap();
            assert_eq!(imported.iter().filter(|mark| mark.appearance_info().is_none())
                .filter_map(Mark::external_id).collect::<Vec<_>>(), vec![ink]);
            assert!(imported.iter().any(|mark| mark.external_id() == Some(bad_ap) && mark.appearance_info().is_some()));
            assert_ne!(base.pixels, after.pixels);
            let (_, repeated) = score.render_editable(0, 360, 460).unwrap();
            assert!(Arc::ptr_eq(&imported, &repeated.unwrap()));
        }
        let mut draft = PageMarks::original(plan.proxies.iter().map(|(_,m)| m.clone())
            .chain(marks.iter().map(|(_,_,m)| m.clone())).collect());
        draft.admitted.extend([square,ink]);
        let path = store.page_path(&source,0);
        let unchanged_snap = [(path.clone(), Arc::new(draft.clone()))].into_iter().collect();
        assert!(!save_editable(&source,Some(&unchanged),&store,None,&unchanged_snap).unwrap());
        assert_eq!(std::fs::read(&original).unwrap(),std::fs::read(&unchanged).unwrap());
        // Absence alone is not consent, including in an old/partially migrated draft.
        draft.marks.retain(|mark| mark.external_id() != Some(ink));
        let omitted = [(path.clone(), Arc::new(draft.clone()))].into_iter().collect();
        assert!(!save_editable(&source,Some(&edited),&store,None,&omitted).unwrap());
        draft.deleted.insert(ink);
        let mut changed = serde_json::to_value(&draft.marks[0]).unwrap();
        changed["bounds"]["x"] = 0.30.into();
        draft.marks[0] = serde_json::from_value(changed).unwrap();
        let changed_snap = [(path, Arc::new(draft))].into_iter().collect();
        assert!(save_editable(&source,Some(&edited),&store,None,&changed_snap).unwrap());
        let saved = Document::load(&edited).unwrap();
        let objects = annotation_array(&saved,page).unwrap().0;
        assert_eq!(objects.len(),4);
        assert_eq!(objects[0],Object::Reference(square));
        assert_eq!(saved.get_dictionary(square).unwrap().get(b"AP").unwrap(),
            doc.get_dictionary(square).unwrap().get(b"AP").unwrap());
        assert_eq!(objects[1..], [Object::Reference(bad_ap), Object::Reference(locked), Object::Reference(highlight)]);
        for id in [ap,bad_ap,locked,highlight] {
            assert_eq!(saved.get_object(id).unwrap(),doc.get_object(id).unwrap());
        }
    }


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
        let snapshots: Snapshots = [(path, Arc::new(PageMarks::original(parsed.clone())))].into_iter().collect();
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

        let identical: Snapshots = [(store.page_path(&native, 0), Arc::new(PageMarks::original(parsed)))]
            .into_iter().collect();
        assert!(!save_editable(&native, None, &store, None, &identical).unwrap());
        export(&native, &flat, &store, None, Some(&Snapshots::new())).unwrap();
        let baked = Document::load(&flat).unwrap();
        assert_eq!(annotation_array(&baked, page).unwrap().0.len(), 1);
        assert!(baked.get_page_contents(page).len() > 1);
        let cleared: Snapshots = [(store.page_path(&native, 0), Arc::new(PageMarks::original(Vec::new())))]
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
