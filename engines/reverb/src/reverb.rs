//! The seven reverbs, ported from the 2026-12-16 ear tests (~/Documents/reverb-ear-tests,
//! round1/render_reverb.py and round2/render2.py): the sounds starred in NAPKIN "Signature reverb".
//!
//! - ROOM: early reflections of a small room + a short 8-line tail.
//! - HALL: 4 input diffusers into a 16-line feedback delay network, chorused.
//! - ROOM HALL: the room's reflections leading into a hall tail.
//! - SPRING A: one long spring per side (stretched allpass chirps in a loop, after
//!   Välimäki/Parker/Abel 2010), clear drip.
//! - SPRING B: a three-spring tank, driven, darker.
//! - BLOOM: long, gentle diffusers before a hall, so the tail swells up after the note.
//! - MOVING: a hall whose walls slide in and out, so the tail glides in pitch.
//!
//! Everything is allocated in `new`; `process` never allocates.

use crate::dsp::{Biquad, Kind, Rng};
use std::f32::consts::TAU;

/// The sample rate the ear-test numbers were made at.
const REF_SR: f32 = 48_000.;

// ---------------------------------------------------------------- building blocks

/// A delay line, power-of-two sized.
pub struct Delay {
    buf: Vec<f32>,
    mask: usize,
    w: usize,
}

impl Delay {
    pub fn new(max: usize) -> Self {
        let n = (max + 4).next_power_of_two();
        Self { buf: vec![0.; n], mask: n - 1, w: 0 }
    }
    pub fn reset(&mut self) {
        self.buf.fill(0.);
    }
    /// Longest delay `tap` can read.
    pub fn max(&self) -> usize {
        self.mask - 2
    }
    #[inline]
    pub fn push(&mut self, x: f32) {
        self.buf[self.w] = x;
        self.w = (self.w + 1) & self.mask;
    }
    /// The sample pushed `d` pushes ago (`d` ≥ 1).
    #[inline]
    pub fn tap(&self, d: usize) -> f32 {
        self.buf[self.w.wrapping_sub(d) & self.mask]
    }
    /// Linear interpolation between taps.
    #[inline]
    pub fn frac(&self, d: f32) -> f32 {
        let d = d.clamp(1., (self.mask - 2) as f32);
        let i = d as usize;
        let f = d - i as f32;
        let a = self.tap(i);
        a + (self.tap(i + 1) - a) * f
    }
}

/// Maximum block size for cache-hot line-major FDN / Early / Allpass processing.
pub const BLK: usize = 32;

/// Schroeder allpass with a settable length.
pub struct Allpass {
    d: Delay,
    len: usize,
    g: f32,
}

impl Allpass {
    pub fn new(max: usize, len: usize, g: f32) -> Self {
        let d = Delay::new(max);
        let len = len.clamp(1, d.max());
        Self { d, len, g }
    }
    pub fn set(&mut self, len: usize, g: f32) {
        self.len = len.clamp(1, self.d.max());
        self.g = g;
    }
    pub fn reset(&mut self) {
        self.d.reset();
    }
    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        let v = self.d.tap(self.len);
        let w = x + self.g * v;
        self.d.push(w);
        v - self.g * w
    }
    /// Process a slice sequentially (streaming L1 access, zero overlap when `len >= buf.len()`).
    #[inline]
    pub fn run_block(&mut self, buf: &mut [f32]) {
        let n = buf.len();
        if self.len < n {
            for x in buf.iter_mut() {
                *x = self.run(*x);
            }
            return;
        }
        let mask = self.d.mask;
        let w0 = self.d.w;
        let r0 = w0.wrapping_sub(self.len) & mask;
        let g = self.g;
        let dbuf = self.d.buf.as_mut_slice();
        if w0 + n <= dbuf.len() && r0 + n <= dbuf.len() {
            for t in 0..n {
                // SAFETY: w0 + n <= len && r0 + n <= len, and len >= n so regions don't overlap.
                let v = unsafe { *dbuf.get_unchecked(r0 + t) };
                let w = buf[t] + g * v;
                unsafe { *dbuf.get_unchecked_mut(w0 + t) = w };
                buf[t] = v - g * w;
            }
        } else {
            for t in 0..n {
                let ri = (r0 + t) & mask;
                let wi = (w0 + t) & mask;
                let v = unsafe { *dbuf.get_unchecked(ri) };
                let w = buf[t] + g * v;
                unsafe { *dbuf.get_unchecked_mut(wi) = w };
                buf[t] = v - g * w;
            }
        }
        self.d.w = (w0 + n) & mask;
    }
}

/// A sine made by turning a phasor: no `sin` per sample.
#[derive(Clone, Copy)]
struct Osc {
    c: f32,
    s: f32,
    dc: f32,
    ds: f32,
}

impl Osc {
    fn new(phase: f32) -> Self {
        Self { c: phase.cos(), s: phase.sin(), dc: 1., ds: 0. }
    }
    fn set_rate(&mut self, hz: f32, sr: f32) {
        let w = TAU * hz / sr;
        self.dc = w.cos();
        self.ds = w.sin();
    }
    #[inline]
    fn next(&mut self) -> f32 {
        let s = self.s;
        let (c, sn) = (self.c * self.dc - self.s * self.ds, self.s * self.dc + self.c * self.ds);
        self.c = c;
        self.s = sn;
        s
    }
    /// Keeps the phasor on the unit circle (call now and then).
    fn renorm(&mut self) {
        let m = (self.c * self.c + self.s * self.s).sqrt().max(1e-9);
        self.c /= m;
        self.s /= m;
    }
}

/// Delay times in samples, `n` primes spread log-wise between `lo` and `hi` (samples at 48 kHz),
/// the same pick as the ear tests' `primes_between`.
fn primes_between(lo: f32, hi: f32, n: usize) -> Vec<f32> {
    let is_prime = |p: u32| p > 1 && (2..).take_while(|k| k * k <= p).all(|k| !p.is_multiple_of(k));
    let ps: Vec<u32> = (lo as u32..hi as u32).filter(|&p| is_prime(p)).collect();
    (0..n)
        .map(|i| {
            let g = if n > 1 { (ps.len() as f32).powf(i as f32 / (n - 1) as f32) } else { 1. };
            ps[(g.round() as usize).clamp(1, ps.len()) - 1] as f32
        })
        .collect()
}

pub const MAX_LINES: usize = 16;

/// How rich the tails are. `SIGNATURE` is the sound starred in ear test round 4 ("ALL MORE");
/// `default()` is 0.0.1's plainer sound, kept for comparison renders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rich {
    /// More diffusion: an allpass inside every line, more input diffusers, springs smeared after.
    pub dense: bool,
    /// Movement: 1 = as 0.0.1; above, deeper chorus with a second, slower wobble per line.
    pub lush: f32,
    /// Lows (under ~300 Hz) ring this many times longer than the rest.
    pub warm: f32,
    /// A cluster of early reflections in front of the hall-type tails.
    pub front: bool,
}

impl Rich {
    pub const SIGNATURE: Rich = Rich { dense: true, lush: 3., warm: 2., front: true };
}

impl Default for Rich {
    fn default() -> Self {
        Self { dense: false, lush: 1., warm: 1., front: false }
    }
}

/// Spring B fixes (ear test round 9: "a bit harsh and digital"). `default()` is 0.0.6's sound.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct SpringFix {
    /// No short allpasses after the tank (they ring metallic).
    pub no_post: bool,
    /// The high-chirp loop gets damping and sits lower.
    pub soft_hf: bool,
    /// The main loop's top end comes down, and a softer output filter.
    pub dark: bool,
    /// Tanks at less related lengths, each wobbling on its own: less comb, less flutter.
    pub spread: bool,
    /// The input drive into the tank oversampled-soft (no tanh inside the loop input).
    pub clean_in: bool,
}

/// Polish options (ear test round 7). `default()` is 0.0.4's sound.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Polish {
    /// Early reflections lose their click: air absorption and a short smear on each side.
    pub soft_early: bool,
    /// Room's tail from 16 lines with diffusers in front (no metallic ring); hall-type tails get
    /// a decorrelating smear on each output.
    pub smooth: bool,
    /// On the wet: a 90 Hz low cut and a gentle dip at 350 Hz (less mud, less box).
    pub eq: bool,
    /// The wet dips a few dB while you play and blooms back in the gaps.
    pub duck: bool,
}

