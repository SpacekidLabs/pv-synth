//! The chorus: two modelled bucket-brigade (BBD) delay lines, from the 2026-12-16 ear test
//! (NAPKIN "CHORUS · signature", stars DIMENSION, BBD ANALOG, GOLDEN DIMENSION, OLD UNIT).
//!
//! Each line: input filter → compressor (2:1, NE570-style) → soft saturation → the delay →
//! an output filter that follows the BBD clock (clock = stages / 2 / delay, so a longer delay
//! is darker) → expander. No clock hold, so no aliasing. The compander's two envelopes
//! don't quite agree, which gives the slight breathing.
//!
//! The lines are moved by rounded triangle LFOs whose rate drifts slowly. GOLDEN blends each
//! line's plain triangle into two triangles at golden-ratio rates (line A: ×1 and ×φ, line B: ×φ²
//! and ×1/φ), so the movement never repeats. WIDTH goes from BBD (the lines move opposite, one
//! per side) to DIMENSION (each side also gets the other line, inverted). AGE goes from a new unit
//! to an old one: more rate drift, the lines further apart, darker filters, a hotter compander.
//!
//! No noise is added anywhere: silence in, silence out.

use crate::diode::{Clipper, Kind, Oversampler, Quality, Side};
use crate::dsp::{coef, Rng};

/// Where the DIODE sits (ear test round 7: POST, PRE and IN LOOP all starred).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiodePlace {
    /// On the chorus's wet output.
    Post,
    /// On what goes into the delay lines: the chorus copies the dirt.
    Pre,
    /// Inside the lines, in place of their soft saturation: with Feedback, each pass gets dirtier.
    Loop,
}

/// The diodes, as starred: germanium on the top of the wave, LED on the bottom (ODD DIODE's
/// "Broken Radio" pair).
const DIODE_UP: Side = Side { kind: Kind::Germanium, cap: 22e-9 };
const DIODE_DOWN: Side = Side { kind: Kind::Led, cap: 22e-9 };
/// With the DIODE in the LOOP, how much of the loop's (1 − g) is left (smaller = rings longer).
const LOOP_DIODE_PUSH: f32 = 0.5;
/// In the LOOP: the same pair with a smaller cap (RC corner ~15 kHz instead of ~3 kHz).
const LOOP_UP: Side = Side { kind: Kind::Germanium, cap: 4.7e-9 };
const LOOP_DOWN: Side = Side { kind: Kind::Led, cap: 4.7e-9 };

/// DIODE knob (0..1) → drive in dB: off at 0, then 6 → 22 dB (the ear test's light was 8, heavy 20).
pub fn diode_drive_db(k: f32) -> f32 {
    6. + 16. * k.clamp(0., 1.)
}

/// One ODD DIODE stage: the RC + diode pair from ODD DIODE (src/diode.rs), 4x oversampled
/// (no aliasing), DC blocked (the lopsided pair makes DC).
pub struct DiodeStage {
    clip: Clipper,
    os: Oversampler,
    dc_x: f32,
    dc_y: f32,
    /// LOOP only: the input delayed by the oversampler's latency, and slow averages of
    /// x·x and x·out (out's part that matches the input, the part that rings).
    hist: [f32; crate::diode::LATENCY],
    h: usize,
    p_in: f32,
    p_xo: f32,
    p_out: f32,
}

impl DiodeStage {
    fn new() -> Self {
        Self { clip: Clipper::default(), os: Oversampler::new(Quality::Low), dc_x: 0., dc_y: 0., hist: [0.; crate::diode::LATENCY], h: 0, p_in: 0., p_xo: 0., p_out: 0. }
    }

