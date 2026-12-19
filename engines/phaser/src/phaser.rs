//! The phaser, from the 2026-12-16 ear test (NAPKIN "PHASER · signature", sketch-1797427383):
//! round 1 starred SYNCED, ENVELOPE, CROSS; round 2 SYNC 2 BARS and ENV SMOOTH; round 3, on the
//! phaser's sound itself, DRIFT, DUAL and CLEAN.
//!
//! The engine is round 3's CLEAN core, the same maths as the Python render:
//! - a chain of first-order allpass stages in trapezoidal (TPT) form, the bilinear allpass;
//! - the feedback from the last stage solved in the same sample (zero-delay), so the peaks
//!   between the notches stay in tune all the way up; no filter and no saturation in the loop;
//! - each stage sits at its own fixed ratio of the sweep (SPREAD, like real parts), and wanders
//!   on its own a little (DRIFT, a slow smooth random value per stage);
//! - DUAL: a second chain of the same size, 2.3× higher, the two averaged (round 3's DUAL).
//! Motion is FREE (a cosine LFO), SYNC (a cosine locked to the host's bars; 2 bars by default)
//! or HITS (an envelope follower, 6 ms up and Glide down: the notches glide up on the hits).
//! CROSS moves the right side's sweep away from the left's, up to opposite.
//!
//! 0.0.2, from ear test round 4 ("more lush, analog and 3D"; stars SPACE, ORBIT, IRON, ROUND,
//! DARK TOP, and the plain copy of 0.0.1), each one a control that can be off:
//! - IRON: an input transformer. The lows (under 180 Hz) saturate softly and thicken.
//! - ROUND: the loop of ear test rounds 1–2 instead of the zero-delay one: a 7 kHz low-pass and
//!   soft saturation in the feedback, so the peaks are rounder.
//! - DARK TOP: the phased sound goes through a 6 kHz low-pass, so the notches stop there and the
//!   air above stays dry.
//! - ORBIT: the phased sound leans left then right, a quarter cycle off the sweep.
//! - SPACE: a few close reflections (11–31 ms, crossing sides, darkened) on the phased sound only.
//! Nothing adds noise, so silence in, silence out.

use crate::dsp::{coef, Biquad, Kind, Rng};
use std::f32::consts::{PI, TAU};

/// Most stages per chain.
pub const MAX_STAGES: usize = 12;
/// Most feedback.
pub const MAX_FEEDBACK: f32 = 0.9;
/// The sweep's range at Depth 100 %: six octaves (round 3's 150..3500 Hz is Depth 76 %).
const SPAN: f32 = 64.;
/// Each stage's place in the sweep (round 3's SPREAD, four more for 12 stages).
pub const SPREAD: [f32; MAX_STAGES] = [0.62, 1.30, 0.85, 1.55, 0.72, 1.12, 0.93, 1.40, 0.78, 1.22, 0.68, 1.48];
/// DUAL: the second chain sits this much higher.
pub const DUAL_RATIO: f32 = 2.3;
/// Drift 100 %: each stage wanders up to ±24 % (round 3's DRIFT star, ±12 %, is Drift 50 %).
const DRIFT_MAX: f32 = 0.24;
/// The stages' tunings are worked out every this many samples (the sweep is slow).
const COEF_EVERY: u32 = 4;
/// HITS attack, seconds.
const ATTACK: f32 = 0.006;
/// The ear test's clip sat 4.3 dB under the level its renders ran at; the two saturating
/// stages (IRON, ROUND) are driven so the plugin does to that clip what the renders did.
const REF: f32 = 0.6095;
/// IRON: the lows under this (Hz) saturate as tanh(D·v)/D, then come back this much louder.
const IRON_HZ: f32 = 180.;
const IRON_DRIVE: f32 = 3. / REF;
const IRON_GAIN: f32 = 1.35;
/// ROUND: the feedback's low-pass (Hz) and the loop's soft saturation.
const ROUND_HZ: f32 = 7_000.;
const ROUND_DRIVE: f32 = 1.2 / REF;
/// DARK TOP: the phased sound's low-pass (Hz).
pub const DARK_HZ: f32 = 6_000.;
/// ORBIT 100 %: the phased sound's sides go ±70 % (the ear test's ±35 % is Orbit 50 %).
const ORBIT_MAX: f32 = 0.7;
/// ORBIT in HITS, where there is no sweep cycle to follow: its own slow turn, Hz.
const ORBIT_HITS_HZ: f32 = 0.25;
/// SPACE: reflections as (ms, gain, from the other side?) per side, and their low-pass (Hz).
const SPACE_TAPS: [[(f32, f32, bool); 3]; 2] = [[(11., 0.5, true), (19., 0.35, false), (29., 0.25, true)], [(13., 0.5, true), (23., 0.35, false), (31., 0.25, true)]];
const SPACE_HZ: f32 = 5_000.;
/// Level trim so the presets sit about as loud as dry (measured on the ear-test clip).
const TRIM: f32 = 1.0;
/// Dual's phased power next to one chain's (measured on the ear-test clip).
const DUAL_POWER: f32 = 0.45;
/// SPACE 100 %'s extra phased power (measured on the ear-test clip).
const SPACE_POWER: f32 = 0.9;
/// ROUND: the feedback's ring grows as 1 / (1 − g²)^this (measured on the ear-test clip).
const ROUND_RING: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Free,
    Sync,
    Hits,
}