impl SpringFix {
    /// Ear test round 9 stars (ALL, DARKER): Spring B's sound from 0.0.7.
    pub const ALL: SpringFix = SpringFix { no_post: true, soft_hf: true, dark: true, spread: true, clean_in: true };
}

impl Polish {
    pub const ALL: Polish = Polish { soft_early: true, smooth: true, eq: true, duck: true };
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

/// Householder feedback delay network with per-line damping, chorus and "breathing" walls.
pub struct Fdn {
    n: usize,
    /// Flattened power-of-two delay lines: line `i` sits at `i * line_stride .. (i + 1) * line_stride`.
    line_buf: Vec<f32>,
    line_stride: usize,
    line_mask: usize,
    line_max: f32,
    line_w: usize,
    /// Line lengths at Size 1, in samples at this rate.
    base: [f32; MAX_LINES],
    lp: [f32; MAX_LINES],
    gain: [f32; MAX_LINES],
    v: [f32; MAX_LINES],
    /// SoA chorus phasors (auto-vectorize across 8 or 16 lines).
    osc_c: [f32; MAX_LINES],
    osc_s: [f32; MAX_LINES],
    osc_dc: [f32; MAX_LINES],
    osc_ds: [f32; MAX_LINES],
    osc2_c: [f32; MAX_LINES],
    osc2_s: [f32; MAX_LINES],
    osc2_dc: [f32; MAX_LINES],
    osc2_ds: [f32; MAX_LINES],
    /// Flattened inner allpasses (g = 0.5): line `i` sits at `i * inner_stride .. (i + 1) * inner_stride`.
    inner_buf: Vec<f32>,
    inner_stride: usize,
    inner_mask: usize,
    inner_w: usize,
    inner_len: [usize; MAX_LINES],
    lo: [f32; MAX_LINES],
    lo_c: f32,
    gain_lo: [f32; MAX_LINES],
    pub rich: Rich,
    damp_a: f32,
    pub mod_depth: f32,
    pub size: f32,
    pub breath: f32,
    breath_osc: Osc,
    sr: f32,
    prep_key: (f32, f32, f32, f32, f32, f32),
    renorm_tick: u32,
}

impl Fdn {
    /// `lo`..`hi` in seconds; `max_scale` = the most Size × breathing will ever stretch the lines.
    pub fn new(sr: f32, n: usize, lo: f32, hi: f32, max_scale: f32) -> Self {
        let mut base = [0.; MAX_LINES];
        for (b, d) in base.iter_mut().zip(primes_between(lo * REF_SR, hi * REF_SR, n)) {
            *b = d * sr / REF_SR;
        }
        let longest = base[..n].iter().fold(0f32, |a, &b| a.max(b));
        let max = (longest * max_scale + 40. * sr / REF_SR) as usize + 4;
        let line_stride = (max + 4).next_power_of_two();
        let line_mask = line_stride - 1;
        let line_max = (line_mask - 2) as f32;

        let mut osc_c = [1.; MAX_LINES];
        let mut osc_s = [0.; MAX_LINES];
        let mut osc2_c = [1.; MAX_LINES];
        let mut osc2_s = [0.; MAX_LINES];
        for i in 0..n {
            let p1 = i as f32 * 2.399;
            let p2 = i as f32 * 1.13 + 0.5;
            osc_c[i] = p1.cos();
            osc_s[i] = p1.sin();
            osc2_c[i] = p2.cos();
            osc2_s[i] = p2.sin();
        }
        // An allpass inside each line, about a quarter of its length.
        let mut inner_len = [1usize; MAX_LINES];
        let mut max_inner = 1usize;
        for i in 0..n {
            let len = ((base[i] * 0.23) as usize).max(1);
            inner_len[i] = len;
            max_inner = max_inner.max(len);
        }
        let inner_stride = (max_inner + 6).next_power_of_two();
        let inner_mask = inner_stride - 1;
        for i in 0..n {
            inner_len[i] = inner_len[i].clamp(1, inner_mask - 2);
        }
        Self {
            n,
            line_buf: vec![0.; n * line_stride],
            line_stride,
            line_mask,
            line_max,
            line_w: 0,
            base,
            lp: [0.; MAX_LINES],
            gain: [0.; MAX_LINES],
            v: [0.; MAX_LINES],
            osc_c,
            osc_s,
            osc_dc: [1.; MAX_LINES],
            osc_ds: [0.; MAX_LINES],
            osc2_c,
            osc2_s,
            osc2_dc: [1.; MAX_LINES],
            osc2_ds: [0.; MAX_LINES],
            inner_buf: vec![0.; n * inner_stride],
            inner_stride,
            inner_mask,
            inner_w: 0,
            inner_len,
            lo: [0.; MAX_LINES],
            lo_c: 1. - (-TAU * 300. / sr).exp(),
            gain_lo: [0.; MAX_LINES],
            rich: Rich::default(),
            damp_a: 0.,
            mod_depth: 0.,
            size: 1.,
            breath: 0.,
            breath_osc: Osc::new(0.),
            sr,
            prep_key: (f32::NAN, f32::NAN, f32::NAN, f32::NAN, f32::NAN, f32::NAN),
            renorm_tick: 0,
        }
    }

    pub fn reset(&mut self) {
        self.line_buf.fill(0.);
        self.inner_buf.fill(0.);
        self.lp = [0.; MAX_LINES];
        self.lo = [0.; MAX_LINES];
    }

    #[inline]
    fn renorm_oscs(&mut self) {
        for i in 0..self.n {
            let m1 = (self.osc_c[i] * self.osc_c[i] + self.osc_s[i] * self.osc_s[i]).sqrt().max(1e-9);
            self.osc_c[i] /= m1;
            self.osc_s[i] /= m1;
            let m2 = (self.osc2_c[i] * self.osc2_c[i] + self.osc2_s[i] * self.osc2_s[i]).sqrt().max(1e-9);
            self.osc2_c[i] /= m2;
            self.osc2_s[i] /= m2;
        }
        self.breath_osc.renorm();
    }

    /// `rt60` seconds, `damp_hz` the tail's top end, chorus `mod_hz`, breathing `breath_hz`.
    pub fn prepare(&mut self, rt60: f32, damp_hz: f32, mod_hz: f32, breath_hz: f32) {
        let key = (rt60, damp_hz, mod_hz, breath_hz, self.size, self.rich.warm);
        if key == self.prep_key {
            self.renorm_tick = self.renorm_tick.wrapping_add(1);
            if self.renorm_tick & 63 == 0 {
                self.renorm_oscs();
            }
            return;
        }
        self.prep_key = key;
        let rt = rt60.max(0.05) * self.sr;
        for i in 0..self.n {
            self.gain[i] = 10f32.powf(-3. * self.base[i] * self.size / rt);
            self.gain_lo[i] = 10f32.powf(-3. * self.base[i] * self.size / (rt * self.rich.warm.max(0.2))).min(0.9995);
            let r = mod_hz * (0.7 + 0.6 * i as f32 / (self.n.max(2) - 1) as f32);
            let w1 = TAU * r / self.sr;
            let (s1, c1) = w1.sin_cos();
            self.osc_dc[i] = c1;
            self.osc_ds[i] = s1;
            let w2 = TAU * (r * 0.37 + 0.05) / self.sr;
            let (s2, c2) = w2.sin_cos();
            self.osc2_dc[i] = c2;
            self.osc2_ds[i] = s2;
        }
        self.breath_osc.set_rate(breath_hz, self.sr);
        self.renorm_oscs();
        self.damp_a = (-TAU * damp_hz.min(self.sr * 0.45) / self.sr).exp();
    }

