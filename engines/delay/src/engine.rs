//! DELAY's sound: five modes picked by ear (NAPKIN "DELAY · signature", rounds 1-4, 2026-12-16).
//!
//! - **Tape** (round 3 TAPE HI-FI ↔ OLD TAPE POLISHED): one tape loop. Recording lifts the
//!   treble before a soft tape saturation and lowers it after (the highs stay clear), playback
//!   has a gentle high cut and a small head bump. Wow and flutter are several slow movements plus
//!   drift. Age goes from a bright, clean machine to a worn one: deeper wow, darker, hotter, and
//!   repeats that dip in and out (dropouts).
//! - **BBD** (round 3 BBD BRIGHT): a bucket-brigade chip. The buckets are clocked at
//!   stages / (2 × time), with steep 4-pole filters on the way in and out, an RMS compander that
//!   tracks evenly, and the steps between clock ticks smoothed. Dark takes buckets away
//!   (16384 → 4096): a lower clock, so darker and grainier repeats.
//! - **Dub** (round 3 DUB POLISHED): band-passed repeats with hot feedback, clean saturation, a
//!   slow tape drift, and a leveller in the loop so a hot loop swells then holds instead of
//!   grinding. The Reverse switch reads it backwards (round 2 DUB REVERSE).
//! - **Reverse** (round 1 REVERSE): each chunk plays backwards. Every repeat flips the one
//!   before it (backwards, forwards, backwards...) and the repeats ping-pong left and right.
//! - **Bounce** (round 1 BOUNCE): repeats that speed up like a dropped ball: each gap is Fall ×
//!   the last one, each bounce a little quieter, the pan jumping from side to side.
//!
//! Every tanh in a loop is tanh(v·d)/d (gain 1 for small signals, so no loop runs away on its
//! own) with antiderivative anti-aliasing. No noise is ever added: silence in, silence out.

use crate::diode::{calibrations, Calibration, Stage, LATENCY as DIODE_LATENCY};
use crate::dsp::{coef, Biquad, Kind as F, Rng};
use std::f32::consts::{PI, TAU};

/// The longest stretch any mode reads back (Time + 2 × Chunk, or Bounce's last tap).
pub const MAX_SECONDS: f32 = 6.;
pub const MAX_TIME: f32 = 2.;
pub const MAX_CHUNK: f32 = 1.;
pub const MAX_BOUNCES: usize = 24;
/// A chip's stage count at Dark 0 and Dark 100.
pub const BRIGHT_STAGES: f32 = 16_384.;
pub const DARK_STAGES: f32 = 4_096.;
const MAX_BUCKETS: usize = BRIGHT_STAGES as usize / 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Tape,
    Bbd,
    Dub,
    Reverse,
    Bounce,
}

/// Everything the sound needs, in plain units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    pub mode: Mode,
    /// Seconds.
    pub time: f32,
    /// 0..1
    pub feedback: f32,
    /// Hz, a low-pass on the repeats (16 kHz = open).
    pub tone: f32,
    /// 0 mono repeats, 0.5 natural, 1 wide.
    pub width: f32,
    pub mix: f32,
    // Tape
    pub age: f32,
    pub wow: f32,
    // BBD
    pub dark: f32,
    pub drive: f32,
    // Dub
    pub heat: f32,
    /// Hz, the centre of the band.
    pub band: f32,
    pub dub_reverse: bool,
    // Reverse
    /// Seconds.
    pub chunk: f32,
    // Bounce
    pub fall: f32,
    pub bounces: usize,
    /// BBD, Dub and Reverse: ODD DIODE's diodes in the loop, 0 = clean, 0.5 = the starred sound.
    pub diode: f32,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            mode: Mode::Tape,
            time: 0.281,
            feedback: 0.6,
            tone: 16_000.,
            width: 0.5,
            mix: 0.35,
            age: 0.,
            wow: 0.3,
            dark: 0.,
            drive: 0.35,
            heat: 0.8,
            band: 1_200.,
            dub_reverse: false,
            chunk: 0.375,
            fall: 0.78,
            bounces: 14,
            diode: 0.5,
        }
    }
}

/// Stages (as a chip counts them) for a Dark setting.
pub fn stages_for(dark: f32) -> f32 {
    BRIGHT_STAGES * 2f32.powf(-2. * dark.clamp(0., 1.))
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0., 1.)
}

// ---------------------------------------------------------------- parts

/// A ring buffer read with 4-point Hermite interpolation.
struct Line {
    buf: Vec<f32>,
    mask: usize,
    w: usize,
}