    /// `x` about ±1 at full scale. `level_kept` (for the LOOP): the diode adds its dirt but the
    /// level coming out follows the level going in (slow, 40 ms), so it doesn't eat the
    /// feedback tail; the sides' smaller cap keeps the ring from going dark each pass.
    /// Otherwise the ear test's make-up: about unity when quiet, squashing more as it's driven.
    fn run(&mut self, x: f32, drive_db: f32, level_kept: bool, sr: f32) -> f32 {
        let drive = 10f32.powf(drive_db / 20.);
        let norm = 1. / (DIODE_UP.kind.knee() + DIODE_DOWN.kind.knee());
        let (up, down) = if level_kept { (LOOP_UP, LOOP_DOWN) } else { (DIODE_UP, DIODE_DOWN) };
        let dt = 1. / (sr * 4.);
        let hi = self.os.up(x);
        let mut out = [0f32; crate::diode::MAX_OS];
        for i in 0..4 {
            out[i] = self.clip.process(hi[i] * drive * 0.5, &up, &down, dt) * norm;
        }
        let y = self.os.down(&out);
        let r = 1. - TAU * 3. / sr;
        let o = y - self.dc_x + r * self.dc_y;
        self.dc_x = y;
        self.dc_y = if o.abs() < 1e-15 { 0. } else { o };
        if level_kept {
            // Line the input up with the diode's output (the oversampler delays it).
            let xd = self.hist[self.h];
            self.hist[self.h] = x;
            self.h = (self.h + 1) % self.hist.len();
            let a = coef(sr, 0.040);
            self.p_in += (1. - a) * (xd * xd - self.p_in);
            self.p_xo += (1. - a) * (xd * o - self.p_xo);
            self.p_out += (1. - a) * (o * o - self.p_out);
            if self.p_in < 1e-20 {
                self.p_in = 0.;
                self.p_xo = 0.;
                self.p_out = 0.;
                return 0.;
            }
            // Gain that puts back the matching part at the input's level: the ring keeps its
            // length, the dirt rides on top.
            let ring = (self.p_in / self.p_xo.max(1e-12)).clamp(0.25, 8.);
            let level = (self.p_in / self.p_out.max(1e-12)).sqrt().clamp(0.25, 8.);
            let g = (level * ring).sqrt();
            o * g
        } else {
            let a = (0.5 * norm * drive).max(0.05);
            o / a * a.powf(0.35)
        }
    }
}

use std::f32::consts::{PI, TAU};

pub const PHI: f32 = 1.618_034;
/// Bucket count of each BBD (a classic 256-stage chip).
const STAGES: f32 = 256.;
/// Longest delay the lines can reach (ms): longest Delay + deepest Depth, with room.
const MAX_MS: f32 = 40.;
/// Most modulation, in ms, at Depth 100 %.
pub const DEPTH_MS: f32 = 3.;
/// Shortest delay a line is allowed (ms).
const MIN_MS: f32 = 0.8;
/// The most loop gain ever used: just short of endless. The loop sits inside the compander
/// (before the expander), so its gain never goes over this, whatever the level: tails always die.
pub const MAX_FEEDBACK: f32 = 0.998;
/// The Feedback knob's top, as x = −log10(1 − g): 1 − 10^−2.7 = 0.998.
const X_MAX: f32 = 2.7;
/// DIFFUSE allpass lengths, ms (line B's are 13 % longer, so the two smear differently).
const ALLPASS_MS: [f32; 4] = [3.1, 4.7, 6.3, 8.9];

/// How much louder the wet gets from feedback, measured (0.0.5, examples/fbloud.rs) on the pad
/// clip with Wide Keys, the same within 0.6 dB for HOLLOW and DIFFUSE: by how close the loop is to
/// 1, as x = −log10(1 − g) → dB. The saturation in the loop holds the build-up down, so it levels
/// off near +21 dB instead of growing like 1 / (1 − g).
const BUILD_UP: [(f32, f32); 12] = [
    (0., 0.),
    (0.14, 1.2),
    (0.27, 3.45),
    (0.54, 8.95),
    (0.81, 13.25),
    (1.08, 16.05),
    (1.35, 17.9),
    (1.62, 19.1),
    (1.89, 19.95),
    (2.16, 20.5),
    (2.43, 20.9),
    (2.7, 21.15),
];

/// The wet trim that undoes the build-up, so turning Feedback up doesn't make it louder.
pub fn feedback_makeup(g: f32) -> f32 {
    let x = -(1. - g.clamp(0., 0.9999)).log10();
    let db = BUILD_UP
        .windows(2)
        .find(|w| x <= w[1].0)
        .map_or(BUILD_UP[BUILD_UP.len() - 1].1, |w| w[0].1 + (w[1].1 - w[0].1) * (x - w[0].0) / (w[1].0 - w[0].0));
    10f32.powf(-db / 20.)
}

/// Loop gain for the Feedback knob (0..1). The knob moves evenly through how close the loop is
/// to endless: x = −log10(1 − g) goes 0 → 2.7, so g = 1 − 10^(−2.7 k), 0.998 at the top.
/// (0.0.4 aimed at a tail time instead, which got close to 1 by 20 % and jumped in level there.)
pub fn feedback_gain(k: f32) -> f32 {
    let k = k.clamp(0., 1.);
    if k <= 0. {
        0.
    } else {
        (1. - 10f32.powf(-X_MAX * k)).min(MAX_FEEDBACK)
    }
}