    #[inline(always)]
    fn run_n<const N: usize>(&mut self, x: f32) -> [f32; 2] {
        let sc = if self.breath != 0. {
            self.size * (1. + self.breath * self.breath_osc.next())
        } else {
            self.size
        };
        let a = self.damp_a;
        let one_minus_a = 1. - a;
        let Rich { dense, lush, warm, .. } = self.rich;
        let (m1, m2) = (self.mod_depth * lush, self.mod_depth * 0.7 * (lush - 1.).max(0.));
        let lo_c = self.lo_c;
        let warm_on = warm != 1.;

        // Vectorizable phase advance + delay calculation for all N lines.
        let mut delays = [0f32; N];
        for i in 0..N {
            let s1 = self.osc_s[i];
            let c1 = self.osc_c[i];
            let dc1 = self.osc_dc[i];
            let ds1 = self.osc_ds[i];
            self.osc_c[i] = c1 * dc1 - s1 * ds1;
            self.osc_s[i] = s1 * dc1 + c1 * ds1;

            let s2 = self.osc2_s[i];
            let c2 = self.osc2_c[i];
            let dc2 = self.osc2_dc[i];
            let ds2 = self.osc2_ds[i];
            self.osc2_c[i] = c2 * dc2 - s2 * ds2;
            self.osc2_s[i] = s2 * dc2 + c2 * ds2;

            delays[i] = (self.base[i] * sc + m1 * s1 + m2 * s2).clamp(1., self.line_max);
        }

        let lw = self.line_w;
        let lmask = self.line_mask;
        let lstride = self.line_stride;
        let line_buf = self.line_buf.as_mut_slice();
        let mut y_arr = [0f32; N];
        for i in 0..N {
            let d = delays[i];
            let di = d as usize;
            let f = d - di as f32;
            let off = i * lstride;
            let i0 = off + (lw.wrapping_sub(di) & lmask);
            let i1 = off + (lw.wrapping_sub(di + 1) & lmask);
            // SAFETY: off + (.. & lmask) < N * lstride == line_buf.len()
            let (ya, yb) = unsafe { (*line_buf.get_unchecked(i0), *line_buf.get_unchecked(i1)) };
            y_arr[i] = ya + (yb - ya) * f;
        }

        // Vectorizable damping.
        for i in 0..N {
            let lp = one_minus_a * y_arr[i] + a * self.lp[i];
            self.lp[i] = lp;
            y_arr[i] = lp;
        }

        if dense {
            let iw = self.inner_w;
            let imask = self.inner_mask;
            let istride = self.inner_stride;
            let inner_buf = self.inner_buf.as_mut_slice();
            for i in 0..N {
                let off = i * istride;
                let r_idx = off + (iw.wrapping_sub(self.inner_len[i]) & imask);
                let w_idx = off + iw;
                // SAFETY: off + (.. & imask) < N * istride == inner_buf.len()
                let v = unsafe { *inner_buf.get_unchecked(r_idx) };
                let w = y_arr[i] + 0.5 * v;
                unsafe { *inner_buf.get_unchecked_mut(w_idx) = w };
                y_arr[i] = v - 0.5 * w;
            }
            self.inner_w = (iw + 1) & imask;
        }

        // Vectorizable warmth shelf + gain + Householder sum.
        let mut s = 0f32;
        if warm_on {
            for i in 0..N {
                let y = y_arr[i];
                let lo = self.lo[i] + lo_c * (y - self.lo[i]);
                self.lo[i] = lo;
                let vi = (y - lo) * self.gain[i] + lo * self.gain_lo[i];
                self.v[i] = vi;
                s += vi;
            }
        } else {
            for i in 0..N {
                let vi = y_arr[i] * self.gain[i];
                self.v[i] = vi;
                s += vi;
            }
        }

        s *= 2. / N as f32;
        let hx = x * 0.5;
        let (mut l, mut r) = (0., 0.);
        for i in 0..N {
            let sign = if i & 1 == 1 { -1. } else { 1. };
            let vi = self.v[i];
            let w_idx = i * lstride + lw;
            // SAFETY: i * lstride + lw < N * lstride == line_buf.len()
            unsafe { *line_buf.get_unchecked_mut(w_idx) = vi - s + sign * hx };
            let out_sign = if (i >> 1) & 1 == 1 { -1. } else { 1. };
            if i & 1 == 0 {
                l += vi * out_sign;
            } else {
                r += vi * out_sign;
            }
        }
        self.line_w = (lw + 1) & lmask;
        [l, r]
    }

    #[inline]
    pub fn run(&mut self, x: f32) -> [f32; 2] {
        if self.n == 16 {
            self.run_n::<16>(x)
        } else {
            self.run_n::<8>(x)
        }
    }

    #[inline(always)]
    fn run_block_n<const N: usize>(&mut self, inp: &[f32], out: &mut [[f32; 2]]) {
        let len = inp.len();
        debug_assert!(len <= BLK);
        let a = self.damp_a;
        let one_minus_a = 1. - a;
        let Rich { dense, lush, warm, .. } = self.rich;
        let (m1, m2) = (self.mod_depth * lush, self.mod_depth * 0.7 * (lush - 1.).max(0.));
        let lo_c = self.lo_c;
        let warm_on = warm != 1.;

        let mut sc_blk = [self.size; BLK];
        if self.breath != 0. {
            let sz = self.size;
            let br = self.breath;
            for t in 0..len {
                sc_blk[t] = sz * (1. + br * self.breath_osc.next());
            }
        }

        // Verify shortest delay & inner allpass length >= len so line-major reads never alias writes.
        let min_sc = sc_blk[..len].iter().copied().fold(f32::INFINITY, f32::min);
        let mod_margin = m1.abs() + m2.abs() + 2.;
        let min_line = self.base[0] * min_sc - mod_margin;
        let min_inner = self.inner_len[0];
        if min_line < (len as f32 + 1.) || (dense && min_inner < len) {
            for t in 0..len {
                out[t] = self.run_n::<N>(inp[t]);
            }
            return;
        }

        let lw = self.line_w;
        let lmask = self.line_mask;
        let lstride = self.line_stride;
        let lmax = self.line_max;
        let iw = self.inner_w;
        let imask = self.inner_mask;
        let istride = self.inner_stride;

        let mut v_blk = [[0f32; BLK]; N];

        let breathing = self.breath != 0.;
        let sz = self.size;
        // Line-major pass: each delay line and inner allpass streams sequentially through L1 cache.
        for i in 0..N {
            let base = self.base[i];
            let base_sz = base * sz;
            let mut c1 = self.osc_c[i];
            let mut s1 = self.osc_s[i];
            let dc1 = self.osc_dc[i];
            let ds1 = self.osc_ds[i];
            let mut c2 = self.osc2_c[i];
            let mut s2 = self.osc2_s[i];
            let dc2 = self.osc2_dc[i];
            let ds2 = self.osc2_ds[i];
            let mut lp = self.lp[i];
            let mut lo = self.lo[i];
            let g = self.gain[i];
            let glo = self.gain_lo[i];
            let ilen = self.inner_len[i];

            let line_row = &self.line_buf[i * lstride..(i + 1) * lstride];
            let inner_row = &mut self.inner_buf[i * istride..(i + 1) * istride];
            let dst = &mut v_blk[i];

            let mut d_arr = [0f32; BLK];
            if breathing {
                for t in 0..len {
                    d_arr[t] = (base * sc_blk[t] + m1 * s1 + m2 * s2).clamp(1., lmax);
                    let nc1 = c1 * dc1 - s1 * ds1;
                    let ns1 = s1 * dc1 + c1 * ds1;
                    c1 = nc1;
                    s1 = ns1;
                    let nc2 = c2 * dc2 - s2 * ds2;
                    let ns2 = s2 * dc2 + c2 * ds2;
                    c2 = nc2;
                    s2 = ns2;
                }
            } else {
                for t in 0..len {
                    d_arr[t] = (base_sz + m1 * s1 + m2 * s2).clamp(1., lmax);
                    let nc1 = c1 * dc1 - s1 * ds1;
                    let ns1 = s1 * dc1 + c1 * ds1;
                    c1 = nc1;
                    s1 = ns1;
                    let nc2 = c2 * dc2 - s2 * ds2;
                    let ns2 = s2 * dc2 + c2 * ds2;
                    c2 = nc2;
                    s2 = ns2;
                }
            }

            let ir0 = iw.wrapping_sub(ilen) & imask;
            let inner_linear = dense && (iw + len <= istride) && (ir0 + len <= istride);

            for t in 0..len {
                let d = d_arr[t];
                let di = d as usize;
                let f = d - di as f32;
                let wt = lw + t;
                // SAFETY: (.. & lmask) < lstride == line_row.len().
                let (ya, yb) = unsafe {
                    (
                        *line_row.get_unchecked(wt.wrapping_sub(di) & lmask),
                        *line_row.get_unchecked(wt.wrapping_sub(di + 1) & lmask),
                    )
                };
                let y = ya + (yb - ya) * f;
                lp = one_minus_a * y + a * lp;
                let y = if inner_linear {
                    let v = unsafe { *inner_row.get_unchecked(ir0 + t) };
                    let w = lp + 0.5 * v;
                    unsafe { *inner_row.get_unchecked_mut(iw + t) = w };
                    v - 0.5 * w
                } else if dense {
                    let iwt = iw + t;
                    let r_idx = iwt.wrapping_sub(ilen) & imask;
                    let w_idx = iwt & imask;
                    // SAFETY: (.. & imask) < istride == inner_row.len().
                    let v = unsafe { *inner_row.get_unchecked(r_idx) };
                    let w = lp + 0.5 * v;
                    unsafe { *inner_row.get_unchecked_mut(w_idx) = w };
                    v - 0.5 * w
                } else {
                    lp
                };
                dst[t] = if warm_on {
                    lo += lo_c * (y - lo);
                    (y - lo) * g + lo * glo
                } else {
                    y * g
                };
            }
            self.osc_c[i] = c1;
            self.osc_s[i] = s1;
            self.osc2_c[i] = c2;
            self.osc2_s[i] = s2;
            self.lp[i] = lp;
            self.lo[i] = lo;
        }
        if dense {
            self.inner_w = (iw + len) & imask;
        }

        // Householder sum + stereo output (2 KB v_blk is 100% hot in L1).
        let mut s_blk = [0f32; BLK];
        let mut out_l = [0f32; BLK];
        let mut out_r = [0f32; BLK];
        for i in 0..N {
            let src = &v_blk[i];
            let out_sign = if (i >> 1) & 1 == 1 { -1. } else { 1. };
            if i & 1 == 0 {
                for t in 0..len {
                    let vi = src[t];
                    s_blk[t] += vi;
                    out_l[t] += vi * out_sign;
                }
            } else {
                for t in 0..len {
                    let vi = src[t];
                    s_blk[t] += vi;
                    out_r[t] += vi * out_sign;
                }
            }
        }
        let scale = 2. / N as f32;
        for t in 0..len {
            s_blk[t] *= scale;
            out[t] = [out_l[t], out_r[t]];
        }

        // Line-major sequential writeback into line_buf.
        for i in 0..N {
            let sign_half = if i & 1 == 1 { -0.5 } else { 0.5 };
            let src = &v_blk[i];
            let line_row = &mut self.line_buf[i * lstride..(i + 1) * lstride];
            if lw + len <= lstride {
                let dst = &mut line_row[lw..lw + len];
                for t in 0..len {
                    dst[t] = src[t] - s_blk[t] + sign_half * inp[t];
                }
            } else {
                for t in 0..len {
                    let wi = (lw + t) & lmask;
                    unsafe { *line_row.get_unchecked_mut(wi) = src[t] - s_blk[t] + sign_half * inp[t] };
                }
            }
        }
        self.line_w = (lw + len) & lmask;
    }