impl Line {
    fn new(len: usize) -> Self {
        let n = len.next_power_of_two();
        Self { buf: vec![0.; n], mask: n - 1, w: 0 }
    }
    #[inline]
    fn push(&mut self, v: f32) {
        let v = if v.abs() < 1e-20 || !v.is_finite() { 0. } else { v };
        self.buf[self.w] = v;
        self.w = (self.w + 1) & self.mask;
    }
    /// `d` samples behind the newest one (d >= 1).
    #[inline]
    fn read(&self, d: f32) -> f32 {
        let d = d.clamp(1., (self.mask - 3) as f32);
        let pos = self.w as f32 - d;
        let i = pos.floor();
        let f = pos - i;
        let i = i as isize;
        let at = |k: isize| self.buf[((i + k) as usize) & self.mask];
        let (xm, x0, x1, x2) = (at(-1), at(0), at(1), at(2));
        let c1 = 0.5 * (x1 - xm);
        let c2 = xm - 2.5 * x0 + 2. * x1 - 0.5 * x2;
        let c3 = 0.5 * (x2 - xm) + 1.5 * (x0 - x1);
        ((c3 * f + c2) * f + c1) * f + x0
    }
    fn clear(&mut self) {
        self.buf.iter_mut().for_each(|v| *v = 0.);
    }
}

/// tanh(x·d)/d with first-order antiderivative anti-aliasing.
#[derive(Clone)]
struct Sat {
    u1: f32,
    f1: f32,
}

impl Default for Sat {
    fn default() -> Self {
        Self { u1: 0., f1: lncosh(0.) }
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

/// Fast, full-f32-precision lncosh(x) = |x| + ln(1 + exp(-2|x|)) - ln(2) using a static
/// 128-bin Horner cubic table on [0, 9] (1 single 16-byte load + 3 FMAs, error < 1e-7).
const LNCOSH_BINS: usize = 128;
const LNCOSH_MAX: f32 = 9.0;
const LNCOSH_INV_H: f32 = LNCOSH_BINS as f32 / LNCOSH_MAX;

fn lncosh_table() -> &'static [[f32; 4]; LNCOSH_BINS] {
    use std::sync::OnceLock;
    static TBL: OnceLock<[[f32; 4]; LNCOSH_BINS]> = OnceLock::new();
    TBL.get_or_init(|| {
        let mut out = [[0f32; 4]; LNCOSH_BINS];
        let h = LNCOSH_MAX as f64 / LNCOSH_BINS as f64;
        let eval = |a: f64| {
            let e = (-2.0 * a).exp();
            (e.ln_1p(), (-2.0 * e / (1.0 + e)) * h)
        };
        let (mut y0, mut m0) = eval(0.0);
        for i in 0..LNCOSH_BINS {
            let (y1, m1) = eval((i + 1) as f64 * h);
            out[i] = [
                y0 as f32,
                m0 as f32,
                (-3.0 * y0 - 2.0 * m0 + 3.0 * y1 - m1) as f32,
                (2.0 * y0 + m0 - 2.0 * y1 + m1) as f32,
            ];
            y0 = y1;
            m0 = m1;
        }
        out
    })
}

#[inline(always)]
fn lncosh(x: f32) -> f32 {
    let a = x.abs();
    if a >= LNCOSH_MAX {
        return a - std::f32::consts::LN_2;
    }
    let tbl = lncosh_table();
    let pos = a * LNCOSH_INV_H;
    let idx = (pos as usize).min(LNCOSH_BINS - 1);
    let f = pos - idx as f32;
    // SAFETY: idx < LNCOSH_BINS.
    let [c0, c1, c2, c3] = unsafe { *tbl.get_unchecked(idx) };
    let corr = c0 + f * (c1 + f * (c2 + f * c3));
    a + corr - std::f32::consts::LN_2
}

impl Sat {
    #[inline(always)]
    fn run(&mut self, x: f32, drive: f32) -> f32 {
        let u = x * drive;
        let d = u - self.u1;
        let f = lncosh(u);
        let y = if d.abs() < 1e-3 { fast_tanh(0.5 * (u + self.u1)) } else { (f - self.f1) / d };
        self.u1 = u;
        self.f1 = f;
        y / drive
    }
}

/// A slow wobble in about -1..1: three slow sines (unit-circle phasors, no sin() per sample)
/// plus filtered drift.
struct Wobble {
    c: [f32; 3],
    s: [f32; 3],
    dc: [f32; 3],
    ds: [f32; 3],
    rate0: f32,
    n: f32,
    n2: f32,
    rng: Rng,
}

impl Wobble {
    fn new(base: f32, seed: u32, sr: f32) -> Self {
        let ph = [0.1 * seed as f32 % 1., 0.37, 0.71];
        let mut w = Self {
            c: ph.map(|p| (TAU * p).cos()),
            s: ph.map(|p| (TAU * p).sin()),
            dc: [1.; 3],
            ds: [0.; 3],
            rate0: base,
            n: 0.,
            n2: 0.,
            rng: Rng::new(seed),
        };
        w.set_rate(base, sr);
        w
    }
    fn set_rate(&mut self, base: f32, sr: f32) {
        self.rate0 = base;
        let rates = [base, base * 1.618, base * 0.47];
        for k in 0..3 {
            let w = TAU * rates[k] / sr;
            let (sn, cs) = w.sin_cos();
            self.dc[k] = cs;
            self.ds[k] = sn;
            // Renormalize phasor to stay on unit circle.
            let m = (self.c[k] * self.c[k] + self.s[k] * self.s[k]).sqrt().max(1e-9);
            self.c[k] /= m;
            self.s[k] /= m;
        }
    }
    #[inline]
    fn next(&mut self, inv_sr: f32) -> f32 {
        let mut sum = 0.;
        const W: [f32; 3] = [0.5, 0.25, 0.25];
        for k in 0..3 {
            let (c, s) = (self.c[k], self.s[k]);
            let (dc, ds) = (self.dc[k], self.ds[k]);
            let nc = c * dc - s * ds;
            let ns = s * dc + c * ds;
            self.c[k] = nc;
            self.s[k] = ns;
            sum += W[k] * ns;
        }
        let a = TAU * self.rate0 * 2. * inv_sr;
        self.n += (self.rng.bipolar() - self.n) * a;
        self.n2 += (self.n - self.n2) * a;
        sum * 0.75 + self.n2 * 6.
    }
}

/// One-pole low-pass.
#[derive(Default, Clone)]
struct OnePole {
    a: f32,
    y: f32,
}

impl OnePole {
    fn set(&mut self, sr: f32, f: f32) {
        self.a = 1. - (-TAU * f.min(sr * 0.49) / sr).exp();
    }
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        self.y += (x - self.y) * self.a;
        self.y
    }
}

