use crate::icons::Glyph;
use crate::ink::Tool;
use std::f32::consts::TAU;
use std::time::Instant;
use windows::Win32::Foundation::{POINT, RECT};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    Tool(Tool),
    Settings,
    Undo,
    Redo,
    Fullscreen,
    Open,
    Library,
    Metronome,
    Tuner,
    ToolOptions(Tool),
    Shapes,
    Back,
}

impl Command {
    pub fn icon(self) -> Glyph {
        match self {
            Self::Tool(Tool::Hand) => Glyph::Move,
            Self::Tool(Tool::Pen) => Glyph::Pencil,
            Self::Tool(Tool::Highlighter) => Glyph::Highlighter,
            Self::Tool(Tool::Eraser) => Glyph::Eraser,
            Self::Tool(Tool::Staff) => Glyph::Staff,
            Self::Metronome => Glyph::Metronome,
            Self::Tool(Tool::Rectangle) => Glyph::Square,
            Self::Tool(Tool::Select) => Glyph::Pointer,
            Self::Settings => Glyph::Sliders,
            Self::Undo => Glyph::Undo,
            Self::Redo => Glyph::Redo,
            Self::Fullscreen => Glyph::Expand,
            Self::Open | Self::Library => Glyph::BookOpen,
            Self::Tuner => Glyph::Gauge,
            Self::ToolOptions(_) => Glyph::Sliders,
            Self::Shapes => Glyph::Shapes,
            Self::Back => Glyph::ChevronLeft,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tool(Tool::Hand) => tr!("Sfoglia", "Browse"),
            Self::Tool(Tool::Pen) => tr!("Penna", "Pen"),
            Self::Tool(Tool::Highlighter) => tr!("Evidenzia", "Highlight"),
            Self::Tool(Tool::Eraser) => tr!("Gomma", "Eraser"),
            Self::Tool(Tool::Staff) => tr!("Rigo", "Staff"),
            Self::Tool(Tool::Rectangle) => tr!("Rettangolo", "Rectangle"),
            Self::Tool(Tool::Select) => tr!("Seleziona", "Select"),
            Self::Settings => tr!("Opzioni", "Options"),
            Self::Undo => tr!("Annulla", "Cancel"),
            Self::Redo => tr!("Ripeti", "Redo"),
            Self::Fullscreen => tr!("Schermo", "Screen"),
            Self::Open => tr!("Apri PDF", "Open PDF"),
            Self::Library => tr!("Scalette", "Setlists"),
            Self::Metronome => tr!("Metronomo", "Metronome"),
            Self::Tuner => tr!("Accordatore", "Tuner"),
            Self::ToolOptions(_) => tr!("Opzioni dello strumento", "Tool options"),
            Self::Shapes => tr!("Altro", "More"),
            Self::Back => tr!("Indietro", "Back"),
        }
    }
}

const PEN_ANGLE: f32 = -TAU / 4.0;
const STUDIO: [Command; 8] = [
    Command::Tool(Tool::Pen),
    Command::Tool(Tool::Highlighter),
    Command::Tool(Tool::Eraser),
    Command::Tool(Tool::Select),
    Command::Tool(Tool::Staff),
    Command::Shapes,
    Command::Metronome,
    Command::Tuner,
];

const SHAPES: [Command; 2] = [Command::Tool(Tool::Rectangle), Command::Back];
// Reserve the peak fan extent, including options badges and the shadow.
// At the settled endpoint the ring and buttons keep their existing dimensions.
const OPEN_SPAN: f32 = 179.0;
const FAN_SPRING: f32 = 1.3;
const FAN_DURATION: f32 = 0.20;
const MAX_FLING_SPEED: f32 = 5600.0;
// Exponential velocity decay per second: 60% lower than the previous 3.9.
const FLING_DRAG: f32 = 1.55;
const HUB_MARGIN: f32 = 37.0;
// Keep the full gradient and compatibility fallback inside the damage bounds.
pub(crate) const SHADOW_SPREAD: f32 = 10.0;
// Compatibility fallback only if a native gradient brush cannot be created.
pub(crate) const SHADOW_LAYERS: [(f32, u8); 5] =
    [(10.0, 3), (7.0, 5), (5.0, 7), (3.0, 10), (1.0, 12)];

pub(crate) fn shadow_rect(rect: RECT, scale: f32, spread: f32) -> RECT {
    let spread = (spread * scale).ceil() as i32;
    let offset = (1.0 * scale).round() as i32;
    RECT {
        left: rect.left - spread,
        top: rect.top - spread + offset,
        right: rect.right + spread,
        bottom: rect.bottom + spread + offset,
    }
}

pub(crate) fn paint_bounds(rect: RECT, scale: f32) -> RECT {
    let shadow = shadow_rect(rect, scale, SHADOW_SPREAD);
    RECT {
        left: rect.left.min(shadow.left) - 1,
        top: rect.top.min(shadow.top) - 1,
        right: rect.right.max(shadow.right) + 1,
        bottom: rect.bottom.max(shadow.bottom) + 1,
    }
}
const RING_RADIUS: f32 = 116.0;
pub(crate) const CONNECTOR_ALPHA: u8 = 148; // 58%, matching B1
const CONNECTOR_RADIUS: f32 = 2.0;
const CONNECTOR_COUNT: usize = 4;
const HUB_ICON_TURN: f32 = TAU / 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IconPose {
    pub angle: f32,
    pub alpha: u8,
}

fn smoothstep(value: f32) -> f32 {
    let v = value.clamp(0.0, 1.0);
    v * v * (3.0 - 2.0 * v)
}