    #[inline]
    pub fn run_block(&mut self, inp: &[f32], out: &mut [[f32; 2]]) {
        if self.n == 16 {
            self.run_block_n::<16>(inp, out);
        } else {
            self.run_block_n::<8>(inp, out);
        }
    }
}

/// Early reflections of a shoebox-ish room: 18 taps (and their echoes 0.7 ms later on the other
/// side), at fixed seeded times scaled by Size.
pub struct Early {
    d: Delay,
    /// Seconds at Size 1.
    times: [f32; 18],
    /// Main gain and cross-side half gain for each tap (even taps go right/left, odd go left/right).
    g_main: [f32; 18],
    g_other: [f32; 18],
    /// Tap positions in samples for the current Size.
    at: [(usize, usize); 18],
    sr: f32,
    /// Polish: air absorption and a short smear per side.
    pub soft: bool,
    air: [f32; 2],
    air_a: f32,
    smear: [[Allpass; 2]; 2],
}

impl Early {
    pub fn new(sr: f32, max_scale: f32) -> Self {
        let mut rng = Rng::new(0x5eed_0001);
        let mut times = [0.; 18];
        let mut g_main = [0.; 18];
        let mut g_other = [0.; 18];
        for k in 0..18 {
            let s = rng.range(0.004, 0.075);
            let sign = if rng.chance(0.5) { -1. } else { 1. };
            let g = 0.8 * (1. - s / 0.08) * sign;
            times[k] = s;
            g_main[k] = g;
            g_other[k] = 0.5 * g;
        }
        let max = ((0.08 * max_scale + 0.002) * sr) as usize + 4;
        let ap = |t: f32| Allpass::new((t * sr) as usize + 2, (t * sr) as usize, 0.6);
        let mut e = Self {
            d: Delay::new(max),
            times,
            g_main,
            g_other,
            at: [(1, 1); 18],
            sr,
            soft: false,
            air: [0.; 2],
            air_a: (-TAU * 5_500. / sr).exp(),
            smear: [[ap(0.0011), ap(0.0023)], [ap(0.0013), ap(0.0029)]],
        };
        e.set_size(1.);
        e
    }
    pub fn reset(&mut self) {
        self.d.reset();
        self.air = [0.; 2];
        for a in self.smear.iter_mut().flatten() {
            a.reset();
        }
    }
    pub fn set_size(&mut self, size: f32) {
        let echo = (0.0007 * self.sr) as usize;
        for (a, &t) in self.at.iter_mut().zip(&self.times) {
            let d = ((t * size * self.sr) as usize).max(1);
            *a = (d, d + echo);
        }
    }
    #[inline]
    pub fn run(&mut self, x: f32) -> [f32; 2] {
        self.d.push(x);
        let buf = self.d.buf.as_slice();
        let w = self.d.w;
        let mask = self.d.mask;
        let mut o0 = 0f32;
        let mut o1 = 0f32;
        for p in 0..9 {
            let e = 2 * p;
            let o = e + 1;
            let (ae, be) = self.at[e];
            let (ao, bo) = self.at[o];
            // SAFETY: (.. & mask) < buf.len() because mask = buf.len() - 1 (power of two).
            unsafe {
                o1 += self.g_main[e] * *buf.get_unchecked(w.wrapping_sub(ae) & mask);
                o0 += self.g_other[e] * *buf.get_unchecked(w.wrapping_sub(be) & mask);
                o0 += self.g_main[o] * *buf.get_unchecked(w.wrapping_sub(ao) & mask);
                o1 += self.g_other[o] * *buf.get_unchecked(w.wrapping_sub(bo) & mask);
            }
        }
        let mut o = [o0, o1];
        if self.soft {
            let a = self.air_a;
            let oma = 1. - a;
            for (k, v) in o.iter_mut().enumerate() {
                let air = oma * *v + a * self.air[k];
                self.air[k] = air;
                let y0 = self.smear[k][0].run(air);
                let y = self.smear[k][1].run(y0);
                // About the level of the clicks it replaces.
                *v = y * 1.25;
            }
        }
        o
    }
    /// Block-process `inp` (len <= BLK): pushes all samples then streams each of the 18 taps
    /// sequentially (vectorizes cleanly across the block).
    #[inline]
    pub fn run_block(&mut self, inp: &[f32], out: &mut [[f32; 2]]) {
        let len = inp.len();
        debug_assert!(len <= BLK);
        let min_tap = self.at.iter().map(|&(a, _)| a).min().unwrap_or(1);
        if min_tap < len {
            for t in 0..len {
                out[t] = self.run(inp[t]);
            }
            return;
        }
        let w0 = self.d.w;
        let mask = self.d.mask;
        let dbuf = self.d.buf.as_mut_slice();
        if w0 + len <= dbuf.len() {
            dbuf[w0..w0 + len].copy_from_slice(inp);
        } else {
            for t in 0..len {
                dbuf[(w0 + t) & mask] = inp[t];
            }
        }
        self.d.w = (w0 + len) & mask;

        let buf = self.d.buf.as_slice();
        let mut o0 = [0f32; BLK];
        let mut o1 = [0f32; BLK];
        let w1 = w0 + 1;
        for k in 0..18 {
            let (a, b) = self.at[k];
            let gm = self.g_main[k];
            let go = self.g_other[k];
            let (main_dst, other_dst) = if k & 1 == 1 {
                (&mut o0[..len], &mut o1[..len])
            } else {
                (&mut o1[..len], &mut o0[..len])
            };
            let ra = w1.wrapping_sub(a) & mask;
            if ra + len <= buf.len() {
                let src = &buf[ra..ra + len];
                for t in 0..len {
                    main_dst[t] += gm * src[t];
                }
            } else {
                for t in 0..len {
                    main_dst[t] += gm * unsafe { *buf.get_unchecked((ra + t) & mask) };
                }
            }
            let rb = w1.wrapping_sub(b) & mask;
            if rb + len <= buf.len() {
                let src = &buf[rb..rb + len];
                for t in 0..len {
                    other_dst[t] += go * src[t];
                }
            } else {
                for t in 0..len {
                    other_dst[t] += go * unsafe { *buf.get_unchecked((rb + t) & mask) };
                }
            }
        }
        if self.soft {
            let a = self.air_a;
            let oma = 1. - a;
            for (k, ch) in [&mut o0[..len], &mut o1[..len]].into_iter().enumerate() {
                let mut air = self.air[k];
                for v in ch.iter_mut() {
                    air = oma * *v + a * air;
                    *v = air;
                }
                self.air[k] = air;
                self.smear[k][0].run_block(ch);
                self.smear[k][1].run_block(ch);
                for v in ch.iter_mut() {
                    *v *= 1.25;
                }
            }
        }
        for t in 0..len {
            out[t] = [o0[t], o1[t]];
        }
    }
}

/// One spring: low chirps from `M_LF` stretched allpasses (a + z^-K)/(1 + a z^-K) in a loop,
/// high chirps from first-order allpasses in a shorter, quieter loop.
pub struct Spring {
    k: usize,
    m_lf: usize,
    xs: Vec<f32>,
    ys: Vec<f32>,
    p: usize,
    pub a_lf: f32,
    lp: Biquad,
    looped: Delay,
    td: f32,
    pub g_lf: f32,
    st: Vec<f32>,
    a_hf: f32,
    loop2: Delay,
    d2: usize,
    g_hf: f32,
    drift: f32,
    wob: f32,
    rng: Rng,
    sr: f32,
    fc: f32,
    /// Fix soft_hf: a one-pole low-pass inside the high-chirp loop, and its mix.
    hf_lp: f32,
    hf_a: f32,
    hf_mix: f32,
    pub clean_in: bool,
}

impl Spring {
    #[allow(clippy::too_many_arguments)]
    pub fn new(sr: f32, td: f32, k: usize, m_lf: usize, a_hf: f32, m_hf: usize, g_hf: f32, td_hf: f32, fc: f32, wob: f32, seed: u32) -> Self {
        let k = ((k as f32 * sr / REF_SR).round() as usize).max(1);
        let max = ((td * sr) + 60.) as usize;
        Self {
            k,
            m_lf,
            xs: vec![0.; m_lf * k],
            ys: vec![0.; m_lf * k],
            p: 0,
            a_lf: -0.6,
            lp: Biquad::new(Kind::Lp, sr, fc, 0.8, 0.),
            looped: Delay::new(max),
            td: td * sr,
            g_lf: -0.75,
            st: vec![0.; m_hf],
            a_hf,
            loop2: Delay::new((td_hf * sr) as usize + 4),
            d2: ((td_hf * sr) as usize).max(1),
            g_hf,
            drift: 0.,
            wob,
            rng: Rng::new(seed),
            sr,
            fc,
            hf_lp: 0.,
            hf_a: 0.,
            hf_mix: 0.12,
            clean_in: false,
        }
    }
    /// Fix soft_hf: damp the high-chirp loop (0 = as before) and set how loud it is.
    pub fn set_hf(&mut self, damp_hz: Option<f32>, mix: f32) {
        self.hf_a = damp_hz.map_or(0., |f| (-TAU * f / self.sr).exp());
        self.hf_mix = mix;
    }
    pub fn reset(&mut self) {
        self.hf_lp = 0.;
        self.xs.fill(0.);
        self.ys.fill(0.);
        self.st.fill(0.);
        self.looped.reset();
        self.loop2.reset();
        self.lp.reset();
        self.drift = 0.;
    }
    /// The loop's top end, scaled from the spring's own `fc` by `tone` (1 = as in the ear test).
    pub fn set_tone(&mut self, tone: f32) {
        self.lp.set(Kind::Lp, self.sr, (self.fc * tone).clamp(1_200., 9_000.), 0.8, 0.);
    }
    pub fn set_wobble(&mut self, wob: f32) {
        self.wob = wob;
    }
    /// Loop gain for a tail of `rt60` seconds.
    pub fn set_decay(&mut self, rt60: f32) {
        self.g_lf = -(10f32.powf(-3. * self.td / (rt60.max(0.05) * self.sr))).min(0.9);
    }
    #[inline]
    pub fn run(&mut self, x: f32) -> f32 {
        self.drift = 0.9995 * self.drift + 0.0005 * self.rng.bipolar();
        let fb = self.looped.frac(self.td + self.wob * self.drift * 40. * self.sr / REF_SR);
        let mut v = if self.clean_in { x } else { fast_tanh(x * 1.2) } + self.g_lf * fb;
        let a = self.a_lf;
        let (k, p, m_lf) = (self.k, self.p, self.m_lf);
        let base = p * m_lf;
        let xs = &mut self.xs[base..base + m_lf];
        let ys = &mut self.ys[base..base + m_lf];
        for (x_slot, y_slot) in xs.iter_mut().zip(ys.iter_mut()) {
            let y = a * v + *x_slot - a * *y_slot;
            *x_slot = v;
            *y_slot = y;
            v = y;
        }
        self.p = if p + 1 == k { 0 } else { p + 1 };
        let y = self.lp.run(v);
        self.looped.push(y);
        let mut fb2 = self.loop2.tap(self.d2);
        if self.hf_a > 0. {
            self.hf_lp = (1. - self.hf_a) * fb2 + self.hf_a * self.hf_lp;
            fb2 = self.hf_lp;
        }
        let mut u = x + self.g_hf * fb2;
        let ah = self.a_hf;
        for st in self.st.iter_mut() {
            let yk = ah * u + *st;
            *st = u - ah * yk;
            u = yk;
        }
        self.loop2.push(u);
        fb + self.hf_mix * fb2
    }
}

/// A one-pole high-pass.
#[derive(Default)]
struct Hp {
    x: f32,
    y: f32,
    c: f32,
}

impl Hp {
    fn new(sr: f32, hz: f32) -> Self {
        Self { x: 0., y: 0., c: (-TAU * hz / sr).exp() }
    }
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        self.y = self.c * (self.y + x - self.x);
        self.x = x;
        self.y
    }
    fn reset(&mut self) {
        self.x = 0.;
        self.y = 0.;
    }
}