/// What the engine runs, in plain units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    /// LFO rate, Hz.
    pub rate: f32,
    /// 0..1 of DEPTH_MS.
    pub depth: f32,
    /// 0 BBD (opposite lines), 1 DIMENSION (crossed).
    pub width: f32,
    /// 0 plain triangle, 1 golden-ratio motion.
    pub golden: f32,
    /// 0 new unit, 1 old unit.
    pub age: f32,
    /// Centre delay of line A and B, ms.
    pub delay: [f32; 2],
    /// Filter corner of line A and B, Hz.
    pub tone: [f32; 2],
    /// Pan of line A and B, -1 left .. 1 right.
    pub pan: [f32; 2],
    /// 0..1 knob: each line's output back into the lines, up to just short of endless.
    pub feedback: f32,
    /// false: HOLLOW (the loop is inverted: a hollow ring). true: DIFFUSE (allpasses in the loop
    /// smear the ring into a wash).
    pub diffuse: bool,
    /// DIODE amount 0..1 (0 = off).
    pub diode: f32,
    pub diode_place: DiodePlace,
    /// Both lines hear (L+R)/2 instead of one side each.
    pub mono_in: bool,
    /// 0 dry .. 1 wet (0.5 = all dry plus the wet).
    pub mix: f32,
    /// Output gain (linear).
    pub output: f32,
}

impl Default for Controls {
    fn default() -> Self {
        Self { rate: 0.42, depth: 0.62, width: 0.45, golden: 0.7, age: 0.3, delay: [6.0, 6.2], tone: [9_000., 9_000.], pan: [-1., 1.], feedback: 0., diffuse: false, diode: 0., diode_place: DiodePlace::Post, mono_in: false, mix: 0.5, output: 0.841 }
    }
}

/// Exact Padé [7/6] tanh: max error < 2e-7 on the entire real line.
#[inline(always)]
fn fast_tanh(x: f32) -> f32 {
    let x2 = x * x;
    if x2 > 24.7 {
        return x.signum();
    }
    let a = x * (135135. + x2 * (17325. + x2 * (378. + x2)));
    let b = 135135. + x2 * (62370. + x2 * (3150. + x2 * 28.));
    a / b
}

/// A triangle -1..1 at phase `p` (any real number).
#[inline]
fn tri(p: f32) -> f32 {
    let f = p - p.floor();
    2. * (2. * f - 1.).abs() - 1.
}

/// One triangle LFO with rounded corners (an RC after it, at 6× its rate).
#[derive(Clone, Default)]
struct Lfo {
    phase: f32,
    round: f32,
}

impl Lfo {
    #[inline]
    fn run(&mut self, hz: f32, inv_sr: f32, a: f32) -> f32 {
        self.phase += hz * inv_sr;
        if self.phase > 1e4 {
            self.phase -= self.phase.floor();
        }
        self.round += a * (tri(self.phase) - self.round);
        self.round
    }
}

/// One bucket-brigade line.
///
/// 0.0.2: the delay is read smoothly every sample. 0.0.1 held each bucket until the next clock
/// tick, like the real chip, and that folded high notes back down as aliasing (a bit-reduced
/// sound the owner didn't like). The darkening of a slow clock stays, as a smooth low-pass
/// that follows the clock. The compander's envelopes are smoothed twice (less ripple on low notes).
struct Line {
    buf: Vec<f32>,
    pos: usize,
    in1: f32,
    in2: f32,
    out1: f32,
    out2: f32,
    /// Two-stage envelopes: compressor and expander.
    ci: [f32; 2],
    co: [f32; 2],
    pub stage: DiodeStage,
    /// The feedback path's high-pass (keeps low rumble from building up in the loop).
    hp: f32,
    /// What this line sends back (compressed domain, filtered, high-passed).
    pub send: f32,
}

impl Line {
    fn new(sr: f32) -> Self {
        let n = ((MAX_MS / 1000. * sr) as usize + 8).next_power_of_two();
        Self { buf: vec![0.; n], pos: 0, in1: 0., in2: 0., out1: 0., out2: 0., ci: [0.; 2], co: [0.; 2], stage: DiodeStage::new(), hp: 0., send: 0. }
    }

