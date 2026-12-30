// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::ink::AppearanceKind;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AppearanceEdit {
    pub(crate) id: ObjectId,
    /// New displayed top-left in normalized coordinates, or None for deletion.
    pub(crate) origin: Option<[f32; 2]>,
}

pub(super) fn admit(doc: &Document, object: &Object, page: &PageGeometry) -> Option<Mark> {
    let dict = resolve(doc, object)?.as_dict().ok()?;
    if dict.has(b"IRT") || dict.has(b"RT") || dict.has(b"GroupNesting") { return None; }
    if dict.has(b"SDMark") || dict.has(b"SDRect") {
        return returned_mark(doc, object, dict, page);
    }
    let (mark, transform) = appearance(doc, object, page)?;
    transform.is_none().then_some(mark)
}

// Native ScoreDraw forms omit Matrix and do not stamp M. Keep an externally
// revised appearance authoritative even if a later move restores the old Rect.
pub(super) fn revised_form(doc: &Document, dict: &Dictionary) -> bool {
    dict.has(b"M") && external::entry(doc, dict, b"AP").and_then(|ap| ap.as_dict().ok())
        .and_then(|ap| external::entry(doc, ap, b"N")).and_then(|n| n.as_stream().ok())
        .is_some_and(|form| form.dict.has(b"Matrix"))
}

fn returned_mark(doc: &Document, object: &Object, dict: &Dictionary, page: &PageGeometry) -> Option<Mark> {
    let id = object.as_reference().ok()?;
    if !revised_form(doc, dict) || !dict.has(b"SDMark") || !dict.has(b"P")
        || dict.get(b"Type").ok()?.as_name().ok()? != b"Annot"
        || decode_text_string(dict.get(b"T").ok()?).ok()? != "ScoreDraw"
        || decode_text_string(dict.get(b"NM").ok()?).ok()? != format!("{NAME_PREFIX}{}", id.0)
        || !decode_text_string(dict.get(b"M").ok()?).ok()?.starts_with("D:")
    { return None; }
    // Never deserialize SDMark. Only admit translations of the original footprint.
    let old = external::values::<4>(external::entry(doc, dict, b"SDRect")?)?;
    let rect = external::values::<4>(external::entry(doc, dict, b"Rect")?)?;
    RigidTransform::checked(IDENTITY, 0., old, rect)?;
    let (mark, transform) = appearance(doc, object, page)?;
    if transform.is_some_and(|t| t.matrix[..4] != IDENTITY[..4]) { return None; }
    match mark.appearance_info()?.0 {
        AppearanceKind::Ink => {
            if dict.has(b"IC") { return None; }
            for path in ink_paths(doc, dict)? {
                if path.len() < 4 || path.chunks_exact(2).any(|p|
                    !(rect[0]..=rect[2]).contains(&p[0]) || !(rect[1]..=rect[3]).contains(&p[1])
                ) { return None; }
            }
        }
        AppearanceKind::Square if !dict.has(b"InkList") && !dict.has(b"RD") => {}
        _ => return None,
    }
    Some(mark)
}

const IDENTITY: [f32; 6] = [1., 0., 0., 1., 0., 0.];

struct RigidTransform {
    matrix: [f32; 6],
    offset: [f32; 2],
}

impl RigidTransform {
    fn matches(&self, other: &Self) -> bool {
        self.matrix.iter().zip(other.matrix).enumerate().all(|(i, (a, b))|
            (*a - b).abs() <= if i < 4 { 0.00001 } else { 0.01 })
            && self.offset.iter().zip(other.offset).all(|(a, b)| (*a - b).abs() <= 0.01)
    }

    fn checked(matrix: [f32; 6], degrees: f32, bbox: [f32; 4], rect: [f32; 4]) -> Option<Self> {
        if !degrees.is_finite() || degrees.abs() > 360.0
            || matrix.iter().chain(&bbox).chain(&rect).any(|v| !v.is_finite() || v.abs() > 32768.0)
        { return None; }
        let [a,b,c,d,tx,ty] = matrix;
        // Drawboard records clockwise degrees. Only accept unit rotations,
        // never reflections, shear or scaling hidden in an appearance.
        let (sin, cos) = (-degrees).to_radians().sin_cos();
        if [a-cos,b-sin,c+sin,d-cos].iter().any(|v| v.abs() > 0.00001) { return None; }
        let [l,t,r,u] = bbox;
        if l >= r || t >= u { return None; }
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for (x,y) in [(l,t),(l,u),(r,t),(r,u)] {
            let point = [a*x+c*y+tx, b*x+d*y+ty];
            for i in 0..2 {
                min[i] = min[i].min(point[i]);
                max[i] = max[i].max(point[i]);
            }
        }
        // PDF maps the transformed form to Rect. A previous ScoreDraw move
        // changes its location, but must not introduce any rescaling.
        for i in 0..2 {
            let extent = max[i] - min[i];
            let size = rect[i+2] - rect[i];
            if size <= 0.0 || extent <= 0.0 || (extent-size).abs() > 0.01_f32.min(size*0.001) {
                return None;
            }
        }
        Some(Self { matrix, offset: [rect[0]-min[0], rect[1]-min[1]] })
    }
}