// ---------------------------------------------------------------- the modes

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Room,
    Hall,
    RoomHall,
    SpringA,
    SpringB,
    Bloom,
    Moving,
}

impl Mode {
    /// Each mode's usual Decay: the times the ear tests (and the `WET` levels) were made at.
    pub fn usual_decay(self) -> f32 {
        [0.65, 3.4, 3.0, 1.56, 1.18, 5.44, 4.0][self.index()]
    }
    pub const ALL: [Mode; 7] = [Mode::Room, Mode::Hall, Mode::RoomHall, Mode::SpringA, Mode::SpringB, Mode::Bloom, Mode::Moving];
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn from_index(i: usize) -> Self {
        Self::ALL[i.min(6)]
    }
    pub fn name(self) -> &'static str {
        ["ROOM", "HALL", "ROOM HALL", "SPRING A", "SPRING B", "BLOOM", "MOVING"][self.index()]
    }
}

/// What every mode reads. Times in seconds, `tone` in Hz, the rest 0..1 unless said.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub decay: f32,
    pub tone: f32,
    /// 0.5..1.5: scales the room.
    pub size: f32,
    /// Hall chorus, 0..1.
    pub chorus: f32,
    /// Room Hall: the room's reflections, 0..1.5.
    pub early: f32,
    /// Springs: how much the chirp drips, 0..1.
    pub drip: f32,
    /// Springs: drive into the tank, 0..1.
    pub drive: f32,
    /// Bloom: seconds until the swell peaks.
    pub swell: f32,
    /// Moving: how far the walls move, 0..0.3.
    pub breath: f32,
    /// Moving: Hz.
    pub rate: f32,
    pub rich: Rich,
    pub polish: Polish,
    pub spring_fix: SpringFix,
}