/// Share the fan's progress so interrupted/reversed clicks never jump icons.
/// The two glyphs rotate through a short overlapping dissolve; the hub stays still.
fn hub_poses(progress: f32) -> (IconPose, IconPose) {
    let outgoing = smoothstep(progress / 0.62);
    let incoming = smoothstep((progress - 0.38) / 0.62);
    (
        IconPose { angle: HUB_ICON_TURN * outgoing, alpha: ((1.0 - outgoing) * 255.0).round() as u8 },
        IconPose { angle: -HUB_ICON_TURN * (1.0 - incoming), alpha: (incoming * 255.0).round() as u8 },
    )
}

/// Four evenly spaced dots in the free radial gap. Use float coordinates,
/// not rounded rectangles, to retain a constant diameter and spacing at all DPI.
fn connector_dots(hub: RECT, item: RECT, scale: f32) -> Option<([(f32, f32, f32); CONNECTOR_COUNT], u8)> {
    let center = |r: RECT| ((r.left + r.right) as f32 * 0.5, (r.top + r.bottom) as f32 * 0.5);
    let radius = |r: RECT| (r.right - r.left).min(r.bottom - r.top) as f32 * 0.5;
    let (a, b) = (center(hub), center(item));
    let delta = sub(b, a);
    let distance = length(delta);
    let gap = distance - radius(hub) - radius(item);
    // Do not crowd the icons while the ring opens, closes or swaps its group.
    if scale <= 0.0 || gap < 28.0 * scale { return None; }
    let direction = mul(delta, 1.0 / distance);
    let points = std::array::from_fn(|i| {
        let along = radius(hub) + gap * (i + 1) as f32 / (CONNECTOR_COUNT + 1) as f32;
        let (x, y) = add(a, mul(direction, along));
        (x, y, CONNECTOR_RADIUS * scale)
    });
    let alpha = (f32::from(CONNECTOR_ALPHA) * smoothstep((gap / scale - 28.0) / 26.0)).round() as u8;
    (alpha > 0).then_some((points, alpha))
}
const RESTITUTION: f32 = 0.84;

#[derive(Default)]
enum Group {
    #[default]
    Tools,
    Shapes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Hub,
    Item(Command),
}

struct Grab {
    id: u32,
    target: Target,
    start: POINT,
    last: POINT,
    stamp: Instant,
    velocity: (f32, f32),
    drag: bool,
    pending: Vector,
    contact: Option<Vector>,
}

#[derive(Default)]
pub struct Radial {
    anchor: Option<(f32, f32)>,
    grab: Option<Grab>,
    velocity: (f32, f32),
    frame: Option<Instant>,
    progress: f32,
    display_scale: Option<f32>,
    pub open: bool,
    group: Group,
    next_group: Option<Group>,
    group_progress: f32,
    presented_document: bool,
    keep_during_load: bool,
}

impl Radial {
    pub fn fit_scale(viewport: RECT, scale: f32) -> f32 {
        scale
            .min((viewport.bottom - viewport.top - 2).max(1) as f32 / (2.0 * OPEN_SPAN))
            .min((viewport.right - viewport.left - 2).max(1) as f32 / (2.0 * OPEN_SPAN))
    }

    pub fn display_scale(&self, viewport: RECT, scale: f32) -> f32 {
        let base = Self::fit_scale(viewport, scale);
        self.display_scale.unwrap_or(base).min(base)
    }

    fn margin(&self, scale: f32) -> f32 {
        (HUB_MARGIN + (OPEN_SPAN - HUB_MARGIN) * self.expansion().min(1.0)) * scale
    }

    fn expansion(&self) -> f32 {
        // A bounded ease-out-back (about 6% overshoot). On closing, reversing
        // this same curve provides a brief outward anticipation before collapse.
        let p = self.progress.clamp(0.0, 1.0) - 1.0;
        1.0 + (FAN_SPRING + 1.0) * p.powi(3) + FAN_SPRING * p.powi(2)
    }

    fn center(&self, viewport: RECT, scale: f32) -> (f32, f32) {
        let (width, height) = (
            viewport.right - viewport.left,
            viewport.bottom - viewport.top,
        );
        let position = self
            .anchor
            .map(|(x, y)| {
                (
                    viewport.left as f32 + x * width as f32,
                    viewport.top as f32 + y * height as f32,
                )
            })
            .unwrap_or((
                viewport.right as f32 - 35.0 * scale,
                viewport.bottom as f32 - 38.0 * scale,
            ));
        limit(position, viewport, HUB_MARGIN * scale)
    }

    pub fn hub(&self, viewport: RECT, scale: f32) -> RECT {
        circle(self.center(viewport, scale), 25.0 * scale)
    }

    pub fn footprint(&self, viewport: RECT, scale: f32) -> RECT {
        let mut bounds = paint_bounds(self.hub(viewport, scale), scale);
        for rect in self
            .items(viewport, scale)
            .chain(self.options(viewport, scale))
            .map(|(_, rect)| rect)
        {
            let paint = paint_bounds(rect, scale);
            bounds.left = bounds.left.min(paint.left);
            bounds.top = bounds.top.min(paint.top);
            bounds.right = bounds.right.max(paint.right);
            bounds.bottom = bounds.bottom.max(paint.bottom);
        }
        bounds
    }

    pub(crate) fn hub_icon_poses(&self) -> (IconPose, IconPose) {
        hub_poses(self.progress)
    }

    pub(crate) fn connectors(&self, viewport: RECT, scale: f32)
        -> impl Iterator<Item = ([(f32, f32, f32); CONNECTOR_COUNT], u8)> {
        let hub = self.hub(viewport, scale);
        self.items(viewport, scale).filter_map(move |(_, item)| connector_dots(hub, item, scale))
    }