/// Four-pole low-pass (two biquads, Butterworth Qs).
struct Lp4([Biquad; 2]);

impl Lp4 {
    fn set(&mut self, sr: f32, f: f32) {
        self.0[0].set(F::Lp, sr, f, 0.541, 0.);
        self.0[1].set(F::Lp, sr, f, 1.307, 0.);
    }
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let a = self.0[0].run(x);
        self.0[1].run(a)
    }
    fn reset(&mut self) {
        self.0[0].reset();
        self.0[1].reset();
    }
}

/// A bucket-brigade chip.
struct Bbd {
    buckets: Vec<f32>,
    n: usize,
    p: usize,
    phase: f32,
    prev: f32,
    held: f32,
    inp: Lp4,
    out: Lp4,
    ein: f32,
    eout: f32,
    env_a: f32,
    sat: Sat,
}

impl Bbd {
    fn new(sr: f32) -> Self {
        Self {
            buckets: vec![0.; MAX_BUCKETS],
            n: MAX_BUCKETS,
            p: 0,
            phase: 0.,
            prev: 0.,
            held: 0.,
            inp: Lp4([Biquad::flat(), Biquad::flat()]),
            out: Lp4([Biquad::flat(), Biquad::flat()]),
            ein: 0.,
            eout: 0.,
            env_a: coef(sr, 0.012),
            sat: Sat::default(),
        }
    }
    fn set(&mut self, sr: f32, stages: f32, cutoff: f32) {
        self.n = ((stages / 2.) as usize).clamp(32, MAX_BUCKETS);
        if self.p >= self.n {
            self.p = 0;
        }
        self.inp.set(sr, cutoff);
        self.out.set(sr, cutoff);
    }
    /// One sample in, one out. `step` = buckets moved per sample.
    #[inline]
    fn run(&mut self, x: f32, step: f32, drive: f32) -> f32 {
        let v = self.inp.run(x);
        // 2:1 compander: the buckets hold about the square root of the level...
        self.ein += (v * v - self.ein) * self.env_a;
        let squash = (self.ein.sqrt() + 1e-3).sqrt();
        let comp = v / squash;
        self.phase += step;
        let mut ticks = 0;
        while self.phase >= 1. {
            self.phase -= 1.;
            ticks += 1;
            if ticks <= 64 {
                self.prev = self.held;
                self.held = self.buckets[self.p];
                self.buckets[self.p] = self.sat.run(comp, drive);
                self.p += 1;
                if self.p >= self.n {
                    self.p = 0;
                }
            }
        }
        // ...smoothed between clock ticks, then back up by their own envelope.
        let b = self.prev + (self.held - self.prev) * self.phase.min(1.);
        self.eout += (b * b - self.eout) * self.env_a;
        self.out.run(b * self.eout.sqrt())
    }
    fn clear(&mut self) {
        self.buckets.iter_mut().for_each(|v| *v = 0.);
        self.prev = 0.;
        self.held = 0.;
        self.phase = 0.;
        self.ein = 0.;
        self.eout = 0.;
        self.sat = Sat::default();
        self.inp.reset();
        self.out.reset();
    }
}