/// The tail's level per mode, so all of them come out about as loud as each other
/// (measured with `examples/render.rs` on the ear-test clip: 100 % wet ≈ 0.7 × the dry level).
const WET: [f32; 7] = [0.338, 0.225, 0.25, 0.362, 0.39, 0.246, 0.23];

const HALL_DIFF: [f32; 4] = [241., 409., 683., 1031.];
/// Dense: four more, longer diffusers before the hall-type tails.
const MORE_DIFF: [f32; 4] = [1381., 1777., 2311., 2903.];
/// Dense: short allpasses after the springs.
const SPRING_POST: [f32; 3] = [113., 229., 401.];
const BLOOM_DIFF: [f32; 5] = [3917., 6421., 9887., 14303., 19609.];
/// Size's widest stretch.
const MAX_SIZE: f32 = 1.5;
/// Swell's longest, in seconds (the ear test's lengths are at 0.9 s).
pub const MAX_SWELL: f32 = 2.0;

pub struct Room {
    early: Early,
    tail: Fdn,
    /// Polish smooth: 16 lines with two diffusers in front.
    tail16: Fdn,
    diff: [Allpass; 2],
    smooth: bool,
}

impl Room {
    fn new(sr: f32) -> Self {
        let r = sr / REF_SR;
        Self {
            early: Early::new(sr, MAX_SIZE),
            tail: Fdn::new(sr, 8, 0.007, 0.025, MAX_SIZE),
            tail16: Fdn::new(sr, 16, 0.007, 0.031, MAX_SIZE),
            diff: [131., 223.].map(|d| Allpass::new((d * r) as usize + 2, (d * r) as usize, 0.6)),
            smooth: false,
        }
    }
    /// `rt60`: the room tail's time.
    fn prepare(&mut self, s: &Settings, sr: f32, rt60: f32) {
        self.early.set_size(s.size);
        self.tail.size = s.size;
        self.tail.rich = s.rich;
        self.tail.mod_depth = 3. * sr / REF_SR;
        self.tail.prepare(rt60, s.tone * 0.77, 0.4, 0.);
        self.early.soft = s.polish.soft_early;
        if s.polish.smooth != self.smooth {
            self.smooth = s.polish.smooth;
            self.tail16.reset();
            for a in &mut self.diff {
                a.reset();
            }
        }
        if self.smooth {
            self.tail16.size = s.size;
            self.tail16.rich = s.rich;
            self.tail16.mod_depth = 3. * sr / REF_SR;
            self.tail16.prepare(rt60, s.tone * 0.77, 0.4, 0.);
        }
    }
    fn reset(&mut self) {
        self.early.reset();
        self.tail.reset();
        self.tail16.reset();
        for a in &mut self.diff {
            a.reset();
        }
    }
    /// `x` now, `late` = `x` 12 ms ago (the tail starts after the first reflections).
    #[inline]
    fn run(&mut self, x: f32, late: f32) -> [f32; 2] {
        let e = self.early.run(x);
        let t = if self.smooth {
            let mut v = late;
            for a in &mut self.diff {
                v = a.run(v);
            }
            // 16 lines put out about √2 more than 8.
            let t = self.tail16.run(v);
            [t[0] * 0.75, t[1] * 0.75]
        } else {
            self.tail.run(late)
        };
        [e[0] + 0.8 * t[0], e[1] + 0.8 * t[1]]
    }
}

pub struct Hall {
    diff: [Allpass; 4],
    more: [Allpass; 4],
    tail: Fdn,
    /// Polish smooth: two allpasses on each output.
    out: [[Allpass; 2]; 2],
    pub smooth: bool,
}

fn hall_out(sr: f32) -> [[Allpass; 2]; 2] {
    let ap = |t: f32| Allpass::new((t * sr) as usize + 2, (t * sr) as usize, 0.5);
    [[ap(0.0047), ap(0.0071)], [ap(0.0053), ap(0.0079)]]
}

impl Hall {
    fn new(sr: f32, max_scale: f32) -> Self {
        let r = sr / REF_SR;
        Self {
            diff: HALL_DIFF.map(|d| Allpass::new((d * r) as usize + 2, (d * r) as usize, 0.65)),
            more: MORE_DIFF.map(|d| Allpass::new((d * r) as usize + 2, (d * r) as usize, 0.6)),
            tail: Fdn::new(sr, 16, 0.031, 0.097, max_scale),
            out: hall_out(sr),
            smooth: false,
        }
    }
    fn reset(&mut self) {
        for a in self.diff.iter_mut().chain(self.more.iter_mut()).chain(self.out.iter_mut().flatten()) {
            a.reset();
        }
        self.tail.reset();
    }
    #[inline]
    fn run(&mut self, x: f32) -> [f32; 2] {
        let mut v = x;
        for a in &mut self.diff {
            v = a.run(v);
        }
        if self.tail.rich.dense {
            for a in &mut self.more {
                v = a.run(v);
            }
        }
        let mut o = self.tail.run(v);
        if self.smooth {
            for (k, y) in o.iter_mut().enumerate() {
                for a in &mut self.out[k] {
                    *y = a.run(*y);
                }
            }
        }
        o
    }
    #[inline]
    fn run_block(&mut self, inp: &[f32], out: &mut [[f32; 2]]) {
        let len = inp.len();
        let mut v = [0f32; BLK];
        v[..len].copy_from_slice(inp);
        let vs = &mut v[..len];
        for a in &mut self.diff {
            a.run_block(vs);
        }
        if self.tail.rich.dense {
            for a in &mut self.more {
                a.run_block(vs);
            }
        }
        self.tail.run_block(vs, out);
        if self.smooth {
            let mut ch0 = [0f32; BLK];
            let mut ch1 = [0f32; BLK];
            for t in 0..len {
                ch0[t] = out[t][0];
                ch1[t] = out[t][1];
            }
            for a in &mut self.out[0] {
                a.run_block(&mut ch0[..len]);
            }
            for a in &mut self.out[1] {
                a.run_block(&mut ch1[..len]);
            }
            for t in 0..len {
                out[t] = [ch0[t], ch1[t]];
            }
        }
    }
}

pub struct Springs {
    tanks: Vec<Spring>,
    /// Spring B, fix spread: three tanks at less related lengths.
    spread_tanks: Vec<Spring>,
    spread: bool,
    fix: SpringFix,
    out_hp: [Biquad; 2],
    out_lp: [Biquad; 2],
    post: [[Allpass; 3]; 2],
    dense: bool,
    three: bool,
    sr: f32,
}

fn spring_post(sr: f32) -> [[Allpass; 3]; 2] {
    let r = sr / REF_SR;
    [0, 1].map(|c| SPRING_POST.map(|d| {
        let len = (d * r * if c == 1 { 1.13 } else { 1. }) as usize;
        Allpass::new(len + 2, len, 0.55)
    }))
}

