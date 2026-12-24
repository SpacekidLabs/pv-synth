//! The MOD page's sound: eight sources, thirteen targets, and an amount for every pair.
//!
//! Every note runs its own copy of the sources ([`Runner`]), and one more runs for the whole
//! plugin, for the sources set to ALL. The sources move every 32 samples; most targets are read
//! once per hop, when a voice makes its next spectrum. With every amount at 0 nothing here
//! touches the sound.

use crate::engine::HopParams;
use crate::gesture::{self, PATH_POINTS};
use crate::LoopMode;
use nih_plug::prelude::*;
use std::f32::consts::TAU;
use std::sync::Arc;

pub const SOURCES: usize = 8;
pub const TARGETS: usize = 13;
pub const STEPS: usize = 16;

/// In the order of the matrix's rows.
pub mod source {
    pub const LFO1: usize = 0;
    pub const LFO2: usize = 1;
    pub const ENV: usize = 2;
    pub const STEPS: usize = 3;
    pub const RANDOM: usize = 4;
    pub const GESTURE: usize = 5;
    pub const VELOCITY: usize = 6;
    pub const WHEEL: usize = 7;
}

/// In the order of the matrix's columns.
pub mod target {
    pub const POSITION: usize = 0;
    pub const SPEED: usize = 1;
    pub const TRANSIENTS: usize = 2;
    pub const NOISE: usize = 3;
    pub const SMEAR: usize = 4;
    pub const PITCH: usize = 5;
    pub const FORMANT: usize = 6;
    pub const GAIN: usize = 7;
    pub const MORPH: usize = 8;
    pub const DETUNE: usize = 9;
    pub const WIDTH: usize = 10;
    pub const DRIVE: usize = 11;
    pub const DELAY: usize = 12;
}

pub const SOURCE_NAMES: [&str; SOURCES] =
    ["LFO 1", "LFO 2", "Env", "Steps", "Random", "Gesture", "Velocity", "Wheel"];
pub const TARGET_NAMES: [&str; TARGETS] = [
    "Position", "Speed", "Transients", "Noise", "Smear", "Pitch", "Formant", "Gain", "Morph", "Detune",
    "Width", "Drive", "Delay Mix",
];

/// The effects behind the last two targets (`fx::SPECS` indices): DIODE's drive, DELAY's mix.
pub const TARGET_FX: [usize; 2] = [0, 2];

/// Semitones at 100 %. An octave, so vibrato still has fine steps (1 % = 12 cents); every other
/// target goes its knob's whole way.
pub const PITCH_SEMITONES: f32 = 12.0;

/// Note values for SYNC, slowest first: the name and its length in beats.
pub const PACES: [(&str, f64); 14] = [
    ("8 bars", 32.0),
    ("4 bars", 16.0),
    ("2 bars", 8.0),
    ("1 bar", 4.0),
    ("1/2", 2.0),
    ("1/2T", 4.0 / 3.0),
    ("1/4", 1.0),
    ("1/4T", 2.0 / 3.0),
    ("1/8", 0.5),
    ("1/8T", 1.0 / 3.0),
    ("1/16", 0.25),
    ("1/16T", 1.0 / 6.0),
    ("1/32", 0.125),
    ("1/64", 0.0625),
];

#[derive(Enum, Debug, PartialEq, Eq, Clone, Copy, Default)]
pub enum Shape {
    #[default]
    #[name = "Sine"]
    Sine,
    #[name = "Triangle"]
    Triangle,
    #[name = "Saw"]
    Saw,
    #[name = "Square"]
    Square,
}

impl Shape {
    pub const ALL: [Shape; 4] = [Shape::Sine, Shape::Triangle, Shape::Saw, Shape::Square];