fn appearance(doc: &Document, object: &Object, page: &PageGeometry) -> Option<(Mark, Option<RigidTransform>)> {
    let oid = object.as_reference().ok()?;
    let dict = resolve(doc, object)?.as_dict().ok()?;
    if [b"AS".as_slice(), b"AA", b"A", b"Popup", b"OC", b"StructParent",
        b"QuadPoints"].iter().any(|key| dict.has(key)) { return None; }
    let kind = match external::entry(doc, dict, b"Subtype")?.as_name().ok()? {
        b"Ink" => AppearanceKind::Ink,
        b"Square" => AppearanceKind::Square,
        _ => return None,
    };
    let flags = if dict.has(b"F") { external::entry(doc, dict, b"F")?.as_i64().ok()? } else { 0 };
    if flags & !4 != 0 { return None; }
    let degrees = if dict.has(b"Rotation") {
        external::number(external::entry(doc, dict, b"Rotation")?)?
    } else { 0.0 };
    let ap = external::entry(doc, dict, b"AP")?.as_dict().ok()?;
    if ap.has(b"D") || ap.has(b"R") { return None; }
    let form = external::entry(doc, ap, b"N")?.as_stream().ok()?;
    if form.dict.get(b"Subtype").ok()?.as_name().ok()? != b"Form" || form.dict.has(b"OC") { return None; }
    let [a,b,c,d] = external::values::<4>(external::entry(doc, &form.dict, b"BBox")?)?;
    if a >= c || b >= d { return None; }
    let matrix = if form.dict.has(b"Matrix") {
        external::values::<6>(external::entry(doc, &form.dict, b"Matrix")?)?
    } else { IDENTITY };
    let rect = external::values::<4>(external::entry(doc, dict, b"Rect")?)?;
    let transform = if matrix == IDENTITY {
        if degrees != 0.0 { return None; }
        if dict.has(b"SDMark") {
            RigidTransform::checked(matrix, degrees, [a,b,c,d], rect)?;
        }
        None
    } else {
        Some(RigidTransform::checked(matrix, degrees, [a,b,c,d], rect)?)
    };
    // Proxy uses the untouched appearance, including blend modes and separate alpha.
    // Restrict selection to bounded path-based Forms; do not activate annotations/rich media.
    let content = external::appearance_content(form)?;
    let operations = lopdf::content::Content::decode(&content).ok()?.operations;
    if operations.is_empty() || operations.iter().any(|op| !matches!(op.operator.as_str(),
        "q"|"Q"|"cm"|"m"|"l"|"c"|"v"|"y"|"h"|"re"|"S"|"s"|"f"|"f*"|"B"|"B*"|"b"|"b*"|"n"|
        "W"|"W*"|"w"|"J"|"j"|"M"|"d"|"gs"|"RG"|"rg"|"G"|"g"|"K"|"k")) { return None; }
    if matches!(kind, AppearanceKind::Ink) { ink_paths(doc, dict)?; }
    let [x0,y0,x1,y1] = rect;
    if x0 >= x1 || y0 >= y1 { return None; }
    Some((Mark::appearance(oid, kind, page.unproject(x0,y0)?, page.unproject(x1,y1)?), transform))
}

pub(super) fn group(doc: &Document, members: &[ObjectId], page_id: ObjectId, page: &PageGeometry) -> Option<Mark> {
    let root = *members.first()?;
    let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    let mut names = HashSet::new();
    let mut transform: Option<RigidTransform> = None;
    for &id in members {
        let dict = doc.objects.get(&id)?.as_dict().ok()?;
        if dict.get(b"Type").is_ok_and(|t| t.as_name().ok() != Some(b"Annot"))
            || dict.get(b"P").is_ok_and(|p| p.as_reference().ok() != Some(page_id))
            || dict.has(b"SDRect") || dict.has(b"SDMark")
            || dict.has(b"Parent") || (id != root && dict.has(b"GroupNesting"))
            || dict.get(b"Subtype").ok()?.as_name().ok()? != b"Ink" { return None; }
        let (_, current) = appearance(doc, &Object::Reference(id), page)?;
        if id == root {
            transform = current;
        } else {
            match (&transform, &current) {
                (None, None) => {}
                (Some(first), Some(next)) if first.matches(next) => {}
                _ => return None,
            }
        }
        let [a,b,c,d] = external::values::<4>(external::entry(doc, dict, b"Rect")?)?;
        for path in ink_paths(doc, dict)? {
            if path.len() < 4 || path.chunks_exact(2).any(|p| !(a..=c).contains(&p[0]) || !(b..=d).contains(&p[1])) {
                return None;
            }
        }
        bounds = [bounds[0].min(a),bounds[1].min(b),bounds[2].max(c),bounds[3].max(d)];
        if let Ok(name) = dict.get(b"NM") {
            if !names.insert(decode_text_string(name).ok()?) { return None; }
        }
    }
    // Drawboard may record a second membership list. Reject nested or inconsistent lists.
    if let Ok(list) = doc.get_dictionary(root).ok()?.get(b"GroupNesting") {
        let list = list.as_array().ok()?;
        if list.len() != members.len() + 1 || decode_text_string(list.first()?).ok()? != "Group" { return None; }
        for item in &list[1..] {
            if !names.remove(std::str::from_utf8(item.as_name().ok()?).ok()?) { return None; }
        }
    }
    let [a,b,c,d] = bounds;
    Some(Mark::appearance(root, AppearanceKind::InkGroup, page.unproject(a,b)?, page.unproject(c,d)?))
}