/// What the engine runs, in plain units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    pub motion: Motion,
    /// FREE rate, Hz.
    pub rate: f32,
    /// SYNC: one sweep (up and back) per this many beats.
    pub beats: f32,
    /// 0..1: how far the sweep goes.
    pub depth: f32,
    /// The middle of the sweep, Hz.
    pub centre: f32,
    /// 0..MAX_FEEDBACK.
    pub feedback: f32,
    /// Stages per chain: 4, 8 or 12.
    pub stages: usize,
    pub dual: bool,
    /// 0..1.
    pub drift: f32,
    /// 0..1: the right side's sweep from the same as the left to opposite.
    pub cross: f32,
    /// HITS: input level (linear) that pushes the sweep all the way.
    pub sens: f32,
    /// HITS: how slowly the notches glide back down, seconds.
    pub glide: f32,
    /// 0..1. 0.5: dry + phased equally (the classic phaser); 1: only the phased sound.
    pub mix: f32,
    /// Output gain, linear.
    pub output: f32,
    /// 0..1: close reflections on the phased sound (0.5 = the ear test's).
    pub space: f32,
    /// 0..1: how far the phased sound leans side to side (0.5 = the ear test's).
    pub orbit: f32,
    pub iron: bool,
    pub round: bool,
    pub dark: bool,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            motion: Motion::Sync,
            rate: 0.2,
            beats: 8.,
            depth: 0.76,
            centre: 725.,
            feedback: 0.6,
            stages: 8,
            dual: false,
            drift: 0.5,
            cross: 1.,
            sens: 0.25,
            glide: 0.4,
            mix: 0.5,
            output: 1.,
            space: 0.,
            orbit: 0.,
            iron: false,
            round: false,
            dark: false,
        }
    }
}

/// The host's tempo and, when it plays, where it is (beats from the song start, at this sample).
#[derive(Clone, Copy, Debug)]
pub struct Transport {
    pub tempo: f32,
    pub beat: Option<f64>,
}

impl Default for Transport {
    fn default() -> Self {
        Self { tempo: 120., beat: None }
    }
}

/// What the window draws: each side's stage frequencies now (Hz; the first `stages` are chain 1,
/// the next `stages` chain 2 when dual), the sweep's middle per side and the hits envelope (0..1).
#[derive(Clone, Copy, Debug)]
pub struct Now {
    pub fc: [[f32; 2 * MAX_STAGES]; 2],
    pub base: [f32; 2],
    pub env: f32,
}