    /// -1..1 at `phase` cycles.
    #[inline]
    pub fn at(self, phase: f64) -> f32 {
        let x = phase.rem_euclid(1.0) as f32;
        match self {
            Shape::Sine => (TAU * x).sin(),
            Shape::Triangle => 4.0 * ((x + 0.75).fract() - 0.5).abs() - 1.0,
            Shape::Saw => 2.0 * x - 1.0,
            Shape::Square => if x < 0.5 { 1.0 } else { -1.0 },
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Settings, as the audio thread reads them once per block
// ---------------------------------------------------------------------------------------------

/// How fast a source goes round.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pace {
    Hz(f32),
    /// Beats per cycle (or per step).
    Beats(f64),
}

impl Default for Pace {
    fn default() -> Self {
        Self::Hz(1.0)
    }
}

impl Pace {
    /// Cycles in `samples`.
    fn step(self, samples: f64, clock: &Clock) -> f64 {
        match self {
            Pace::Hz(hz) => hz as f64 * samples / clock.sample_rate as f64,
            Pace::Beats(beats) => samples * clock.beats_per_sample / beats,
        }
    }
    /// Where the host's song is, in cycles.
    fn at_song(self, clock: &Clock) -> Option<f64> {
        match (self, clock.beat) {
            (Pace::Beats(beats), Some(beat)) => Some(beat / beats),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Lfo {
    pub shape: Shape,
    pub pace: Pace,
    /// One for every note, starting with it. Otherwise they share one.
    pub per_note: bool,
    /// Cycles the LFO starts at.
    pub phase: f32,
    /// 0..1: rounds the corners off.
    pub smooth: f32,
    /// Seconds until the LFO is fully there after a note starts.
    pub fade: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Envelope {
    /// Seconds, and a level.
    pub attack: f32,
    pub decay: f32,
    pub sustain: f32,
    pub release: f32,
}

impl Envelope {
    /// How many time constants fit in the decay and release times: they end within 5 %.
    const REACH: f32 = 3.0;

    /// The level `t` seconds into a held note.
    pub fn held(&self, t: f32) -> f32 {
        if t < self.attack {
            return t / self.attack;
        }
        self.sustain + (1.0 - self.sustain) * (-Self::REACH * (t - self.attack) / self.decay.max(1e-4)).exp()
    }
    /// The level `t` seconds after letting go at level `from`.
    pub fn released(&self, from: f32, t: f32) -> f32 {
        from * (-Self::REACH * t / self.release.max(1e-4)).exp()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sequence {
    pub values: [f32; STEPS],
    /// Steps played, 1..=STEPS.
    pub length: usize,
    /// Time per step.
    pub pace: Pace,
    pub per_note: bool,
    /// 0..1: the part of a step spent sliding to it from the one before.
    pub glide: f32,
}

impl Default for Sequence {
    fn default() -> Self {
        Self { values: [0.0; STEPS], length: STEPS, pace: Pace::default(), per_note: true, glide: 0.0 }
    }
}

impl Sequence {
    /// 0..1 at `x` steps since the start.
    pub fn at(&self, x: f64) -> f32 {
        let n = x.floor();
        let len = self.length.clamp(1, STEPS) as i64;
        let value = |n: i64| self.values[n.rem_euclid(len) as usize];
        // The very first step has none before it.
        let from = if n <= 0.0 { value(n as i64) } else { value(n as i64 - 1) };
        slide(from, value(n as i64), (x - n) as f32, self.glide)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Random {
    pub pace: Pace,
    pub per_note: bool,
    /// 0 = jumps to each new value, 1 = always on its way to the next.
    pub smooth: f32,
}

impl Random {
    /// -1..1 at `x` values since the start; the same `seed` gives the same movement.
    pub fn at(&self, seed: u64, x: f64) -> f32 {
        let n = x.floor();
        let i = n as i64 as u64;
        slide(random(seed, i.wrapping_sub(1)), random(seed, i), (x - n) as f32, self.smooth)
    }
}

/// From one value to the next over the first `part` of the way.
fn slide(from: f32, to: f32, x: f32, part: f32) -> f32 {
    if part <= 0.0 || x >= part {
        return to;
    }
    let t = x / part;
    from + (to - from) * t * t * (3.0 - 2.0 * t)
}

/// splitmix64 to -1..1.
fn random(seed: u64, n: u64) -> f32 {
    let mut x = seed.wrapping_mul(0xD134_2543_DE82_EF95).wrapping_add(n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 23) as f32 - 1.0
}

/// Everything on the MOD page.
#[derive(Clone, Copy, Debug, Default)]
pub struct Modulation {
    pub lfo: [Lfo; 2],
    pub env: Envelope,
    pub steps: Sequence,
    pub random: Random,
    /// The recorded gesture as a source: passes per sample, and whether each note has its own.
    pub gesture_rate: f64,
    /// Beats per pass when it follows the host.
    pub gesture_beats: Option<f64>,
    pub gesture_per_note: bool,
    /// The mod wheel, 0..1.
    pub wheel: f32,
    /// By source, then target: -1..1.
    pub amounts: [[f32; TARGETS]; SOURCES],
}

impl Modulation {
    pub fn active(&self) -> bool {
        self.amounts.iter().flatten().any(|a| *a != 0.0)
    }

    /// What all sources together add to one target.
    pub fn sum(&self, now: &[f32; SOURCES], target: usize) -> f32 {
        self.amounts.iter().zip(now).map(|(a, v)| a[target] * v).sum()
    }

    /// `p` with every target moved as far as `now` moves it. The effects and the gain are
    /// not in `p`.
    pub fn applied(&self, now: &[f32; SOURCES], p: &HopParams) -> HopParams {
        let by = |t: usize| self.sum(now, t);
        let unit = |v: f32, t: usize| (v + by(t)).clamp(0.0, 1.0);
        let mut m = *p;
        m.position_offset = by(target::POSITION);
        m.pitch = by(target::PITCH) * PITCH_SEMITONES;
        let speed = by(target::SPEED);
        if speed != 0.0 {
            m.speed = (p.speed + speed * 8.0).clamp(-4.0, 4.0);
        }
        m.transient_preserve = unit(p.transient_preserve, target::TRANSIENTS);
        let noise = by(target::NOISE);
        if noise != 0.0 {
            // Along the knob, which is finer at the bottom.
            let range = noise_range();
            m.noise_threshold = range.unnormalize((range.normalize(p.noise_threshold) + noise).clamp(0.0, 1.0));
        }
        m.incoherence = unit(p.incoherence, target::SMEAR);
        m.formant = (p.formant + by(target::FORMANT) * 48.0).clamp(-24.0, 24.0);
        // Velocity's own share is added later, so Morph may still be over or under here.
        m.morph = p.morph + by(target::MORPH);
        m.detune = (p.detune + by(target::DETUNE) * 50.0).clamp(0.0, 50.0);
        m.width = unit(p.width, target::WIDTH);
        m
    }

    /// What GAIN does to one voice: 1 at rest, along the knob's own scale (up to +12 dB, down to
    /// silence).
    pub fn gain(&self, now: &[f32; SOURCES]) -> f32 {
        let by = self.sum(now, target::GAIN);
        if by == 0.0 {
            return 1.0;
        }
        let range = gain_range();
        range.unnormalize((range.normalize(1.0) + by).clamp(0.0, 1.0))
    }
}

/// The NOISE knob's scale.
pub fn noise_range() -> FloatRange {
    FloatRange::Skewed { min: 0.0, max: 0.2, factor: FloatRange::skew_factor(-1.5) }
}

/// The GAIN knob's scale. Its bottom is silence.
pub fn gain_range() -> FloatRange {
    FloatRange::Skewed {
        min: 0.0,
        max: util::db_to_gain(12.0),
        factor: FloatRange::gain_skew_factor(-36.0, 12.0),
    }
}

/// Where a playhead at `pos` frames reads with POSITION moved by `offset` loop lengths.
pub fn moved_position(pos: f64, offset: f32, lo: f64, hi: f64, mode: LoopMode) -> f64 {
    if offset == 0.0 {
        return pos;
    }
    let span = hi - lo;
    let x = pos - lo + offset as f64 * span;
    lo + match mode {
        LoopMode::Loop => x.rem_euclid(span),
        LoopMode::PingPong => span - (x.rem_euclid(2.0 * span) - span).abs(),
        LoopMode::OneShot => x.clamp(0.0, span),
    }
}

// ---------------------------------------------------------------------------------------------
// The sources, running
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub sample_rate: f32,
    pub beats_per_sample: f64,
    /// Where the host's song is at the end of this stretch, while it plays.
    pub beat: Option<f64>,
}

/// One set of running sources: a note's own, or the one all notes share.
#[derive(Clone, Copy, Debug, Default)]
pub struct Runner {
    /// Cycles since the start.
    pub lfo: [f64; 2],
    smoothed: [Option<f32>; 2],
    pub steps: f64,
    pub random: f64,
    pub gesture: f64,
    pub seed: u64,
    /// Seconds since the note started, and since it was let go (with the envelope's level then).
    pub age: f32,
    let_go: Option<(f32, f32)>,
    pub now: [f32; SOURCES],
}

impl Runner {
    /// Seconds since the note was let go, if it was.
    pub fn let_go(&self) -> Option<f32> {
        self.let_go.map(|(_, t)| t)
    }

    /// `ahead` is how far into its movement a note starts, in seconds: half a hop, because that is
    /// where the middle of its first spectrum is heard.
    pub fn new(seed: u64, ahead: f32) -> Self {
        Self { seed, age: ahead, ..Self::default() }
    }

    /// Move on by `samples`.
    pub fn advance(&mut self, m: &Modulation, samples: usize, clock: &Clock, held: bool) {
        let n = samples as f64;
        let secs = samples as f32 / clock.sample_rate;
        self.age += secs;
        match &mut self.let_go {
            Some((_, t)) if !held => *t += secs,
            // Played again before it had faded (the drone).
            Some(_) => self.let_go = None,
            None if !held => self.let_go = Some((m.env.held(self.age), 0.0)),
            None => {}
        }
        for i in 0..2 {
            self.lfo[i] += m.lfo[i].pace.step(n, clock);
            let raw = m.lfo[i].shape.at(self.lfo[i] + m.lfo[i].phase as f64);
            self.smoothed[i] = Some(match self.smoothed[i] {
                Some(v) if m.lfo[i].smooth > 0.0 => v + (raw - v) * smoothing(m.lfo[i].smooth, m.lfo[i].pace.step(n, clock)),
                _ => raw,
            });
        }
        self.steps += m.steps.pace.step(n, clock);
        self.random += m.random.pace.step(n, clock);
        self.gesture += m.gesture_rate * n;
    }

    /// The shared set keeps to the song while the host plays.
    pub fn follow_song(&mut self, m: &Modulation, clock: &Clock) {
        for i in 0..2 {
            if let Some(x) = m.lfo[i].pace.at_song(clock) {
                self.lfo[i] = x;
            }
        }
        if let Some(x) = m.steps.pace.at_song(clock) {
            self.steps = x;
        }
        if let Some(x) = m.random.pace.at_song(clock) {
            self.random = x;
        }
        if let (Some(beats), Some(beat)) = (m.gesture_beats, clock.beat) {
            self.gesture = beat / beats;
        }
    }

    /// Work out what every source is at now. `all` is the shared set.
    pub fn read(&mut self, m: &Modulation, all: &Runner, velocity: f32, path: Option<&[f32; PATH_POINTS]>, mode: LoopMode) {
        for i in 0..2 {
            let l = &m.lfo[i];
            let from = if l.per_note { &*self } else { all };
            let v = from.smoothed[i].unwrap_or_else(|| l.shape.at(from.lfo[i] + l.phase as f64));
            let fade = if l.fade > 0.0 { (self.age / l.fade).min(1.0) } else { 1.0 };
            self.now[i] = v * fade;
        }
        self.now[source::ENV] = match self.let_go {
            Some((from, t)) => m.env.released(from, t),
            None => m.env.held(self.age),
        };
        self.now[source::STEPS] = m.steps.at(if m.steps.per_note { self.steps } else { all.steps });
        let (seed, x) = if m.random.per_note { (self.seed, self.random) } else { (all.seed, all.random) };
        self.now[source::RANDOM] = m.random.at(seed, x);
        let x = if m.gesture_per_note { self.gesture } else { all.gesture };
        self.now[source::GESTURE] = path.map_or(0.0, |p| gesture::at(p, on_path(x, mode)) as f32);
        self.now[source::VELOCITY] = velocity;
        self.now[source::WHEEL] = m.wheel;
    }
}

/// The place on the path after `x` passes.
pub fn on_path(x: f64, mode: LoopMode) -> f64 {
    match mode {
        LoopMode::Loop => x.rem_euclid(1.0),
        LoopMode::PingPong => 1.0 - (x.rem_euclid(2.0) - 1.0).abs(),
        LoopMode::OneShot => x.clamp(0.0, 1.0),
    }
}

/// How far a smoothed LFO gets towards its shape in `cycles`.
pub fn smoothing(smooth: f32, cycles: f64) -> f32 {
    /// Cycles the corners take at full SMOOTH.
    const MOST: f64 = 0.12;
    1.0 - (-cycles / (MOST * smooth as f64)).exp() as f32
}

// ---------------------------------------------------------------------------------------------
// Host parameters
// ---------------------------------------------------------------------------------------------

/// What one source moves, and how far. Never renumber or rename the ids: sessions and sounds
/// find the amounts by them.
#[derive(Params)]
pub struct RouteParams {
    #[id = "r-position"]
    position: FloatParam,
    #[id = "r-speed"]
    speed: FloatParam,
    #[id = "r-transients"]
    transients: FloatParam,
    #[id = "r-noise"]
    noise: FloatParam,
    #[id = "r-smear"]
    smear: FloatParam,
    #[id = "r-pitch"]
    pitch: FloatParam,
    #[id = "r-formant"]
    formant: FloatParam,
    #[id = "r-gain"]
    gain: FloatParam,
    #[id = "r-morph"]
    morph: FloatParam,
    #[id = "r-detune"]
    detune: FloatParam,
    #[id = "r-width"]
    width: FloatParam,
    #[id = "r-drive"]
    drive: FloatParam,
    #[id = "r-delay"]
    delay: FloatParam,
}

impl RouteParams {
    fn new(source: usize, amounts: &[f32; TARGETS]) -> Self {
        let amount = |target: usize| {
            crate::bipolar_param(&format!("{} to {}", SOURCE_NAMES[source], TARGET_NAMES[target]), amounts[target])
        };
        Self {
            position: amount(0),
            speed: amount(1),
            transients: amount(2),
            noise: amount(3),
            smear: amount(4),
            pitch: amount(5),
            formant: amount(6),
            gain: amount(7),
            morph: amount(8),
            detune: amount(9),
            width: amount(10),
            drive: amount(11),
            delay: amount(12),
        }
    }

    /// By target.
    pub fn all(&self) -> [&FloatParam; TARGETS] {
        [
            &self.position,
            &self.speed,
            &self.transients,
            &self.noise,
            &self.smear,
            &self.pitch,
            &self.formant,
            &self.gain,
            &self.morph,
            &self.detune,
            &self.width,
            &self.drive,
            &self.delay,
        ]
    }
}

/// One speed in two units: Hz, or a note value while SYNC is on. And whether every note has its own.
#[derive(Params)]
pub struct PaceParams {
    #[id = "hz"]
    pub hz: FloatParam,
    #[id = "note"]
    pub note: IntParam,
    #[id = "sync"]
    pub sync: BoolParam,
    #[id = "all"]
    pub all: BoolParam,
}

impl PaceParams {
    fn new(name: &str, sync: bool, hz: f32, note: i32) -> Self {
        Self {
            hz: FloatParam::new(
                format!("{name} Rate"),
                hz,
                FloatRange::Skewed { min: 0.02, max: 20.0, factor: FloatRange::skew_factor(-2.0) },
            )
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_rounded(2)),
            note: IntParam::new(
                format!("{name} Rate (Synced)"),
                note,
                IntRange::Linear { min: 0, max: PACES.len() as i32 - 1 },
            )
            .with_value_to_string(Arc::new(|v| pace(v).0.to_owned()))
            .with_string_to_value(Arc::new(|s| {
                PACES.iter().position(|(name, _)| name.eq_ignore_ascii_case(s.trim())).map(|i| i as i32)
            })),
            sync: BoolParam::new(format!("{name} Sync"), sync),
            all: all_param(name, false),
        }
    }

    pub fn value(&self) -> Pace {
        if self.sync.value() {
            Pace::Beats(pace(self.note.value()).1)
        } else {
            Pace::Hz(self.hz.value())
        }
    }

    pub fn per_note(&self) -> bool {
        !self.all.value()
    }
}

fn pace(note: i32) -> (&'static str, f64) {
    PACES[(note.max(0) as usize).min(PACES.len() - 1)]
}

fn all_param(name: &str, default: bool) -> BoolParam {
    BoolParam::new(format!("{name} Shared"), default)
        .with_value_to_string(Arc::new(|v| if v { "All" } else { "Per note" }.into()))
        .with_string_to_value(Arc::new(|s| match s.trim().to_ascii_lowercase().as_str() {
            "all" => Some(true),
            "per note" => Some(false),
            _ => None,
        }))
}

fn percent(name: &str, default: f32) -> FloatParam {
    FloatParam::new(name, default, FloatRange::Linear { min: 0.0, max: 1.0 })
        .with_unit(" %")
        .with_value_to_string(formatters::v2s_f32_percentage(0))
        .with_string_to_value(formatters::s2v_f32_percentage())
}

#[derive(Params)]
pub struct LfoParams {
    #[id = "shape"]
    pub shape: EnumParam<Shape>,
    #[nested]
    pub pace: PaceParams,
    #[id = "phase"]
    pub phase: FloatParam,
    #[id = "smooth"]
    pub smooth: FloatParam,
    #[id = "fade"]
    pub fade: FloatParam,
}

impl LfoParams {
    fn new(name: &str, sync: bool, hz: f32, note: i32) -> Self {
        Self {
            shape: EnumParam::new(format!("{name} Shape"), Shape::Sine),
            pace: PaceParams::new(name, sync, hz, note),
            phase: FloatParam::new(format!("{name} Phase"), 0.0, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit("°")
                .with_value_to_string(Arc::new(|v| format!("{:.0}", v * 360.0)))
                .with_string_to_value(Arc::new(|s| {
                    s.trim().trim_end_matches('°').trim().parse::<f32>().ok().map(|v| v / 360.0)
                })),
            smooth: percent(&format!("{name} Smooth"), 0.0),
            fade: crate::ms_param(&format!("{name} Fade In"), 0.0, 0.0, 10_000.0),
        }
    }

    fn value(&self) -> Lfo {
        Lfo {
            shape: self.shape.value(),
            pace: self.pace.value(),
            per_note: self.pace.per_note(),
            phase: self.phase.value(),
            smooth: self.smooth.value(),
            fade: self.fade.value() / 1000.0,
        }
    }
}

#[derive(Params)]
pub struct StepParam {
    #[id = "step"]
    pub value: FloatParam,
}

/// Prefixed with `mod_` in the plugin's own list.
#[derive(Params)]
pub struct ModParams {
    #[nested(id_prefix = "l1", group = "LFO 1")]
    pub lfo1: LfoParams,
    #[nested(id_prefix = "l2", group = "LFO 2")]
    pub lfo2: LfoParams,
    #[id = "env-a"]
    pub attack: FloatParam,
    #[id = "env-d"]
    pub decay: FloatParam,
    #[id = "env-s"]
    pub sustain: FloatParam,
    #[id = "env-r"]
    pub release: FloatParam,
    #[nested(id_prefix = "st", group = "Steps")]
    pub steps_pace: PaceParams,
    #[id = "st-length"]
    pub steps_length: IntParam,
    #[id = "st-glide"]
    pub steps_glide: FloatParam,
    #[nested(array, group = "Steps")]
    pub steps: [StepParam; STEPS],
    #[nested(id_prefix = "rnd", group = "Random")]
    pub random_pace: PaceParams,
    #[id = "rnd-smooth"]
    pub random_smooth: FloatParam,
    #[id = "ges-all"]
    pub gesture_all: BoolParam,
    /// By source.
    #[nested(array, group = "Mod Amounts")]
    pub routes: [RouteParams; SOURCES],
}

impl Default for ModParams {
    fn default() -> Self {
        Self::new(&[[0.0; TARGETS]; SOURCES])
    }
}

impl ModParams {
    /// With these amounts as the defaults (0 but for pictures).
    pub(crate) fn new(amounts: &[[f32; TARGETS]; SOURCES]) -> Self {
        // Something to hear as soon as STEPS is routed.
        const START: [f32; STEPS] =
            [0.9, 0.2, 0.55, 0.35, 1.0, 0.1, 0.7, 0.45, 0.85, 0.3, 0.6, 0.15, 0.95, 0.5, 0.25, 0.75];
        Self {
            lfo1: LfoParams::new("LFO 1", true, 1.0, 4),
            lfo2: LfoParams::new("LFO 2", false, 0.2, 1),
            attack: crate::ms_param("Mod Attack", 10.0, 1.0, 10_000.0),
            decay: crate::ms_param("Mod Decay", 600.0, 5.0, 10_000.0),
            sustain: percent("Mod Sustain", 0.3),
            release: crate::ms_param("Mod Release", 600.0, 5.0, 10_000.0),
            steps_pace: PaceParams::new("Steps", true, 8.0, 10),
            steps_length: IntParam::new("Steps Length", STEPS as i32, IntRange::Linear { min: 1, max: STEPS as i32 }),
            steps_glide: percent("Steps Glide", 0.0),
            steps: std::array::from_fn(|i| StepParam { value: percent(&format!("Step {}", i + 1), START[i]) }),
            random_pace: PaceParams::new("Random", true, 4.0, 8),
            random_smooth: percent("Random Smooth", 0.65),
            gesture_all: all_param("Gesture", false),
            routes: std::array::from_fn(|s| RouteParams::new(s, &amounts[s])),
        }
    }

    /// Everything but the wheel and the gesture's speed, which `process` knows.
    pub fn value(&self) -> Modulation {
        Modulation {
            lfo: [self.lfo1.value(), self.lfo2.value()],
            env: self.envelope(),
            steps: self.sequence(),
            random: self.random(),
            gesture_per_note: !self.gesture_all.value(),
            amounts: std::array::from_fn(|s| self.routes[s].all().map(|p| p.value())),
            ..Default::default()
        }
    }

    pub fn envelope(&self) -> Envelope {
        Envelope {
            attack: self.attack.value() / 1000.0,
            decay: self.decay.value() / 1000.0,
            sustain: self.sustain.value(),
            release: self.release.value() / 1000.0,
        }
    }

    pub fn sequence(&self) -> Sequence {
        Sequence {
            values: std::array::from_fn(|i| self.steps[i].value.value()),
            length: self.steps_length.value() as usize,
            pace: self.steps_pace.value(),
            per_note: self.steps_pace.per_note(),
            glide: self.steps_glide.value(),
        }
    }

    pub fn random(&self) -> Random {
        Random {
            pace: self.random_pace.value(),
            per_note: self.random_pace.per_note(),
            smooth: self.random_smooth.value(),
        }
    }
}

/// Move DIODE's drive and DELAY's mix by `by` (1 = the knob's whole way).
pub fn move_fx(by: [f32; 2], settings: &mut [crate::fx::Setting; crate::fx::N]) {
    if by[0] != 0.0 {
        let k = &crate::fx::SPECS[TARGET_FX[0]].knobs[0];
        let drive = &mut settings[TARGET_FX[0]].k[0];
        *drive = (*drive + by[0] * (k.max - k.min)).clamp(k.min, k.max);
    }
    if by[1] != 0.0 {
        let mix = &mut settings[TARGET_FX[1]].mix;
        *mix = (*mix + by[1] * 100.0).clamp(0.0, 100.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: Clock = Clock { sample_rate: 48_000.0, beats_per_sample: 2.0 / 48_000.0, beat: None };

    fn with(source: usize, target: usize, amount: f32) -> Modulation {
        let mut m = ModParams::default().value();
        m.amounts[source][target] = amount;
        m
    }

    #[test]
    fn nothing_is_routed_until_you_do_it() {
        let m = ModParams::default().value();
        assert!(!m.active());
        // Not even a rounding: the knobs come through as they are.
        let p = HopParams { noise_threshold: 0.0371, morph: 0.3, detune: 12.3, speed: 0.71, ..Default::default() };
        let q = m.applied(&[1.0; SOURCES], &p);
        assert_eq!(format!("{p:?}"), format!("{q:?}"));
        assert_eq!(m.gain(&[1.0; SOURCES]), 1.0);
    }

    #[test]
    fn the_amounts_are_in_the_order_of_the_sound() {
        for (s, source) in SOURCE_NAMES.iter().enumerate() {
            let p = RouteParams::new(s, &[0.0; TARGETS]);
            for (t, target) in TARGET_NAMES.iter().enumerate() {
                assert_eq!(p.all()[t].name(), format!("{source} to {target}"));
            }
        }
        use crate::fx::SPECS;
        assert_eq!((SPECS[TARGET_FX[0]].name, SPECS[TARGET_FX[0]].knobs[0].name), ("DIODE", "DRIVE"));
        assert_eq!(SPECS[TARGET_FX[1]].name, "DELAY");
    }

    #[test]
    fn full_amounts_stay_inside_the_knobs() {
        for sign in [-1.0f32, 1.0] {
            let m = Modulation { amounts: [[sign; TARGETS]; SOURCES], ..Default::default() };
            let p = m.applied(&[1.0; SOURCES], &HopParams::default());
            assert!((-4.0..=4.0).contains(&p.speed) && (-24.0..=24.0).contains(&p.formant));
            assert!((0.0..=0.2001).contains(&p.noise_threshold), "{}", p.noise_threshold);
            for v in [p.transient_preserve, p.incoherence, p.width] {
                assert!((0.0..=1.0).contains(&v));
            }
            assert!((0.0..=50.0).contains(&p.detune));
            let gain = m.gain(&[1.0; SOURCES]);
            assert!(if sign > 0.0 { (gain - 3.98).abs() < 0.01 } else { gain == 0.0 }, "{gain}");
        }
    }

    #[test]
    fn shapes_start_where_they_are_drawn() {
        for (shape, at) in [
            (Shape::Sine, [0.0, 1.0, 0.0, -1.0]),
            (Shape::Triangle, [0.0, 1.0, 0.0, -1.0]),
            (Shape::Saw, [-1.0, -0.5, 0.0, 0.5]),
            (Shape::Square, [1.0, 1.0, -1.0, -1.0]),
        ] {
            for (i, want) in at.into_iter().enumerate() {
                for cycle in [-3.0, 0.0, 1000.0] {
                    let got = shape.at(cycle + i as f64 / 4.0);
                    assert!((got - want).abs() < 1e-4, "{shape:?} {i}: {got}");
                }
            }
        }
    }

    #[test]
    fn an_lfo_goes_round_at_its_rate_and_fades_in() {
        let mut m = Modulation::default();
        m.lfo[0] = Lfo { pace: Pace::Hz(2.0), per_note: true, fade: 1.0, ..Default::default() };
        // Half a second per beat: a 1/2 note is a second.
        m.lfo[1] = Lfo { pace: Pace::Beats(2.0), per_note: true, ..Default::default() };
        let (all, mut r) = (Runner::default(), Runner::new(1, 0.0));
        for i in 1..=1500 {
            r.advance(&m, 32, &CLOCK, true);
            r.read(&m, &all, 1.0, None, LoopMode::Loop);
            let t = i as f32 * 32.0 / 48_000.0;
            assert!((r.now[0] - (TAU * 2.0 * t).sin() * t.min(1.0)).abs() < 2e-3);
            assert!((r.now[1] - (TAU * t).sin()).abs() < 2e-3);
        }
    }

    #[test]
    fn the_envelope_has_no_jumps() {
        let m = Modulation {
            env: Envelope { attack: 0.05, decay: 0.2, sustain: 0.4, release: 0.3 },
            ..Default::default()
        };
        let (all, mut r) = (Runner::default(), Runner::new(1, 0.0));
        let mut last = 0.0;
        let mut most = 0.0f32;
        for i in 0..3000 {
            r.advance(&m, 32, &CLOCK, i < 1500);
            r.read(&m, &all, 1.0, None, LoopMode::Loop);
            let v = r.now[source::ENV];
            // The steepest it goes is the attack.
            assert!((v - last).abs() < 1.1 * 32.0 / 48_000.0 / 0.05, "{i}: {last} to {v}");
            most = most.max(v);
            if i == 1499 {
                assert!((v - 0.4).abs() < 1e-3);
            }
            last = v;
        }
        assert!(most > 0.98 && last < 0.001, "{most} {last}");
    }

    #[test]
    fn steps_play_their_length_and_glide() {
        let mut s = Sequence { length: 3, ..Default::default() };
        s.values[..4].copy_from_slice(&[0.2, 0.8, 0.4, 1.0]);
        let played: Vec<f32> = (0..7).map(|i| s.at(i as f64 + 0.5)).collect();
        assert_eq!(played, [0.2, 0.8, 0.4, 0.2, 0.8, 0.4, 0.2]);
        s.glide = 1.0;
        assert_eq!(s.at(0.0), 0.2, "nothing to glide from at the start");
        assert!((s.at(1.5) - 0.5).abs() < 1e-6);
        assert!((s.at(3.0) - 0.4).abs() < 1e-6, "from the last step back to the first");
    }

    #[test]
    fn random_is_the_same_for_a_note_and_different_between_notes() {
        let r = Random { smooth: 1.0, ..Default::default() };
        let line = |seed| (0..400).map(|i| r.at(seed, i as f64 * 0.05)).collect::<Vec<_>>();
        assert_eq!(line(7), line(7));
        assert_ne!(line(7), line(8));
        let a = line(7);
        assert!(a.iter().all(|v| v.abs() <= 1.0));
        assert!(a.windows(2).all(|w| (w[1] - w[0]).abs() < 0.2), "smooth has no jumps");
        assert!(a.iter().fold(0.0f32, |m, v| m.max(v.abs())) > 0.7);
    }

    #[test]
    fn a_shared_source_is_the_same_in_every_note_and_keeps_to_the_song() {
        let mut m = Modulation::default();
        m.lfo[0] = Lfo { pace: Pace::Beats(4.0), per_note: false, ..Default::default() };
        m.steps = Sequence { pace: Pace::Beats(0.25), per_note: false, ..ModParams::default().sequence() };
        m.steps.per_note = false;
        let mut all = Runner::default();
        let clock = Clock { beat: Some(5.1), ..CLOCK };
        all.advance(&m, 32, &clock, true);
        all.follow_song(&m, &clock);
        // The LFO's smoothed value is worked out before the jump; read it at the next step.
        all.advance(&m, 32, &clock, true);
        let (mut a, mut b) = (Runner::new(1, 0.0), Runner::new(2, 0.3));
        for r in [&mut a, &mut b] {
            r.read(&m, &all, 1.0, None, LoopMode::Loop);
        }
        assert_eq!(a.now[0], b.now[0]);
        assert_eq!(a.now[source::STEPS], b.now[source::STEPS]);
        // Beat 5.1 is a quarter and a bit into bar 2, on step 21 (5 of 16).
        assert!((a.now[0] - (TAU * 1.275).sin()).abs() < 1e-2, "{}", a.now[0]);
        assert_eq!(a.now[source::STEPS], m.steps.values[4]);
    }

    #[test]
    fn position_stays_in_the_loop() {
        for (mode, offset, want) in [
            (LoopMode::Loop, 0.75, 125.0),
            (LoopMode::PingPong, 0.75, 175.0),
            (LoopMode::OneShot, 0.75, 200.0),
            (LoopMode::Loop, -0.75, 175.0),
            (LoopMode::PingPong, -0.75, 125.0),
            (LoopMode::OneShot, -0.75, 100.0),
            (LoopMode::Loop, 0.0, 150.0),
        ] {
            assert_eq!(moved_position(150.0, offset, 100.0, 200.0, mode), want, "{mode:?} {offset}");
        }
    }

    #[test]
    fn effects_move_within_their_knobs() {
        let start = crate::fx::Setting { on: true, mode: 0, k: [18.0, 0.0, 0.0, 0.0], mix: 30.0 };
        for (by, drive, mix) in [([0.0, 0.0], 18.0, 30.0), ([0.25, 0.5], 27.0, 80.0), ([2.0, -2.0], 36.0, 0.0)] {
            let mut s = [start; crate::fx::N];
            move_fx(by, &mut s);
            assert_eq!((s[0].k[0], s[2].mix), (drive, mix));
            assert_eq!((s[2].k[0], s[0].mix), (18.0, 30.0), "nothing else moves");
        }
    }

    #[test]
    fn one_route_moves_one_target() {
        let base = format!("{:?}", HopParams::default());
        for t in 0..TARGETS {
            let m = with(source::VELOCITY, t, 0.3);
            let mut now = [0.0; SOURCES];
            now[source::VELOCITY] = 1.0;
            let moved = format!("{:?}", m.applied(&now, &HopParams::default()));
            let fields = |s: &str| s.split(", ").map(str::to_owned).collect::<Vec<_>>();
            let changed = fields(&moved).iter().zip(fields(&base)).filter(|(a, b)| *a != b).count();
            let want = !matches!(t, target::GAIN | target::DRIVE | target::DELAY) as usize;
            assert_eq!(changed, want, "{}", TARGET_NAMES[t]);
        }
    }
}