    /// `f` the tone filter coefficient, `env` the envelope coefficient, `drive` the saturation,
    /// `fb` what comes back from the lines' sends (already scaled), `hp` the loop high-pass coefficient.
    /// `release` the expander's fall coefficient (slower with more feedback, so a feedback tail
    /// fades at the loop's own rate instead of twice as fast).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn run(&mut self, x: f32, delay_ms: f32, sr: f32, inv_sr: f32, f: f32, env: f32, release: f32, drive: f32, inv_drive: f32, fb: f32, hp: f32, loop_diode: Option<f32>) -> f32 {
        // Input filter (two poles).
        self.in1 += f * (x - self.in1);
        self.in2 += f * (self.in1 - self.in2);
        let v = self.in2;
        // Compressor: gain 1/sqrt(envelope).
        self.ci[0] += env * (v.abs() - self.ci[0]);
        self.ci[1] += env * (self.ci[0] - self.ci[1]);
        let c = v / (self.ci[1] + 1e-3).sqrt() * 0.25;
        // The feedback joins here, inside the compander; the saturation keeps the loop bounded.
        let c = match loop_diode {
            Some(db) => fast_tanh(drive * self.stage.run((c + fb) * 3., db, true, sr) * (1. / 3.)) * inv_drive,
            None => fast_tanh(drive * (c + fb)) * inv_drive,
        };
        let mask = self.buf.len() - 1;
        self.buf[self.pos] = c;

        // The delay, read every sample (Catmull-Rom).
        let d = (delay_ms.clamp(MIN_MS, MAX_MS - 2.) * (sr * 0.001)).max(1.);
        let read = self.pos as f32 - d;
        let i = read.floor();
        let fr = read - i;
        let i = i as isize;
        let at = |k: isize| unsafe { *self.buf.get_unchecked(((i + k) as usize) & mask) };
        let (a, b, cc, e) = (at(-1), at(0), at(1), at(2));
        let tap = b + 0.5 * fr * (cc - a + fr * (2. * a - 5. * b + 4. * cc - e + fr * (3. * (b - cc) + e - a)));
        self.pos = (self.pos + 1) & mask;

        // Output filter: w = (TAU * 0.42 * STAGES * 500 / sr) / delay_ms; w / (1 + w) = cw / (cw + delay_ms).
        let dm = delay_ms.max(MIN_MS);
        let cw = (TAU * 0.42 * STAGES * 500.) * inv_sr;
        let fo = f.min(cw / (cw + dm));
        self.out1 += fo * (tap - self.out1);
        self.out2 += fo * (self.out1 - self.out2);
        let y = self.out2;
        self.hp += hp * (y - self.hp);
        self.send = y - self.hp;
        // Expander: follows the compressed signal.
        let k = if y.abs() > self.co[0] { env } else { release };
        self.co[0] += k * (y.abs() - self.co[0]);
        let k = if self.co[0] > self.co[1] { env } else { release };
        self.co[1] += k * (self.co[0] - self.co[1]);
        // Keep the envelopes out of denormals in silence.
        for e in self.ci.iter_mut().chain(self.co.iter_mut()) {
            // (envelopes only; the loop's tiny values are flushed below)
            if *e < 1e-12 {
                *e = 0.;
            }
        }
        if self.send.abs() < 1e-15 {
            self.send = 0.;
            self.hp = 0.;
        }
        y * self.co[1] * 15.
    }
}

/// Where the two lines are, for the window (ms).
#[derive(Clone, Copy, Default)]
pub struct Motion {
    pub a: f32,
    pub b: f32,
}

pub struct Engine {
    sr: f32,
    inv_sr: f32,
    wander: f32,
    lines: [Line; 2],
    /// A plain, B plain (a hair off: tolerance), A ×φ, B ×φ², B ×1/φ.
    lfos: [Lfo; 5],
    lfo_a: [f32; 5],
    drift: [f32; 2],
    rng: Rng,
    // Per-block values from `prepare`.
    f: [f32; 2],
    env: f32,
    release: f32,
    drive: f32,
    hp: f32,
    fb_gain: f32,
    fb_makeup: f32,
    pan_a: [f32; 2],
    pan_b: [f32; 2],
    last_pan: [f32; 2],
    last_fb: f32,
    last_rate: f32,
    last_age: f32,
    pub motion: Motion,
    /// DIFFUSE's allpasses, per line: buffer and position.
    ap: [[(Vec<f32>, usize); 4]; 2],
    /// DIODE stages: POST left/right, PRE line A/B (the LOOP ones live in the lines).
    stages: [DiodeStage; 4],
}