struct Chan {
    line: Line,
    /// The smoothed delay, in samples (time changes glide like a tape machine's speed).
    d: f32,
    /// Reverse heads' phase, 0..1 per chunk.
    rev: f32,
    fb: f32,
    // tape
    play: Biquad,
    hp: Biquad,
    bump: Biquad,
    pre: Biquad,
    de: Biquad,
    sat: Sat,
    sat2: Sat,
    wow: Wobble,
    flutter: Wobble,
    drop: f32,
    drop_to: f32,
    drop_left: u32,
    // bbd
    bbd: Bbd,
    // dub
    band_hp: Biquad,
    band_lp: Biquad,
    level: f32,
    // reverse + bounce
    lp1: OnePole,
    hp1: OnePole,
    // the diodes in the loop (BBD, Dub, Reverse)
    dio: Stage,
}

impl Chan {
    fn new(sr: f32, side: u32) -> Self {
        Self {
            line: Line::new((MAX_SECONDS * sr) as usize + 16),
            d: 0.,
            rev: 0.,
            fb: 0.,
            play: Biquad::flat(),
            hp: Biquad::flat(),
            bump: Biquad::flat(),
            pre: Biquad::flat(),
            de: Biquad::flat(),
            sat: Sat::default(),
            sat2: Sat::default(),
            wow: Wobble::new(0.55, 11 + side, sr),
            flutter: Wobble::new(6.3, 23 + side, sr),
            drop: 1.,
            drop_to: 1.,
            drop_left: 0,
            bbd: Bbd::new(sr),
            band_hp: Biquad::flat(),
            band_lp: Biquad::flat(),
            level: 0.,
            lp1: OnePole::default(),
            hp1: OnePole::default(),
            dio: Stage::new(),
        }
    }

    fn clear(&mut self) {
        self.line.clear();
        self.bbd.clear();
        for f in [&mut self.play, &mut self.hp, &mut self.bump, &mut self.pre, &mut self.de, &mut self.band_hp, &mut self.band_lp] {
            f.reset();
        }
        self.sat = Sat::default();
        self.sat2 = Sat::default();
        self.rev = 0.;
        self.fb = 0.;
        self.drop = 1.;
        self.drop_to = 1.;
        self.drop_left = 0;
        self.level = 0.;
        self.lp1.y = 0.;
        self.hp1.y = 0.;
        self.dio.reset();
    }

    /// Two crossfaded heads reading backwards: chunk-long slices, reversed, `base` behind.
    #[inline]
    fn reversed(&mut self, base: f32, chunk: f32) -> f32 {
        let ph0 = self.rev;
        let ph1 = if ph0 >= 0.5 { ph0 - 0.5 } else { ph0 + 0.5 };
        let w = (PI * ph0).sin();
        let w0 = w * w;
        let y = w0 * self.line.read(base + 2. * ph0 * chunk)
            + (1. - w0) * self.line.read(base + 2. * ph1 * chunk);
        let next = self.rev + 1. / chunk.max(16.);
        self.rev = if next >= 1. { next - next.floor() } else { next };
        y
    }
}

pub struct Engine {
    sr: f32,
    inv_sr: f32,
    ch: [Chan; 2],
    rng: Rng,
    /// The mode that is sounding; a new one fades the repeats out first.
    active: Mode,
    fade: f32,
    fade_step: f32,
    glide: f32,
    level_a: f32,
    stages: f32,
    prep_key: (Mode, f32, f32, f32, f32, f32),
    /// Ear-test hook: runs on every repeat inside the loop (channel, sample), so whatever it
    /// does builds up pass after pass. None in the plugin.
    pub loop_fx: Option<Box<dyn FnMut(usize, f32) -> f32 + Send>>,
    soft: Calibration,
    lopsided: Calibration,
    dc_r: f32,
}

impl Engine {
    pub fn new(sr: f32) -> Self {
        let (soft, lopsided) = calibrations(sr);
        Self {
            sr,
            inv_sr: 1. / sr,
            ch: [Chan::new(sr, 0), Chan::new(sr, 1)],
            rng: Rng::new(0x5EED),
            active: Mode::Tape,
            fade: 1.,
            fade_step: 1. / (0.012 * sr),
            glide: coef(sr, 0.07),
            level_a: coef(sr, 0.08),
            stages: BRIGHT_STAGES,
            prep_key: (Mode::Tape, f32::NAN, f32::NAN, f32::NAN, f32::NAN, f32::NAN),
            loop_fx: None,
            soft,
            lopsided,
            dc_r: 1. - TAU * 10. / sr,
        }
    }

    /// Starts straight in a mode, with no fade (for the window's picture and renders).
    pub fn set_mode(&mut self, mode: Mode) {
        self.active = mode;
        self.fade = 1.;
    }

