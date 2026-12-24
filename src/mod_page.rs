//! PV Synth's MOD tab: what moves what, as a matrix, and the chosen source below it. Layout 1
//! "Matrix" of the 2026-12-24 NAPKIN round "PV SYNTH · modulation".

use crate::editor::{set, turn};
use crate::fx;
use crate::fx_page::dark_knob;
use crate::modulation::{
    self, on_path, smoothing, source, target, PaceParams, Shape as Wave, PITCH_SEMITONES, SOURCES, STEPS, TARGETS,
};
use crate::{PvParams, Shared};
use nih_plug::prelude::*;
use nih_plug_egui::egui::{
    self, epaint::Mesh, Align2, Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2,
};
use std::sync::atomic::Ordering;

const SCREEN: Color32 = Color32::from_rgb(14, 16, 19);
const LINE: Color32 = Color32::from_rgb(34, 40, 50);
const GRID: Color32 = Color32::from_rgb(26, 30, 37);
const TEXT: Color32 = Color32::from_rgb(232, 232, 232);
const DIM: Color32 = Color32::from_rgb(138, 147, 163);
const FAINT: Color32 = Color32::from_rgb(91, 99, 112);
const AMBER: Color32 = Color32::from_rgb(255, 178, 63);
const BUTTON: Color32 = Color32::from_rgb(30, 34, 41);
const BUTTON_EDGE: Color32 = Color32::from_rgb(64, 72, 86);
const ROW: Color32 = Color32::from_rgb(26, 31, 40);
const CELL: Color32 = Color32::from_rgb(20, 23, 28);
const CELL_EDGE: Color32 = Color32::from_rgb(30, 35, 44);
const CELL_USED: Color32 = Color32::from_rgb(35, 41, 52);
const WELL: Color32 = Color32::from_rgb(10, 12, 14);
const TRACK: Color32 = Color32::from_rgb(42, 48, 59);

/// Every source has a colour, also where its amounts are.
const COLOURS: [Color32; SOURCES] = [
    Color32::from_rgb(63, 214, 176),
    Color32::from_rgb(111, 178, 255),
    Color32::from_rgb(242, 96, 58),
    Color32::from_rgb(212, 234, 120),
    Color32::from_rgb(255, 143, 184),
    Color32::from_rgb(180, 140, 255),
    TEXT,
    TEXT,
];
const ROWS: [&str; SOURCES] = ["LFO 1", "LFO 2", "ENV", "STEPS", "RANDOM", "GESTURE", "VELOCITY", "WHEEL"];
const COLUMNS: [&str; TARGETS] = [
    "POSITION", "SPEED", "TRANSIENTS", "NOISE", "SMEAR", "PITCH", "FORMANT", "GAIN", "MORPH", "DETUNE", "WIDTH",
    "DRIVE", "DELAY MIX",
];
/// The section a target's knob is in, its colour, and how many targets there are in a row.
const GROUPS: [(&str, Color32, usize); 6] = [
    ("TIME", Color32::from_rgb(242, 96, 58), 2),
    ("PHASE", AMBER, 3),
    ("VOICE", Color32::from_rgb(240, 240, 236), 3),
    ("MORPH", Color32::from_rgb(180, 140, 255), 1),
    ("UNISON", Color32::from_rgb(180, 140, 255), 2),
    ("FX", Color32::from_rgb(111, 178, 255), 2),
];
/// What a click puts into an empty cell.
const CLICK: f32 = 0.5;
/// Values RANDOM's screen shows at once.
const RANDOM_PAGE: f64 = 8.0;

#[derive(Default)]
pub(crate) struct State {
    source: usize,
    /// The step being drawn.
    step: Option<usize>,
}

impl State {
    #[cfg(test)]
    pub(crate) fn showing(source: usize) -> Self {
        Self { source, step: None }
    }
}

struct Page<'a> {
    setter: &'a ParamSetter<'a>,
    params: &'a PvParams,
    shared: &'a Shared,
    origin: Pos2,
    /// The recorded gesture, if there is one.
    path: Option<[f32; crate::gesture::PATH_POINTS]>,
    sounding: bool,
}