impl Engine {
    pub fn new(sr: f32) -> Self {
        let mut lfos: [Lfo; 5] = Default::default();
        // Start the golden ones apart, as in the ear test. (Line B's plain LFO is inverted where
        // it is used, so it starts at 0 too: opposite to line A.)
        for (l, p) in lfos.iter_mut().zip([0., 0., 0.3, 0.5, 0.8]) {
            l.phase = p;
        }
        let lfo_coef = |hz: f32| 1. - (-TAU * (hz * 6.).max(0.05) / sr).exp();
        let def_r = 0.42f32;
        Self {
            sr,
            inv_sr: 1. / sr,
            wander: 1. - (-TAU * 0.15 / sr).exp(),
            lines: [Line::new(sr), Line::new(sr)],
            lfos,
            lfo_a: [lfo_coef(def_r), lfo_coef(def_r), lfo_coef(def_r * PHI), lfo_coef(def_r * PHI * PHI), lfo_coef(def_r / PHI)],
            drift: [0.; 2],
            rng: Rng::new(0x5eed_c40),
            f: [0.5; 2],
            env: coef(sr, 0.010),
            release: coef(sr, 0.010),
            drive: 1.4,
            hp: 1. - (-TAU * 3. / sr).exp(),
            fb_gain: 0.,
            fb_makeup: 1.,
            pan_a: [std::f32::consts::SQRT_2, 0.],
            pan_b: [0., std::f32::consts::SQRT_2],
            last_pan: [-1., 1.],
            last_fb: 0.,
            last_rate: -1.,
            last_age: -1.,
            motion: Motion::default(),
            ap: [0, 1].map(|k| ALLPASS_MS.map(|ms| (vec![0.; ((ms * if k == 1 { 1.13 } else { 1. }) / 1000. * sr) as usize + 1], 0))),
            stages: [DiodeStage::new(), DiodeStage::new(), DiodeStage::new(), DiodeStage::new()],
        }
    }

    pub fn reset(&mut self) {
        let sr = self.sr;
        *self = Self::new(sr);
    }

    /// Per block (every 32 samples): filter corners, drive.
    pub fn prepare(&mut self, c: &Controls) {
        let dark = 1. - 0.28 * c.age;
        for k in 0..2 {
            // The old unit's two lines drift apart in tone too.
            let tol = if k == 1 { 1. + 0.1 * c.age } else { 1. };
            let hz = (c.tone[k] * dark * tol).clamp(500., self.sr * 0.45);
            self.f[k] = 1. - (-TAU * hz / self.sr).exp();
        }
        self.env = coef(self.sr, 0.010);
        let k = c.feedback.clamp(0., 1.);
        self.release = coef(self.sr, 0.010 + 2.5 * k * k * k);
        self.drive = 1.4 + 1.0 * c.age;
        if c.rate != self.last_rate || c.age != self.last_age {
            self.last_rate = c.rate;
            self.last_age = c.age;
            let r0 = c.rate;
            let r1 = c.rate * (1. + 0.01 + 0.05 * c.age);
            let lfo_coef = |hz: f32| 1. - (-TAU * (hz * 6.).max(0.05) * self.inv_sr).exp();
            self.lfo_a = [
                lfo_coef(r0),
                lfo_coef(r1),
                lfo_coef(r0 * PHI),
                lfo_coef(r1 * PHI * PHI),
                lfo_coef(r1 / PHI),
            ];
        }
        if c.feedback != self.last_fb {
            self.last_fb = c.feedback;
            self.fb_gain = feedback_gain(c.feedback);
            self.fb_makeup = if self.fb_gain == 0. { 1. } else { feedback_makeup(self.fb_gain) };
        }
        if c.pan != self.last_pan {
            self.last_pan = c.pan;
            let pa = (c.pan[0].clamp(-1., 1.) + 1.) * 0.25 * PI;
            let pb = (c.pan[1].clamp(-1., 1.) + 1.) * 0.25 * PI;
            let (sa, ca) = pa.sin_cos();
            let (sb, cb) = pb.sin_cos();
            self.pan_a = [ca * std::f32::consts::SQRT_2, sa * std::f32::consts::SQRT_2];
            self.pan_b = [cb * std::f32::consts::SQRT_2, sb * std::f32::consts::SQRT_2];
        }
    }

