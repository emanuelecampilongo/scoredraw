use super::{Instant, direct2d::trace};

pub(super) struct Probe {
    pub(super) smaller: bool,
    pub(super) hide_chrome: bool,
    turn: Option<Turn>,
}

struct Turn {
    index: u32,
    start: Instant,
    swipe: bool,
    raster_ready: bool,
    prepared: bool,
    frames: Vec<(Instant, f64)>,
}

impl Probe {
    pub(super) fn from_env() -> Option<Self> {
        let mode = std::env::var("SCOREDRAW_TURN_PROBE").ok()?;
        let (smaller, hide_chrome) = match mode.as_str() {
            "normal" => (false, false),
            "no-chrome" => (false, true),
            "raster75" => (true, false),
            "both" => (true, true),
            _ => return None,
        };
        trace(format_args!("Probe mode: {mode}"));
        Some(Self { smaller, hide_chrome, turn: None })
    }

    pub(super) fn begin(&mut self, index: u32, swipe: bool, raster_ready: bool, prepared: bool) {
        if self.turn.is_some() {
            trace(format_args!("Turn interrupted before completion; sample discarded"));
        }
        self.turn = Some(Turn { index, start: Instant::now(), swipe, raster_ready, prepared, frames: Vec::new() });
    }

    pub(super) fn painted(&mut self, index: u32, size: (i32, i32), started: Instant, sliding: bool, direct2d: bool) {
        let Some(turn) = self.turn.as_mut().filter(|turn| turn.index == index) else { return };
        let now = Instant::now();
        turn.frames.push((now, now.duration_since(started).as_secs_f64() * 1000.0));
        if sliding { return; }
        let turn = self.turn.take().unwrap();
        let first = turn.frames[0].0.duration_since(turn.start).as_secs_f64() * 1000.0;
        let worst = turn.frames.windows(2).map(|pair| pair[1].0.duration_since(pair[0].0).as_secs_f64() * 1000.0)
            .fold(0.0, f64::max);
        let paint = turn.frames.iter().map(|(_, ms)| ms).sum::<f64>() / turn.frames.len() as f64;
        trace(format_args!(
            "TURN index={} swipe={} cached={} prepared={} raster={}x{} direct2d={} first_ms={first:.2} frames={} worst_gap_ms={worst:.2} mean_paint_ms={paint:.2}",
            index + 1, turn.swipe, turn.raster_ready, turn.prepared, size.0, size.1, direct2d, turn.frames.len(),
        ));
    }
}