impl Page<'_> {
    /// Places are the mockup's: the panel's corner is at 14, 96.
    fn at(&self, x: f32, y: f32) -> Pos2 {
        self.origin + Vec2::new(x - 14.0, y - 96.0)
    }
    fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(self.at(x, y), Vec2::new(w, h))
    }
}

/// Draws the page. True: the user wants to record a gesture.
pub(crate) fn draw(ui: &mut Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared, st: &mut State) -> bool {
    let h = (ui.available_height() - 120.0).clamp(364.0, 420.0);
    let (panel, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
    ui.painter().rect_filled(panel, CornerRadius::same(6), SCREEN);
    let page = Page {
        setter,
        params,
        shared,
        origin: panel.min,
        path: params.gesture_path.read().unwrap().points().copied(),
        sounding: shared.active_voices.load(Ordering::Relaxed) > 0,
    };
    matrix(ui, &page, st);
    ui.painter().hline(page.at(20.0, 0.0).x..=page.at(940.0, 0.0).x, page.at(0.0, 341.0).y, Stroke::new(1.0, LINE));
    editor(ui, &page, st)
}

// ---------------------------------------------------------------------------------------------
// The matrix
// ---------------------------------------------------------------------------------------------

const X0: f32 = 150.0;
const COLUMN: f32 = 59.2;
const GAP: f32 = 3.0;
const Y0: f32 = 138.0;
const HEIGHT: f32 = 24.5;

/// Left edge of a target's column.
fn column(target: usize) -> f32 {
    let mut first = 0;
    for (g, (_, _, n)) in GROUPS.iter().enumerate() {
        if target < first + n {
            return X0 + target as f32 * COLUMN + g as f32 * GAP;
        }
        first += n;
    }
    X0
}

/// Why a target can't be heard right now, if it can't.
fn silent(page: &Page, t: usize) -> Option<&'static str> {
    let p = page.params;
    let effect = |i: usize| {
        let used = p.fx_slots.read().unwrap().iter().any(|&s| fx::slot_fx(s) == Some(i));
        used && p.fx[i].on.value()
    };
    match t {
        target::MORPH if !page.shared.has_sample_b() => Some("No sample B"),
        target::DETUNE | target::WIDTH if p.unison.value() <= 1 => Some("Unison is off"),
        target::DRIVE if !effect(modulation::TARGET_FX[0]) => Some("DIODE is off"),
        target::DELAY if !effect(modulation::TARGET_FX[1]) => Some("DELAY is off"),
        _ => None,
    }
}