    pub fn reset(&mut self) {
        for c in self.ch.iter_mut() {
            c.clear();
            c.d = 0.;
        }
    }

    /// Filter settings: call every few dozen samples (cheap enough, not every sample).
    pub fn prepare(&mut self, c: &Controls) {
        let key = (self.active, c.tone, c.age, c.time, c.dark, c.band);
        if key == self.prep_key {
            return;
        }
        self.prep_key = key;
        let sr = self.sr;
        let tone = c.tone.clamp(200., sr * 0.45);
        // Tape: bright and clean when new, darker when worn.
        let cut = lerp(13_000., 5_200., c.age).min(tone).min(sr * 0.45);
        // BBD: the filters sit under half the clock.
        self.stages = stages_for(c.dark);
        let clock = self.stages / (2. * c.time.max(0.01));
        let bbd_cut = lerp(11_000., 4_000., c.dark).min(clock * 0.45).min(tone).max(200.);
        let wow_rate = lerp(0.55, 0.42, c.age);
        for ch in self.ch.iter_mut() {
            ch.play.set(F::Lp, sr, cut, 0.5, 0.);
            ch.hp.set(F::Hp, sr, 85., 0.6, 0.);
            ch.bump.set(F::Peak, sr, 110., 1., 1.2);
            ch.pre.set(F::Peak, sr, 4_500., 0.5, 6.);
            ch.de.set(F::Peak, sr, 4_500., 0.5, -6.);
            ch.wow.set_rate(wow_rate, sr);
            ch.bbd.set(sr, self.stages, bbd_cut);
            ch.band_hp.set(F::Hp, sr, c.band / 1.8, 0.707, 0.);
            ch.band_lp.set(F::Lp, sr, (c.band * 1.8).min(tone), 0.707, 0.);
            match self.active {
                // The originals: a gentle one-pole high cut (9 kHz at Tone's top) and low cut.
                Mode::Bounce => {
                    ch.lp1.set(sr, tone * 0.56);
                    ch.hp1.set(sr, 100.);
                }
                Mode::Dub => {
                    ch.lp1.set(sr, (c.band * 2.3).min(tone));
                    ch.hp1.set(sr, c.band / 2.4);
                }
                _ => {
                    // Tone all the way up leaves the repeats open, as in the original.
                    ch.lp1.set(sr, if c.tone >= 15_900. { sr } else { tone });
                    ch.hp1.set(sr, 40.);
                }
            }
        }
    }