impl Springs {
    fn a(sr: f32) -> Self {
        let tanks = vec![
            Spring::new(sr, 0.056, 6, 100, 0.6, 140, 0.55, 0.019, 4300., 1.0, 1),
            Spring::new(sr, 0.061, 6, 100, 0.6, 140, 0.55, 0.021, 4200., 1.0, 2),
        ];
        Self { tanks, spread_tanks: Vec::new(), spread: false, fix: SpringFix::default(), out_hp: [0; 2].map(|_| Biquad::new(Kind::Hp, sr, 90., 0.707, 0.)), out_lp: [0; 2].map(|_| Biquad::new(Kind::Lp, sr, 5500., 0.707, 0.)), post: spring_post(sr), dense: false, three: false, sr }
    }
    fn b(sr: f32) -> Self {
        let tanks = [(0.033, 3800.), (0.041, 3500.), (0.047, 3300.)]
            .iter()
            .enumerate()
            .map(|(k, &(td, fc))| Spring::new(sr, td, 5, 90, 0.58, 120, 0.4, td * 0.33, fc, 1.5, k as u32 + 7))
            .collect();
        // Lengths with no simple ratios between them (and their high loops off the 1/3 grid).
        let spread_tanks = [(0.0337, 3800., 0.29), (0.0443, 3500., 0.37), (0.0529, 3300., 0.31)]
            .iter()
            .enumerate()
            .map(|(k, &(td, fc, h))| Spring::new(sr, td, 5, 90, 0.58, 120, 0.4, td * h, fc, 1.5, k as u32 + 17))
            .collect();
        Self { tanks, spread_tanks, spread: false, fix: SpringFix::default(), out_hp: [0; 2].map(|_| Biquad::new(Kind::Hp, sr, 120., 0.707, 0.)), out_lp: [0; 2].map(|_| Biquad::new(Kind::Lp, sr, 4500., 0.707, 0.)), post: spring_post(sr), dense: false, three: true, sr }
    }
    fn prepare(&mut self, s: &Settings) {
        let tone = (s.tone / 6_500.).sqrt() / s.rich.warm.max(1.).powf(0.3);
        // Decay is the longest spring's time; B's shorter springs ring 0.55 and 0.8 of it.
        let drip = 0.45 + 0.27 * s.drip;
        self.dense = s.rich.dense;
        let fix = if self.three { s.spring_fix } else { SpringFix::default() };
        if fix.spread != self.spread {
            self.spread = fix.spread;
            for t in &mut self.spread_tanks {
                t.reset();
            }
        }
        self.fix = fix;
        let lp_hz = if fix.dark { 3_400. } else { 4_500. };
        let lp_q = if fix.dark { 0.55 } else { 0.707 };
        if self.three {
            for b in &mut self.out_lp {
                b.set(Kind::Lp, self.sr, lp_hz, lp_q, 0.);
            }
        }
        let hp = if self.three { 120. } else { 90. } / s.rich.warm.max(1.);
        for b in &mut self.out_hp {
            b.set(Kind::Hp, self.sr, hp, 0.707, 0.);
        }
        let three = self.three;
        let tanks = if self.spread { &mut self.spread_tanks } else { &mut self.tanks };
        for (k, t) in tanks.iter_mut().enumerate() {
            // Spread: each tank wobbles a different amount.
            let wob = if fix.spread { [1.2, 1.9, 1.5][k] } else if three { 1.5 } else { 1. };
            t.set_wobble(wob * s.rich.lush);
            t.set_tone(if fix.dark { tone * 0.78 } else { tone });
            t.set_hf(if fix.soft_hf { Some(2_800.) } else { None }, if fix.soft_hf { 0.06 } else { 0.12 });
            t.clean_in = fix.clean_in;
            t.set_decay(s.decay * if three { [0.546, 0.798, 1.][k] } else { 1. });
            t.a_lf = -(drip + if three { [-0.02, 0.01, -0.01][k] } else { [0., -0.02][k] });
        }
    }
    fn reset(&mut self) {
        for t in self.tanks.iter_mut().chain(self.spread_tanks.iter_mut()) {
            t.reset();
        }
        for b in self.out_hp.iter_mut().chain(self.out_lp.iter_mut()) {
            b.reset();
        }
        for a in self.post.iter_mut().flatten() {
            a.reset();
        }
    }
    #[inline]
    fn run(&mut self, x: f32) -> [f32; 2] {
        let o = if self.three {
            let t = if self.spread { &mut self.spread_tanks } else { &mut self.tanks };
            let s: [f32; 3] = [t[0].run(x), t[1].run(x), t[2].run(x)];
            [s[0] + 0.7 * s[1] + 0.4 * s[2], 0.4 * s[0] + 0.7 * s[1] + s[2]]
        } else {
            [self.tanks[0].run(x), self.tanks[1].run(x)]
        };
        let mut o = [self.out_lp[0].run(self.out_hp[0].run(o[0])), self.out_lp[1].run(self.out_hp[1].run(o[1]))];
        if self.dense && !self.fix.no_post {
            for (c, v) in o.iter_mut().enumerate() {
                for a in &mut self.post[c] {
                    *v = a.run(*v);
                }
            }
        }
        o
    }
}

pub struct Bloom {
    diff: [Allpass; 5],
    hp: Hp,
    tail: Fdn,
    sr: f32,
}

impl Bloom {
    fn new(sr: f32) -> Self {
        let r = sr / REF_SR;
        let stretch = MAX_SWELL / 0.9;
        Self {
            diff: BLOOM_DIFF.map(|d| Allpass::new((d * r * stretch) as usize + 2, (d * r) as usize, 0.72)),
            hp: Hp::new(sr, 180.),
            tail: Fdn::new(sr, 16, 0.04, 0.12, MAX_SIZE),
            sr,
        }
    }
    fn prepare(&mut self, s: &Settings) {
        let r = self.sr / REF_SR * (s.swell / 0.9);
        for (a, d) in self.diff.iter_mut().zip(BLOOM_DIFF) {
            a.set((d * r) as usize, 0.72);
        }
        self.tail.size = s.size;
        self.tail.rich = s.rich;
        self.tail.mod_depth = 18. * self.sr / REF_SR;
        self.tail.prepare(s.decay, s.tone * 0.8, 0.35, 0.);
    }
    fn reset(&mut self) {
        for a in &mut self.diff {
            a.reset();
        }
        self.hp.reset();
        self.tail.reset();
    }
    #[inline]
    fn run(&mut self, x: f32) -> [f32; 2] {
        let mut v = x;
        for a in &mut self.diff {
            v = a.run(v);
        }
        self.tail.run(self.hp.run(v))
    }
}

/// One mode's sound, all of them allocated up front.
pub struct Modes {
    sr: f32,
    room: Room,
    hall: Hall,
    rh_room: Room,
    rh_hall: Hall,
    /// The hall part of Room Hall starts this much after the room.
    rh_gap: Delay,
    rh_gap_len: usize,
    room_late: Delay,
    rh_late: Delay,
    room_late_len: usize,
    spring_a: Springs,
    spring_b: Springs,
    bloom: Bloom,
    moving: Hall,
    early: f32,
    /// Rich "front": early reflections ahead of Hall, Bloom and Moving.
    front: Early,
    front_on: bool,
}

impl Modes {
    pub fn new(sr: f32) -> Self {
        let gap = (0.017 * sr) as usize;
        let late = (0.012 * sr) as usize;
        Self {
            sr,
            room: Room::new(sr),
            hall: Hall::new(sr, MAX_SIZE),
            rh_room: Room::new(sr),
            rh_hall: Hall::new(sr, MAX_SIZE),
            rh_gap: Delay::new(gap + 2),
            rh_gap_len: gap.max(1),
            room_late: Delay::new(late + 2),
            rh_late: Delay::new(late + 2),
            room_late_len: late.max(1),
            spring_a: Springs::a(sr),
            spring_b: Springs::b(sr),
            bloom: Bloom::new(sr),
            // The moving room: 35..100 ms lines that breathe up to ±30 % on top of Size 1.
            moving: {
                let h = Hall::new(sr, 1.);
                Hall { diff: h.diff, more: h.more, tail: Fdn::new(sr, 16, 0.035, 0.1, 1.35), out: h.out, smooth: false }
            },
            early: 0.8,
            front: Early::new(sr, 1.),
            front_on: false,
        }
    }