impl Default for Now {
    fn default() -> Self {
        Self { fc: [[725.; 2 * MAX_STAGES]; 2], base: [725.; 2], env: 0. }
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

/// Fused `g / (1 + g)` where `g = tan(x)` via Padé [5/4] on [0, 0.49*PI]: 1 division instead of 2,
/// max error < 3e-7 (full f32 precision).
#[inline(always)]
fn fast_tan_g(x: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};
    if x <= FRAC_PI_4 {
        let x2 = x * x;
        let num = x * (945. + x2 * (-105. + x2));
        let den = 945. + x2 * (-420. + 15. * x2);
        num / (den + num)
    } else {
        let r = FRAC_PI_2 - x;
        let r2 = r * r;
        let num = 945. + r2 * (-420. + 15. * r2);
        let den = r * (945. + r2 * (-105. + r2));
        num / (den + num)
    }
}

/// Sweep position (0..1, 1 = highest) → the sweep's frequency, Hz.
pub fn sweep_hz(u: f32, depth: f32, centre: f32) -> f32 {
    centre * SPAN.powf(depth * (u - 0.5))
}

/// The phaser's response at `f` Hz as the engine mixes it (dry `a` + phased `b`), for chains of
/// `n` stages at `fc` (two chains when `dual`), relative to the response at 0 Hz. `sr` gives the
/// trapezoidal stages' warping. Used by the window.
#[allow(clippy::too_many_arguments)]
pub fn response(f: f32, fc: &[f32], n: usize, dual: bool, g: f32, a: f32, b: f32, sr: f32, dark: bool) -> f32 {
    let tf = (PI * f.min(sr * 0.49) / sr).tan();
    let chain = |list: &[f32]| {
        let ph: f32 = list.iter().map(|&c| -2. * (tf / (PI * c.min(sr * 0.45) / sr).tan()).atan()).sum();
        let (hr, hi) = (ph.cos(), ph.sin());
        let (dr, di) = (1. - g * hr, -g * hi);
        let den = dr * dr + di * di;
        ((hr * dr + hi * di) / den, (hi * dr - hr * di) / den)
    };
    let (wr, wi) = if dual {
        let (ar, ai) = chain(&fc[..n]);
        let (br, bi) = chain(&fc[n..2 * n]);
        ((ar + br) / 2., (ai + bi) / 2.)
    } else {
        chain(&fc[..n])
    };
    // DARK TOP: the phased sound through 1 / (1 + j f / DARK_HZ).
    let (wr, wi) = if dark {
        let q = f / DARK_HZ;
        let den = 1. + q * q;
        ((wr + wi * q) / den, (wi - wr * q) / den)
    } else {
        (wr, wi)
    };
    let (r, i) = (a + b * wr, b * wi);
    let dc = (a + b / (1. - g)).abs().max(1e-6);
    (r * r + i * i).sqrt() / dc
}

/// A slow smooth random value in −1..1 (value noise with smoothstep), as the Python render's.
#[derive(Clone)]
struct Wander {
    a: f32,
    b: f32,
    ph: f32,
    rate: f32,
    rng: Rng,
}

impl Wander {
    fn new(rate: f32, seed: u32) -> Self {
        let mut rng = Rng::new(seed);
        let a = rng.uniform();
        let b = rng.uniform();
        let ph = rng.uniform();
        Self { a, b, ph, rate, rng }
    }
    /// Moves on by `dt` seconds.
    fn next(&mut self, dt: f32) -> f32 {
        self.ph += self.rate * dt;
        while self.ph >= 1. {
            self.ph -= 1.;
            self.a = self.b;
            self.b = self.rng.uniform();
        }
        let s = self.ph * self.ph * (3. - 2. * self.ph);
        2. * (self.a + (self.b - self.a) * s) - 1.
    }
}

/// One chain of TPT allpass stages with zero-delay feedback.
#[derive(Clone)]
struct Chain {
    s: [f32; MAX_STAGES],
    g: [f32; MAX_STAGES],
    /// ROUND: the chain's last output and the feedback's low-pass.
    prev: f32,
    fb_lp: f32,
}

impl Chain {
    fn new() -> Self {
        Self { s: [0.; MAX_STAGES], g: [0.5; MAX_STAGES], prev: 0., fb_lp: 0. }
    }
    fn reset(&mut self) {
        self.s = [0.; MAX_STAGES];
        self.prev = 0.;
        self.fb_lp = 0.;
    }
    /// `round`: the feedback low-pass's coefficient, for the ROUND loop; None is the clean one.
    #[inline]
    fn run(&mut self, x: f32, n: usize, fb: f32, round: Option<f32>) -> f32 {
        let u = if let Some(a_lp) = round {
            // Last sample's output, darkened, fed back; the sum softly saturated.
            self.fb_lp = (1. - a_lp) * self.prev + a_lp * self.fb_lp;
            fast_tanh((x + fb * self.fb_lp) * ROUND_DRIVE) * (1. / ROUND_DRIVE)
        } else {
            // The chain is linear in its input: y = A·u + B. Solve u = x + fb·y in this sample.
            let (mut a, mut b) = (1f32, 0f32);
            for k in 0..n {
                let ak = 2. * self.g[k] - 1.;
                a *= ak;
                b = ak * b + 2. * (1. - self.g[k]) * self.s[k];
            }
            (x + fb * b) / (1. - fb * a)
        };
        let mut v = u;
        for k in 0..n {
            let w = self.g[k] * (v - self.s[k]);
            let lp = w + self.s[k];
            self.s[k] = lp + w;
            v = 2. * lp - v;
        }
        if !v.is_finite() {
            self.reset();
            return 0.;
        }
        self.prev = v;
        v
    }