    /// One stereo frame. `channels` 1 or 2.
    #[inline]
    pub fn process(&mut self, x: [f32; 2], channels: usize, c: &Controls) -> [f32; 2] {
        let sr = self.sr;
        let inv_sr = self.inv_sr;
        // Slow random rate drift (a 0.15 Hz wander), more with age.
        let wander = self.wander;
        for d in self.drift.iter_mut() {
            *d += wander * (self.rng.bipolar() * 3. - *d);
        }
        let drift = 0.01 + 0.07 * c.age;
        let r0 = c.rate * (1. + drift * self.drift[0].clamp(-1., 1.));
        let r1 = c.rate * (1. + drift * self.drift[1].clamp(-1., 1.)) * (1. + 0.01 + 0.05 * c.age);
        let la = self.lfo_a;
        let a_plain = self.lfos[0].run(r0, inv_sr, la[0]);
        let b_plain = -self.lfos[1].run(r1, inv_sr, la[1]);
        let a_phi = self.lfos[2].run(r0 * PHI, inv_sr, la[2]);
        let b_phi2 = self.lfos[3].run(r1 * PHI * PHI, inv_sr, la[3]);
        let b_inv = self.lfos[4].run(r1 / PHI, inv_sr, la[4]);
        let a_gold = (0.6 * a_plain + 0.5 * a_phi) * (1. / 1.1);
        let b_gold = (0.6 * b_phi2 + 0.5 * b_inv) * (1. / 1.1);
        let g = c.golden;
        let ma = (1. - g) * a_plain + g * a_gold;
        let mb = (1. - g) * b_plain + g * b_gold;
        let depth = c.depth * DEPTH_MS;
        let da = c.delay[0] + depth * ma;
        let db = c.delay[1] + depth * mb;
        self.motion = Motion { a: da, b: db };

        let (ia, ib) = if c.mono_in || channels < 2 { let m = 0.5 * (x[0] + x[1.min(channels - 1)]); (m, m) } else { (x[0], x[1]) };
        let mut g = if c.feedback == self.last_fb { self.fb_gain } else { feedback_gain(c.feedback) };
        let on = c.diode > 0.;
        if on && c.diode_place == DiodePlace::Loop {
            g = (1. - (1. - g) * LOOP_DIODE_PUSH).min(MAX_FEEDBACK);
        }
        let (fa, fb) = if g > 0. || c.diffuse {
            let mut s2 = [self.lines[0].send, self.lines[1].send];
            if c.diffuse {
                for (i, v) in s2.iter_mut().enumerate() {
                    for (buf, pos) in self.ap[i].iter_mut() {
                        let d = buf[*pos];
                        let w = *v + 0.6 * d;
                        buf[*pos] = if w.abs() < 1e-15 { 0. } else { w };
                        *pos = (*pos + 1) % buf.len();
                        *v = d - 0.6 * w;
                    }
                }
            }
            let r = std::f32::consts::FRAC_1_SQRT_2;
            let sign = if c.diffuse { 1. } else { -1. };
            (sign * g * r * (s2[0] + s2[1]), sign * g * r * (s2[1] - s2[0]))
        } else {
            (0., 0.)
        };
        let ddb = if on { diode_drive_db(c.diode) } else { 0. };
        let (ia, ib) = if on && c.diode_place == DiodePlace::Pre {
            (self.stages[2].run(ia, ddb, false, sr), self.stages[3].run(ib, ddb, false, sr))
        } else {
            (ia, ib)
        };
        let in_loop = (on && c.diode_place == DiodePlace::Loop).then_some(ddb);
        let inv_drive = 1. / self.drive;
        let wa = self.lines[0].run(ia, da, sr, inv_sr, self.f[0], self.env, self.release, self.drive, inv_drive, fa, self.hp, in_loop);
        let wb = self.lines[1].run(ib, db, sr, inv_sr, self.f[1], self.env, self.release, self.drive, inv_drive, fb, self.hp, in_loop);
        // WIDTH: BBD (0) .. DIMENSION (each line also gets the other, inverted).
        let k = 0.5 * c.width;
        let (la, lb) = (wa - k * wb, wb - k * wa);
        let (pa, pb) = if c.pan == self.last_pan {
            ([la * self.pan_a[0], la * self.pan_a[1]], [lb * self.pan_b[0], lb * self.pan_b[1]])
        } else {
            let ta = (c.pan[0].clamp(-1., 1.) + 1.) * 0.25 * PI;
            let tb = (c.pan[1].clamp(-1., 1.) + 1.) * 0.25 * PI;
            let (sa, ca) = ta.sin_cos();
            let (sb, cb) = tb.sin_cos();
            let s2 = std::f32::consts::SQRT_2;
            ([la * ca * s2, la * sa * s2], [lb * cb * s2, lb * sb * s2])
        };
        let mut wet = [0.5 * (pa[0] + pb[0]), 0.5 * (pa[1] + pb[1])];
        if on && c.diode_place == DiodePlace::Post {
            wet = [self.stages[0].run(wet[0], ddb, false, sr), self.stages[1].run(wet[1], ddb, false, sr)];
        }
        let dry_g = (2. * (1. - c.mix)).min(1.);
        let makeup = if g == self.fb_gain && c.feedback == self.last_fb { self.fb_makeup } else { feedback_makeup(g) };
        let wet_g = (2. * c.mix).min(1.) * 1.13 * makeup;
        if channels < 2 {
            let y = (dry_g * x[0] + wet_g * 0.5 * (wet[0] + wet[1])) * c.output;
            return [y, y];
        }
        [(dry_g * x[0] + wet_g * wet[0]) * c.output, (dry_g * x[1] + wet_g * wet[1]) * c.output]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(c: &Controls, input: impl Fn(f32) -> f32, secs: f32) -> Vec<[f32; 2]> {
        let mut e = Engine::new(48_000.);
        e.prepare(c);
        (0..(secs * 48_000.) as usize)
            .map(|i| {
                if i % 32 == 0 {
                    e.prepare(c);
                }
                let v = input(i as f32 / 48_000.);
                e.process([v, v], 2, c)
            })
            .collect()
    }

    #[test]
    fn silence_in_silence_out() {
        let c = Controls { age: 1., ..Controls::default() };
        let y = run(&c, |_| 0., 2.);
        assert!(y.iter().all(|f| f[0] == 0. && f[1] == 0.));
        // And after a sound stops, it dies away completely.
        let y = run(&c, |t| if t < 0.5 { 0.5 * (TAU * 220. * t).sin() } else { 0. }, 3.);
        let tail = y[y.len() - 4800..].iter().fold(0f32, |a, f| a.max(f[0].abs()).max(f[1].abs()));
        assert!(tail < 1e-5, "tail {tail}");
    }

    #[test]
    fn wet_is_about_as_loud_as_dry_and_wide() {
        let c = Controls { mix: 1., ..Controls::default() };
        let y = run(&c, |t| 0.4 * (TAU * 220. * t).sin(), 3.);
        let s = &y[48_000..];
        let rms = |k: usize| (s.iter().map(|f| f[k] * f[k]).sum::<f32>() / s.len() as f32).sqrt();
        let dry = 0.4 / 2f32.sqrt();
        for k in 0..2 {
            let r = rms(k);
            assert!(r > dry * 0.4 && r < dry * 2.5, "wet rms {r} vs dry {dry}");
        }
        let corr = s.iter().map(|f| f[0] * f[1]).sum::<f32>() / (rms(0) * rms(1) * s.len() as f32);
        assert!(corr < 0.95, "should be stereo, corr {corr}");
        assert!(y.iter().all(|f| f[0].is_finite() && f[1].is_finite()));
    }

    #[test]
    fn full_feedback_rings_long_but_dies_and_stays_bounded() {
        for diffuse in [false, true] {
        let c = Controls { feedback: 1., diffuse, age: 1., ..Controls::default() };
        // A loud burst, then silence for 30 s.
        let y = run(&c, |t| if t < 0.3 { 0.9 * (TAU * 330. * t).sin() } else { 0. }, 30.);
        let peak = y.iter().fold(0f32, |a, f| a.max(f[0].abs()).max(f[1].abs()));
        assert!(peak < 2., "peak {peak}");
        assert!(y.iter().all(|f| f[0].is_finite() && f[1].is_finite()));
        let level = |from: f32, to: f32| y[(from * 48_000.) as usize..(to * 48_000.) as usize].iter().fold(0f32, |a, f| a.max(f[0].abs()).max(f[1].abs()));
        // Still clearly ringing three seconds later (it's long)...
        assert!(level(3., 3.3) > 1e-3, "rings {}", level(3., 3.3));
        // ...but gone in the end.
        assert!(level(29., 30.) < 1e-5, "tail {}", level(29., 30.));
        // And with no feedback it's short.
        let dry = run(&Controls::default(), |t| if t < 0.3 { 0.9 * (TAU * 330. * t).sin() } else { 0. }, 2.);
        let short = dry[(1.3 * 48_000.) as usize..(1.5 * 48_000.) as usize].iter().fold(0f32, |a, f| a.max(f[0].abs()));
        assert!(short < 1e-4, "no-feedback tail {short}");
        }
    }

    #[test]
    fn loud_input_at_full_feedback_stays_bounded() {
        // A long, loud, rich input (saw chord) with everything at the top.
        for diffuse in [false, true] {
            let c = Controls { feedback: 1., diffuse, age: 1., depth: 1., mix: 1., ..Controls::default() };
            let y = run(&c, |t| (0..3).map(|k| 0.33 * (2. * ((t * [110., 165., 220.][k]) % 1.) - 1.)).sum(), 10.);
            let peak = y.iter().fold(0f32, |a, f| a.max(f[0].abs()).max(f[1].abs()));
            assert!(peak.is_finite() && peak < 3., "diffuse {diffuse}: peak {peak}");
        }
    }

    #[test]
    fn feedback_does_not_make_it_louder() {
        // A chord, mix 100 %: the wet's level at Feedback 30 / 60 / 100 % stays near 0 %'s.
        let chord = |t: f32| [220., 277.2, 329.6, 440.].iter().map(|f| 0.15 * (TAU * f * t).sin() * (0.6 + 0.4 * (TAU * 0.7 * t).sin())).sum();
        for diffuse in [false, true] {
            let rms = |k: f32| {
                let c = Controls { feedback: k, diffuse, mix: 1., ..Controls::default() };
                let y = run(&c, chord, 4.);
                let s = &y[48_000..];
                (s.iter().map(|f| f[0] * f[0] + f[1] * f[1]).sum::<f32>() / (2 * s.len()) as f32).sqrt()
            };
            let r0 = rms(0.);
            for k in [0.3, 0.6, 1.] {
                let db = 20. * (rms(k) / r0).log10();
                assert!(db.abs() < 3., "diffuse {diffuse}, feedback {k}: {db:+.1} dB");
            }
        }
    }

    #[test]
    fn diode_dirties_the_wet_only_and_keeps_silence() {
        let tone = |t: f32| 0.3 * (TAU * 220. * t).sin();
        let thd = |y: &[[f32; 2]]| {
            let y: Vec<f64> = y[48_000..].iter().map(|f| f[0] as f64).collect();
            let bin = |f: f64| {
                let (mut re, mut im) = (0., 0.);
                for (i, v) in y.iter().enumerate() {
                    let a = std::f64::consts::TAU * f * i as f64 / 48_000.;
                    re += v * a.cos();
                    im += v * a.sin();
                }
                (re * re + im * im).sqrt()
            };
            let h: f64 = (2..10).map(|k| bin(220. * k as f64).powi(2)).sum::<f64>().sqrt();
            20. * (h / bin(220.)).log10()
        };
        let base = Controls { depth: 0., width: 0., mix: 1., ..Controls::default() };
        let clean = thd(&run(&base, tone, 2.));
        for place in [DiodePlace::Post, DiodePlace::Pre, DiodePlace::Loop] {
            let c = Controls { diode: 0.5, diode_place: place, feedback: if place == DiodePlace::Loop { 0.6 } else { 0. }, ..base };
            let d = thd(&run(&c, tone, 2.));
            assert!(d > clean + 10., "{place:?}: {d:.1} dB vs clean {clean:.1} dB");
            // Silence in, silence out.
            let y = run(&c, |_| 0., 1.);
            assert!(y.iter().all(|f| f[0] == 0. && f[1] == 0.), "{place:?} makes noise in silence");
            // Loud input stays bounded.
            let y = run(&Controls { diode: 1., feedback: 1., ..c }, |t| 4. * (TAU * 97. * t).sin(), 2.);
            assert!(y.iter().all(|f| f[0].abs() < 4. && f[1].abs() < 4.), "{place:?} runs away");
        }
        // Dry only (mix 0): the diode does nothing.
        let c = Controls { diode: 1., mix: 0., ..base };
        assert!(thd(&run(&c, tone, 2.)) < -60.);
    }

    #[test]
    fn diode_in_the_loop_keeps_the_tail() {
        let tail = |diode: f32| {
            let c = Controls { feedback: 0.9, diode, diode_place: DiodePlace::Loop, mix: 1., ..Controls::default() };
            let y = run(&c, |t| if t < 0.5 { 0.3 * (TAU * 330. * t).sin() } else { 0. }, 4.);
            let m = |a: f32, b: f32| y[(a * 48_000.) as usize..(b * 48_000.) as usize].iter().fold(0f32, |p, f| p.max(f[0].abs()));
            m(1.5, 1.6) / m(0.4, 0.5)
        };
        // One held tone is the worst case (it clips hardest): about 40 % of the clean ring a
        // second later (before 0.0.6's fix it died in 0.2 s). On music the tails match
        // (examples/fbloud.rs).
        let (clean, dirty) = (tail(0.), tail(0.6));
        assert!(dirty > clean * 0.3, "diode in loop eats the tail: {dirty} vs {clean}");
    }

    #[test]
    fn plain_motion_repeats_and_golden_does_not() {
        // How far line A is from where it was one LFO cycle earlier.
        let off = |g: f32| {
            let c = Controls { golden: g, age: 0., rate: 0.5, ..Controls::default() };
            let mut e = Engine::new(48_000.);
            let a: Vec<f32> = (0..48_000 * 20).map(|_| { e.process([0., 0.], 2, &c); e.motion.a }).collect();
            let period = 96_000;
            let n = a.len() - period;
            (48_000..n).step_by(100).map(|i| (a[i] - a[i + period]).abs()).sum::<f32>() / ((n - 48_000) / 100) as f32
        };
        let plain = off(0.);
        let gold = off(1.);
        assert!(gold > plain * 3., "golden {gold} vs plain {plain}");
    }
}