    /// One stereo frame. `n` = channels in use (1 or 2).
    pub fn process(&mut self, x: [f32; 2], n: usize, c: &Controls) -> [f32; 2] {
        let sr = self.sr;
        // Mode change: fade the repeats out, clear, fade the new mode in.
        if c.mode != self.active {
            self.fade -= self.fade_step;
            if self.fade <= 0. {
                self.fade = 0.;
                self.active = c.mode;
                for ch in self.ch.iter_mut() {
                    ch.clear();
                }
                self.prepare(c);
            }
        } else if self.fade < 1. {
            self.fade = (self.fade + self.fade_step).min(1.);
        }

        let n = n.clamp(1, 2);
        let base = (c.time.clamp(0.001, MAX_TIME) * sr).max(2.);
        // The right side runs a little longer, so wider repeats split apart.
        let target = [base, base * (1. + 0.025 * c.width)];
        let mid = if n == 2 { 0.5 * (x[0] + x[1]) } else { x[0] };
        let mut wet = [0f32; 2];
        let ping_pong = self.active == Mode::Reverse || (self.active == Mode::Dub && c.dub_reverse);

        match self.active {
            Mode::Bounce => {
                let ch = &mut self.ch[0];
                if ch.d < 1. {
                    ch.d = base;
                }
                ch.d += (base - ch.d) * self.glide;
                ch.line.push(mid);
                let g0 = 0.6 + 0.35 * c.feedback;
                let max_d = (MAX_SECONDS - 0.01) * sr;
                let (mut off, mut gap, mut g) = (0f32, ch.d, 0.78f32);
                const BOUNCE_SIN: [f32; MAX_BOUNCES] = [
                    0.0, 0.9635582, 0.5155014, -0.68776613, -0.8834546, 0.21511999,
                    0.9985433, 0.31909835, -0.82782644, -0.7596879, 0.4198033, 0.98544973,
                    0.10703667, -0.9279667, -0.6003084, 0.60553986, 0.9258146, -0.11038724,
                    -0.9851463, -0.41664526, 0.76255846, 0.8257855, -0.32248867, -0.99834657,
                ];
                for k in 0..c.bounces.min(MAX_BOUNCES) {
                    off += gap;
                    if off >= max_d {
                        break;
                    }
                    gap *= c.fall;
                    let v = ch.line.read(off) * g;
                    g *= g0;
                    // As the original: centre first, then jumping side to side.
                    let pan = (0.5 + 0.9 * c.width.min(1.) * BOUNCE_SIN[k]).clamp(0.05, 0.95);
                    wet[0] += v * (1. - pan) * 2.;
                    wet[1] += v * pan * 2.;
                }
                for (i, w) in wet.iter_mut().enumerate() {
                    let ch = &mut self.ch[i];
                    let l = ch.lp1.run(*w);
                    *w = l - ch.hp1.run(l);
                }
                if n == 1 {
                    wet[0] = 0.5 * (wet[0] + wet[1]);
                }
            }
            _ if ping_pong => {
                // Two lines feeding each other: each repeat crosses sides and is reversed again,
                // so it plays backwards, forwards, backwards... left, right, left...
                let dub = self.active == Mode::Dub;
                let fb = if dub { lerp(c.feedback, 0.97, c.heat * 0.85) } else { c.feedback.min(0.95) };
                let mut y = [0f32; 2];
                let fx = &mut self.loop_fx;
                let (cal, dc_r) = (&self.lopsided, self.dc_r);
                let lat = DIODE_LATENCY as f32;
                for (i, ch) in self.ch.iter_mut().enumerate() {
                    if ch.d < 1. {
                        ch.d = base;
                    }
                    ch.d += (base - ch.d) * self.glide;
                    // A chunk plays backwards as soon as it has passed, so repeats sit Time apart.
                    let chunk = if dub { ch.d } else { c.chunk.clamp(0.02, MAX_CHUNK) * sr };
                    let raw = ch.reversed((ch.d - chunk - lat).max(2.), chunk);
                    y[i] = if dub {
                        // Gentle one-pole slopes here (the starred original), not the steep band.
                        let l = ch.lp1.run(raw);
                        let b = l - ch.hp1.run(l);
                        let s = ch.sat.run(b, 1. + 1.5 * c.heat);
                        ch.level += (s * s - ch.level) * self.level_a;
                        let lv = ch.level.sqrt();
                        s * if lv > 0.25 { (0.25 / lv).max(0.3) } else { 1. }
                    } else {
                        let l = ch.lp1.run(raw);
                        l - ch.hp1.run(l)
                    };
                    y[i] = ch.dio.run(y[i], cal, c.diode, sr, dc_r);
                    if let Some(f) = fx.as_mut() {
                        y[i] = f(i, y[i]);
                    }
                }
                self.ch[0].line.push(mid + fb * y[1]);
                self.ch[1].line.push(fb * y[0]);
                let gain = if dub { 1. + 0.6 * c.heat } else { 1. };
                let cross = 0.7 * (1. - c.width.min(1.));
                wet = [(y[0] + cross * y[1]) * gain, (y[1] + cross * y[0]) * gain];
                if n == 1 {
                    wet[0] = 0.5 * (wet[0] + wet[1]);
                }
            }
            mode => {
                let fx = &mut self.loop_fx;
                let (soft, lopsided, dc_r) = (&self.soft, &self.lopsided, self.dc_r);
                let lat = DIODE_LATENCY as f32;
                for (i, ch) in self.ch.iter_mut().enumerate().take(n) {
                    if ch.d < 1. {
                        ch.d = target[i];
                    }
                    ch.d += (target[i] - ch.d) * self.glide;
                    let input = x[i];
                    let y = match mode {
                        Mode::Tape => {
                            let inv_sr = self.inv_sr;
                            let m = sr * ((0.00035 + 0.0008 * c.age) * c.wow * 2. * ch.wow.next(inv_sr) + (0.00003 + 0.00009 * c.age) * ch.flutter.next(inv_sr));
                            let mut y = ch.line.read(ch.d + m);
                            let p = ch.play.run(y);
                            let h = ch.hp.run(p);
                            y = ch.bump.run(h);
                            if ch.drop_left > 0 {
                                ch.drop_left -= 1;
                            } else if ch.drop_to < 1. {
                                ch.drop_to = 1.;
                            } else if c.age > 0.3 && self.rng.uniform() < (c.age - 0.3) * (c.age - 0.3) * 3. / sr {
                                ch.drop_to = 1. - 0.7 * self.rng.uniform();
                                ch.drop_left = (sr * self.rng.range(0.025, 0.13)) as u32;
                            }
                            ch.drop += (ch.drop_to - ch.drop) * 0.003;
                            y *= ch.drop;
                            if let Some(f) = fx.as_mut() {
                                y = f(i, y);
                            }
                            // Record: lift the treble, saturate, lower it again.
                            let drive = lerp(1.1, 1.3, c.age) + 2.2 * c.age;
                            let pre = ch.pre.run(input + c.feedback.min(0.98) * y);
                            let s = ch.sat.run(pre, drive);
                            ch.line.push(ch.de.run(s));
                            y
                        }
                        Mode::Bbd => {
                            let step = self.stages / (2. * (ch.d - lat).max(1.));
                            let y = ch.bbd.run(input + c.feedback.min(0.98) * ch.fb, step, 0.6 + 1.2 * c.drive);
                            let l = ch.lp1.run(y);
                            let mut y = l - ch.hp1.run(l);
                            y = ch.dio.run(y, soft, c.diode, sr, dc_r);
                            if let Some(f) = fx.as_mut() {
                                y = f(i, y);
                            }
                            ch.fb = ch.sat2.run(y, 1. + c.drive);
                            y
                        }
                        Mode::Dub => {
                            let m = sr * 0.00015 * ch.wow.next(self.inv_sr);
                            let raw = ch.line.read((ch.d - lat).max(2.) + m);
                            let a = ch.band_hp.run(raw);
                            let b = ch.band_lp.run(a);
                            let mut y = ch.sat.run(b, 1. + 1.5 * c.heat);
                            // Leveller: a hot loop swells, then holds instead of grinding.
                            ch.level += (y * y - ch.level) * self.level_a;
                            let lv = ch.level.sqrt();
                            if lv > 0.25 {
                                y *= (0.25 / lv).max(0.3);
                            }
                            y = ch.dio.run(y, lopsided, c.diode, sr, dc_r);
                            if let Some(f) = fx.as_mut() {
                                y = f(i, y);
                            }
                            let fb = lerp(c.feedback, 0.995, c.heat * 0.85);
                            ch.line.push(input + fb * y);
                            y * (1. + 0.6 * c.heat)
                        }
                        Mode::Reverse | Mode::Bounce => unreachable!(),
                    };
                    wet[i] = y;
                }
                if n == 2 {
                    let m = 0.5 * (wet[0] + wet[1]);
                    let s = 0.5 * (wet[0] - wet[1]) * 2. * c.width;
                    wet = [m + s, m - s];
                }
            }
        }

        let mix = c.mix.clamp(0., 1.);
        let mut out = [0f32; 2];
        for i in 0..n {
            out[i] = x[i] * (1. - mix) + wet[i] * mix * self.fade;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Mode; 5] = [Mode::Tape, Mode::Bbd, Mode::Dub, Mode::Reverse, Mode::Bounce];

    fn hit(t: usize, sr: f32) -> f32 {
        let u = t as f32 / sr;
        if u > 0.17 {
            return 0.;
        }
        (-u * 26.).exp() * (1. - (-u * 900.).exp()) * ((TAU * 90. * u).sin() + 0.5 * (TAU * 310. * u).sin())
    }

    fn run_lr(mode: Mode, f: impl Fn(&mut Controls)) -> Vec<[f32; 2]> {
        let sr = 48_000.;
        let mut e = Engine::new(sr);
        let mut c = Controls { mode, mix: 1., ..Controls::default() };
        f(&mut c);
        e.set_mode(mode);
        e.prepare(&c);
        (0..(sr as usize * 4))
            .map(|t| {
                if t % 32 == 0 {
                    e.prepare(&c);
                }
                let x = hit(t, sr);
                let y = e.process([x, x], 2, &c);
                assert!(y[0].is_finite() && y[1].is_finite());
                y
            })
            .collect()
    }

    fn run(mode: Mode, f: impl Fn(&mut Controls)) -> Vec<f32> {
        run_lr(mode, f).iter().map(|y| 0.5 * (y[0] + y[1])).collect()
    }

    fn rms(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt()
    }

    #[test]
    fn every_mode_repeats_then_dies_away() {
        for mode in ALL {
            let y = run(mode, |c| c.age = 1.);
            let early = rms(&y[..48_000]);
            let late = rms(&y[48_000 * 3..]);
            assert!(early > 0.005, "{mode:?} makes no repeats ({early})");
            assert!(late < early * 0.5, "{mode:?} does not die away ({late} vs {early})");
            assert!(y.iter().all(|v| v.abs() < 2.), "{mode:?} too loud");
        }
    }

    #[test]
    fn hot_dub_stays_bounded() {
        for rev in [false, true] {
            let y = run(Mode::Dub, |c| {
                c.heat = 1.;
                c.feedback = 1.;
                c.dub_reverse = rev;
                c.diode = 1.;
            });
            assert!(y.iter().all(|v| v.abs() < 3.));
        }
    }

    #[test]
    fn silence_in_silence_out() {
        let sr = 48_000.;
        for mode in ALL {
            for rev in [false, true] {
                let mut e = Engine::new(sr);
                let c = Controls { mode, mix: 1., age: 1., heat: 1., dub_reverse: rev, ..Controls::default() };
                e.set_mode(mode);
                e.prepare(&c);
                for _ in 0..48_000 {
                    let y = e.process([0., 0.], 2, &c);
                    assert_eq!(y, [0., 0.], "{mode:?}");
                }
            }
        }
    }

    #[test]
    fn first_repeat_lands_on_time() {
        let sr = 48_000.;
        for mode in [Mode::Tape, Mode::Bbd, Mode::Dub, Mode::Bounce] {
            let y = run(mode, |c| {
                c.time = 0.25;
                c.wow = 0.;
                c.width = 0.;
            });
            let (i, _) = y[(0.2 * sr) as usize..(0.45 * sr) as usize].iter().enumerate().fold((0, 0f32), |a, (i, v)| if v.abs() > a.1 { (i, v.abs()) } else { a });
            let t = 0.2 + i as f32 / sr;
            assert!((0.24..0.33).contains(&t), "{mode:?} first repeat at {t}");
        }
    }

    #[test]
    fn the_diodes_keep_the_repeats_on_time() {
        // The stage is late by its oversampling; the loop reads early by the same amount.
        let sr = 48_000.;
        for mode in [Mode::Bbd, Mode::Dub] {
            let first = |diode: f32| {
                let y = run(mode, |c| {
                    c.time = 0.25;
                    c.wow = 0.;
                    c.width = 0.;
                    c.diode = diode;
                });
                let (i, _) = y[(0.2 * sr) as usize..(0.45 * sr) as usize].iter().enumerate().fold((0, 0f32), |a, (i, v)| if v.abs() > a.1 { (i, v.abs()) } else { a });
                i as f32 / sr
            };
            let (clean, dirty) = (first(0.), first(1.));
            assert!((clean - dirty).abs() < 0.0015, "{mode:?}: clean {clean}, diode {dirty}");
        }
    }

    #[test]
    fn diode_0_is_clean_and_100_is_dirtier() {
        // A loud steady tone through the Dub loop: more Diode, more harmonics above it.
        let sr = 48_000.;
        let dirt = |diode: f32| {
            let mut e = Engine::new(sr);
            let c = Controls { mode: Mode::Dub, mix: 1., time: 0.1, diode, heat: 0.5, ..Controls::default() };
            e.set_mode(Mode::Dub);
            e.prepare(&c);
            let y: Vec<f32> = (0..24_000).map(|t| e.process([0.7 * (TAU * 300. * t as f32 / sr).sin(); 2], 2, &c)[0]).collect();
            // Energy left after taking out the 300 Hz fundamental, as a share of all of it.
            let tail = &y[12_000..];
            let (mut cs, mut sn) = (0f32, 0f32);
            for (k, v) in tail.iter().enumerate() {
                let ph = TAU * 300. * (12_000 + k) as f32 / sr;
                cs += v * ph.cos();
                sn += v * ph.sin();
            }
            let n = tail.len() as f32;
            let fund = 2. * (cs * cs + sn * sn) / (n * n);
            let all = tail.iter().map(|v| v * v).sum::<f32>() / n;
            1. - fund / (2. * all)
        };
        let (clean, dirty) = (dirt(0.), dirt(1.));
        assert!(dirty > clean + 0.02, "clean {clean}, diode {dirty}");
    }

    #[test]
    fn reverse_repeats_ping_pong() {
        // The first repeat sits on the left, the second on the right.
        let sr = 48_000.;
        let y = run_lr(Mode::Reverse, |c| {
            c.time = 0.375;
            c.chunk = 0.375;
            c.width = 1.;
        });
        // Where each side is loudest after the hit: the left first, then the right.
        let peak = |i: usize| -> f32 {
            let (k, _) = y[(0.3 * sr) as usize..(1.3 * sr) as usize].iter().enumerate().fold((0, 0f32), |a, (k, v)| if v[i].abs() > a.1 { (k, v[i].abs()) } else { a });
            0.3 + k as f32 / sr
        };
        let (l, r) = (peak(0), peak(1));
        assert!(l + 0.2 < r, "left peaks at {l}, right at {r}");
    }

    #[test]
    fn bbd_is_darker_with_dark() {
        // A click has treble to lose.
        let render = |dark: f32| -> f32 {
            let sr = 48_000.;
            let mut e = Engine::new(sr);
            let c = Controls { mode: Mode::Bbd, mix: 1., dark, time: 0.2, ..Controls::default() };
            e.set_mode(c.mode);
            e.prepare(&c);
            let y: Vec<f32> = (0..24_000).map(|t| e.process([if t == 100 { 1. } else { 0. }; 2], 2, &c)[0]).collect();
            y.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum::<f32>() / y.iter().map(|v| v * v).sum::<f32>().max(1e-12)
        };
        let (bright, dark) = (render(0.), render(1.));
        assert!(bright > 2. * dark, "{bright} {dark}");
    }
}
