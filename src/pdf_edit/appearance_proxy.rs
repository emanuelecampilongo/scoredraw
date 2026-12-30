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
    let oid = object.as_reference().ok()?;
    let dict = resolve(doc, object)?.as_dict().ok()?;
    if [b"AS".as_slice(), b"AA", b"A", b"Popup", b"IRT", b"RT", b"OC", b"StructParent",
        b"SDRect", b"SDMark", b"QuadPoints"].iter().any(|key| dict.has(key)) { return None; }
    let kind = match external::entry(doc, dict, b"Subtype")?.as_name().ok()? {
        b"Ink" => AppearanceKind::Ink,
        b"Square" => AppearanceKind::Square,
        _ => return None,
    };
    let flags = if dict.has(b"F") { external::entry(doc, dict, b"F")?.as_i64().ok()? } else { 0 };
    if flags & !4 != 0 { return None; }
    if dict.has(b"Rotation") && external::number(external::entry(doc, dict, b"Rotation")?)? != 0.0 { return None; }
    let ap = external::entry(doc, dict, b"AP")?.as_dict().ok()?;
    if ap.has(b"D") || ap.has(b"R") { return None; }
    let form = external::entry(doc, ap, b"N")?.as_stream().ok()?;
    if form.dict.get(b"Subtype").ok()?.as_name().ok()? != b"Form" || form.dict.has(b"OC") { return None; }
    let [a,b,c,d] = external::values::<4>(external::entry(doc, &form.dict, b"BBox")?)?;
    if a >= c || b >= d { return None; }
    if form.dict.has(b"Matrix") && external::values::<6>(external::entry(doc, &form.dict,b"Matrix")?)? != [1.0,0.0,0.0,1.0,0.0,0.0] { return None; }
    // Proxy uses the untouched appearance, including blend modes and separate alpha.
    // Restrict selection to bounded path-based Forms; do not activate annotations/rich media.
    let content = external::appearance_content(form)?;
    let operations = lopdf::content::Content::decode(&content).ok()?.operations;
    if operations.is_empty() || operations.iter().any(|op| !matches!(op.operator.as_str(),
        "q"|"Q"|"cm"|"m"|"l"|"c"|"v"|"y"|"h"|"re"|"S"|"s"|"f"|"f*"|"B"|"B*"|"b"|"b*"|"n"|
        "W"|"W*"|"w"|"J"|"j"|"M"|"d"|"gs"|"RG"|"rg"|"G"|"g"|"K"|"k")) { return None; }
    if matches!(kind, AppearanceKind::Ink) { ink_paths(doc, dict)?; }
    let [x0,y0,x1,y1] = external::values::<4>(external::entry(doc, dict, b"Rect")?)?;
    if x0 >= x1 || y0 >= y1 { return None; }
    Some(Mark::appearance(oid, kind, page.unproject(x0,y0)?, page.unproject(x1,y1)?))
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

pub(super) fn translate(doc: &mut Document, id: ObjectId, page: &PageGeometry, before: &Mark,
    after: [f32; 2]) -> EditResult<()> {
    let (_, original) = before.appearance_info().ok_or("Not a PDF appearance annotation")?;
    let [x,y] = page.project(original[0], original[1]);
    let [u,v] = page.project(after[0], after[1]);
    let dx = u-x;
    let dy = v-y;
    if !dx.is_finite() || !dy.is_finite() { return Err("Invalid annotation translation".into()); }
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
    doc.set_object(id, dict);
    Ok(())
}