fn ink_paths(doc: &Document, dict: &Dictionary) -> Option<Vec<Vec<f32>>> {
    let arrays = external::entry(doc, dict, b"InkList")?.as_array().ok()?;
    if arrays.is_empty() || arrays.len() > 128 { return None; }
    let mut budget = 2 * MAX_POINTS;
    arrays.iter().map(|array| {
        let coords = resolve(doc, array)?.as_array().ok()?;
        if coords.len() < 2 || coords.len()%2 != 0 || coords.len() > budget { return None; }
        budget -= coords.len();
        coords.iter().map(external::number).collect()
    }).collect()
}

pub(super) fn translate(doc: &mut Document, members: impl Iterator<Item = ObjectId>, page: &PageGeometry, before: &Mark,
    after: [f32; 2]) -> EditResult<()> {
    let (_, original) = before.appearance_info().ok_or("Not a PDF appearance annotation")?;
    let [x,y] = page.project(original[0], original[1]);
    let [u,v] = page.project(after[0], after[1]);
    let dx = u-x;
    let dy = v-y;
    if !dx.is_finite() || !dy.is_finite() { return Err("Invalid annotation translation".into()); }
    // Validate every member before replacing even one dictionary.
    let updates = members.map(|id| translated(doc, id, page, dx, dy).map(|d| (id, d)))
        .collect::<EditResult<Vec<_>>>()?;
    for (id, dict) in updates { doc.set_object(id, dict); }
    Ok(())
}

fn translated(doc: &Document, id: ObjectId, page: &PageGeometry, dx: f32, dy: f32) -> EditResult<Dictionary> {
    let mut dict = doc.get_dictionary(id)?.clone();
    let [a,b,c,d] = external::values::<4>(external::entry(doc, &dict, b"Rect").ok_or("Missing Rect")?)
        .ok_or("Invalid Rect")?;
    let rect = [a+dx,b+dy,c+dx,d+dy];
    if page.unproject(rect[0],rect[1]).is_none() || page.unproject(rect[2],rect[3]).is_none() {
        return Err("Translated annotation falls outside the visible PDF page".into());
    }
    dict.set("Rect", rect.into_iter().map(Object::Real).collect::<Vec<_>>());
    if external::entry(doc, &dict, b"Subtype").and_then(|v| v.as_name().ok()).is_some_and(|v| v == b"Ink") {
        let paths = ink_paths(doc, &dict).ok_or("Invalid InkList")?;
        dict.set("InkList", paths.into_iter().map(|p| Object::Array(p.into_iter().enumerate()
            .map(|(i, v)| Object::Real(v + if i % 2 == 0 { dx } else { dy })).collect())).collect::<Vec<_>>());
    }
    Ok(dict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rigid_group_accepts_moves_and_clockwise_rotation_without_rescaling() {
        let bbox = [1., 2., 11., 22.];
        let translation = [1., 0., 0., 1., 5., -2.];
        let rect = [6., 0., 16., 20.];
        let first = RigidTransform::checked(translation, 0., bbox, rect).unwrap();
        assert!(first.matches(&RigidTransform::checked(translation, 0., bbox,
            [6.002, 0., 16., 20.]).unwrap()));
        let rotated = [0., -1., 1., 0., 0., 20.];
        let moved = RigidTransform::checked(rotated, 90., bbox, [7., 9., 27., 19.]).unwrap();
        assert!(!first.matches(&moved));
        assert!(!moved.matches(&RigidTransform::checked(rotated, 90., bbox,
            [8., 9., 28., 19.]).unwrap()));
    }

    #[test]
    fn rigid_group_rejects_bad_matrix_angle_and_bounds() {
        let bbox = [0., 0., 20., 20.];
        for matrix in [[0.;6], [-1.,0.,0.,1.,0.,0.], [1.,0.1,0.,1.,0.,0.],
            [2.,0.,0.,2.,0.,0.], [1.,0.,0.,1.,1e8,0.], [1.,0.,0.,1.,f32::NAN,0.]] {
            assert!(RigidTransform::checked(matrix, 0., bbox, bbox).is_none());
        }
        for angle in [90., f32::INFINITY, f32::NAN, 720.] {
            assert!(RigidTransform::checked(IDENTITY, angle, bbox, bbox).is_none());
        }
        for bad in [[0.;4], [1.,2.,0.,2.], [0.,0.,21.,20.], [0.,0.,20.,f32::INFINITY]] {
            assert!(RigidTransform::checked(IDENTITY, 0., bad, bbox).is_none());
            assert!(RigidTransform::checked(IDENTITY, 0., bbox, bad).is_none());
        }
    }
}