fn matrix(ui: &mut Ui, page: &Page, st: &mut State) {
    let mut first = 0;
    for (name, colour, n) in GROUPS {
        let x = column(first);
        ui.painter().text(page.at(x + 2.0, 107.0), Align2::LEFT_CENTER, name, FontId::proportional(9.0), DIM);
        let (from, to) = (page.at(x + 2.0, 115.0), page.at(x + n as f32 * COLUMN - 3.0, 115.0));
        ui.painter().line_segment([from, to], Stroke::new(2.0, colour));
        first += n;
    }
    for (t, name) in COLUMNS.iter().enumerate() {
        let at = page.at(column(t) + COLUMN / 2.0 - 0.5, 126.0);
        let why = silent(page, t);
        let ink = if why.is_some() { FAINT } else { TEXT };
        ui.painter().text(at, Align2::CENTER_CENTER, name, FontId::proportional(8.6), ink);
        if let Some(why) = why {
            let area = Rect::from_center_size(at, Vec2::new(COLUMN - 2.0, 15.0));
            ui.interact(area, ui.id().with(("mod column", t)), Sense::hover()).on_hover_text_at_pointer(why);
        }
    }
    let mut touched = None;
    for (s, name) in ROWS.iter().enumerate() {
        let y = Y0 + s as f32 * HEIGHT;
        let row = ui
            .interact(page.rect(20.0, y, 126.0, HEIGHT - 2.0), ui.id().with(("mod source", s)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        if row.clicked() {
            st.source = s;
        }
        let chosen = st.source == s;
        if chosen {
            ui.painter().rect_filled(page.rect(20.0, y, 920.0, HEIGHT - 2.0), CornerRadius::same(3), ROW);
        } else if row.hovered() {
            ui.painter().rect_filled(page.rect(20.0, y, 126.0, HEIGHT - 2.0), CornerRadius::same(3), CELL);
        }
        let nothing = s == source::GESTURE && page.path.is_none();
        let ink = if nothing { FAINT } else if chosen { COLOURS[s] } else { TEXT };
        let dot = if nothing { FAINT } else { COLOURS[s] };
        ui.painter().circle_filled(page.at(31.0, y + 11.5), 3.5, dot);
        ui.painter().text(page.at(41.0, y + 11.5), Align2::LEFT_CENTER, name, FontId::monospace(10.0), ink);
        small_picture(ui, page, s, page.rect(104.0, y + 5.0, 34.0, 13.0));
        for t in 0..TARGETS {
            let r = page.rect(column(t) + 1.5, y + 1.5, COLUMN - 4.0, HEIGHT - 5.0);
            if cell(ui, page, st, r, s, t) {
                touched = Some((s, t));
            }
        }
    }
    // The cell under the pointer, in words and in its knob's own units.
    if let Some((s, t)) = touched {
        let amount = page.params.modulation.routes[s].all()[t].unmodulated_plain_value();
        let text = format!("{} › {}", ROWS[s], COLUMNS[t]);
        ui.painter().text(page.at(26.0, 107.0), Align2::LEFT_CENTER, text, FontId::monospace(9.0), COLOURS[s]);
        ui.painter().text(page.at(26.0, 123.0), Align2::LEFT_CENTER, reach(t, amount), FontId::monospace(10.0), AMBER);
    }
}

/// How far a target goes at this amount.
fn reach(t: usize, amount: f32) -> String {
    let by = |v: f32, digits: usize, unit: &str| {
        let sign = if v < 0.0 { "−" } else { "+" };
        format!("{sign}{:.digits$} {unit}", v.abs())
    };
    match t {
        _ if amount == 0.0 => "0".into(),
        target::SPEED => by(amount * 8.0, 2, "x"),
        target::PITCH => by(amount * PITCH_SEMITONES, 2, "st"),
        target::FORMANT => by(amount * 48.0, 1, "st"),
        target::DETUNE => by(amount * 50.0, 1, "ct"),
        target::DRIVE => by(amount * 36.0, 1, "dB"),
        target::GAIN => {
            let range = modulation::gain_range();
            let gain = range.unnormalize((range.normalize(1.0) + amount).clamp(0.0, 1.0));
            if gain <= 0.0 { "−∞ dB".into() } else { by(20.0 * gain.log10(), 1, "dB") }
        }
        _ => by(amount * 100.0, 0, "%"),
    }
}

/// One pair of a source and a target. Returns whether the pointer is on it.
fn cell(ui: &mut Ui, page: &Page, st: &mut State, r: Rect, s: usize, t: usize) -> bool {
    let p = page.params.modulation.routes[s].all()[t];
    let response = ui
        .interact(r, ui.id().with(("mod cell", s, t)), Sense::click_and_drag())
        .on_hover_cursor(CursorIcon::ResizeVertical);
    if response.clicked() && !response.double_clicked() && p.unmodulated_plain_value() == 0.0 {
        set(page.setter, p, CLICK);
    }
    turn(ui, page.setter, p, &response, None);
    if response.clicked() || response.drag_started() {
        st.source = s;
    }
    let here = response.hovered() || response.dragged();
    let amount = p.unmodulated_plain_value();
    let used = amount != 0.0;
    let painter = ui.painter();
    painter.rect_filled(r, CornerRadius::same(3), if used { CELL_USED } else { CELL });
    if here || !used {
        let edge = if here { COLOURS[s].gamma_multiply(0.8) } else { CELL_EDGE };
        painter.rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0, edge), StrokeKind::Inside);
    }
    if used {
        let middle = r.center().x;
        let ink = if silent(page, t).is_some() { COLOURS[s].gamma_multiply(0.45) } else { COLOURS[s] };
        let to = middle + (r.width() / 2.0 - 3.0) * amount;
        let y = r.bottom() - 3.0;
        let bar = Rect::from_x_y_ranges(middle.min(to)..=middle.max(to), (y - 3.0)..=y);
        painter.rect_filled(bar, CornerRadius::same(1), ink);
        painter.vline(middle, (y - 4.0)..=(y + 1.0), Stroke::new(1.0, DIM));
        let number = (amount * 100.0).round() as i32;
        let text = format!("{}{}", if number < 0 { "−" } else { "+" }, number.abs());
        painter.text(Pos2::new(middle, r.top() + 7.5), Align2::CENTER_CENTER, text, FontId::monospace(10.0), ink);
    }
    here
}

