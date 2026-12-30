use crate::canvas::{self, Canvas, Path};
use crate::data::{self, FavoriteTool, Settings, Style};
use crate::icons::{self, Glyph};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, sync::Arc};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::PointF;
use windows::Win32::UI::Input::Pointer::{
    GetPointerPenInfo, GetPointerPenInfoHistory, POINTER_PEN_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_MASK_PRESSURE, WM_POINTERDOWN,
};

mod saves;
pub use saves::{SAVE_RESULT, SaveStatus, Saver};

pub const MOUSE: u32 = u32::MAX;

#[derive(Clone, Copy)]
pub struct InkArea {
    pub page: RECT,
    pub viewport: RECT,
    pub dpi: f32,
}

impl From<RECT> for InkArea {
    fn from(page: RECT) -> Self {
        Self {
            page,
            viewport: page,
            dpi: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Hand,
    #[default]
    Pen,
    Highlighter,
    Eraser,
    Staff,
    Rectangle,
    Select,
}

impl Tool {
    pub fn favorite_group(self) -> Option<FavoriteTool> {
        match self {
            Self::Pen => Some(FavoriteTool::Pen),
            Self::Highlighter => Some(FavoriteTool::Highlighter),
            _ => None,
        }
    }

    pub fn has_options(self) -> bool {
        matches!(
            self,
            Self::Pen | Self::Highlighter | Self::Staff | Self::Rectangle
        )
    }

    pub fn style(self, settings: &Settings) -> Style {
        match self {
            Self::Highlighter => settings.highlighter,
            Self::Staff => settings.staff,
            Self::Rectangle => settings.rectangle,
            _ => settings.pen,
        }
    }
}

impl From<FavoriteTool> for Tool {
    fn from(tool: FavoriteTool) -> Self {
        match tool {
            FavoriteTool::Pen => Self::Pen,
            FavoriteTool::Highlighter => Self::Highlighter,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct Point {
    x: f32,
    y: f32,
    pressure: f32,
}

impl Point {
    fn from_client(position: POINT, area: RECT, pressure: f32) -> Self {
        Self {
            x: ((position.x - area.left) as f32 / (area.right - area.left) as f32).clamp(0.0, 1.0),
            y: ((position.y - area.top) as f32 / (area.bottom - area.top) as f32).clamp(0.0, 1.0),
            pressure,
        }
    }

    fn client(self, area: RECT) -> POINT {
        pixel(
            area.left as f32 + self.x * (area.right - area.left) as f32,
            area.top as f32 + self.y * (area.bottom - area.top) as f32,
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub(crate) struct Bounds {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Bounds {
    fn between(start: Point, end: Point) -> Self {
        let x = start.x.min(end.x);
        let y = start.y.min(end.y);
        Self {
            x,
            y,
            w: (start.x - end.x).abs(),
            h: (start.y - end.y).abs(),
        }
    }

    fn pixels(self, area: RECT) -> RECT {
        let a = Point {
            x: self.x,
            y: self.y,
            pressure: 0.0,
        }
        .client(area);
        let b = Point {
            x: self.x + self.w,
            y: self.y + self.h,
            pressure: 0.0,
        }
        .client(area);
        RECT {
            left: a.x,
            top: a.y,
            right: b.x.max(a.x + 1),
            bottom: b.y.max(a.y + 1),
        }
    }

    fn contains(self, point: Point, margin: f32) -> bool {
        point.x >= self.x - margin
            && point.x <= self.x + self.w + margin
            && point.y >= self.y - margin
            && point.y <= self.y + self.h + margin
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) enum AppearanceKind { Ink, Square, InkGroup }

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct AppearanceTrace { origin: [f32;2], width: f32, points: Arc<Vec<Point>> }

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Mark {
    Stroke {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external: Option<lopdf::ObjectId>,
        style: Style,
        variable: bool,
        points: Arc<Vec<Point>>,
    },
    Shape {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        appearance: Option<AppearanceKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        appearance_trace: Option<AppearanceTrace>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external: Option<lopdf::ObjectId>,
        style: Style,
        staff: bool,
        bounds: Bounds,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PageMarks {
    version: u8,
    pub(crate) marks: Vec<Mark>,
    pub(crate) admitted: std::collections::BTreeSet<lopdf::ObjectId>,
    pub(crate) deleted: std::collections::BTreeSet<lopdf::ObjectId>,
}

impl PageMarks {
    pub(crate) fn original(marks: Vec<Mark>) -> Self {
        Self { version: 1, marks, ..Self::default() }
    }
}

impl Serialize for PageMarks {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Local-only drafts retain the existing on-disk array format for
        // compatibility with previous releases. Provenance is needed only for imported marks.
        if self.admitted.is_empty() && self.deleted.is_empty() && self.marks.iter().all(|m| m.external_id().is_none()) {
            return self.marks.serialize(serializer);
        }
        #[derive(Serialize)]
        struct Versioned<'a> {
            version: u8,
            marks: &'a [Mark],
            admitted: &'a std::collections::BTreeSet<lopdf::ObjectId>,
            deleted: &'a std::collections::BTreeSet<lopdf::ObjectId>,
        }
        Versioned { version: self.version, marks: &self.marks, admitted: &self.admitted, deleted: &self.deleted }.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for PageMarks {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Legacy(Vec<Mark>),
            Versioned {
                version: u8,
                marks: Vec<Mark>,
                admitted: std::collections::BTreeSet<lopdf::ObjectId>,
                deleted: std::collections::BTreeSet<lopdf::ObjectId>,
            }
        }
        match Stored::deserialize(input)? {
            Stored::Legacy(mut marks) => {
                for mark in &mut marks { mark.forget_external(); }
                Ok(Self::original(marks))
            }
            Stored::Versioned { version: 1, marks, admitted, deleted } if deleted.is_subset(&admitted) =>
                Ok(Self { version: 1, marks, admitted, deleted }),
            _ => Err(serde::de::Error::custom("Unsupported annotation draft version or provenance")),
        }
    }
}



impl Mark {
    pub(crate) fn appearance(id: lopdf::ObjectId, kind: AppearanceKind, [a,b]: [f32;2], [c,d]: [f32;2]) -> Self {
        Self::Shape { appearance: Some(kind), appearance_trace: None, external: Some(id), staff: false,
            style: Style {color: 0, opacity: 0, width: 0.0},
            bounds: Bounds {x: a.min(c), y: b.min(d), w: (a-c).abs(), h: (b-d).abs()} }
    }

    pub(crate) fn appearance_info(&self) -> Option<(AppearanceKind, [f32;2])> {
        if let Self::Shape { appearance: Some(kind), bounds, .. } = self {
            Some((*kind, [bounds.x,bounds.y]))
        } else { None }
    }

    pub(crate) fn external_id(&self) -> Option<lopdf::ObjectId> {
        match self { Self::Stroke { external, .. } | Self::Shape { external, .. } => *external }
    }

    pub(crate) fn forget_external(&mut self) {
        match self {
            Self::Stroke { external, .. } => *external = None,
            Self::Shape { appearance, appearance_trace, external, .. } => {
                *appearance = None; *appearance_trace = None; *external = None;
            }
        }
    }

    pub(crate) fn external_stroke(id: lopdf::ObjectId, style: Style, positions: Vec<[f32; 2]>) -> Self {
        Self::Stroke { external: Some(id), style, variable: true, points: Arc::new(positions
            .into_iter().map(|[x, y]| Point { x, y, pressure: (1.0 - 0.18) / 1.72 }).collect()) }
    }

    pub(crate) fn external_rectangle_geometry(&self) -> Option<(Style, [f32; 4])> {
        if let Self::Shape { appearance: None, external: Some(_), style, staff: false, bounds, .. } = self {
            Some((*style, [bounds.x, bounds.y, bounds.w, bounds.h]))
        } else { None }
    }
    pub(crate) fn external_rectangle(id: lopdf::ObjectId, style: Style, [a, b]: [f32; 2], [c, d]: [f32; 2]) -> Self {
        Self::Shape { appearance: None, appearance_trace: None, external: Some(id), style, staff: false,
            bounds: Bounds { x: a.min(c), y: b.min(d), w: (a-c).abs(), h: (b-d).abs() } }
    }

    pub(crate) fn keep_appearance_hit_geometry(mut self, equivalent: Option<&Self>) -> Self {
        if let (Self::Shape { bounds, appearance_trace, .. }, Some(Self::Stroke { style, points, .. }))
            = (&mut self, equivalent)
        {
            *appearance_trace = Some(AppearanceTrace {origin: [bounds.x,bounds.y],
                width: style.width, points: points.clone()});
        }
        self
    }

    fn hit(&self, point: Point) -> bool {
        match self {
            Self::Shape { bounds, appearance_trace: Some(trace), .. } => {
                let p = Point {x: point.x - (bounds.x - trace.origin[0]), y: point.y - (bounds.y - trace.origin[1]), ..point};
                let radius = (trace.width * 0.75 + 0.012).clamp(0.01, 0.065);
                trace.points.first().is_some_and(|first| distance(p,*first,*first) <= radius)
                    || trace.points.windows(2).any(|line| distance(p,line[0],line[1]) <= radius)
            }
            Self::Shape { .. } => false,
            Self::Stroke { points, style, .. } => {
                let radius = (style.width * 0.75 + 0.012).clamp(0.01, 0.065);
                points
                    .first()
                    .is_some_and(|p| distance(point, *p, *p) <= radius)
                    || points
                        .windows(2)
                        .any(|segment| distance(point, segment[0], segment[1]) <= radius)
            }
        }
    }
}

struct Gesture {
    contact: u32,
    before: Vec<Mark>,
    action: Action,
    changed: bool,
    last_sample: u64,
}

enum Action {
    Stroke,
    Erase,
    Remove,
    Shape {
        start: Point,
        default: Bounds,
    },
    Move {
        start: Point,
        original: Bounds,
        index: usize,
        handle: (i32, i32),
    },
}

#[derive(Default)]
pub struct Ink {
    path: Option<PathBuf>,
    marks: Vec<Mark>,
    undo: Vec<Vec<Mark>>,
    redo: Vec<Vec<Mark>>,
    gesture: Option<Gesture>,
    selected: Option<usize>,
    dirty: bool,
    hidden: bool,
    revision: data::Revision,
    layer_generation: u64,
    last_layer_edit: Option<(LayerVersion, usize, Bounds, f32)>,
    damage: Damage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayerVersion {
    generation: u64,
    pub count: usize,
}

impl LayerVersion {
    pub fn append_from(self, previous: Option<Self>) -> Option<usize> {
        let previous = previous?;
        (self.generation == previous.generation && self.count >= previous.count)
            .then_some(previous.count)
    }
}

#[derive(Default)]
enum Damage {
    #[default]
    None,
    Area {
        bounds: Bounds,
        width: f32,
    },
    Full,
}

impl Damage {
    fn region(&mut self, next: Bounds, next_width: f32) {
        *self = match *self {
            Self::Full => Self::Full,
            Self::None => Self::Area { bounds: next, width: next_width },
            Self::Area { bounds, width } => {
                let x = bounds.x.min(next.x);
                let y = bounds.y.min(next.y);
                Self::Area {
                    width: width.max(next_width),
                    bounds: Bounds {
                        x,
                        y,
                        w: (bounds.x + bounds.w).max(next.x + next.w) - x,
                        h: (bounds.y + bounds.h).max(next.y + next.h) - y,
                    },
                }
            }
        };
    }

    fn points(&mut self, points: &[Point], width: f32) {
        // A new sample can change the smoothed curve around the previous endpoint.
        for point in points.iter().rev().take(3) {
            self.region(Bounds { x: point.x, y: point.y, w: 0.0, h: 0.0 }, width);
        }
    }
}

impl Ink {
    pub(crate) fn appearance_edits(&self, originals: &[Mark]) -> Vec<crate::pdf_edit::AppearanceEdit> {
        // Only called on pages with admitted PDF appearance objects, after edits.
        let committed = self.gesture.as_ref().map_or(self.marks.as_slice(), |g| g.before.as_slice());
        let current: std::collections::HashMap<_,_> = committed.iter().filter_map(|m|
            Some((m.external_id()?, m.appearance_info()?.1))).collect();
        originals.iter().filter_map(|m| {
            let id = m.external_id()?;
            let (_, original) = m.appearance_info()?;
            let origin = current.get(&id).copied();
            (origin != Some(original)).then_some(crate::pdf_edit::AppearanceEdit {id, origin})
        }).collect()
    }

    pub fn bind(&mut self, path: Option<PathBuf>, saver: &Saver) -> io::Result<bool> {
        self.bind_with_import(path, saver, &[])
    }

    pub fn bind_with_import(&mut self, path: Option<PathBuf>, saver: &Saver, imported: &[Mark]) -> io::Result<bool> {
        if self.path == path {
            return Ok(false);
        }
        self.save(saver)?;
        *self = Self::default();
        if let Some(path) = path {
            let (marks, revision, recovered) = saver.load_with_import(&path, imported)?;
            self.marks = marks;
            self.revision = revision;
            self.path = Some(path);
            self.dirty = recovered;
            return Ok(recovered);
        }
        Ok(false)
    }

    pub fn save(&mut self, saver: &Saver) -> io::Result<()> {
        if self.dirty {
            if let Some(path) = &self.path {
                let committed = self
                    .gesture
                    .as_ref()
                    .map_or(&self.marks, |gesture| &gesture.before);
                saver.submit(path.clone(), self.revision, committed.clone())?;
            }
            self.dirty = false;
        }
        Ok(())
    }

    pub fn is_drawing(&self) -> bool {
        self.gesture.is_some()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn has_unsaved(&self) -> bool {
        self.dirty
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        if self.hidden != hidden {
            self.cancel_contact();
            self.selected = None;
            self.hidden = hidden;
            self.change_layer();
            self.damage = Damage::Full;
        }
    }

    pub fn clear_marks(&mut self) -> bool {
        self.cancel_contact();
        if self.marks.is_empty() { return false; }
        self.selected = None;
        let before = std::mem::take(&mut self.marks);
        self.change_layer();
        self.damage = Damage::Full;
        self.commit_edit(before);
        true
    }

    pub fn layer_version(&self) -> LayerVersion {
        LayerVersion {
            generation: self.layer_generation,
            count: if self.hidden { 0 } else { self.marks.len() - usize::from(self.active_mark().is_some()) },
        }
    }

    pub fn take_damage(&mut self, page: RECT, viewport: RECT) -> Option<RECT> {
        match std::mem::take(&mut self.damage) {
            Damage::None => None,
            Damage::Full => Some(viewport),
            Damage::Area { bounds, width } => {
                let zone = bounds.pixels(page);
                let short = (page.right - page.left).min(page.bottom - page.top) as f32;
                let pad = (width * short).ceil() as i32 + 5;
                Some(RECT {
                    left: (zone.left - pad).max(viewport.left),
                    top: (zone.top - pad).max(viewport.top),
                    right: (zone.right + pad).min(viewport.right),
                    bottom: (zone.bottom + pad).min(viewport.bottom),
                })
            }
        }
    }

    fn change_layer(&mut self) {
        self.layer_generation = self.layer_generation.wrapping_add(1);
        self.last_layer_edit = None;
    }

    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    pub fn edited_damage(&self, area: RECT, previous: Option<LayerVersion>) -> Option<RECT> {
        let (before, after_count, bounds, width) = self.last_layer_edit?;
        // If more edits or an append happened before paint, use the full rebuild.
        if previous != Some(before) || self.layer_version().count != after_count {
            return None;
        }
        let zone = bounds.pixels(area);
        let short = (area.right - area.left).min(area.bottom - area.top) as f32;
        let pad = (width * short).ceil() as i32 + 5;
        Some(RECT { left: zone.left - pad, top: zone.top - pad,
            right: zone.right + pad, bottom: zone.bottom + pad })
    }

    pub fn has_contact(&self, contact: u32) -> bool {
        self.gesture
            .as_ref()
            .is_some_and(|gesture| gesture.contact == contact)
    }

    pub fn select_shape(&mut self, area: RECT, position: POINT) -> bool {
        let point = Point::from_client(position, area, 0.5);
        self.selected = contains(area, position)
            .then(|| self.shape_at(point))
            .flatten()
            .map(|(i, _)| i);
        self.selected.is_some()
    }

    fn shape_at(&self, point: Point) -> Option<(usize, Bounds)> {
        self.marks
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, mark)| match mark {
                Mark::Shape { bounds, .. } if bounds.contains(point, 0.006) => {
                    Some((index, *bounds))
                }
                _ => None,
            })
    }

    pub fn selected_hit(&self, geometry: InkArea, position: POINT) -> bool {
        let Some(mark @ Mark::Shape { bounds, .. }) = self.selected.and_then(|i| self.marks.get(i)) else {
            return false;
        };
        let rect = bounds.pixels(geometry.page);
        contains(geometry.selection_rect(rect), position)
            || (mark.appearance_info().is_none() && geometry.resize_hit(rect, position).is_some())
            || geometry
                .trash(rect)
                .is_some_and(|button| contains(button, position))
    }

    pub fn has_selected_shape(&self) -> bool {
        self.selected
            .and_then(|index| self.marks.get(index))
            .is_some_and(|mark| matches!(mark, Mark::Shape { .. }))
    }

    pub fn delete_selected_shape(&mut self) -> bool {
        self.cancel_contact();
        if !self.has_selected_shape() {
            return false;
        }
        let before = self.marks.clone();
        self.remove_selected();
        self.commit_edit(before);
        true
    }

    fn remove_selected(&mut self) {
        if let Some(index) = self.selected.take() {
            self.marks.remove(index);
            self.change_layer();
            self.damage = Damage::Full;
        }
    }

    fn commit_edit(&mut self, before: Vec<Mark>) {
        if self.undo.len() == 20 {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
        self.dirty = true;
    }

    pub fn undo(&mut self) {
        self.cancel_contact();
        if let Some(before) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.marks, before));
            self.selected = None;
            self.dirty = true;
            self.change_layer();
        }
    }

    pub fn redo(&mut self) {
        self.cancel_contact();
        if let Some(after) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.marks, after));
            self.selected = None;
            self.dirty = true;
            self.change_layer();
        }
    }

    pub fn cancel_contact(&mut self) {
        if let Some(gesture) = self.gesture.take()
            && gesture.changed
        {
            self.commit_edit(gesture.before);
        }
    }

    pub fn complete_contact(&mut self) -> bool {
        let placed_shape = self.gesture.as_ref().is_some_and(|gesture| {
            matches!(gesture.action, Action::Shape { .. })
                && matches!(self.marks.last(), Some(Mark::Shape { .. }))
        });
        self.cancel_contact();
        if placed_shape {
            self.selected = self.marks.len().checked_sub(1);
            self.damage = Damage::Full;
        }
        placed_shape
    }

    pub fn pen(
        &mut self,
        hwnd: HWND,
        geometry: InkArea,
        msg: u32,
        id: u32,
        tool: Tool,
        settings: &Settings,
    ) -> bool {
        let area = geometry.page;
        if msg != WM_POINTERDOWN && !self.has_contact(id) {
            return false;
        }
        let mut current = POINTER_PEN_INFO::default();
        if unsafe { GetPointerPenInfo(id, &mut current) }.is_err() {
            return false;
        }
        if msg == WM_POINTERDOWN {
            let (position, pressure) = pen_sample(hwnd, &current);
            let tool = if current.penFlags & (PEN_FLAG_ERASER | PEN_FLAG_INVERTED | PEN_FLAG_BARREL)
                != 0
            {
                Tool::Eraser
            } else {
                tool
            };
            let handled = self.begin(id, geometry, position, pressure, tool, settings);
            if handled && let Some(gesture) = &mut self.gesture {
                gesture.last_sample = current.pointerInfo.PerformanceCount;
            }
            return handled;
        }
        if current.pointerInfo.historyCount > 1 {
            let mut history = [POINTER_PEN_INFO::default(); 64];
            let mut count = history.len() as u32;
            if unsafe { GetPointerPenInfoHistory(id, &mut count, Some(history.as_mut_ptr())) }
                .is_ok()
            {
                for entry in history.iter().take(count as usize).rev() {
                    self.apply_pen_sample(hwnd, area, entry);
                }
            } else {
                self.apply_pen_sample(hwnd, area, &current);
            }
        } else {
            self.apply_pen_sample(hwnd, area, &current);
        }
        true
    }

    fn apply_pen_sample(&mut self, hwnd: HWND, area: RECT, entry: &POINTER_PEN_INFO) {
        let Some(gesture) = &mut self.gesture else {
            return;
        };
        let stamp = entry.pointerInfo.PerformanceCount;
        if stamp > 0 {
            if stamp <= gesture.last_sample {
                return;
            }
            gesture.last_sample = stamp;
        }
        let (position, mut pressure) = pen_sample(hwnd, entry);
        if entry.pressure == 0
            && let Some(Mark::Stroke { points, .. }) = self.marks.last()
        {
            let Some(last) = points.last() else { return };
            pressure = last.pressure;
        }
        self.update(Point::from_client(position, area, pressure));
    }

    pub fn mouse_update(&mut self, area: RECT, position: POINT) {
        self.contact_update(MOUSE, area, position);
    }

    pub fn contact_update(&mut self, id: u32, area: RECT, position: POINT) {
        if self.has_contact(id) {
            self.update(Point::from_client(position, area, 0.5));
        }
    }

    pub fn begin(
        &mut self,
        contact: u32,
        geometry: impl Into<InkArea>,
        position: POINT,
        pressure: f32,
        tool: Tool,
        settings: &Settings,
    ) -> bool {
        let geometry = geometry.into();
        let area = geometry.page;
        if self.hidden || self.path.is_none()
            || tool == Tool::Hand
            || self.gesture.is_some()
            || !(contains(area, position)
                || tool == Tool::Select && self.selected_hit(geometry, position))
        {
            return false;
        }
        let point = Point::from_client(position, area, pressure);
        let before = self.marks.clone();
        let style = tool.style(settings);
        let mut changed = false;
        let action = match tool {
            Tool::Pen | Tool::Highlighter => {
                if self.selected.take().is_some() {
                    self.damage = Damage::Full;
                }
                self.marks.push(Mark::Stroke {
                    external: None,
                    style,
                    variable: tool == Tool::Pen,
                    points: Arc::new(vec![point]),
                });
                self.damage.points(&[point], style.width);
                changed = true;
                Action::Stroke
            }
            Tool::Eraser => {
                self.selected = None;
                Action::Erase
            }
            Tool::Staff | Tool::Rectangle => {
                if self.selected.take().is_some() {
                    self.damage = Damage::Full;
                }
                let staff = tool == Tool::Staff;
                let (w, h) = if staff { (0.32, 0.045) } else { (0.18, 0.065) };
                let default = Bounds {
                    x: point.x.min(1.0 - w),
                    y: point.y.min(1.0 - h),
                    w,
                    h,
                };
                self.marks.push(Mark::Shape {
                    appearance: None,
                    appearance_trace: None,
                    external: None,
                    style,
                    staff,
                    bounds: default,
                });
                // Preview on the live layer until the shape is placed.
                self.damage.region(default, 0.0);
                changed = true;
                Action::Shape {
                    start: point,
                    default,
                }
            }
            Tool::Select => {
                let selected = self.selected.and_then(|index| match self.marks.get(index) {
                    Some(Mark::Shape { bounds, .. }) => Some((index, *bounds)),
                    _ => None,
                });
                if let Some((_, bounds)) = selected
                    && geometry
                        .trash(bounds.pixels(area))
                        .is_some_and(|button| contains(button, position))
                {
                    self.remove_selected();
                    self.gesture = Some(Gesture {
                        contact,
                        before,
                        action: Action::Remove,
                        changed: true,
                        last_sample: 0,
                    });
                    return true;
                }
                let selected = selected
                    .and_then(|(index, bounds)| {
                        let rect = bounds.pixels(area);
                        self.marks[index].appearance_info().is_none()
                            .then(|| geometry.resize_hit(rect, position)).flatten()
                            .or_else(|| {
                                contains(geometry.selection_rect(rect), position).then_some((0, 0))
                            })
                            .map(|handle| (index, bounds, handle))
                    })
                    .or_else(|| {
                        self.shape_at(point)
                            .map(|(index, bounds)| (index, bounds, (0, 0)))
                    });
                self.selected = selected.map(|(index, _, _)| index);
                self.damage = Damage::Full;
                let Some((index, original, handle)) = selected else {
                    return true;
                };
                Action::Move {
                    start: point,
                    original,
                    index,
                    handle,
                }
            }
            Tool::Hand => return false,
        };
        self.gesture = Some(Gesture {
            contact,
            before,
            action,
            changed,
            last_sample: 0,
        });
        if tool == Tool::Eraser {
            self.update(point);
        }
        true
    }

    fn update(&mut self, point: Point) {
        let Some(gesture) = &mut self.gesture else {
            return;
        };
        match gesture.action {
            Action::Remove => {}
            Action::Stroke => {
                if let Some(Mark::Stroke { points, style, .. }) = self.marks.last_mut()
                    && points.last() != Some(&point)
                {
                    Arc::make_mut(points).push(point);
                    self.damage.points(points, style.width);
                }
            }
            Action::Erase => {
                if let Some(index) = self.marks.iter().rposition(|mark| mark.hit(point)) {
                    let before = LayerVersion { generation: self.layer_generation, count: self.marks.len() };
                    let removed = self.marks.remove(index);
                    gesture.changed = true;
                    self.layer_generation = self.layer_generation.wrapping_add(1);
                    self.last_layer_edit = if let Mark::Stroke { style, points, .. } = removed {
                        points.first().map(|first| {
                            let (mut left, mut top, mut right, mut bottom) = (first.x, first.y, first.x, first.y);
                            for point in points.iter().skip(1) {
                                left = left.min(point.x);
                                top = top.min(point.y);
                                right = right.max(point.x);
                                bottom = bottom.max(point.y);
                            }
                            (before, self.marks.len(), Bounds { x: left, y: top, w: right - left, h: bottom - top }, style.width)
                        })
                    } else { None };
                    self.damage = Damage::Full;
                }
            }
            Action::Shape { start, default } => {
                if let Some(Mark::Shape { bounds, .. }) = self.marks.last_mut() {
                    let drawn = Bounds::between(start, point);
                    let resized = if drawn.w >= 0.016 && drawn.h >= 0.009 {
                        drawn
                    } else {
                        default
                    };
                    if *bounds != resized {
                        self.damage.region(*bounds, 0.0);
                        self.damage.region(resized, 0.0);
                        *bounds = resized;
                    }
                }
            }
            Action::Move {
                start,
                original,
                index,
                handle,
            } => {
                let count = self.marks.len();
                if let Some(Mark::Shape { bounds, .. }) = self.marks.get_mut(index) {
                    let previous = *bounds;
                    let (dx, dy) = (point.x - start.x, point.y - start.y);
                    *bounds = if handle != (0, 0) {
                        let (x, w) = resize_axis(original.x, original.w, dx, handle.0, 0.012);
                        let (y, h) = resize_axis(original.y, original.h, dy, handle.1, 0.009);
                        Bounds { x, y, w, h }
                    } else {
                        Bounds {
                            x: (original.x + dx).clamp(0.0, (1.0 - original.w).max(0.0)),
                            y: (original.y + dy).clamp(0.0, (1.0 - original.h).max(0.0)),
                            ..original
                        }
                    };
                    gesture.changed |= *bounds != original;
                    if previous != *bounds {
                        let before = LayerVersion { generation: self.layer_generation, count };
                        self.layer_generation = self.layer_generation.wrapping_add(1);
                        let x = previous.x.min(bounds.x);
                        let y = previous.y.min(bounds.y);
                        let w = (previous.x + previous.w).max(bounds.x + bounds.w) - x;
                        let h = (previous.y + previous.h).max(bounds.y + bounds.h) - y;
                        self.last_layer_edit = Some((before, count, Bounds { x, y, w, h }, 0.0));
                        self.damage = Damage::Full;
                    }
                }
            }
        }
    }

    pub fn draw_committed(&self, dc: HDC, area: RECT, clip: RECT, from: usize) {
        let committed = &self.marks[from..self.layer_version().count];
        if !committed.is_empty()
            && let Some(canvas) = Canvas::new(dc)
        {
            canvas.clip(clip);
            canvas.clip(area);
            for mark in committed {
                draw_mark(&canvas, area, mark, clip);
            }
        }
    }

    pub fn committed_damage(&self, area: RECT, from: usize) -> Option<RECT> {
        self.marks[from..self.layer_version().count].iter().filter_map(|mark| {
            match mark {
                Mark::Stroke { points, style, .. } => {
                    let first = points.first()?.client(area);
                    let short = (area.right - area.left).min(area.bottom - area.top) as f32;
                    let pad = (style.width * short).ceil() as i32 + 4;
                    let mut bounds = RECT { left: first.x, top: first.y, right: first.x, bottom: first.y };
                    for p in points.iter().skip(1) {
                        let p = p.client(area);
                        bounds.left = bounds.left.min(p.x);
                        bounds.top = bounds.top.min(p.y);
                        bounds.right = bounds.right.max(p.x);
                        bounds.bottom = bounds.bottom.max(p.y);
                    }
                    Some(RECT { left: bounds.left - pad, top: bounds.top - pad,
                        right: bounds.right + pad, bottom: bounds.bottom + pad })
                }
                Mark::Shape { bounds, .. } => {
                    let bounds = bounds.pixels(area);
                    Some(RECT { left: bounds.left - 2, top: bounds.top - 2,
                        right: bounds.right + 2, bottom: bounds.bottom + 2 })
                }
            }
        }).reduce(|a, b| RECT { left: a.left.min(b.left), top: a.top.min(b.top),
            right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) })
    }

    fn active_mark(&self) -> Option<&Mark> {
        if matches!(
            self.gesture.as_ref().map(|gesture| &gesture.action),
            Some(Action::Stroke | Action::Shape { .. })
        ) {
            self.marks.last()
        } else {
            None
        }
    }

    pub fn draw_live(&self, dc: HDC, geometry: InkArea, clip: RECT, tool: Tool) {
        if self.hidden { return; }
        let area = geometry.page;
        if let Some(mark) = self.active_mark()
            && let Some(canvas) = Canvas::new(dc)
        {
            canvas.clip(clip);
            canvas.clip(area);
            draw_mark(&canvas, area, mark, clip);
        }
        if tool == Tool::Select
            && let Some(mark @ Mark::Shape { bounds, .. }) = self.selected.and_then(|i| self.marks.get(i))
            && let Some(canvas) = Canvas::new(dc)
        {
            canvas.clip(clip);
            let shape = bounds.pixels(area);
            let rect = geometry.selection_rect(shape);
            let (x, y) = (rect.left as f32, rect.top as f32);
            let (w, h) = (
                (rect.right - rect.left) as f32,
                (rect.bottom - rect.top) as f32,
            );
            let outline = 0xff176889;
            let line = 1.6 * geometry.dpi;
            canvas.rectangle(x, y, w, line, outline);
            canvas.rectangle(x, y + h - line, w, line, outline);
            canvas.rectangle(x, y, line, h, outline);
            canvas.rectangle(x + w - line, y, line, h, outline);
            for (_, point) in handles(rect).into_iter().filter(|_| mark.appearance_info().is_none()) {
                canvas.ellipse(
                    around(point, geometry.px(9.0)),
                    0xfff6fbff,
                    outline,
                    2.4 * geometry.dpi,
                );
            }
            if let Some(bin) = geometry.trash(shape) {
                canvas.ellipse(bin, 0xffffede9, 0xffb94142, 1.8 * geometry.dpi);
                icons::draw_on(
                    &canvas,
                    Glyph::Trash,
                    bin,
                    23.0 * geometry.dpi,
                    COLORREF(0x4535ad),
                );
            }
        }
    }
}

fn draw_mark(canvas: &Canvas, area: RECT, mark: &Mark, clip: RECT) {
    if mark.appearance_info().is_some() { return; }
    match mark {
        Mark::Stroke {
            style,
            variable,
            points, ..
        } => {
            let scale = (area.right - area.left).min(area.bottom - area.top) as f32;
            let width = style.width * scale;
            let points = stroke_points_in_clip(points, area, clip, width);
            let samples = stroke_samples(points, area, width, *variable, mark.external_id().is_none());
            draw_stroke_clipped(
                canvas,
                &samples,
                canvas::argb(COLORREF(style.color), style.opacity),
                clip,
                *variable,
            );
        }
        Mark::Shape {
            style,
            staff,
            bounds, ..
        } => {
            let rect = bounds.pixels(area);
            let (x, y) = (rect.left as f32, rect.top as f32);
            let (w, h) = (
                (rect.right - rect.left) as f32,
                (rect.bottom - rect.top) as f32,
            );
            let color = canvas::argb(COLORREF(style.color), style.opacity);
            if *staff {
                let line_height = ((area.right - area.left) as f32 * style.width)
                    .clamp(0.65, h / 5.0 + 0.65)
                    .min(h);
                for line in 0..5 {
                    canvas.rectangle(
                        x,
                        y + (h - line_height) * line as f32 / 4.0,
                        w,
                        line_height,
                        color,
                    );
                }
            } else {
                canvas.rectangle(x, y, w, h, color);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StrokeSample {
    x: f32,
    y: f32,
    radius: f32,
}

impl StrokeSample {
    fn towards(self, end: Self, t: f32) -> Self {
        Self {
            x: self.x + (end.x - self.x) * t,
            y: self.y + (end.y - self.y) * t,
            radius: self.radius + (end.radius - self.radius) * t,
        }
    }

    fn distance(self, end: Self) -> f32 {
        (self.x - end.x).hypot(self.y - end.y)
    }
}

fn stroke_points_in_clip(points: &[Point], area: RECT, clip: RECT, width: f32) -> &[Point] {
    if points.len() < 8 { return points; }
    let w = (area.right - area.left).max(1) as f32;
    let h = (area.bottom - area.top).max(1) as f32;
    // Padding covers the widest pressure sample and antialiasing. Curves stay
    // inside the union of their local control points.
    let pad = width.max(1.0) + 2.0;
    let left = ((clip.left - area.left) as f32 - pad) / w;
    let right = ((clip.right - area.left) as f32 + pad) / w;
    let top = ((clip.top - area.top) as f32 - pad) / h;
    let bottom = ((clip.bottom - area.top) as f32 + pad) / h;
    // A quadratic can cut a corner even if neither of the two straight
    // segments touches the clip, so also test their three-point bounds.
    let touches_curve = |triple: &[Point]| {
        let [a, b, c] = [triple[0], triple[1], triple[2]];
        a.x.max(b.x).max(c.x) >= left && a.x.min(b.x).min(c.x) <= right
            && a.y.max(b.y).max(c.y) >= top && a.y.min(b.y).min(c.y) <= bottom
    };
    let Some(first) = points.windows(3).position(touches_curve) else { return &[] };
    let last = points.windows(3).rposition(touches_curve).unwrap_or(first);
    // Keep enough neighboring points to preserve pressure and smoothing at
    // both ends of the visible portion.
    &points[first.saturating_sub(3)..(last + 6).min(points.len())]
}

fn stroke_samples(points: &[Point], area: RECT, width: f32, variable: bool, smooth: bool) -> Vec<StrokeSample> {
    let (w, h) = (
        (area.right - area.left) as f32,
        (area.bottom - area.top) as f32,
    );
    let raw: Vec<_> = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let factor = if variable {
                let before = points[i.saturating_sub(1)].pressure;
                let after = points[(i + 1).min(points.len() - 1)].pressure;
                let pressure = ((before + 2.0 * p.pressure + after) / 4.0).clamp(0.0, 1.0);
                0.18 + 1.72 * pressure
            } else {
                1.0
            };
            StrokeSample {
                x: area.left as f32 + p.x * w,
                y: area.top as f32 + p.y * h,
                radius: (width * factor / 2.0).max(0.4),
            }
        })
        .collect();
    if !smooth || raw.len() < 3 {
        return raw;
    }

    let mut smoothed = Vec::with_capacity(raw.len() * 2);
    smoothed.push(raw[0]);
    for window in raw.windows(3) {
        let [previous, center, next] = [window[0], window[1], window[2]];
        let incoming = (center.x - previous.x, center.y - previous.y);
        let outgoing = (next.x - center.x, next.y - center.y);
        let cosine_scaled = incoming.0 * outgoing.0 + incoming.1 * outgoing.1;
        if cosine_scaled < 0.15 * previous.distance(center) * center.distance(next) {
            // Keep intentional corners and pen reversals, which carry meaning in musical notation.
            smoothed.push(center);
            continue;
        }
        let start = previous.towards(center, 0.5);
        let end = center.towards(next, 0.5);
        let segments = ((start.distance(center) + center.distance(end)) / 3.5)
            .ceil()
            .clamp(1.0, 12.0) as u32;
        for segment in 0..=segments {
            let t = segment as f32 / segments as f32;
            smoothed.push(start.towards(center, t).towards(center.towards(end, t), t));
        }
    }
    smoothed.push(raw[raw.len() - 1]);
    smoothed
}

fn stroke_quads(samples: &[StrokeSample]) -> impl Iterator<Item = [PointF; 4]> + '_ {
    samples.windows(2).filter_map(|segment| {
        let [a, b] = [segment[0], segment[1]];
        let length = a.distance(b);
        if length < 0.01 {
            return None;
        }
        let (nx, ny) = (-(b.y - a.y) / length, (b.x - a.x) / length);
        let point = |p: StrokeSample, sign: f32| PointF {
            X: p.x + nx * p.radius * sign,
            Y: p.y + ny * p.radius * sign,
        };
        Some([point(a, 1.0), point(a, -1.0), point(b, -1.0), point(b, 1.0)])
    })
}

fn highlighter_polygons(samples: &[StrokeSample]) -> impl Iterator<Item = [PointF; 8]> + '_ {
    samples
        .iter()
        .enumerate()
        .map(|(index, &end)| {
            let start = samples[index.saturating_sub(1)];
            let nib = |sample: StrokeSample| {
                let r = sample.radius;
                let c = r * 0.65;
                [
                    (-c, -r),
                    (c, -r),
                    (r, -c),
                    (r, c),
                    (c, r),
                    (-c, r),
                    (-r, c),
                    (-r, -c),
                ]
                .map(|(x, y)| PointF {
                    X: sample.x + x,
                    Y: sample.y + y,
                })
            };
            (nib(start), nib(end))
        })
        .flat_map(|(start, end)| {
            // Sweep the beveled nib along the segment, keeping all figures wound alike.
            let dx = end[0].X - start[0].X;
            let dy = end[0].Y - start[0].Y;
            std::iter::once(end).chain((0..8).filter_map(move |i| {
                let next = (i + 1) % 8;
                let edge_x = start[next].X - start[i].X;
                let edge_y = start[next].Y - start[i].Y;
                (edge_x * dy - edge_y * dx > 0.0).then_some([
                    start[i],
                    start[next],
                    end[next],
                    end[i],
                    end[i],
                    end[i],
                    end[i],
                    end[i],
                ])
            }))
        })
}

fn draw_stroke_clipped(
    canvas: &Canvas,
    samples: &[StrokeSample],
    color: u32,
    clip: RECT,
    variable: bool,
) {
    if samples.is_empty() || color >> 24 == 0 {
        return;
    }
    let dots = || samples.iter().filter(|sample| {
        sample.x + sample.radius >= clip.left as f32
            && sample.x - sample.radius <= clip.right as f32
            && sample.y + sample.radius >= clip.top as f32
            && sample.y - sample.radius <= clip.bottom as f32
    }).map(|sample| (sample.x, sample.y, sample.radius));
    let quads = || stroke_quads(samples).filter(|quad| polygon_overlaps(quad, clip));
    let highlighter = || highlighter_polygons(samples).filter(|polygon| polygon_overlaps(polygon, clip));
    let mut dirty = RECT { left: clip.right, top: clip.bottom, right: clip.left, bottom: clip.top };
    for sample in samples {
        dirty.left = dirty.left.min((sample.x - sample.radius).floor() as i32 - 2);
        dirty.top = dirty.top.min((sample.y - sample.radius).floor() as i32 - 2);
        dirty.right = dirty.right.max((sample.x + sample.radius).ceil() as i32 + 2);
        dirty.bottom = dirty.bottom.max((sample.y + sample.radius).ceil() as i32 + 2);
    }
    dirty.left = dirty.left.max(clip.left);
    dirty.top = dirty.top.max(clip.top);
    dirty.right = dirty.right.min(clip.right);
    dirty.bottom = dirty.bottom.min(clip.bottom);
    let solid = color | 0xff00_0000;
    if canvas.stroke_group(dirty, (color >> 24) as u8, |canvas| {
        if variable {
            canvas.opaque_stroke(quads(), dots(), solid);
        } else {
            canvas.opaque_stroke(highlighter(), std::iter::empty(), solid);
        }
    }) {
        return;
    }
    let Some(path) = Path::new() else { return };
    if !variable {
        for polygon in highlighter() {
            path.polygon(&polygon);
        }
        canvas.fill_path(&path, color);
        return;
    }
    for quad in quads() {
        path.polygon(&quad);
    }
    for (x, y, radius) in dots() {
        path.dot(x, y, radius);
    }
    // Fill all segments together so a translucent stroke has uniform opacity at its joins.
    canvas.fill_path(&path, color);
}

fn polygon_overlaps(points: &[PointF], clip: RECT) -> bool {
    points.iter().any(|p| p.X >= clip.left as f32)
        && points.iter().any(|p| p.X <= clip.right as f32)
        && points.iter().any(|p| p.Y >= clip.top as f32)
        && points.iter().any(|p| p.Y <= clip.bottom as f32)
}

impl Mark {
    pub(crate) fn append_pdf(&self, out: &mut String, area: RECT) -> std::fmt::Result {
        use std::fmt::Write;
        let style = match self {
            Self::Stroke { style, .. } | Self::Shape { style, .. } => style,
        };
        if style.opacity == 0 {
            return Ok(());
        }
        let channel = |shift| ((style.color >> shift) & 255u32) as f32 / 255.0;
        writeln!(
            out,
            "/SD{} gs {:.5} {:.5} {:.5} rg",
            style.opacity,
            channel(0),
            channel(8),
            channel(16)
        )?;
        match self {
            Self::Stroke {
                variable, points, ..
            } => {
                let scale = (area.right - area.left).min(area.bottom - area.top) as f32;
                let samples = stroke_samples(points, area, style.width * scale, *variable, self.external_id().is_none());
                if !variable {
                    for polygon in highlighter_polygons(&samples) {
                        let [first, rest @ ..] = polygon;
                        writeln!(out, "{:.3} {:.3} m", first.X, first.Y)?;
                        for point in rest {
                            writeln!(out, "{:.3} {:.3} l", point.X, point.Y)?;
                        }
                        writeln!(out, "h")?;
                    }
                    return writeln!(out, "f");
                }
                for [a, b, c, d] in stroke_quads(&samples) {
                    writeln!(
                        out,
                        "{:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l {:.3} {:.3} l h",
                        a.X, a.Y, b.X, b.Y, c.X, c.Y, d.X, d.Y
                    )?;
                }
                for StrokeSample { x, y, radius: r } in samples {
                    let k = r * 0.552_284_8;
                    writeln!(out, "{:.3} {:.3} m", x + r, y)?;
                    for (a, b, c, d, e, f) in [
                        (x + r, y + k, x + k, y + r, x, y + r),
                        (x - k, y + r, x - r, y + k, x - r, y),
                        (x - r, y - k, x - k, y - r, x, y - r),
                        (x + k, y - r, x + r, y - k, x + r, y),
                    ] {
                        writeln!(out, "{a:.3} {b:.3} {c:.3} {d:.3} {e:.3} {f:.3} c")?;
                    }
                    writeln!(out, "h")?;
                }
            }
            Self::Shape { staff, bounds, .. } => {
                let rect = bounds.pixels(area);
                let (x, y) = (rect.left, rect.top as f32);
                let (w, h) = (rect.right - rect.left, (rect.bottom - rect.top) as f32);
                if *staff {
                    let line = ((area.right - area.left) as f32 * style.width)
                        .clamp(0.65, h / 5.0 + 0.65)
                        .min(h);
                    for number in 0..5 {
                        let top = y + (h - line) * number as f32 / 4.0;
                        writeln!(out, "{x} {top:.3} {w} {line:.3} re")?;
                    }
                } else {
                    writeln!(out, "{x} {y:.3} {w} {h:.3} re")?;
                }
            }
        }
        writeln!(out, "f")
    }

    pub(crate) fn opacity(&self) -> u8 {
        match self {
            Self::Stroke { style, .. } | Self::Shape { style, .. } => style.opacity,
        }
    }
}

fn distance(point: Point, start: Point, end: Point) -> f32 {
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((point.x - start.x) * dx + (point.y - start.y) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (point.x - (start.x + t * dx)).hypot(point.y - (start.y + t * dy))
}

fn resize_axis(start: f32, length: f32, delta: f32, handle: i32, min: f32) -> (f32, f32) {
    let end = start + length;
    match handle {
        -1 => {
            let low = (start + delta).clamp(0.0, (end - min).max(0.0));
            (low, end - low)
        }
        1 => (start, (length + delta).clamp(min, (1.0 - start).max(min))),
        _ => (start, length),
    }
}

fn handles(rect: RECT) -> impl Iterator<Item = ((i32, i32), POINT)> {
    let x = [rect.left, (rect.left + rect.right) / 2, rect.right];
    let y = [rect.top, (rect.top + rect.bottom) / 2, rect.bottom];
    (-1i32..=1).flat_map(move |dy| {
        (-1i32..=1).filter_map(move |dx| {
            (dx != 0 || dy != 0).then_some((
                (dx, dy),
                POINT {
                    x: x[(dx + 1) as usize],
                    y: y[(dy + 1) as usize],
                },
            ))
        })
    })
}

fn around(point: POINT, radius: i32) -> RECT {
    RECT {
        left: point.x - radius,
        top: point.y - radius,
        right: point.x + radius,
        bottom: point.y + radius,
    }
}

impl InkArea {
    fn px(self, dip: f32) -> i32 {
        (dip * self.dpi).round().max(1.0) as i32
    }

    fn selection_rect(self, rect: RECT) -> RECT {
        let minimum = self.px(54.0);
        let extend = |start: i32, end: i32| {
            let space = (minimum - (end - start)).max(0);
            (start - space / 2, end + space - space / 2)
        };
        let (left, right) = extend(rect.left, rect.right);
        let (top, bottom) = extend(rect.top, rect.bottom);
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn trash(self, rect: RECT) -> Option<RECT> {
        let visible = self.viewport;
        if rect.bottom <= visible.top
            || rect.top >= visible.bottom
            || rect.right <= visible.left
            || rect.left >= visible.right
        {
            return None;
        }
        let rect = self.selection_rect(rect);
        let radius = self.px(22.0);
        let gap = self.px(15.0);
        let above = rect.top - radius - gap;
        let below = rect.bottom + radius + gap;
        let x = (rect.left + rect.right) / 2;
        let y = if above - radius >= visible.top {
            above
        } else {
            below
        };
        let x = x.clamp(
            visible.left + radius,
            (visible.right - radius).max(visible.left + radius),
        );
        let y = y.clamp(
            visible.top + radius,
            (visible.bottom - radius).max(visible.top + radius),
        );
        Some(around(POINT { x, y }, radius))
    }

    fn resize_hit(self, rect: RECT, position: POINT) -> Option<(i32, i32)> {
        let radius = self.px(21.0);
        handles(self.selection_rect(rect))
            .map(|(handle, point)| {
                (
                    handle,
                    (point.x - position.x).pow(2) + (point.y - position.y).pow(2),
                )
            })
            .filter(|(_, distance)| *distance <= radius * radius)
            .min_by_key(|(_, distance)| *distance)
            .map(|(handle, _)| handle)
    }
}

fn contains(area: RECT, point: POINT) -> bool {
    point.x >= area.left && point.x < area.right && point.y >= area.top && point.y < area.bottom
}

fn pen_sample(hwnd: HWND, info: &POINTER_PEN_INFO) -> (POINT, f32) {
    let mut position = info.pointerInfo.ptPixelLocation;
    let _ = unsafe { ScreenToClient(hwnd, &mut position) };
    let pressure = if info.penMask & PEN_MASK_PRESSURE != 0 {
        (info.pressure as f32 / 1024.0).clamp(0.0, 1.0)
    } else {
        0.5
    };
    (position, pressure)
}

fn pixel(x: f32, y: f32) -> POINT {
    POINT {
        x: x.round() as i32,
        y: y.round() as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_selection_moves_deletes_and_undoes_without_resizing() {
        for kind in [AppearanceKind::Ink, AppearanceKind::InkGroup] {
            check_appearance_undo(kind);
        }
    }

    fn check_appearance_undo(kind: AppearanceKind) {
        let area = RECT { left: 0, top: 0, right: 1000, bottom: 1000 };
        let settings = Settings::default();
        let original = Mark::appearance((41,0), kind, [0.2,0.2], [0.4,0.4]);
        let mut ink = Ink::default();
        let scratch = data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        ink.bind_with_import(Some(scratch.0.join("proxy.json")), &saver, std::slice::from_ref(&original)).unwrap();
        let originals = [original];
        assert!(ink.select_shape(area, POINT { x: 300, y: 300 }));
        assert!(ink.begin(1, area, POINT { x: 200, y: 200 }, 0.5, Tool::Select, &settings));
        ink.contact_update(1, area, POINT { x: 300, y: 300 });
        assert!(ink.appearance_edits(&originals).is_empty(), "don't render each sample");
        ink.complete_contact();
        let edits = ink.appearance_edits(&originals);
        assert_eq!(edits.len(), 1);
        let [x,y] = edits[0].origin.unwrap();
        assert!((x-0.3).abs() < 1e-5 && (y-0.3).abs() < 1e-5);
        let Mark::Shape {bounds, ..} = &ink.marks[0] else { panic!("missing appearance"); };
        assert!((bounds.w-0.2).abs() < 1e-5 && (bounds.h-0.2).abs() < 1e-5);
        assert!(ink.select_shape(area, POINT { x: 400, y: 400 }));
        assert!(ink.delete_selected_shape());
        assert_eq!(ink.appearance_edits(&originals)[0].origin,None);
        ink.undo();
        assert_eq!(ink.appearance_edits(&originals), edits);
        ink.undo();
        assert!(ink.appearance_edits(&originals).is_empty());
        ink.redo();
        assert_eq!(ink.appearance_edits(&originals), edits);
    }


    #[test]
    fn thin_staff_keeps_large_handles_separate_at_high_dpi() {
        let page = RECT {
            left: 0,
            top: 0,
            right: 900,
            bottom: 700,
        };
        let geometry = InkArea {
            page,
            viewport: page,
            dpi: 1.5,
        };
        let staff = RECT {
            left: 250,
            top: 300,
            right: 510,
            bottom: 321,
        };
        let control = geometry.selection_rect(staff);
        assert!(control.bottom - control.top >= 81);
        let top = POINT {
            x: control.left,
            y: control.top,
        };
        let bottom = POINT {
            x: control.left,
            y: control.bottom,
        };
        assert_eq!(geometry.resize_hit(staff, top), Some((-1, -1)));
        assert_eq!(geometry.resize_hit(staff, bottom), Some((-1, 1)));
        let trash = geometry.trash(staff).unwrap();
        assert_eq!(trash.right - trash.left, 66);
        assert!(trash.bottom + geometry.px(9.0) < control.top);
    }

    #[test]
    fn clipped_thick_stroke_keeps_the_visible_pressure_samples() {
        let points: Vec<_> = (0..100).map(|i| Point {
            x: i as f32 / 100.0,
            y: if i % 5 == 0 { 0.53 } else { 0.5 },
            pressure: (i % 9) as f32 / 8.0,
        }).collect();
        let area = RECT { left: 0, top: 0, right: 2000, bottom: 1000 };
        let clip = RECT { left: 1780, top: 400, right: 2000, bottom: 650 };
        let clipped = stroke_points_in_clip(&points, area, clip, 80.0);
        assert!(clipped.len() < points.len() / 2);
        let visible = |p: &StrokeSample| p.x + p.radius >= clip.left as f32;
        let full: Vec<_> = stroke_samples(&points, area, 80.0, true, true).into_iter()
            .filter(visible).map(|p| (p.x, p.y, p.radius)).collect();
        let optimised: Vec<_> = stroke_samples(clipped, area, 80.0, true, true).into_iter()
            .filter(visible).map(|p| (p.x, p.y, p.radius)).collect();
        assert_eq!(full, optimised);
    }

    #[test]
    fn active_stroke_damages_only_the_recent_segment_at_high_zoom() {
        let scratch = data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(scratch.0.join("stroke.json")), &saver)
            .unwrap();
        let page = RECT {
            left: -800,
            top: -1100,
            right: 1800,
            bottom: 2300,
        };
        let viewport = RECT {
            left: 0,
            top: 0,
            right: 900,
            bottom: 1200,
        };
        let revision = ink.layer_version();
        ink.begin(
            1,
            page,
            POINT { x: 120, y: 150 },
            0.6,
            Tool::Pen,
            &Settings::default(),
        );
        let first = ink.take_damage(page, viewport).unwrap();
        assert!(first.right - first.left < 40);
        ink.contact_update(1, page, POINT { x: 140, y: 158 });
        ink.contact_update(1, page, POINT { x: 160, y: 170 });
        ink.contact_update(1, page, POINT { x: 165, y: 170 });
        let next = ink.take_damage(page, viewport).unwrap();
        assert!(next.left < 120 && next.right > 165);
        assert!(next.right - next.left < 90);
        assert_eq!(ink.layer_version(), revision);
        assert_eq!(revision.count, 0);
        ink.cancel_contact();
        assert_eq!(ink.layer_version().append_from(Some(revision)), Some(0));
        assert_eq!(ink.layer_version().count, 1);
    }

    #[test]
    fn dragging_a_new_staff_on_zoomed_page_does_not_invalidate_committed_ink() {
        let scratch = data::Scratch::new();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(scratch.0.join("staff.json")), &saver).unwrap();
        let page = RECT { left: -800, top: -1100, right: 1800, bottom: 2300 };
        let viewport = RECT { left: 0, top: 0, right: 900, bottom: 1200 };
        let settings = Settings::default();
        assert!(ink.begin(1, page, POINT { x: 100, y: 120 }, 0.6, Tool::Pen, &settings));
        ink.cancel_contact();
        ink.take_damage(page, viewport);
        let committed = ink.layer_version();

        assert!(ink.begin(2, page, POINT { x: 120, y: 150 }, 0.5, Tool::Staff, &settings));
        let initial = ink.take_damage(page, viewport).unwrap();
        assert_eq!(ink.layer_version(), committed);
        assert!(initial.bottom - initial.top < 200);
        assert!(matches!(ink.active_mark(), Some(Mark::Shape { staff: true, .. })));

        ink.contact_update(2, page, POINT { x: 420, y: 240 });
        let replace_default = ink.take_damage(page, viewport).unwrap();
        assert!(replace_default.right >= initial.right);
        assert!(replace_default.bottom >= initial.bottom);
        ink.contact_update(2, page, POINT { x: 350, y: 195 });
        let shrink = ink.take_damage(page, viewport).unwrap();
        assert!(shrink.left < 120 && shrink.right > 420);
        assert!(shrink.top < 150 && shrink.bottom > 240);
        assert!(shrink.right - shrink.left < 330);
        assert!(shrink.bottom - shrink.top < 120);
        assert_eq!(ink.layer_version(), committed);

        assert!(ink.complete_contact());
        assert!(ink.active_mark().is_none());
        assert_eq!(ink.layer_version().count, 2);
        assert_eq!(ink.layer_version().append_from(Some(committed)), Some(1));
        assert!(ink.has_selected_shape());
        ink.undo();
        assert_eq!(ink.layer_version().count, 1);
    }

    #[test]
    fn completing_a_rectangle_selects_it_immediately() {
        let scratch = data::Scratch::new();
        let area = RECT {
            right: 800,
            bottom: 1200,
            ..RECT::default()
        };
        let settings = Settings::default();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(scratch.0.join("rectangle.json")), &saver).unwrap();
        let start = POINT { x: 200, y: 300 };
        assert!(ink.begin(1, area, start, 0.5, Tool::Rectangle, &settings));
        assert!(ink.complete_contact());
        assert!(ink.has_selected_shape());
        assert!(matches!(ink.marks.as_slice(), [Mark::Shape { staff: false, .. }]));
    }

    #[test]
    fn eraser_removes_strokes_and_selected_shapes_have_independent_handles() {
        let scratch = data::Scratch::new();
        let area = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 1200,
        };
        let settings = Settings::default();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(scratch.0.join("shape.json")), &saver)
            .unwrap();
        let point = POINT { x: 200, y: 300 };
        ink.begin(1, area, point, 0.5, Tool::Staff, &settings);
        assert!(ink.complete_contact());
        assert!(ink.has_selected_shape());
        let inside = POINT { x: 250, y: 325 };
        ink.begin(1, area, inside, 0.6, Tool::Pen, &settings);
        ink.cancel_contact();
        ink.begin(1, area, inside, 0.6, Tool::Eraser, &settings);
        ink.cancel_contact();
        assert!(ink.select_shape(area, inside));
        assert_eq!(ink.marks.len(), 1);
        let Mark::Shape {
            bounds: original, ..
        } = ink.marks[0]
        else {
            panic!("missing shape")
        };
        let rect = original.pixels(area);
        assert!(ink.begin(
            1,
            area,
            POINT {
                x: rect.left,
                y: rect.top
            },
            0.5,
            Tool::Select,
            &settings
        ));
        ink.contact_update(
            1,
            area,
            POINT {
                x: rect.left - 30,
                y: rect.top - 20,
            },
        );
        ink.cancel_contact();
        let Mark::Shape {
            bounds: resized, ..
        } = ink.marks[0]
        else {
            panic!("missing resized shape")
        };
        assert!(resized.w > original.w && resized.h > original.h && resized.x < original.x);
        let bin = InkArea::from(area).trash(resized.pixels(area)).unwrap();
        ink.begin(
            1,
            area,
            POINT {
                x: (bin.left + bin.right) / 2,
                y: (bin.top + bin.bottom) / 2,
            },
            0.5,
            Tool::Select,
            &settings,
        );
        ink.cancel_contact();
        assert!(ink.marks.is_empty());
        ink.undo();
        assert_eq!(ink.marks.len(), 1);
        assert!(ink.select_shape(area, inside));
        assert!(ink.delete_selected_shape());
        assert!(ink.marks.is_empty());
        ink.undo();
        assert_eq!(ink.marks.len(), 1);
    }

    #[test]
    fn reloads_marks_with_pressure_and_preserves_shape_edits() {
        let scratch = data::Scratch::new();
        let path = scratch.0.join("page.json");
        let area = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 1200,
        };
        let settings = Settings::default();
        let saver = Saver::start(None).unwrap();
        let mut ink = Ink::default();
        ink.bind(Some(path.clone()), &saver).unwrap();
        ink.begin(1, area, POINT { x: 200, y: 90 }, 0.15, Tool::Pen, &settings);
        ink.update(Point {
            x: 0.4,
            y: 0.12,
            pressure: 0.8,
        });
        ink.cancel_contact();
        ink.begin(
            1,
            area,
            POINT { x: 320, y: 360 },
            0.5,
            Tool::Staff,
            &settings,
        );
        ink.update(Point {
            x: 0.76,
            y: 0.38,
            pressure: 0.5,
        });
        ink.cancel_contact();
        ink.save(&saver).unwrap();

        let mut reloaded = Ink::default();
        reloaded.bind(Some(path.clone()), &saver).unwrap();
        assert!(matches!(&reloaded.marks[0], Mark::Stroke { points, .. }
            if points[0].pressure == 0.15 && points[1].pressure == 0.8));
        reloaded.begin(
            1,
            area,
            POINT { x: 395, y: 405 },
            0.5,
            Tool::Select,
            &settings,
        );
        reloaded.update(Point {
            x: 0.57,
            y: 0.5,
            pressure: 0.5,
        });
        reloaded.cancel_contact();
        reloaded.save(&saver).unwrap();
        assert!(
            matches!(reloaded.marks[1], Mark::Shape { staff: true, bounds, .. } if bounds.y > 0.4)
        );
        reloaded.undo();
        assert!(
            matches!(reloaded.marks[1], Mark::Shape { staff: true, bounds, .. } if bounds.y < 0.4)
        );
        reloaded.redo();
        assert!(matches!(reloaded.marks[1], Mark::Shape { bounds, .. } if bounds.y > 0.4));
        reloaded.save(&saver).unwrap();
        let start = std::time::Instant::now();
        while matches!(saver.status(), SaveStatus::Saving) {
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(matches!(saver.status(), SaveStatus::Idle));
        let (saved, _, _) = data::read_page::<PageMarks>(&path).unwrap();
        assert!(matches!(saved.marks[1], Mark::Shape { bounds, .. } if bounds.y > 0.4));
    }

    #[test]
    fn pressure_curve_is_smooth_and_keeps_the_input_endpoints() {
        let points = [
            Point {
                x: 0.1,
                y: 0.2,
                pressure: 0.05,
            },
            Point {
                x: 0.18,
                y: 0.25,
                pressure: 0.2,
            },
            Point {
                x: 0.25,
                y: 0.26,
                pressure: 0.85,
            },
            Point {
                x: 0.5,
                y: 0.3,
                pressure: 1.0,
            },
        ];
        let rect = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 1200,
        };
        let sample = stroke_samples(&points, rect, 4.0, true, true);
        assert!(sample.len() > points.len());
        assert_eq!(sample.first().unwrap().x, 80.0);
        assert_eq!(sample.last().unwrap().x, 400.0);
        assert!(
            sample
                .windows(2)
                .all(|pair| pair[0].radius <= pair[1].radius)
        );
    }

    #[test]
    fn translucent_stroke_has_no_seams_at_joins() {
        use windows::Win32::Graphics::Gdi::*;
        let _startup = canvas::Startup::new().unwrap();
        let (width, height) = (80, 48);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let dib = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let original = SelectObject(dc, dib.into());
            let rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            for variable in [true, false] {
                FillRect(dc, &rect, HBRUSH(GetStockObject(WHITE_BRUSH).0));
                {
                    let canvas = Canvas::new(dc).unwrap();
                    let stroke = [10.0, 24.0, 40.0, 60.0].map(|x| StrokeSample {
                        x,
                        y: 20.0,
                        radius: 6.0,
                    });
                    draw_stroke_clipped(&canvas, &stroke, 0x80ffb400, rect, variable);
                }
                let _ = GdiFlush();
                let sample = |x, y| *bits.cast::<u32>().add((y * width + x) as usize) & 0x00ff_ffff;
                let center = sample(17, 20);
                assert_eq!(sample(24, 20), center);
                assert_eq!(sample(17, 4), 0xffffff);
                assert!((110..=145).contains(&(center & 255)));
                // Near the first endpoint the beveled nib reaches farther than a round tip.
                assert_eq!(sample(5, 16) != 0xffffff, !variable);
            }
            SelectObject(dc, original);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
        }
    }
}
