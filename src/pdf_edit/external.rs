// SPDX-License-Identifier: GPL-3.0-only
use super::*;

pub(super) fn entry<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    resolve(doc, dict.get(key).ok()?)
}

pub(super) fn number(obj: &Object) -> Option<f32> {
    obj.as_float().ok().filter(|v| v.is_finite())
}

pub(super) fn values<const N: usize>(obj: &Object) -> Option<[f32; N]> {
    let a = obj.as_array().ok()?;
    if a.len() != N { return None; }
    let mut result = [0.0; N];
    for (dst, src) in result.iter_mut().zip(a) { *dst = number(src)?; }
    Some(result)
}

fn rgb(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<u32> {
    let c = values::<3>(entry(doc, dict, key)?)?;
    if !c.iter().all(|v| (0.0..=1.0).contains(v)) { return None; }
    Some(c.iter().enumerate().fold(0, |acc, (i, v)| acc | ((*v * 255.0).round() as u32) << (8 * i)))
}

/// Only self-contained standard annotations with a representable default appearance.
/// Never infer drawing geometry from a custom AP, a markup highlight, or group relations.
pub(super) fn decode(doc: &Document, object: &Object, page: &PageGeometry) -> Option<Mark> {
    let id = object.as_reference().ok()?;
    let dict = resolve(doc, object)?.as_dict().ok()?;
    if [b"AS".as_slice(), b"AA", b"A", b"Popup", b"IRT", b"RT", b"OC", b"StructParent",
        b"RD", b"Border", b"SDMark", b"SDRect"].iter().any(|key| dict.has(key)) {
        return None;
    }
    if dict.has(b"BE") {
        let effect = entry(doc, dict, b"BE")?.as_dict().ok()?;
        if effect.get(b"S").ok()?.as_name().ok()? != b"S"
            || number(effect.get(b"I").ok()?)? != 0.0
            || effect.iter().any(|(key,_)| !matches!(key.as_slice(), b"S"|b"I")) { return None; }
    }
    if dict.has(b"BM") && entry(doc, dict, b"BM")?.as_name().ok()? != b"Normal" { return None; }
    if dict.has(b"Rotation") && number(entry(doc, dict, b"Rotation")?)? != 0.0 { return None; }
    if dict.has(b"HatchPatternName") && decode_text_string(entry(doc, dict, b"HatchPatternName")?).ok()? != "None" { return None; }
    let flags = if dict.has(b"F") { entry(doc, dict, b"F")?.as_i64().ok()? } else { 0 };
    if flags & !4 != 0 { return None; }
    let opacity = if dict.has(b"CA") { number(entry(doc, dict, b"CA")?)? } else { 1.0 };
    if !(0.0 < opacity && opacity <= 1.0) { return None; }
    let alpha = opacity;
    let opacity = (opacity * 255.0).round() as u8;
    if opacity == 0 { return None; }
    let rect = values::<4>(entry(doc, dict, b"Rect")?)?;
    if rect[0] >= rect[2] || rect[1] >= rect[3] { return None; }
    let lo = page.unproject(rect[0], rect[1])?;
    let hi = page.unproject(rect[2], rect[3])?;
    let border = entry(doc, dict, b"BS")?.as_dict().ok()?;
    if border.has(b"D") || (border.has(b"S") && border.get(b"S").ok()?.as_name().ok()? != b"S") { return None; }
    if border.has(b"CustomBorderStyle")
        && decode_text_string(entry(doc, border, b"CustomBorderStyle")?).ok()? != "None" { return None; }
    if border.iter().any(|(key,_)| !matches!(key.as_slice(), b"Type"|b"S"|b"W"|b"CustomBorderStyle")) { return None; }
    let width = number(border.get(b"W").ok()?)?;
    let subtype = entry(doc, dict, b"Subtype")?.as_name().ok()?;
    match subtype {
        b"Ink" => {
            if dict.has(b"ca") && number(entry(doc, dict, b"ca")?)? != 0.0 { return None; }
            if width <= 0.0 { return None; }
            let pdf_width = width;
            let width = width / page.stroke_scale();
            if !(0.0 < width && width <= 1.0) { return None; }
            let paths = entry(doc, dict, b"InkList")?.as_array().ok()?;
            if paths.len() != 1 { return None; }
            let path = resolve(doc, &paths[0])?.as_array().ok()?;
            if path.len() < 4 || path.len() % 2 != 0 || path.len() > MAX_POINTS * 2 { return None; }
            let points = path.chunks_exact(2).map(|p| {
                let (x, y) = (number(&p[0])?, number(&p[1])?);
                if x < rect[0] || x > rect[2] || y < rect[1] || y > rect[3] { return None; }
                page.unproject(x, y)
            }).collect::<Option<Vec<_>>>()?;
            let color = rgb(doc, dict, b"C")?;
            appearance_matches(doc, dict, rect, Some(path), pdf_width, color, alpha)?;
            Some(Mark::external_stroke(id, Style {color, opacity, width}, points))
        }
        b"Square" if width == 0.0 => {
            let color = rgb(doc, dict, b"IC")?;
            appearance_matches(doc, dict, rect, None, 0.0, color, alpha)?;
            Some(Mark::external_rectangle(id, Style {color, opacity, width: 0.0}, lo, hi))
        }
        _ => None,
    }
}


// Verify the appearance instead of replacing arbitrary PDF drawing operations. The
// BBox may be in local coordinates; PDF maps its (identity-Matrix) bounds to Rect.
fn appearance_matches(doc: &Document, dict: &Dictionary, rect: [f32; 4],
    path: Option<&[Object]>, width: f32, color: u32, opacity: f32) -> Option<()> {
    use lopdf::content::Content;
    let Some(ap) = entry(doc, dict, b"AP") else {
        return (!dict.has(b"AP")).then_some(());
    };
    let ap = ap.as_dict().ok()?;
    if ap.has(b"R") || ap.has(b"D") { return None; }
    let stream = entry(doc, ap, b"N")?.as_stream().ok()?;
    let form = &stream.dict;
    if form.get(b"Subtype").ok()?.as_name().ok()? != b"Form" || form.has(b"Group") || form.has(b"OC") { return None; }
    if form.has(b"Matrix") && values::<6>(entry(doc, form, b"Matrix")?)? != [1.0,0.0,0.0,1.0,0.0,0.0] { return None; }
    let [a,b,c,d] = values::<4>(entry(doc, form, b"BBox")?)?;
    let [l,t,r,s] = rect;
    if c <= a || d <= b { return None; }
    let sx = (r - l) / (c - a);
    let sy = (s - t) / (d - b);
    if sx <= 0.0 || sy <= 0.0 || !sx.is_finite() || !sy.is_finite() { return None; }
    let close = |x: f32, y: f32| (x-y).abs() <= 0.02;
    let color_close = |x: f32, y: f32| (x-y).abs() <= 0.5/255.0 + 1e-5;
    let color_matches = |args: &[Object]| args.len() == 3 && args.iter().enumerate().all(|(i,obj)| {
        number(obj).is_some_and(|v| (0.0..=1.0).contains(&v)
            && color_close(v, ((color >> (i*8)) & 255) as f32 / 255.0))
    });
    let content = appearance_content(stream)?;
    let operations = Content::decode(&content).ok()?.operations;
    let mut state = (1.0_f32, 0.0_f32, 0.0_f32);
    let mut stack = None;
    let mut stroke_width = 1.0;
    let mut alpha = 1.0;
    let mut fill_alpha = 1.0;
    let mut matching_color = color == 0;
    let mut round_cap = false;
    let mut round_join = false;
    let mut points = Vec::new();
    let mut box_seen = false;
    let mut paint = false;
    for op in operations {
        let o = &op.operands;
        let floats = |i| o.get(i).and_then(number);
        let point = |x, y| [l + ((x * state.0 + state.1) - a) * sx, t + ((y * state.0 + state.2) - b) * sy];
        let begun = !points.is_empty() || box_seen;
        match op.operator.as_str() {
            "q" if !begun && !paint && stack.is_none() && o.is_empty() => stack = Some(state),
            "Q" if paint && o.is_empty() => { state = stack.take()?; }
            "cm" if !begun && o.len() == 6 => {
                let k = floats(0)?;
                if k <= 0.0 || floats(1)? != 0.0 || floats(2)? != 0.0 || floats(3)? != k { return None; }
                state = (state.0*k, state.1+state.0*floats(4)?, state.2+state.0*floats(5)?);
            }
            "gs" if !begun && o.len() == 1 => {
                let ext = entry(doc, form, b"Resources")?.as_dict().ok()?;
                let ext = entry(doc, ext, b"ExtGState")?.as_dict().ok()?;
                let g = entry(doc, ext, o[0].as_name().ok()?)?.as_dict().ok()?;
                if g.iter().any(|(key,_)| !matches!(key.as_slice(), b"Type"|b"CA"|b"ca")) { return None; }
                fill_alpha = entry(doc, g, b"ca").and_then(number).unwrap_or(1.0);
                alpha = if path.is_some() { entry(doc, g, b"CA").and_then(number).unwrap_or(1.0) } else { fill_alpha };
            }
            "RG" if !begun && path.is_some() => matching_color = color_matches(o),
            "rg" if !begun && path.is_none() => matching_color = color_matches(o),
            "rg" if !begun && path.is_some() && o.len() == 3 && o.iter().all(|v| number(v).is_some_and(|v| (0.0..=1.0).contains(&v))) => {},
            "w" if !begun && path.is_some() && o.len() == 1 => stroke_width = floats(0)?,
            "J" if !begun && path.is_some() && o.len() == 1 => round_cap = floats(0)? == 1.0,
            "M" if !begun && path.is_some() && o.len() == 1 && floats(0)? >= 1.0 => {},
            "j" if !begun && path.is_some() && o.len() == 1 => round_join = floats(0)? == 1.0,
            "m" | "l" if path.is_some() && !paint && o.len() == 2 => {
                if (op.operator == "m") != points.is_empty() { return None; }
                points.push(point(floats(0)?, floats(1)?));
            }
            "re" if path.is_none() && !begun && !paint && o.len() == 4 => {
                let (x,y,w,h) = (floats(0)?,floats(1)?,floats(2)?,floats(3)?);
                let [x0,y0] = point(x,y);
                let [x1,y1] = point(x+w,y+h);
                box_seen = close(x0,l) && close(y0,t) && close(x1,r) && close(y1,s);
                if !box_seen { return None; }
            }
            "S" | "B" | "B*" if !paint && path.is_some() && o.is_empty()
                && (op.operator == "S" || fill_alpha == 0.0) => {
                let expected = path?;
                if !round_cap || (!round_join && points.len() > 2) || !close(sx,sy)
                    || !close(stroke_width * state.0 * sx,width) || points.len()*2 != expected.len()
                    || !points.iter().zip(expected.chunks_exact(2)).all(|([x,y], e)|
                        number(&e[0]).is_some_and(|a| close(*x,a)) && number(&e[1]).is_some_and(|b| close(*y,b))
                        && *x - width/2.0 >= l-0.02 && *x + width/2.0 <= r+0.02
                        && *y - width/2.0 >= t-0.02 && *y + width/2.0 <= s+0.02) {
                    return None;
                }
                paint = true;
            }
            "f" | "f*" if !paint && box_seen && o.is_empty() => paint = true,
            _ => return None,
        }
    }
    (paint && stack.is_none() && matching_color && color_close(alpha, opacity)).then_some(())
}

pub(super) fn appearance_content(stream: &Stream) -> Option<Vec<u8>> {
    // Limit both parsing cost and decompression expansion for untrusted PDFs.
    const MAX_AP: usize = 512 * 1024;
    if stream.content.len() > MAX_AP { return None; }
    if !stream.dict.has(b"Filter") { return Some(stream.content.clone()); }
    if stream.dict.has(b"DecodeParms") || stream.filters().ok()?.as_slice() != [b"FlateDecode".as_slice()] { return None; }
    use std::io::Read;
    let mut decoded = Vec::new();
    flate2::read::ZlibDecoder::new(stream.content.as_slice()).take((MAX_AP+1) as u64)
        .read_to_end(&mut decoded).ok()?;
    (decoded.len() <= MAX_AP).then_some(decoded)
}

/// Default-appearance filled rectangles can be moved/resized in place without
/// replacing their author, name, contents, flags, style or custom metadata.
pub(super) fn resize_rectangle(doc: &mut Document, id: ObjectId, page: &PageGeometry,
    before: &Mark, after: &Mark) -> EditResult<()> {
    let (old_style, _) = before.external_rectangle_geometry().ok_or("Unexpected external annotation geometry")?;
    let (style, [x, y, w, h]) = after.external_rectangle_geometry().ok_or("Unexpected external rectangle edit")?;
    if style != old_style || ![x, y, w, h].iter().all(|v| v.is_finite())
        || x < 0.0 || y < 0.0 || w <= 0.0 || h <= 0.0 || x + w > 1.00001 || y + h > 1.00001 {
        return Err("Invalid external rectangle edit".into());
    }
    let mut dict = doc.get_dictionary(id)?.clone();
    if dict.has(b"AP") || entry(doc, &dict, b"Subtype").and_then(|v| v.as_name().ok()) != Some(b"Square".as_slice()) {
        return Err("Cannot replace a foreign PDF appearance".into());
    }
    let [a,b] = page.project(x,y);
    let [c,d] = page.project(x+w,y+h);
    dict.set("Rect", [a.min(c),b.min(d),a.max(c),b.max(d)].into_iter().map(Object::Real).collect::<Vec<_>>());
    doc.set_object(id,dict);
    Ok(())
}