    pub fn items(&self, viewport: RECT, scale: f32) -> impl Iterator<Item = (Command, RECT)> {
        let center = self.center(viewport, scale);
        let level = if self.next_group.is_some() || self.group_progress > 0.0 {
            1.0 - self.group_progress
        } else { 1.0 };
        let progress = self.expansion() * level;
        let commands: &[Command] = if progress < 0.25 {
            &[]
        } else {
            match self.group {
                Group::Tools => &STUDIO[..],
                Group::Shapes => &SHAPES[..],
            }
        };
        commands
            .iter()
            .copied()
            .enumerate()
            .map(move |(index, command)| {
                let angle = ring_angle(index, commands.len());
                let center = offset_at(center, angle, RING_RADIUS * scale * progress);
                (command, circle(center, (24.0 + 9.0 * progress) * scale))
            })
    }

    pub fn options(&self, viewport: RECT, scale: f32) -> impl Iterator<Item = (Command, RECT)> {
        self.items(viewport, scale)
            .filter_map(move |(command, rect)| {
                let Command::Tool(tool) = command else {
                    return None;
                };
                if !tool.has_options() || self.expansion() * (1.0 - self.group_progress) < 0.8 {
                    return None;
                }
                let radius = (rect.right - rect.left) as f32 / 2.0;
                let overlap = radius * 0.14;
                let center = (rect.right as f32 - overlap, rect.bottom as f32 - overlap);
                Some((Command::ToolOptions(tool), circle(center, 11.0 * scale)))
            })
    }

    fn target(&self, viewport: RECT, scale: f32, point: POINT) -> Option<Target> {
        if hit(self.hub(viewport, scale), point) {
            return Some(Target::Hub);
        }
        self.options(viewport, scale)
            .chain(self.items(viewport, scale))
            .filter(|_| self.open && self.next_group.is_none() && self.group_progress == 0.0)
            .find_map(|(command, rect)| hit(rect, point).then_some(Target::Item(command)))
    }

    pub(crate) fn hover(&self, viewport: RECT, scale: f32, point: POINT) -> Option<(Target, RECT)> {
        if self.grab.is_some() || point.x < viewport.left || point.x >= viewport.right
            || point.y < viewport.top || point.y >= viewport.bottom { return None; }
        let hub = self.hub(viewport, scale);
        if hit(hub, point) { return Some((Target::Hub, hub)); }
        if !self.open || self.next_group.is_some() || self.group_progress != 0.0 { return None; }
        // Avoid walking the fan on the much more common moves over the page.
        let (x, y) = self.center(viewport, scale);
        let span = OPEN_SPAN * scale;
        if (point.x as f32 - x).abs() > span || (point.y as f32 - y).abs() > span { return None; }
        self.options(viewport, scale).chain(self.items(viewport, scale))
            .find_map(|(command, rect)| hit(rect, point).then_some((Target::Item(command), rect)))
    }

    pub fn begin(&mut self, viewport: RECT, scale: f32, id: u32, point: POINT) -> bool {
        let Some(target) = self.target(viewport, scale, point) else {
            return false;
        };
        if self.grab.is_some() {
            return false;
        }
        self.velocity = (0.0, 0.0);
        self.frame = Some(Instant::now());
        self.grab = Some(Grab {
            id,
            target,
            start: point,
            last: point,
            stamp: Instant::now(),
            velocity: (0.0, 0.0),
            drag: false,
            pending: (0.0, 0.0),
            contact: None,
        });
        true
    }

    pub fn grabbed(&self, id: u32) -> bool {
        self.grab.as_ref().is_some_and(|grab| grab.id == id)
    }

    pub fn move_to(&mut self, scale: f32, id: u32, point: POINT) {
        let Some(grab) = self.grab.as_mut().filter(|grab| grab.id == id) else { return };
        if !matches!(grab.target, Target::Hub) { return; }
        let from = if grab.drag { grab.last } else { grab.start };
        let movement = ((point.x - from.x) as f32, (point.y - from.y) as f32);
        grab.drag |= length(movement) >= 6.0 * scale;
        if !grab.drag || point == grab.last { return; }
        let seconds = grab.stamp.elapsed().as_secs_f32().clamp(0.006, 0.12);
        grab.velocity = add(mul(grab.velocity, 0.45), mul(movement, 0.55 / seconds));
        grab.pending = add(grab.pending, movement);
        grab.last = point;
        grab.stamp = Instant::now();
    }

    pub fn finish(&mut self, viewport: RECT, scale: f32, id: u32, point: POINT) -> Option<Command> {
        if !self.grabbed(id) { return None; }
        self.move_to(scale, id, point);
        let grab = self.grab.take().unwrap();
        if grab.drag {
            let gain = (-8.0 * grab.stamp.elapsed().as_secs_f32()).exp();
            let speed = grab.velocity.0.hypot(grab.velocity.1).max(1.0);
            let factor = gain * (MAX_FLING_SPEED * scale / speed).min(1.0);
            let velocity = mul(grab.velocity, factor);
            self.velocity = grab.contact.map_or(velocity, |normal| reflect(velocity, normal));
            self.frame = Some(Instant::now());
            return None;
        }
        self.frame = Some(Instant::now());
        match (grab.target, self.target(viewport, scale, point)) {
            (Target::Hub, Some(Target::Hub)) => {
                self.open = !self.open;
                if self.open {
                    self.group = Group::Tools;
                    self.next_group = None;
                    self.group_progress = 0.0;
                }
                None
            }
            (Target::Item(a), Some(Target::Item(b))) if a == b => {
                match a {
                    Command::Shapes => self.next_group = Some(Group::Shapes),
                    Command::Back => self.next_group = Some(Group::Tools),
                    _ => return Some(a),
                }
                None
            }
            _ => None,
        }
    }

    pub fn cancel(&mut self, id: u32) -> bool {
        self.grabbed(id) && self.grab.take().is_some_and(|grab| grab.drag)
    }