/// A source in its row: its shape, or how far it is now.
fn small_picture(ui: &Ui, page: &Page, s: usize, r: Rect) {
    let m = &page.params.modulation;
    let stroke = Stroke::new(1.2, COLOURS[s]);
    let line = |f: &dyn Fn(f32) -> f32| {
        let points = (0..=34).map(|i| r.lerp_inside(Vec2::new(i as f32 / 34.0, 1.0 - f(i as f32 / 34.0)))).collect();
        ui.painter().add(Shape::line(points, stroke));
    };
    match s {
        source::LFO1 | source::LFO2 => {
            let l = if s == source::LFO1 { &m.lfo1 } else { &m.lfo2 };
            let (shape, phase) = (l.shape.value(), l.phase.value() as f64);
            line(&|x| 0.5 + 0.5 * shape.at(phase + x as f64 * 1.999));
        }
        source::ENV => {
            let points = envelope(page, r).0;
            ui.painter().add(Shape::line(points, stroke));
        }
        source::STEPS => bars(ui, page, r, 0.62, None),
        source::RANDOM => {
            let random = m.random();
            line(&|x| 0.5 + 0.5 * random.at(21, 3.0 + x as f64 * 4.999));
        }
        source::GESTURE => {
            if let Some(path) = &page.path {
                line(&|x| crate::gesture::at(path, x as f64) as f32);
            }
        }
        _ => {
            let bar = Rect::from_min_size(Pos2::new(r.left(), r.bottom() - 3.0), Vec2::new(r.width(), 2.5));
            ui.painter().rect_filled(bar, CornerRadius::same(1), TRACK);
            // Velocity is a note's: nothing plays, nothing there.
            let there = s == source::WHEEL || page.sounding;
            let v = if there { page.shared.mods.now[s].load(Ordering::Relaxed).clamp(0.0, 1.0) } else { 0.0 };
            let filled = Rect::from_min_size(bar.min, Vec2::new(bar.width() * v, bar.height()));
            ui.painter().rect_filled(filled, CornerRadius::same(1), COLOURS[s]);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The chosen source
// ---------------------------------------------------------------------------------------------

fn editor(ui: &mut Ui, page: &Page, st: &mut State) -> bool {
    let (p, m, s) = (page.params, &page.params.modulation, st.source);
    let colour = COLOURS[s];
    let turns = page.shared.mods.turns(s);
    ui.painter().text(page.at(26.0, 358.0), Align2::LEFT_CENTER, ROWS[s], FontId::monospace(12.0), colour);
    let well = page.rect(150.0, 350.0, 500.0, 106.0);
    ui.painter().rect_filled(well, CornerRadius::same(4), WELL);
    let r = Rect::from_min_size(page.at(154.0, 358.0), Vec2::new(492.0, 90.0));
    let mut record = false;
    match s {
        source::LFO1 | source::LFO2 => {
            let l = if s == source::LFO1 { &m.lfo1 } else { &m.lfo2 };
            grid(ui, well, 8, true);
            shapes(ui, page, page.rect(26.0, 372.0, 116.0, 20.0), &l.shape);
            pace(ui, page, &l.pace);
            let curve = lfo_curve(l.shape.value(), l.phase.value(), l.smooth.value());
            graph(ui, r, colour, curve.len(), |i| 0.5 + 0.5 * curve[i]);
            playhead(ui, page, well, r, turns.rem_euclid(2.0) as f32 / 2.0);
            rate(ui, page, &l.pace, colour);
            knob(ui, page, &l.phase, 1, "PHASE", colour);
            knob(ui, page, &l.smooth, 2, "SMOOTH", colour);
            knob(ui, page, &l.fade, 3, "FADE IN", colour);
        }
        source::ENV => {
            grid(ui, well, 8, true);
            let (points, x) = envelope(page, r);
            fill(ui, &points, r.bottom(), colour);
            ui.painter().add(Shape::line(points, Stroke::new(1.8, colour)));
            playhead(ui, page, well, r, x(turns as f32));
            knob(ui, page, &m.attack, 0, "ATTACK", colour);
            knob(ui, page, &m.decay, 1, "DECAY", colour);
            knob(ui, page, &m.sustain, 2, "SUSTAIN", colour);
            knob(ui, page, &m.release, 3, "RELEASE", colour);
        }
        source::STEPS => {
            grid(ui, well, 4, false);
            pace(ui, page, &m.steps_pace);
            let length = m.steps_length.value().max(1) as f64;
            let now = page.sounding.then(|| turns.rem_euclid(length) as usize);
            draw_steps(ui, page, st, r);
            bars(ui, page, r, 0.62, now);
            rate(ui, page, &m.steps_pace, colour);
            knob(ui, page, &m.steps_length, 1, "LENGTH", colour);
            knob(ui, page, &m.steps_glide, 2, "GLIDE", colour);
        }
        source::RANDOM => {
            grid(ui, well, 8, true);
            pace(ui, page, &m.random_pace);
            let random = m.random();
            let seed = page.shared.mods.seed.load(Ordering::Relaxed);
            let first = (turns / RANDOM_PAGE).floor() * RANDOM_PAGE;
            graph(ui, r, colour, 493, |i| 0.5 + 0.5 * random.at(seed, first + i as f64 / 492.01 * RANDOM_PAGE));
            playhead(ui, page, well, r, ((turns - first) / RANDOM_PAGE) as f32);
            rate(ui, page, &m.random_pace, colour);
            knob(ui, page, &m.random_smooth, 1, "SMOOTH", colour);
        }
        source::GESTURE => {
            if let Some(path) = &page.path {
                grid(ui, well, 8, true);
                let picked = choice(ui, page.rect(26.0, 400.0, 116.0, 20.0), "sync", &["FREE", "SYNC"], p.gesture_sync.value() as usize);
                if let Some(i) = picked {
                    set(page.setter, &p.gesture_sync, i == 1);
                }
                per_note(ui, page, &m.gesture_all);
                graph(ui, r, colour, 493, |i| crate::gesture::at(path, i as f64 / 492.0) as f32);
                playhead(ui, page, well, r, on_path(turns, p.loop_mode.value()) as f32);
                if p.gesture_sync.value() {
                    knob(ui, page, &p.gesture_beats, 0, "LENGTH", colour);
                } else {
                    knob(ui, page, &p.gesture_seconds, 0, "LENGTH", colour);
                }
                record = button(ui, page.rect(796.0, 385.0, 112.0, 22.0), "REC GESTURE");
            } else {
                record = button(ui, Rect::from_center_size(well.center(), Vec2::new(112.0, 22.0)), "REC GESTURE");
            }
        }
        _ => {
            grid(ui, well, 8, true);
            graph(ui, r, colour, 2, |i| i as f32);
            if page.sounding || s == source::WHEEL {
                let v = page.shared.mods.now[s].load(Ordering::Relaxed).clamp(0.0, 1.0);
                line_at(ui, well, r, v);
                let text = format!("{:.0} %", v * 100.0);
                ui.painter().text(page.at(26.0, 380.0), Align2::LEFT_CENTER, text, FontId::monospace(10.0), AMBER);
            }
        }
    }
    ui.painter().rect_stroke(well, CornerRadius::same(4), Stroke::new(1.0, LINE), StrokeKind::Inside);
    record
}

fn grid(ui: &Ui, well: Rect, columns: usize, middle: bool) {
    for i in 1..columns {
        let x = well.left() + well.width() * i as f32 / columns as f32;
        ui.painter().vline(x, well.y_range(), Stroke::new(1.0, GRID));
    }
    if middle {
        ui.painter().hline(well.x_range(), well.center().y, Stroke::new(1.0, GRID));
    }
}

/// `n` values of 0..1 across `r`, filled down to the bottom.
fn graph(ui: &Ui, r: Rect, colour: Color32, n: usize, value: impl Fn(usize) -> f32) {
    let points: Vec<Pos2> =
        (0..n).map(|i| r.lerp_inside(Vec2::new(i as f32 / (n - 1) as f32, 1.0 - value(i)))).collect();
    fill(ui, &points, r.bottom(), colour);
    ui.painter().add(Shape::line(points, Stroke::new(1.8, colour)));
}

/// The area under a line, as strips (egui only fills convex shapes itself).
fn fill(ui: &Ui, line: &[Pos2], bottom: f32, colour: Color32) {
    let mut mesh = Mesh::default();
    let colour = colour.gamma_multiply(0.16);
    for (i, p) in line.iter().enumerate() {
        mesh.colored_vertex(*p, colour);
        mesh.colored_vertex(Pos2::new(p.x, bottom), colour);
        if i > 0 {
            let v = 2 * i as u32;
            mesh.add_triangle(v - 2, v - 1, v);
            mesh.add_triangle(v - 1, v, v + 1);
        }
    }
    ui.painter().add(Shape::mesh(mesh));
}

/// Where the newest note is, while one sounds.
fn playhead(ui: &Ui, page: &Page, well: Rect, r: Rect, x: f32) {
    if page.sounding {
        line_at(ui, well, r, x);
    }
}

fn line_at(ui: &Ui, well: Rect, r: Rect, x: f32) {
    let x = r.left() + r.width() * x.clamp(0.0, 1.0);
    ui.painter().vline(x, well.shrink(1.0).y_range(), Stroke::new(1.5, AMBER));
}

/// Two cycles, as they sound after the first one.
fn lfo_curve(shape: Wave, phase: f32, smooth: f32) -> Vec<f32> {
    const PER_CYCLE: usize = 246;
    let at = |i: usize| shape.at(phase as f64 + i as f64 / PER_CYCLE as f64);
    let k = if smooth > 0.0 { smoothing(smooth, 1.0 / PER_CYCLE as f64) } else { 1.0 };
    let mut v = at(0);
    let mut out = Vec::with_capacity(2 * PER_CYCLE + 1);
    for i in 0..=3 * PER_CYCLE {
        v += (at(i) - v) * k;
        if i >= PER_CYCLE {
            out.push(v);
        }
    }
    out
}

/// The envelope's line in `r`, and where a time is on it (below 0: since the note was let go).
fn envelope(page: &Page, r: Rect) -> (Vec<Pos2>, impl Fn(f32) -> f32) {
    let e = page.params.modulation.envelope();
    let hold = 0.25 * (e.attack + e.decay + e.release);
    let up = e.attack + e.decay + hold;
    let total = up + e.release;
    let point = |t: f32, v: f32| r.lerp_inside(Vec2::new(t / total, 1.0 - v));
    let mut points = vec![point(0.0, 0.0)];
    points.extend((0..=60).map(|i| {
        let t = e.attack + (e.decay + hold) * i as f32 / 60.0;
        point(t, e.held(t))
    }));
    let level = e.held(up);
    points.extend((1..=30).map(|i| {
        let t = e.release * i as f32 / 30.0;
        point(up + t, e.released(level, t))
    }));
    (points, move |t| if t < 0.0 { (up - t) / total } else { t.min(up) / total })
}

fn bars(ui: &Ui, page: &Page, r: Rect, strength: f32, now: Option<usize>) {
    let m = &page.params.modulation;
    let length = m.steps_length.value() as usize;
    let w = r.width() / STEPS as f32;
    for (i, step) in m.steps.iter().enumerate() {
        let h = (r.height() * step.value.unmodulated_plain_value()).max(1.0);
        let inset = (w * 0.15).min(1.0);
        let x = r.left() + i as f32 * w + inset;
        let bar = Rect::from_min_max(Pos2::new(x, r.bottom() - h), Pos2::new(x + w - 2.0 * inset, r.bottom()));
        let strength = if i >= length { 0.18 } else if now == Some(i) { 1.0 } else { strength };
        ui.painter().rect_filled(bar, CornerRadius::same(1), COLOURS[source::STEPS].gamma_multiply(strength));
    }
}

/// Draw the steps with the mouse, across as many as it goes over.
fn draw_steps(ui: &mut Ui, page: &Page, st: &mut State, r: Rect) {
    let response = ui
        .interact(r.expand2(Vec2::new(3.0, 7.0)), ui.id().with("mod steps"), Sense::click_and_drag())
        .on_hover_cursor(CursorIcon::ResizeVertical);
    let steps = &page.params.modulation.steps;
    let pointer = response.interact_pointer_pos().filter(|_| response.is_pointer_button_down_on());
    let Some(p) = pointer else {
        if let Some(i) = st.step.take() {
            page.setter.end_set_parameter(&steps[i].value);
        }
        return;
    };
    let i = (((p.x - r.left()) / r.width() * STEPS as f32).max(0.0) as usize).min(STEPS - 1);
    let v = ((r.bottom() - p.y) / r.height()).clamp(0.0, 1.0);
    if st.step != Some(i) {
        if let Some(last) = st.step {
            page.setter.end_set_parameter(&steps[last].value);
            // The ones a fast mouse jumped over.
            for j in (last.min(i) + 1)..last.max(i) {
                set(page.setter, &steps[j].value, v);
            }
        }
        page.setter.begin_set_parameter(&steps[i].value);
        st.step = Some(i);
    }
    if steps[i].value.unmodulated_plain_value() != v {
        page.setter.set_parameter(&steps[i].value, v);
    }
}

// ---------------------------------------------------------------------------------------------
// Its controls
// ---------------------------------------------------------------------------------------------

/// The knob's name, or its value while the mouse is on it.
fn knob<P: Param>(ui: &mut Ui, page: &Page, param: &P, place: usize, name: &str, colour: Color32) {
    let c = page.at(694.0 + place as f32 * 68.0, 395.0);
    let r = Rect::from_center_size(c, Vec2::splat(48.0));
    let response = dark_knob(ui, page.setter, param, r, colour, ("mod knob", param.name()));
    let at = c + Vec2::new(0.0, 28.0);
    if response.hovered() || response.dragged() {
        let text = param.normalized_value_to_string(param.unmodulated_normalized_value(), true);
        ui.painter().text(at, Align2::CENTER_CENTER, text, FontId::monospace(9.5), AMBER);
    } else {
        ui.painter().text(at, Align2::CENTER_CENTER, name, FontId::proportional(9.0), DIM);
    }
}

fn rate(ui: &mut Ui, page: &Page, q: &PaceParams, colour: Color32) {
    if q.sync.value() {
        knob(ui, page, &q.note, 0, "RATE", colour);
    } else {
        knob(ui, page, &q.hz, 0, "RATE", colour);
    }
}

fn pace(ui: &mut Ui, page: &Page, q: &PaceParams) {
    let r = page.rect(26.0, 400.0, 116.0, 20.0);
    if let Some(i) = choice(ui, r, "sync", &["FREE", "SYNC"], q.sync.value() as usize) {
        set(page.setter, &q.sync, i == 1);
    }
    per_note(ui, page, &q.all);
}

fn per_note(ui: &mut Ui, page: &Page, all: &BoolParam) {
    let r = page.rect(26.0, 428.0, 116.0, 20.0);
    if let Some(i) = choice(ui, r, "all", &["PER NOTE", "ALL"], all.value() as usize) {
        set(page.setter, all, i == 1);
    }
}

fn piece(ui: &mut Ui, r: Rect, id: egui::Id, on: bool, first: bool, last: bool) -> Response {
    let response = ui.interact(r, id, Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
    let (left, right) = (if first { 3 } else { 0 }, if last { 3 } else { 0 });
    let corners = CornerRadius { nw: left, sw: left, ne: right, se: right };
    let edge = if on { AMBER } else if response.hovered() { DIM } else { BUTTON_EDGE };
    ui.painter().rect_filled(r, corners, if on { AMBER } else { BUTTON });
    ui.painter().rect_stroke(r, corners, Stroke::new(1.0, edge), StrokeKind::Inside);
    response
}

fn choice(ui: &mut Ui, r: Rect, id: &str, labels: &[&str], selected: usize) -> Option<usize> {
    let w = r.width() / labels.len() as f32;
    let mut clicked = None;
    for (i, label) in labels.iter().enumerate() {
        let r = Rect::from_min_size(r.min + Vec2::new(i as f32 * w, 0.0), Vec2::new(w, r.height()));
        let on = i == selected;
        let id = ui.id().with(("mod choice", id, i));
        if piece(ui, r, id, on, i == 0, i + 1 == labels.len()).clicked() && !on {
            clicked = Some(i);
        }
        let ink = if on { SCREEN } else { TEXT };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::monospace(9.5), ink);
    }
    clicked
}

fn shapes(ui: &mut Ui, page: &Page, r: Rect, param: &EnumParam<Wave>) {
    let w = r.width() / Wave::ALL.len() as f32;
    for (i, shape) in Wave::ALL.into_iter().enumerate() {
        let r = Rect::from_min_size(r.min + Vec2::new(i as f32 * w, 0.0), Vec2::new(w, r.height()));
        let on = param.value() == shape;
        let id = ui.id().with(("mod shape", i));
        let response = piece(ui, r, id, on, i == 0, i + 1 == Wave::ALL.len());
        if response.clicked() && !on {
            set(page.setter, param, shape);
        }
        let points: &[(f32, f32)] = match shape {
            Wave::Sine => &[],
            Wave::Triangle => &[(0.0, 0.5), (0.25, 0.0), (0.75, 1.0), (1.0, 0.5)],
            Wave::Saw => &[(0.0, 1.0), (0.85, 0.0), (0.85, 1.0)],
            Wave::Square => &[(0.0, 1.0), (0.0, 0.0), (0.5, 0.0), (0.5, 1.0), (1.0, 1.0), (1.0, 0.25)],
        };
        let icon = Rect::from_center_size(r.center(), Vec2::new(12.0, 8.0));
        let points: Vec<Pos2> = if points.is_empty() {
            (0..=16)
                .map(|i| i as f32 / 16.0)
                .map(|x| icon.lerp_inside(Vec2::new(x, 0.5 - 0.5 * (std::f32::consts::TAU * x).sin())))
                .collect()
        } else {
            points.iter().map(|&(x, y)| icon.lerp_inside(Vec2::new(x, y))).collect()
        };
        ui.painter().add(Shape::line(points, Stroke::new(1.4, if on { SCREEN } else { TEXT })));
        response.on_hover_text_at_pointer(Wave::variants()[shape.to_index()]);
    }
}

fn button(ui: &mut Ui, r: Rect, label: &str) -> bool {
    let id = ui.id().with(("mod button", label));
    let clicked = piece(ui, r, id, false, true, true).clicked();
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::monospace(9.5), TEXT);
    clicked
}