    /// Run left and right chains side-by-side so independent stage dependencies execute in parallel.
    #[inline]
    fn run_stereo(c0: &mut Self, c1: &mut Self, x0: f32, x1: f32, n: usize, fb: f32, round: Option<f32>) -> [f32; 2] {
        let (u0, u1) = if let Some(a_lp) = round {
            let oma = 1. - a_lp;
            c0.fb_lp = oma * c0.prev + a_lp * c0.fb_lp;
            c1.fb_lp = oma * c1.prev + a_lp * c1.fb_lp;
            (
                fast_tanh((x0 + fb * c0.fb_lp) * ROUND_DRIVE) * (1. / ROUND_DRIVE),
                fast_tanh((x1 + fb * c1.fb_lp) * ROUND_DRIVE) * (1. / ROUND_DRIVE),
            )
        } else {
            let (mut a0, mut b0) = (1f32, 0f32);
            let (mut a1, mut b1) = (1f32, 0f32);
            for k in 0..n {
                let g0 = c0.g[k];
                let g1 = c1.g[k];
                let ak0 = 2. * g0 - 1.;
                let ak1 = 2. * g1 - 1.;
                a0 *= ak0;
                a1 *= ak1;
                b0 = ak0 * b0 + 2. * (1. - g0) * c0.s[k];
                b1 = ak1 * b1 + 2. * (1. - g1) * c1.s[k];
            }
            ((x0 + fb * b0) / (1. - fb * a0), (x1 + fb * b1) / (1. - fb * a1))
        };
        let mut v0 = u0;
        let mut v1 = u1;
        for k in 0..n {
            let g0 = c0.g[k];
            let g1 = c1.g[k];
            let s0 = c0.s[k];
            let s1 = c1.s[k];
            let w0 = g0 * (v0 - s0);
            let w1 = g1 * (v1 - s1);
            let lp0 = w0 + s0;
            let lp1 = w1 + s1;
            c0.s[k] = lp0 + w0;
            c1.s[k] = lp1 + w1;
            v0 = 2. * lp0 - v0;
            v1 = 2. * lp1 - v1;
        }
        if !v0.is_finite() {
            c0.reset();
            v0 = 0.;
        }
        if !v1.is_finite() {
            c1.reset();
            v1 = 0.;
        }
        c0.prev = v0;
        c1.prev = v1;
        [v0, v1]
    }
}

struct Side {
    chains: [Chain; 2],
    wander: [Wander; 2 * MAX_STAGES],
    drift: [f32; 2 * MAX_STAGES],
    iron_lp: Biquad,
    iron_bell: Biquad,
    dark: f32,
    /// SPACE: the phased sound's last 31 ms, and the reflections' low-pass.
    line: Vec<f32>,
    space_lp: f32,
}

impl Side {
    fn new(seed: u32, sr: f32) -> Self {
        Self {
            iron_lp: Biquad::new(Kind::Lp, sr, IRON_HZ, std::f32::consts::FRAC_1_SQRT_2, 0.),
            iron_bell: Biquad::new(Kind::Peak, sr, 90., 0.8, 1.5),
            dark: 0.,
            line: vec![0.; ((sr * 0.033) as usize + 8).next_power_of_two()],
            space_lp: 0.,
            chains: [Chain::new(), Chain::new()],
            wander: std::array::from_fn(|k| Wander::new(0.35 + 0.11 * (k % MAX_STAGES) as f32, seed.wrapping_mul(31).wrapping_add(k as u32 * 7919 + 1))),
            drift: [0.; 2 * MAX_STAGES],
        }
    }
}

pub struct Engine {
    sr: f32,
    inv_sr: f32,
    sides: [Side; 2],
    /// FREE / SYNC phase in cycles.
    phase: f64,
    env: f32,
    att: f32,
    last_glide: f32,
    rel: f32,
    tick: u32,
    /// IRON and DARK TOP fade in and out (0..1) so their switches never click.
    iron_m: f32,
    dark_m: f32,
    fade: f32,
    a_round: f32,
    a_dark: f32,
    a_space: f32,
    space_taps: [[(usize, f32, bool); 3]; 2],
    trim_key: (f32, f32, f32, bool, bool),
    cached_a: f32,
    cached_b: f32,
    cached_trim: f32,
    /// ORBIT's own turn in HITS, cycles.
    orbit_ph: f64,
    orbit_p: f32,
    w: usize,
    pub now: Now,
}

impl Engine {
    pub fn new(sr: f32) -> Self {
        let pole = |hz: f32| (-TAU * hz.min(sr * 0.45) / sr).exp();
        let space_taps = [0, 1].map(|k| SPACE_TAPS[k].map(|(ms, gain, cross)| ((ms * sr / 1000.) as usize, gain, cross)));
        Self {
            sr,
            inv_sr: 1. / sr,
            sides: [Side::new(0x0a11_0001, sr), Side::new(0x0b22_0002, sr)],
            phase: 0.,
            env: 0.,
            att: coef(sr, ATTACK),
            last_glide: -1.,
            rel: coef(sr, 0.4),
            tick: 0,
            iron_m: 0.,
            dark_m: 0.,
            fade: coef(sr, 0.03),
            a_round: pole(ROUND_HZ),
            a_dark: pole(DARK_HZ),
            a_space: pole(SPACE_HZ),
            space_taps,
            trim_key: (f32::NAN, f32::NAN, f32::NAN, false, false),
            cached_a: 1.,
            cached_b: 1.,
            cached_trim: 1.,
            orbit_ph: 0.,
            orbit_p: 0.,
            w: 0,
            now: Now::default(),
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.sides {
            for c in &mut s.chains {
                c.reset();
            }
            s.iron_lp.reset();
            s.iron_bell.reset();
            s.dark = 0.;
            s.line.fill(0.);
            s.space_lp = 0.;
        }
        self.env = 0.;
    }

    /// Works out the stage tunings for where the sweep is now (before the first sample).
    pub fn settle(&mut self, c: &Controls) {
        self.tick = 0;
        self.iron_m = if c.iron { 1. } else { 0. };
        self.dark_m = if c.dark { 1. } else { 0. };
        let u = self.positions([0., 0.], c, &Transport::default(), false);
        self.tune(u, c);
    }

    /// Advance LFO / envelope by one sample; only compute trig/powf positions when `compute` is true.
    #[inline]
    fn advance_and_positions(&mut self, x: [f32; 2], c: &Controls, t: &Transport, advance: bool, compute: bool) -> [f32; 2] {
        let cosu = |p: f64| 0.5 - 0.5 * (TAU * p.rem_euclid(1.) as f32).cos();
        match c.motion {
            Motion::Free => {
                if advance {
                    self.phase = (self.phase + c.rate as f64 * self.inv_sr as f64).rem_euclid(1.);
                }
                if compute { [cosu(self.phase), cosu(self.phase + c.cross as f64 * 0.5)] } else { [0., 0.] }
            }
            Motion::Sync => {
                let beats = c.beats.max(0.1) as f64;
                if advance {
                    match t.beat {
                        Some(b) => {
                            if compute {
                                self.phase = (b / beats).rem_euclid(1.);
                            }
                        }
                        None => {
                            self.phase = (self.phase + t.tempo.max(20.) as f64 / 60. / beats * self.inv_sr as f64).rem_euclid(1.);
                        }
                    }
                }
                if compute { [cosu(self.phase), cosu(self.phase + c.cross as f64 * 0.5)] } else { [0., 0.] }
            }
            Motion::Hits => {
                if advance {
                    let level = x[0].abs().max(x[1].abs());
                    if c.glide != self.last_glide {
                        self.last_glide = c.glide;
                        self.rel = coef(self.sr, c.glide);
                    }
                    let k = if level > self.env { self.att } else { self.rel };
                    self.env += (level - self.env) * k;
                }
                if !compute {
                    return [0., 0.];
                }
                let e = (self.env / c.sens.max(1e-4)).min(1.).powf(0.7);
                let r = e * 0.9 + 0.05;
                [e, r + (1. - e - r) * c.cross]
            }
        }
    }

    fn positions(&mut self, x: [f32; 2], c: &Controls, t: &Transport, advance: bool) -> [f32; 2] {
        self.advance_and_positions(x, c, t, advance, true)
    }

    fn tune(&mut self, u: [f32; 2], c: &Controls) {
        let n = c.stages.clamp(1, MAX_STAGES);
        let dt = COEF_EVERY as f32 * self.inv_sr;
        let amp = DRIFT_MAX * c.drift.clamp(0., 1.);
        let top = self.sr * 0.45;
        let pi_inv_sr = PI * self.inv_sr;
        let chains = if c.dual { 2 } else { 1 };
        for (side, &us) in u.iter().enumerate() {
            let base = sweep_hz(us, c.depth, c.centre);
            self.now.base[side] = base;
            let s = &mut self.sides[side];
            for ch in 0..chains {
                let mult = if ch == 1 { DUAL_RATIO } else { 1. };
                let base_m = base * mult;
                let off = ch * MAX_STAGES;
                for k in 0..n {
                    let dr = s.wander[off + k].next(dt);
                    s.drift[off + k] = dr;
                    let f = (base_m * SPREAD[k] * (1. + amp * dr)).clamp(10., top);
                    s.chains[ch].g[k] = fast_tan_g(pi_inv_sr * f);
                    self.now.fc[side][ch * n + k] = f;
                }
            }
        }
    }

    /// One frame. `channels` is 1 or 2.
    #[inline]
    pub fn process(&mut self, x: [f32; 2], channels: usize, c: &Controls, t: &Transport) -> [f32; 2] {
        let input = if channels == 1 { [x[0], x[0]] } else { x };
        let do_tune = self.tick == 0;
        let u = self.advance_and_positions(input, c, t, true, do_tune);
        if do_tune {
            self.tune(u, c);
        }
        self.tick = (self.tick + 1) & (COEF_EVERY - 1);
        let n = c.stages.clamp(1, MAX_STAGES);
        let g = c.feedback.clamp(0., MAX_FEEDBACK);
        let space = c.space.clamp(0., 1.);
        let key = (g, c.mix, space, c.dual, c.round);
        if key != self.trim_key {
            self.trim_key = key;
            let a = (2. * (1. - c.mix)).min(1.);
            let b = (2. * c.mix).min(1.);
            let ring = (1. - g * g).powf(if c.round { ROUND_RING } else { 1. });
            let wet_power = if c.dual { DUAL_POWER } else { 1. } / ring * (1. + SPACE_POWER * space * space);
            self.cached_a = a;
            self.cached_b = b;
            self.cached_trim = TRIM / (a * a + b * b * wet_power).sqrt().max(0.3);
        }
        let (a, b, trim) = (self.cached_a, self.cached_b, self.cached_trim);
        self.iron_m += ((if c.iron { 1. } else { 0. }) - self.iron_m) * self.fade;
        self.dark_m += ((if c.dark { 1. } else { 0. }) - self.dark_m) * self.fade;
        let round = c.round.then_some(self.a_round);
        let stereo = channels >= 2;
        // The phased sound per side, and the (maybe thickened) dry it is mixed with.
        let mut dry = input;
        let mut wet = [0f32; 2];
        if stereo {
            let [s0, s1] = &mut self.sides;
            if self.iron_m > 1e-4 {
                let lo0 = s0.iron_lp.run(input[0]);
                let lo1 = s1.iron_lp.run(input[1]);
                let z0 = fast_tanh(lo0 * IRON_DRIVE) * (IRON_GAIN / IRON_DRIVE) + (input[0] - lo0);
                let z1 = fast_tanh(lo1 * IRON_DRIVE) * (IRON_GAIN / IRON_DRIVE) + (input[1] - lo1);
                dry[0] = input[0] + (s0.iron_bell.run(z0) - input[0]) * self.iron_m;
                dry[1] = input[1] + (s1.iron_bell.run(z1) - input[1]) * self.iron_m;
            }
            let mut w = Chain::run_stereo(&mut s0.chains[0], &mut s1.chains[0], dry[0], dry[1], n, g, round);
            if c.dual {
                let w2 = Chain::run_stereo(&mut s0.chains[1], &mut s1.chains[1], dry[0], dry[1], n, g, round);
                w[0] = 0.5 * (w[0] + w2[0]);
                w[1] = 0.5 * (w[1] + w2[1]);
            }
            let oma_d = 1. - self.a_dark;
            s0.dark = oma_d * w[0] + self.a_dark * s0.dark;
            s1.dark = oma_d * w[1] + self.a_dark * s1.dark;
            wet[0] = w[0] + (s0.dark - w[0]) * self.dark_m;
            wet[1] = w[1] + (s1.dark - w[1]) * self.dark_m;
        } else {
            let s = &mut self.sides[0];
            if self.iron_m > 1e-4 {
                let lo = s.iron_lp.run(input[0]);
                let z = fast_tanh(lo * IRON_DRIVE) * (IRON_GAIN / IRON_DRIVE) + (input[0] - lo);
                dry[0] = input[0] + (s.iron_bell.run(z) - input[0]) * self.iron_m;
            }
            let w1 = s.chains[0].run(dry[0], n, g, round);
            let w = if c.dual { 0.5 * (w1 + s.chains[1].run(dry[0], n, g, round)) } else { w1 };
            s.dark = (1. - self.a_dark) * w + self.a_dark * s.dark;
            wet[0] = w + (s.dark - w) * self.dark_m;
            wet[1] = wet[0];
            dry[1] = dry[0];
        }
        // ORBIT: a quarter cycle off the sweep (its own slow turn in HITS); stereo only.
        // Slow (<= 0.5 Hz): updating cos every COEF_EVERY=4 samples is accurate to < 1e-6.
        if stereo && c.orbit > 0. {
            if c.motion == Motion::Hits {
                self.orbit_ph = (self.orbit_ph + (ORBIT_HITS_HZ * self.inv_sr) as f64).rem_euclid(1.);
            }
            if do_tune {
                let ph = if c.motion == Motion::Hits { self.orbit_ph } else { self.phase };
                self.orbit_p = ORBIT_MAX * c.orbit.min(1.) * (TAU * ph as f32).cos();
            }
            wet[0] *= 1. + self.orbit_p;
            wet[1] *= 1. - self.orbit_p;
        }
        // SPACE: reflections of the phased sound, crossing sides.
        let m = self.sides[0].line.len() - 1;
        let w = self.w;
        self.sides[0].line[w] = wet[0];
        self.sides[1].line[w] = wet[1];
        if space > 0. {
            for k in 0..2 {
                let mut r = 0f32;
                for &(d, gain, cross) in &self.space_taps[k] {
                    r += gain * self.sides[if cross { 1 - k } else { k }].line[w.wrapping_sub(d) & m];
                }
                let s = &mut self.sides[k];
                s.space_lp = (1. - self.a_space) * r + self.a_space * s.space_lp;
                wet[k] += space * s.space_lp;
            }
        }
        self.w = (w + 1) & m;
        let mut y = [0f32; 2];
        for k in 0..2 {
            y[k] = (a * dry[k] + b * wet[k]) * trim * c.output;
        }
        if !stereo {
            y[1] = y[0];
        }
        self.now.env = (self.env / c.sens.max(1e-4)).min(1.);
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(c: &Controls, input: impl Fn(f32) -> f32, secs: f32) -> Vec<[f32; 2]> {
        let sr = 48_000.;
        let mut e = Engine::new(sr);
        e.settle(c);
        let t = Transport::default();
        (0..(secs * sr) as usize)
            .map(|i| {
                let v = input(i as f32 / sr);
                e.process([v, v], 2, c, &t)
            })
            .collect()
    }

    fn noise(t: f32) -> f32 {
        let x = (t * 48_000.) as u32;
        let h = x.wrapping_mul(2_654_435_761).rotate_left(13).wrapping_mul(2_246_822_519);
        (h >> 8) as f32 / (1u32 << 24) as f32 * 2. - 1.
    }

    fn rms(y: &[[f32; 2]]) -> f32 {
        (y.iter().map(|f| f[0] * f[0] + f[1] * f[1]).sum::<f32>() / (2 * y.len()) as f32).sqrt()
    }

    #[test]
    fn silence_in_silence_out() {
        for dual in [false, true] {
            for stages in [4, 8, 12] {
                let c = Controls { feedback: MAX_FEEDBACK, drift: 1., stages, dual, space: 1., orbit: 1., iron: true, round: dual, dark: true, ..Default::default() };
                assert!(run(&c, |_| 0., 1.).iter().all(|f| f[0] == 0. && f[1] == 0.));
            }
        }
    }

    #[test]
    fn about_as_loud_as_dry_at_any_setting() {
        let lp = std::cell::Cell::new(0f32);
        let a = (-TAU * 2_000. / 48_000.).exp();
        let colored = |t: f32| {
            let v = (1. - a) * noise(t) + a * lp.get();
            lp.set(v);
            v
        };
        let probe: Vec<f32> = (0..48_000).map(|i| colored(i as f32 / 48_000.)).collect();
        let dry = 0.25 * (probe.iter().map(|v| v * v).sum::<f32>() / probe.len() as f32).sqrt();
        for g in [0., 0.6, 0.9] {
            for (stages, dual) in [(4, false), (8, false), (12, false), (4, true), (8, true)] {
                for motion in [Motion::Free, Motion::Sync, Motion::Hits] {
                    let all = stages == 8;
                    let c = Controls { feedback: g, stages, dual, motion, space: if all { 0.5 } else { 0. }, orbit: if all { 0.5 } else { 0. }, iron: all, round: all, dark: all, ..Default::default() };
                    lp.set(0.);
                    let y = run(&c, |t| 0.25 * colored(t), 3.);
                    let db = 20. * (rms(&y[48_000..]) / dry).log10();
                    assert!(db.abs() < 6., "fb {g} {stages} dual {dual} {motion:?}: {db:.1} dB");
                }
            }
        }
    }

    #[test]
    fn loud_input_at_full_feedback_stays_bounded() {
        let c = Controls { feedback: MAX_FEEDBACK, stages: 12, ..Default::default() };
        let y = run(&c, |t| (TAU * 110. * t).sin(), 2.);
        assert!(y.iter().all(|f| f[0].is_finite() && f[0].abs() < 8.));
    }

    #[test]
    fn notches_cut_deep_without_feedback() {
        // Depth 0 and no drift: the stages stand still. A sine at the response's deepest point
        // should nearly vanish next to one well away from it.
        let c = Controls { depth: 0., drift: 0., feedback: 0., stages: 4, ..Default::default() };
        let mut e = Engine::new(48_000.);
        e.settle(&c);
        let fc = e.now.fc[0];
        let r = |f: f32| response(f, &fc, 4, false, 0., 1., 1., 48_000., false);
        let notch = (0..4000).map(|i| 50. * 400f32.powf(i as f32 / 4000.)).min_by(|&x, &y| r(x).partial_cmp(&r(y)).unwrap()).unwrap();
        let y = run(&c, |t| 0.1 * (TAU * notch * t).sin(), 1.);
        let y_off = run(&c, |t| 0.1 * (TAU * 60. * t).sin(), 1.);
        let db = 20. * (rms(&y[24_000..]) / rms(&y_off[24_000..])).log10();
        assert!(db < -25., "notch at {notch:.0} Hz only {db:.1} dB");
    }

    #[test]
    fn round_loop_at_full_feedback_stays_bounded() {
        let c = Controls { feedback: MAX_FEEDBACK, stages: 12, round: true, iron: true, space: 1., ..Default::default() };
        let y = run(&c, |t| (TAU * 110. * t).sin(), 2.);
        assert!(y.iter().all(|f| f[0].is_finite() && f[0].abs() < 8.));
    }

    #[test]
    fn orbit_leans_the_phased_sound() {
        // Mix 100 %: only the phased sound. Orbit makes the sides' levels differ over time.
        let c = Controls { motion: Motion::Free, rate: 1., cross: 0., drift: 0., mix: 1., orbit: 1., ..Default::default() };
        let y = run(&c, |t| 0.2 * noise(t), 1.);
        let (l, r) = y[..12_000].iter().fold((0f32, 0f32), |a, f| (a.0 + f[0] * f[0], a.1 + f[1] * f[1]));
        assert!(l > r * 2., "{l} {r}");
    }

    #[test]
    fn mono_works_with_everything_on() {
        let c = Controls { space: 1., orbit: 1., iron: true, round: true, dark: true, ..Default::default() };
        let mut e = Engine::new(48_000.);
        e.settle(&c);
        let t = Transport::default();
        let mut sum = 0f32;
        for i in 0..24_000 {
            let y = e.process([0.2 * noise(i as f32 / 48_000.), 0.], 1, &c, &t);
            assert!(y[0].is_finite() && y[0] == y[1]);
            sum += y[0] * y[0];
        }
        assert!(sum > 1.);
    }

    #[test]
    fn cross_full_moves_the_sides_opposite() {
        let mut e = Engine::new(48_000.);
        let c = Controls { motion: Motion::Free, rate: 1., cross: 1., ..Default::default() };
        let t = Transport::default();
        let mut diff = 0f32;
        for _ in 0..48_000 {
            e.process([0., 0.], 2, &c, &t);
            diff = diff.max((e.now.base[0].ln() - e.now.base[1].ln()).abs());
        }
        assert!(diff > 2., "{diff}");
    }

    #[test]
    fn sync_follows_the_host_bars() {
        let mut e = Engine::new(48_000.);
        let c = Controls { motion: Motion::Sync, beats: 8., cross: 0., ..Default::default() };
        // At the start of the 2 bars the sweep is lowest, a bar later highest.
        e.process([0., 0.], 2, &c, &Transport { tempo: 120., beat: Some(16.) });
        e.settle(&c);
        let start = e.now.base[0];
        e.process([0., 0.], 2, &c, &Transport { tempo: 120., beat: Some(20.) });
        e.settle(&c);
        let half = e.now.base[0];
        assert!(half > start * 10., "{start} {half}");
    }

    #[test]
    fn hits_push_the_sweep_up() {
        let c = Controls { motion: Motion::Hits, ..Default::default() };
        let mut e = Engine::new(48_000.);
        e.settle(&c);
        let t = Transport::default();
        for _ in 0..4800 {
            e.process([0., 0.], 2, &c, &t);
        }
        let quiet = e.now.base[0];
        for i in 0..2400 {
            let v = 0.8 * (TAU * 200. * i as f32 / 48_000.).sin();
            e.process([v, v], 2, &c, &t);
        }
        assert!(e.now.base[0] > quiet * 5., "{quiet} {}", e.now.base[0]);
    }
}