    /// Cancel document-specific contacts, retaining the user's menu choice and position.
    pub fn begin_document_load(&mut self, keep_visible: bool) {
        self.keep_during_load = keep_visible;
        self.grab = None;
        self.velocity = (0.0, 0.0);
    }

    pub fn showing_during_load(&self) -> bool {
        self.keep_during_load
    }

    pub fn finish_document_load(&mut self) {
        if std::mem::take(&mut self.keep_during_load) {
            self.frame = None;
        }
    }

    pub fn present_document(&mut self, viewport: RECT, input_scale: f32, obstacles: &[RECT]) {
        if std::mem::replace(&mut self.presented_document, true) {
            return;
        }

        // First page: place the fully open menu before painting, instead of
        // flashing a closed hub near the corner and moving it a frame later.
        let base = Self::fit_scale(viewport, input_scale);
        let center = self.center(viewport, base);
        for fraction in [1.0, 0.9, 0.8, 0.7, 0.6, 0.5, 0.4] {
            let scale = base * fraction;
            if let Some(position) = clear_position(center, viewport, OPEN_SPAN * scale + 1.0, obstacles) {
                self.open = true;
                self.progress = 1.0;
                self.display_scale = Some(scale);
                self.place(viewport, scale, position);
                break;
            }
        }
    }

    pub fn reset_frame_time(&mut self) {
        self.frame = None;
    }

    pub fn tick(&mut self, viewport: RECT, input_scale: f32, obstacles: &[RECT]) -> bool {
        // While the raster and dock contents are changing, keep the same layout,
        // including the angular fan and the text size derived from display_scale.
        // Also keep an already-pressed target under the pointer until release,
        // even while an overlapping menu fades away.
        if self.keep_during_load || self.grab.as_ref().is_some_and(|grab| !grab.drag) {
            return false;
        }
        let now = Instant::now();
        let dt = self.frame.replace(now)
            .map_or(0.016, |last| now.duration_since(last).as_secs_f32().min(0.05));
        let base = Self::fit_scale(viewport, input_scale);
        let previous_scale = self.display_scale(viewport, input_scale);
        let center = self.center(viewport, previous_scale);
        let mut target_scale = base;
        if self.open {
            let fit = [1.0, 0.9, 0.8, 0.7, 0.6, 0.5, 0.4].into_iter()
                .map(|fraction| base * fraction)
                .find(|&scale| clear_position(center, viewport, OPEN_SPAN * scale + 1.0, obstacles).is_some());
            if let Some(fit) = fit {
                target_scale = fit;
            } else {
                self.open = false;
            }
        } else if self.progress > 0.0 {
            target_scale = previous_scale;
        }
        let scale_gap = target_scale - previous_scale;
        let scale = if scale_gap.abs() < 0.002 {
            target_scale
        } else {
            previous_scale + scale_gap * (1.0 - (-18.0 * dt).exp())
        };
        self.display_scale = Some(scale);
        let center = self.center(viewport, scale);
        let previous = self.progress;
        let old_group_progress = self.group_progress;
        if self.next_group.is_some() {
            self.group_progress = (self.group_progress + dt / 0.075).min(1.0);
            if self.group_progress >= 1.0 {
                self.group = self.next_group.take().unwrap();
            }
        } else {
            self.group_progress = (self.group_progress - dt / 0.115).max(0.0);
        }
        let direction = if self.open { 1.0 } else { -1.0 };
        self.progress = (self.progress + direction * dt / FAN_DURATION).clamp(0.0, 1.0);
        let radius = self.margin(scale) + 1.0;
        let changing = self.progress != previous || scale != previous_scale || self.group_progress != old_group_progress;

        // A panel can grow into the menu. Resolve the overlap over several frames.
        if !is_clear(center, viewport, radius, obstacles) {
            let target = clear_position(center, viewport, radius, obstacles)
                .or_else(|| clear_position(center, viewport, HUB_MARGIN * scale + 1.0, obstacles));
            if let Some(target) = target {
                let gap = sub(target, center);
                let distance = length(gap);
                let fraction = if distance <= 1.0 {
                    1.0
                } else {
                    (1.0 - (-18.0 * dt).exp()).min(900.0 * scale * dt / distance)
                };
                if let Some(grab) = &mut self.grab {
                    grab.pending = (0.0, 0.0);
                }
                self.velocity = (0.0, 0.0);
                self.place(viewport, scale, add(center, mul(gap, fraction)));
                return true;
            }
            return changing;
        }

        if let Some(grab) = &mut self.grab {
            if !grab.drag || length(grab.pending) < 0.08 { return changing; }
            let motion = mul(grab.pending, 1.0 - (-85.0 * dt).exp());
            grab.pending = sub(grab.pending, motion);
            let next = if let Some(hit) = collision(center, motion, viewport, radius, obstacles) {
                grab.contact = Some(hit.normal);
                grab.pending = without_inward(grab.pending, hit.normal);
                let contact = add(center, mul(motion, hit.time));
                let rest = without_inward(mul(motion, 1.0 - hit.time), hit.normal);
                let fraction = collision(contact, rest, viewport, radius, obstacles).map_or(1.0, |hit| hit.time);
                add(contact, mul(rest, fraction))
            } else {
                grab.contact = None;
                add(center, motion)
            };
            self.place(viewport, scale, next);
            return true;
        }

        if length(self.velocity) < 7.0 * scale { return changing; }
        let mut center = center;
        let damping = (-FLING_DRAG * dt).exp();
        let mut time = (1.0 - damping) / FLING_DRAG;
        for _ in 0..4 {
            let motion = mul(self.velocity, time);
            if let Some(hit) = collision(center, motion, viewport, radius, obstacles) {
                center = add(center, mul(motion, hit.time));
                self.velocity = reflect(self.velocity, hit.normal);
                time *= 1.0 - hit.time;
            } else {
                center = add(center, motion);
                break;
            }
        }
        self.velocity = mul(self.velocity, damping);
        self.place(viewport, scale, center);
        true
    }