    pub fn reset(&mut self, m: Mode) {
        match m {
            Mode::Room => {
                self.room.reset();
                self.room_late.reset();
            }
            Mode::Hall => self.hall.reset(),
            Mode::RoomHall => {
                self.rh_room.reset();
                self.rh_hall.reset();
                self.rh_gap.reset();
                self.rh_late.reset();
            }
            Mode::SpringA => self.spring_a.reset(),
            Mode::SpringB => self.spring_b.reset(),
            Mode::Bloom => self.bloom.reset(),
            Mode::Moving => self.moving.reset(),
        }
    }

    pub fn prepare(&mut self, m: Mode, s: &Settings) {
        let sr = self.sr;
        let k = sr / REF_SR;
        self.front_on = s.rich.front;
        self.front.soft = s.polish.soft_early;
        for h in [&mut self.hall, &mut self.rh_hall, &mut self.moving] {
            h.smooth = s.polish.smooth;
        }
        match m {
            Mode::Room => self.room.prepare(s, sr, s.decay),
            Mode::Hall => {
                self.hall.tail.size = s.size;
                self.hall.tail.rich = s.rich;
                self.hall.tail.mod_depth = 30. * s.chorus * k;
                self.hall.tail.prepare(s.decay, s.tone, 0.6, 0.);
            }
            Mode::RoomHall => {
                // The room part rings about a fifth of the hall, as in the ear test.
                self.rh_room.prepare(s, sr, s.decay * 0.215);
                self.rh_hall.tail.size = s.size;
                self.rh_hall.tail.rich = s.rich;
                self.rh_hall.tail.mod_depth = 10. * k;
                // The hall part, a touch darker.
                self.rh_hall.tail.prepare(s.decay, s.tone * 0.92, 0.5, 0.);
                self.early = s.early;
            }
            Mode::SpringA => self.spring_a.prepare(s),
            Mode::SpringB => self.spring_b.prepare(s),
            Mode::Bloom => self.bloom.prepare(s),
            Mode::Moving => {
                self.moving.tail.size = 1.;
                self.moving.tail.rich = s.rich;
                self.moving.tail.breath = s.breath;
                self.moving.tail.mod_depth = 4. * k;
                self.moving.tail.prepare(s.decay, s.tone * 0.92, 0.3, s.rate);
            }
        }
    }

    /// One sample of mode `m`'s tail from the (pre-delayed, mono) input `x`.
    #[inline]
    pub fn run(&mut self, m: Mode, x: f32, drive: f32) -> [f32; 2] {
        let o = match m {
            Mode::Room => {
                let late = self.room_late.tap(self.room_late_len);
                self.room_late.push(x);
                self.room.run(x, late)
            }
            Mode::Hall => self.hall.run(x),
            Mode::RoomHall => {
                let late = self.rh_late.tap(self.room_late_len);
                self.rh_late.push(x);
                let r = self.rh_room.run(x, late);
                let g = self.rh_gap.tap(self.rh_gap_len);
                self.rh_gap.push(x);
                let h = self.rh_hall.run(g);
                // Each part at about the same level first (as the ear test's `norm`), then Early.
                [0.55 * self.early * r[0] + h[0], 0.55 * self.early * r[1] + h[1]]
            }
            Mode::SpringA | Mode::SpringB => {
                // Drive: 0 = as clean as Spring A in the ear test, 1 = hot.
                let g = 1. + 9. * drive * drive;
                let xd = fast_tanh(x * g) / fast_tanh(g);
                if m == Mode::SpringA {
                    self.spring_a.run(xd)
                } else {
                    self.spring_b.run(xd)
                }
            }
            Mode::Bloom => self.bloom.run(x),
            Mode::Moving => self.moving.run(x),
        };
        let o = if self.front_on && matches!(m, Mode::Hall | Mode::Bloom | Mode::Moving) {
            let e = self.front.run(x);
            [o[0] + 0.5 * e[0], o[1] + 0.5 * e[1]]
        } else {
            o
        };
        let w = WET[m.index()];
        [o[0] * w, o[1] * w]
    }

    /// Block-process `inp` (len <= BLK) for mode `m`, using cache-hot line-major FDN & Early
    /// paths for Hall, Bloom, Moving, Room, and RoomHall.
    #[inline]
    pub fn run_block(&mut self, m: Mode, inp: &[f32], drive: f32, out: &mut [[f32; 2]]) {
        let len = inp.len();
        debug_assert!(len <= BLK);
        match m {
            Mode::Hall => self.hall.run_block(inp, out),
            Mode::Moving => self.moving.run_block(inp, out),
            Mode::Bloom => {
                let mut v = [0f32; BLK];
                v[..len].copy_from_slice(inp);
                let vs = &mut v[..len];
                for a in &mut self.bloom.diff {
                    a.run_block(vs);
                }
                for x in vs.iter_mut() {
                    *x = self.bloom.hp.run(*x);
                }
                self.bloom.tail.run_block(vs, out);
            }
            Mode::Room => {
                let mut late = [0f32; BLK];
                for t in 0..len {
                    late[t] = self.room_late.tap(self.room_late_len);
                    self.room_late.push(inp[t]);
                }
                let mut e = [[0f32; 2]; BLK];
                self.room.early.run_block(inp, &mut e[..len]);
                let mut tail_out = [[0f32; 2]; BLK];
                if self.room.smooth {
                    let vs = &mut late[..len];
                    for a in &mut self.room.diff {
                        a.run_block(vs);
                    }
                    self.room.tail16.run_block(vs, &mut tail_out[..len]);
                    for t in 0..len {
                        out[t] = [e[t][0] + 0.6 * tail_out[t][0], e[t][1] + 0.6 * tail_out[t][1]];
                    }
                } else {
                    self.room.tail.run_block(&late[..len], &mut tail_out[..len]);
                    for t in 0..len {
                        out[t] = [e[t][0] + 0.8 * tail_out[t][0], e[t][1] + 0.8 * tail_out[t][1]];
                    }
                }
            }
            Mode::RoomHall => {
                let mut late = [0f32; BLK];
                let mut gap = [0f32; BLK];
                for t in 0..len {
                    late[t] = self.rh_late.tap(self.room_late_len);
                    self.rh_late.push(inp[t]);
                    gap[t] = self.rh_gap.tap(self.rh_gap_len);
                    self.rh_gap.push(inp[t]);
                }
                let mut e = [[0f32; 2]; BLK];
                self.rh_room.early.run_block(inp, &mut e[..len]);
                let mut r_tail = [[0f32; 2]; BLK];
                if self.rh_room.smooth {
                    let vs = &mut late[..len];
                    for a in &mut self.rh_room.diff {
                        a.run_block(vs);
                    }
                    self.rh_room.tail16.run_block(vs, &mut r_tail[..len]);
                } else {
                    self.rh_room.tail.run_block(&late[..len], &mut r_tail[..len]);
                }
                let mut h = [[0f32; 2]; BLK];
                self.rh_hall.run_block(&gap[..len], &mut h[..len]);
                let rm = if self.rh_room.smooth { 0.6 } else { 0.8 };
                let es = 0.55 * self.early;
                for t in 0..len {
                    let r0 = e[t][0] + rm * r_tail[t][0];
                    let r1 = e[t][1] + rm * r_tail[t][1];
                    out[t] = [es * r0 + h[t][0], es * r1 + h[t][1]];
                }
            }
            Mode::SpringA | Mode::SpringB => {
                let g = 1. + 9. * drive * drive;
                let inv_tg = 1. / fast_tanh(g);
                if m == Mode::SpringA {
                    for t in 0..len {
                        let xd = fast_tanh(inp[t] * g) * inv_tg;
                        out[t] = self.spring_a.run(xd);
                    }
                } else {
                    for t in 0..len {
                        let xd = fast_tanh(inp[t] * g) * inv_tg;
                        out[t] = self.spring_b.run(xd);
                    }
                }
            }
        }
        if self.front_on && matches!(m, Mode::Hall | Mode::Bloom | Mode::Moving) {
            let mut e = [[0f32; 2]; BLK];
            self.front.run_block(inp, &mut e[..len]);
            for t in 0..len {
                out[t][0] += 0.5 * e[t][0];
                out[t][1] += 0.5 * e[t][1];
            }
        }
        let w = WET[m.index()];
        for frame in out.iter_mut() {
            frame[0] *= w;
            frame[1] *= w;
        }
    }
}