    fn place(&mut self, viewport: RECT, scale: f32, position: (f32, f32)) {
        let place = limit(position, viewport, HUB_MARGIN * scale);
        let (width, height) = (
            (viewport.right - viewport.left).max(1),
            (viewport.bottom - viewport.top).max(1),
        );
        self.anchor = Some((
            (place.0 - viewport.left as f32) / width as f32,
            (place.1 - viewport.top as f32) / height as f32,
        ));
    }
}

type Vector = (f32, f32);

fn add(a: Vector, b: Vector) -> Vector { (a.0 + b.0, a.1 + b.1) }
fn sub(a: Vector, b: Vector) -> Vector { (a.0 - b.0, a.1 - b.1) }
fn mul(v: Vector, factor: f32) -> Vector { (v.0 * factor, v.1 * factor) }
fn dot(a: Vector, b: Vector) -> f32 { a.0 * b.0 + a.1 * b.1 }
fn length(v: Vector) -> f32 { v.0.hypot(v.1) }

fn without_inward(v: Vector, normal: Vector) -> Vector {
    sub(v, mul(normal, dot(v, normal).min(0.0)))
}

fn reflect(v: Vector, normal: Vector) -> Vector {
    sub(v, mul(normal, (1.0 + RESTITUTION) * dot(v, normal).min(0.0)))
}

fn nearest(rect: RECT, point: Vector) -> Vector {
    (point.0.clamp(rect.left as f32, rect.right as f32), point.1.clamp(rect.top as f32, rect.bottom as f32))
}

fn is_clear(point: Vector, viewport: RECT, radius: f32, obstacles: &[RECT]) -> bool {
    let gap = sub(point, limit(point, viewport, radius));
    length(gap) <= 0.025
        && obstacles.iter().all(|&rect| length(sub(point, nearest(rect, point))) >= radius - 0.025)
}

fn clear_position(point: Vector, viewport: RECT, radius: f32, obstacles: &[RECT]) -> Option<Vector> {
    if ((viewport.right - viewport.left) as f32) < 2.0 * radius
        || ((viewport.bottom - viewport.top) as f32) < 2.0 * radius
    {
        return None;
    }
    let point = limit(point, viewport, radius);
    if is_clear(point, viewport, radius, obstacles) { return Some(point); }
    let min = limit((f32::NEG_INFINITY, f32::NEG_INFINITY), viewport, radius);
    let max = limit((f32::INFINITY, f32::INFINITY), viewport, radius);
    let mut xs = vec![point.0, min.0, max.0];
    let mut ys = vec![point.1, min.1, max.1];
    let mut candidates = Vec::new();
    for &rect in obstacles {
        xs.extend([rect.left as f32 - radius, rect.right as f32 + radius]);
        ys.extend([rect.top as f32 - radius, rect.bottom as f32 + radius]);
        let contact = nearest(rect, point);
        let normal = sub(point, contact);
        let distance = length(normal);
        if distance > 0.0 && distance < radius {
            candidates.push(add(contact, mul(normal, radius / distance)));
        }
    }
    candidates.into_iter()
        .chain(xs.iter().flat_map(|&x| ys.iter().map(move |&y| (x, y))))
        .filter(|&candidate| is_clear(candidate, viewport, radius, obstacles))
        .min_by(|&a, &b| length(sub(a, point)).total_cmp(&length(sub(b, point))))
}

struct Impact {
    time: f32,
    normal: Vector,
}

fn collision(
    from: Vector, delta: Vector, viewport: RECT, radius: f32, obstacles: &[RECT],
) -> Option<Impact> {
    let mut first: Option<Impact> = None;
    let mut consider = |time: f32, normal: Vector| {
        if (-0.0001..=1.0).contains(&time)
            && dot(delta, normal) < -0.0001
            && first.as_ref().is_none_or(|best| time < best.time)
        {
            first = Some(Impact { time: time.max(0.0), normal });
        }
    };
    let walls = [
        (0, viewport.left as f32 + radius, (1.0, 0.0)),
        (0, viewport.right as f32 - radius, (-1.0, 0.0)),
        (1, viewport.top as f32 + radius, (0.0, 1.0)),
        (1, viewport.bottom as f32 - radius, (0.0, -1.0)),
    ];
    let coord = |(x, y): Vector, axis| if axis == 0 { x } else { y };
    for (axis, edge, normal) in walls {
        let distance = coord(delta, axis);
        if distance != 0.0 {
            consider((edge - coord(from, axis)) / distance, normal);
        }
    }
    let speed = dot(delta, delta);
    if speed < 0.00001 { return first; }
    for rect in obstacles {
        let (left, right, top, bottom) = (rect.left as f32, rect.right as f32, rect.top as f32, rect.bottom as f32);
        let faces = [
            (0, left - radius, top, bottom, (-1.0, 0.0)),
            (0, right + radius, top, bottom, (1.0, 0.0)),
            (1, top - radius, left, right, (0.0, -1.0)),
            (1, bottom + radius, left, right, (0.0, 1.0)),
        ];
        for (axis, edge, min, max, normal) in faces {
            let distance = coord(delta, axis);
            if distance == 0.0 { continue; }
            let time = (edge - coord(from, axis)) / distance;
            let parallel = coord(add(from, mul(delta, time)), 1 - axis);
            if (min..=max).contains(&parallel) { consider(time, normal); }
        }
        for corner in [(left, top), (left, bottom), (right, top), (right, bottom)] {
            let gap = sub(from, corner);
            let toward = dot(gap, delta);
            let discriminant = toward * toward - speed * (dot(gap, gap) - radius * radius);
            if discriminant < 0.0 || toward >= 0.0 { continue; }
            let time = (-toward - discriminant.sqrt()) / speed;
            let normal = mul(add(gap, mul(delta, time)), 1.0 / radius);
            consider(time, normal);
        }
    }
    first
}

fn limit(point: (f32, f32), rect: RECT, margin: f32) -> (f32, f32) {
    let left = rect.left as f32 + margin;
    let ceiling = rect.top as f32 + margin;
    (
        point.0.clamp(left, (rect.right as f32 - margin).max(left)),
        point
            .1
            .clamp(ceiling, (rect.bottom as f32 - margin).max(ceiling)),
    )
}

fn offset_at((x, y): (f32, f32), angle: f32, radius: f32) -> (f32, f32) {
    (x + angle.cos() * radius, y + angle.sin() * radius)
}

fn ring_angle(index: usize, count: usize) -> f32 {
    PEN_ANGLE + TAU * index as f32 / count as f32
}

fn circle(center: (f32, f32), radius: f32) -> RECT {
    RECT {
        left: (center.0 - radius).round() as i32,
        top: (center.1 - radius).round() as i32,
        right: (center.0 + radius).round() as i32,
        bottom: (center.1 + radius).round() as i32,
    }
}

fn hit(rect: RECT, point: POINT) -> bool {
    let cx = (rect.left + rect.right) as f32 / 2.0;
    let cy = (rect.top + rect.bottom) as f32 / 2.0;
    (point.x as f32 - cx).hypot(point.y as f32 - cy) <= (rect.right - rect.left) as f32 / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elastic_open_and_close_have_bounded_overshoot_and_exact_endpoints() {
        let viewport = RECT { right: 900, bottom: 700, ..Default::default() };
        let mut radial = Radial { anchor: Some((0.5, 0.5)), open: true, ..Default::default() };
        assert!(radial.expansion().abs() < 0.00001);
        let mut peak: f32 = 0.0;
        for _ in 0..15 {
            radial.reset_frame_time(); radial.tick(viewport, 1.0, &[]);
            peak = peak.max(radial.expansion());
        }
        assert!((1.05..1.07).contains(&peak));
        assert_eq!(radial.expansion(), 1.0);
        radial.open = false;
        let mut closing_peak: f32 = 0.0;
        for _ in 0..15 {
            radial.reset_frame_time(); radial.tick(viewport, 1.0, &[]);
            closing_peak = closing_peak.max(radial.expansion());
        }
        assert!((1.05..1.07).contains(&closing_peak));
        assert!(radial.expansion().abs() < 0.00001);
        assert!(radial.items(viewport, 1.0).next().is_none());
    }

    #[test]
    fn elastic_fan_peak_stays_inside_minimum_viewport_and_collision_margin() {
        for requested_scale in [0.75, 1.0, 1.5, 2.0, 3.0] {
            let viewport = RECT { right: 360, bottom: 340, ..Default::default() };
            let scale = Radial::fit_scale(viewport, requested_scale);
            let mut radial = Radial { anchor: Some((0.5, 0.5)), open: true, ..Default::default() };
            let center = radial.center(viewport, scale);
            for step in 0..=100 {
                radial.progress = step as f32 / 100.0;
                let b = radial.footprint(viewport, scale);
                assert!(b.left >= viewport.left && b.top >= viewport.top && b.right <= viewport.right && b.bottom <= viewport.bottom,
                    "clipped at progress {}: {:?}", radial.progress, b);
                let radius = radial.margin(scale) + 1.0;
                assert!((center.0 - b.left as f32).max(b.right as f32 - center.0) <= radius + 1.0);
                assert!((center.1 - b.top as f32).max(b.bottom as f32 - center.1) <= radius + 1.0);
            }
        }
    }

    #[test]
    fn lower_fling_friction_keeps_momentum_without_changing_launch_cap() {
        let viewport = RECT { right: 4000, bottom: 3000, ..Default::default() };
        let mut radial = Radial { anchor: Some((0.5, 0.5)), velocity: (1000.0, 0.0), ..Default::default() };
        let start = radial.center(viewport, 1.0);
        for _ in 0..62 {
            radial.reset_frame_time(); radial.tick(viewport, 1.0, &[]);
        }
        let speed = length(radial.velocity);
        assert!((200.0..225.0).contains(&speed), "speed after one second: {speed}");
        let travel = radial.center(viewport, 1.0).0 - start.0;
        assert!((490.0..530.0).contains(&travel), "travel: {travel}");
        assert_eq!(MAX_FLING_SPEED, 5600.0);
    }

    #[test]
    fn launch_speed_is_bounded_and_rebound_keeps_more_normal_momentum() {
        let viewport = RECT { right: 900, bottom: 700, ..Default::default() };
        let mut radial = Radial { anchor: Some((0.5, 0.5)), ..Default::default() };
        let hub = radial.hub(viewport, 1.0);
        let point = POINT { x: (hub.left + hub.right) / 2, y: (hub.top + hub.bottom) / 2 };
        assert!(radial.begin(viewport, 1.0, 1, point));
        {
            let grab = radial.grab.as_mut().unwrap();
            grab.drag = true;
            grab.velocity = (100000.0, 100000.0);
            grab.stamp = Instant::now();
        }
        radial.finish(viewport, 1.0, 1, point);
        assert!(length(radial.velocity) > 5400.0 && length(radial.velocity) <= MAX_FLING_SPEED + 0.01);
        let bounced = reflect((-1000.0, 200.0), (1.0, 0.0));
        assert!((bounced.0 - 840.0).abs() < 0.01 && bounced.1 == 200.0);
        // Stress the maximum-speed path with slow frames and several rebounds.
        for _ in 0..120 {
            radial.frame = Some(Instant::now() - std::time::Duration::from_millis(50));
            radial.tick(viewport, 1.0, &[]);
            let b = radial.footprint(viewport, 1.0);
            assert!(b.left >= 0 && b.top >= 0 && b.right <= viewport.right && b.bottom <= viewport.bottom);
        }
        assert!(length(radial.velocity) < 7.0);
    }

    #[test]
    fn connector_dots_are_uniform_evenly_spaced_and_not_hit_targets() {
        let viewport = RECT { right: 1800, bottom: 1400, ..Default::default() };
        for scale in [0.75, 1.0, 1.5, 2.0, 3.0] {
            let radial = Radial { anchor: Some((0.5, 0.5)), open: true, progress: 1.0, ..Default::default() };
            let groups: Vec<_> = radial.connectors(viewport, scale).collect();
            assert_eq!(groups.len(), 8);
            for (dots, alpha) in groups {
                assert_eq!(alpha, CONNECTOR_ALPHA);
                let spacing = (dots[1].0 - dots[0].0).hypot(dots[1].1 - dots[0].1);
                for (i, &(x, y, radius)) in dots.iter().enumerate() {
                    assert_eq!(radius, CONNECTOR_RADIUS * scale);
                    if i > 0 {
                        let previous = dots[i - 1];
                        assert!(((x - previous.0).hypot(y - previous.1) - spacing).abs() < 0.001);
                    }
                    assert!(radial.target(viewport, scale, POINT { x: x.round() as i32, y: y.round() as i32 }).is_none());
                    let bounds = radial.footprint(viewport, scale);
                    assert!(x - radius >= bounds.left as f32 && x + radius <= bounds.right as f32);
                    assert!(y - radius >= bounds.top as f32 && y + radius <= bounds.bottom as f32);
                }
            }
        }
        let closed = Radial::default();
        assert_eq!(closed.connectors(viewport, 1.0).count(), 0);
        let opening = Radial { progress: 0.1, open: true, ..Default::default() };
        assert_eq!(opening.connectors(viewport, 1.0).count(), 0);
    }

    #[test]
    fn hub_click_uses_reversible_icon_transition_with_stable_geometry() {
        let viewport = RECT { right: 900, bottom: 700, ..Default::default() };
        let mut radial = Radial { anchor: Some((0.5, 0.5)), ..Default::default() };
        let hub = radial.hub(viewport, 1.0);
        let point = POINT { x: (hub.left + hub.right) / 2, y: (hub.top + hub.bottom) / 2 };
        assert_eq!(radial.hub_icon_poses().0, IconPose { angle: 0.0, alpha: 255 });
        assert_eq!(radial.hub_icon_poses().1.alpha, 0);
        assert!(radial.begin(viewport, 1.0, 1, point));
        assert!(radial.finish(viewport, 1.0, 1, point).is_none());
        assert!(radial.open);
        assert_eq!(radial.hub_icon_poses().0.alpha, 255);
        radial.progress = 0.5;
        let middle = radial.hub_icon_poses();
        assert!(middle.0.angle > 0.0 && middle.1.angle < 0.0);
        assert!(middle.0.alpha > 0 && middle.0.alpha < 128 && middle.1.alpha > 0 && middle.1.alpha < 128);
        assert!(radial.begin(viewport, 1.0, 2, point));
        assert!(radial.finish(viewport, 1.0, 2, point).is_none());
        assert!(!radial.open);
        assert_eq!(radial.hub_icon_poses(), middle);
        assert_eq!(radial.hub(viewport, 1.0), hub);
        radial.progress = 1.0;
        assert_eq!(radial.hub_icon_poses().0.alpha, 0);
        assert_eq!(radial.hub_icon_poses().1, IconPose { angle: 0.0, alpha: 255 });
    }

    #[test]
    fn first_document_opens_radial_without_reopening_a_closed_menu_on_switch() {
        let viewport = RECT { left: 0, top: 0, right: 900, bottom: 700 };
        let utilities = RECT { left: 175, top: 636, right: 725, bottom: 689 };
        let mut radial = Radial::default();
        radial.begin_document_load(false);
        assert!(!radial.open && !radial.showing_during_load());
        radial.present_document(viewport, 1.0, &[utilities]);
        assert!(radial.open);
        assert_eq!(radial.progress, 1.0);
        let point = radial.anchor;

        radial.open = false;
        radial.progress = 0.0;
        radial.begin_document_load(true);
        assert!(radial.showing_during_load());
        radial.present_document(viewport, 1.0, &[utilities]);
        assert!(!radial.open && radial.showing_during_load());
        radial.finish_document_load();
        assert!(!radial.showing_during_load());
        assert_eq!(radial.anchor, point);

        radial.begin_document_load(false);
        assert!(!radial.showing_during_load());
    }

    #[test]
    fn switch_keeps_label_sizes_and_circle_positions_through_the_first_frame() {
        let viewport = RECT { right: 900, bottom: 700, ..RECT::default() };
        let mut radial = Radial::default();
        radial.present_document(viewport, 1.0, &[]);
        let scale = radial.display_scale(viewport, 1.0);
        let before: Vec<_> = radial.items(viewport, scale).chain(radial.options(viewport, scale)).collect();
        radial.begin_document_load(true);

        // A transient overlap covers the viewport: an unfrozen tick would
        // normally force the menu closed and then animate new geometry.
        for _ in 0..5 { assert!(!radial.tick(viewport, 1.0, &[viewport])); }
        radial.present_document(viewport, 1.0, &[]);
        assert!(!radial.tick(viewport, 1.0, &[viewport]));
        assert!(radial.open);
        assert_eq!(radial.display_scale(viewport, 1.0), scale);
        let after: Vec<_> = radial.items(viewport, scale).chain(radial.options(viewport, scale)).collect();
        assert_eq!(before, after);

        radial.finish_document_load();
        assert!(radial.tick(viewport, 1.0, &[viewport]));
        assert!(!radial.open);
    }

    #[test]
    fn radial_shadows_are_in_damage_bounds_but_not_hit_targets() {
        let viewport = RECT { right: 1800, bottom: 1300, ..RECT::default() };
        for scale in [0.75, 1.0, 1.5, 2.0, 3.0] {
            let radial = Radial { anchor: Some((0.5, 0.5)), ..Radial::default() };
            let hub = radial.hub(viewport, scale);
            let damage = radial.footprint(viewport, scale);
            let outer = shadow_rect(hub, scale, SHADOW_SPREAD);
            assert!(damage.left < outer.left && damage.right > outer.right);
            assert!(damage.top < outer.top && damage.bottom > outer.bottom);
            let shadow_only = POINT { x: (hub.left + hub.right) / 2, y: hub.bottom + 1 };
            assert!(shadow_only.y < outer.bottom);
            assert!(radial.target(viewport, scale, shadow_only).is_none());
        }
    }

    #[test]
    fn a_fast_radial_flick_rebounds_from_a_panel() {
        let viewport = RECT { right: 900, bottom: 600, ..RECT::default() };
        let panel = RECT { left: 340, top: 100, right: 440, bottom: 350 };
        let mut radial = Radial {
            anchor: Some((300.0 / 900.0, 0.4)),
            velocity: (MAX_FLING_SPEED, 0.0),
            frame: Some(Instant::now() - std::time::Duration::from_millis(48)),
            ..Radial::default()
        };
        assert!(radial.tick(viewport, 1.0, &[panel]));
        assert!(radial.velocity.0 < 0.0);
        assert!(radial.footprint(viewport, 1.0).right <= panel.left);
    }

    #[test]
    fn an_expanding_panel_pushes_a_resting_radial_menu_out() {
        let viewport = RECT { right: 900, bottom: 600, ..RECT::default() };
        let panel = RECT { left: 340, top: 100, right: 540, bottom: 350 };
        let mut radial = Radial { anchor: Some((0.4, 0.4)), ..Radial::default() };
        assert!(radial.tick(viewport, 1.0, &[panel]));
        let after = radial.center(viewport, 1.0);
        assert!(after.0 > 310.0 && after.0 < 360.0);
        for _ in 0..20 {
            radial.frame = Some(Instant::now() - std::time::Duration::from_millis(17));
            radial.tick(viewport, 1.0, &[panel]);
        }
        assert!(radial.footprint(viewport, 1.0).right <= panel.left);
    }

    #[test]
    fn circular_contact_clears_the_square_corner_and_reflects_diagonally() {
        let viewport = RECT { right: 900, bottom: 600, ..RECT::default() };
        let panel = RECT { left: 340, top: 100, right: 540, bottom: 350 };
        assert!(collision((250.0, 71.0), (70.0, 0.0), viewport, 31.0, &[panel]).is_none());
        let impact = collision((250.0, 71.0), (105.0, 0.0), viewport, 31.0, &[panel]).unwrap();
        assert!(impact.normal.0 < 0.0 && impact.normal.1 < 0.0);
        assert!(reflect((105.0, 0.0), impact.normal).1 < 0.0);
    }

    #[test]
    fn both_fans_fit_inside_a_compact_window_and_have_distinct_targets() {
        let viewport = RECT {
            left: 9,
            top: 55,
            right: 450,
            bottom: 366,
        };
        let scale = Radial::fit_scale(viewport, 1.0);
        let mut radial = Radial { open: true, ..Radial::default() };
        for _ in 0..45 {
            radial.frame = Some(Instant::now() - std::time::Duration::from_millis(16));
            radial.tick(viewport, 1.0, &[]);
        }
        let buttons: Vec<_> = radial
            .items(viewport, scale)
            .chain(radial.options(viewport, scale))
            .collect();
        assert_eq!(buttons.len(), 11);
        for (index, &(command, rect)) in buttons.iter().enumerate() {
            assert!(rect.left >= viewport.left && rect.right <= viewport.right);
            assert!(rect.top >= viewport.top && rect.bottom <= viewport.bottom);
            let point = POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            };
            assert!(
                matches!(radial.target(viewport, scale, point), Some(Target::Item(target)) if target == command)
            );
            for &(other_cmd, other) in &buttons[index + 1..] {
                if matches!((command, other_cmd), (Command::Tool(tool), Command::ToolOptions(badge)) if tool == badge)
                {
                    continue;
                }
                let distance = (
                    (point.x * 2 - other.left - other.right) as f32 / 2.0,
                    (point.y * 2 - other.top - other.bottom) as f32 / 2.0,
                );
                let radii = (rect.right - rect.left + other.right - other.left) as f32 / 2.0;
                assert!(distance.0.hypot(distance.1) >= radii - 1.0);
            }
        }

        let select = |radial: &mut Radial, command, rect: RECT| {
            let point = POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            };
            assert!(radial.begin(viewport, scale, 7, point));
            assert_eq!(radial.finish(viewport, scale, 7, point), Some(command));
            assert!(radial.open);
        };
        let pen = buttons
            .iter()
            .copied()
            .find(|(command, _)| *command == Command::Tool(Tool::Pen))
            .unwrap();
        select(&mut radial, pen.0, pen.1);
        let options = buttons
            .iter()
            .copied()
            .find(|(command, _)| *command == Command::ToolOptions(Tool::Pen))
            .unwrap();
        select(&mut radial, options.0, options.1);
    }
}
