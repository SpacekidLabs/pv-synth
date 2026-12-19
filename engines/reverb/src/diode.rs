//! Copied from ODD DIODE (src/diode.rs, a2edc25) for the wet-diode ear test. ODD DIODE's two
//! engines from its 2026-12-16 ear test (~/Documents/distortion-ear-tests):
//!
//! * `Clipper`: an RC low-pass into a pair of diodes to ground, solved per sample (backward
//!   Euler + Newton). Each side of the wave has its own diode: silicon, germanium or LED, so
//!   the top and the bottom clip at different places and with different knees.
//! * `harmonics`: odd Chebyshev harmonics (3rd to 11th) added to a gently squashed copy.
//!
//! Both run oversampled, 4x (Low) or 8x (High): see `Oversampler`.

/// Thermal voltage at room temperature.
const VT: f32 = 0.025_85;
/// The series resistor.
const R: f32 = 2_200.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Silicon,
    Germanium,
    Led,
}

impl Kind {
    /// Saturation current and emission coefficient (1N4148, a germanium point-contact, a red LED).
    pub fn model(self) -> (f32, f32) {
        match self {
            Kind::Silicon => (2.52e-9, 1.752),
            Kind::Germanium => (2.0e-6, 1.3),
            Kind::Led => (1.0e-18, 1.9),
        }
    }

    /// Roughly where it starts to conduct (volts at 1 mA).
    pub fn knee(self) -> f32 {
        let (is, n) = self.model();
        n * VT * (1e-3 / is).ln()
    }
}

/// One side's diode and its own capacitor.
#[derive(Clone, Copy, Debug)]
pub struct Side {
    pub kind: Kind,
    /// Farads.
    pub cap: f32,
}

pub struct Clipper {
    v: f32,
}

impl Default for Clipper {
    fn default() -> Self {
        Self { v: 0. }
    }
}

impl Clipper {
    pub fn reset(&mut self) {
        self.v = 0.;
    }

    /// `vin` in volts, `dt` the (oversampled) sample time. Returns the voltage across the diodes.
    pub fn process(&mut self, vin: f32, up: &Side, down: &Side, dt: f32) -> f32 {
        let (is_p, n_p) = up.kind.model();
        let (is_n, n_n) = down.kind.model();
        let vp = self.v;
        // The capacitor of the side the wave is on.
        let c = if vp >= 0. { up.cap } else { down.cap };
        let rc = R * c;
        let mut v = vp;
        for _ in 0..8 {
            let ep = (v / (n_p * VT)).min(80.).exp();
            let en = (-v / (n_n * VT)).min(80.).exp();
            let i = is_p * (ep - 1.) - is_n * (en - 1.);
            let di = is_p * ep / (n_p * VT) + is_n * en / (n_n * VT);
            let f = (v - vp) - dt * ((vin - v) / rc - i / c);
            let df = 1. + dt * (1. / rc + di / c);
            let step = f / df;
            v -= step;
            if step.abs() < 1e-7 {
                break;
            }
        }
        if !v.is_finite() {
            v = 0.;
        }
        self.v = v;
        v
    }
}

/// Chebyshev polynomial T_k(u), u in -1..1.
pub fn cheby(k: usize, u: f32) -> f32 {
    let (mut a, mut b) = (1., u);
    if k == 0 {
        return a;
    }
    for _ in 1..k {
        let c = 2. * u * b - a;
        a = b;
        b = c;
    }
    b
}

/// The odd harmonics for one sample. `x` about -1..1 (driven), `levels` for 3, 5, 7, 9, 11.
pub fn harmonics(x: f32, levels: &[f32; 5]) -> f32 {
    const SQ: f32 = 1.3;
    let u = ((SQ * x).tanh() / SQ.tanh()).clamp(-1., 1.);
    let mut y = 0.5 * u;
    for (i, l) in levels.iter().enumerate() {
        y += l * cheby(3 + 2 * i, u);
    }
    // Peak about 1 however many harmonics are up (every T_k is 1 at u = 1).
    y / (0.5 + levels.iter().sum::<f32>())
}

/// Oversampling with linear-phase windowed-sinc filters: Low = 4x (65 taps at the high rate),
/// High = 8x (129 taps). Both are 16 * OS + 1 taps long, so up then down adds exactly `LATENCY`
/// samples at the base rate in either quality, and the dry path never has to change.
pub const MAX_OS: usize = 8;
const MAX_TAPS: usize = 16 * MAX_OS + 1;
pub const LATENCY: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Low,
    High,
}

impl Quality {
    pub fn factor(self) -> usize {
        match self {
            Quality::Low => 4,
            Quality::High => 8,
        }
    }
}

pub struct Oversampler {
    os: usize,
    taps: usize,
    h: [f32; MAX_TAPS],
    /// Base-rate input history, newest first, doubled so a slice never wraps.
    hist: [f32; 2 * (MAX_TAPS / 2 + 2)],
    hist_len: usize,
    hist_pos: usize,
    /// High-rate history for the down filter, newest first, doubled.
    down: [f32; 2 * MAX_TAPS],
    down_pos: usize,
}

impl Default for Oversampler {
    fn default() -> Self {
        Self::new(Quality::Low)
    }
}

impl Oversampler {
    pub fn new(q: Quality) -> Self {
        let os = q.factor();
        let taps = 16 * os + 1;
        let mut h = [0f32; MAX_TAPS];
        let fc = 0.45 / os as f64; // cutoff as a fraction of the high rate
        let mid = (taps - 1) as f64 / 2.;
        let mut sum = 0.;
        let tau = std::f64::consts::TAU;
        for (i, v) in h.iter_mut().enumerate().take(taps) {
            let t = i as f64 - mid;
            let sinc = if t == 0. { 2. * fc } else { (tau * fc * t).sin() / (std::f64::consts::PI * t) };
            // Blackman window.
            let n = (taps - 1) as f64;
            let w = 0.42 - 0.5 * (tau * i as f64 / n).cos() + 0.08 * (2. * tau * i as f64 / n).cos();
            *v = (sinc * w) as f32;
            sum += sinc * w;
        }
        for v in h.iter_mut().take(taps) {
            *v = (*v as f64 / sum) as f32;
        }
        let hist_len = taps / os + 1;
        Self { os, taps, h, hist: [0.; 2 * (MAX_TAPS / 2 + 2)], hist_len, hist_pos: 0, down: [0.; 2 * MAX_TAPS], down_pos: 0 }
    }

    pub fn factor(&self) -> usize {
        self.os
    }

    pub fn reset(&mut self) {
        self.hist = [0.; 2 * (MAX_TAPS / 2 + 2)];
        self.down = [0.; 2 * MAX_TAPS];
    }

    /// One base-rate sample in, `factor()` high-rate samples out (the rest of the array is 0).
    ///
    /// The same as stuffing OS - 1 zeros before each sample (times OS) and filtering at the high
    /// rate, but polyphase: only the taps that land on real samples are summed.
    pub fn up(&mut self, x: f32) -> [f32; MAX_OS] {
        let (os, len) = (self.os, self.hist_len);
        self.hist_pos = (self.hist_pos + len - 1) % len;
        self.hist[self.hist_pos] = x * os as f32;
        self.hist[self.hist_pos + len] = x * os as f32;
        let xs = &self.hist[self.hist_pos..self.hist_pos + len]; // xs[q] = x[n - q] * OS
        let mut out = [0.; MAX_OS];
        for (j, o) in out.iter_mut().enumerate().take(os) {
            // The newest sample sits at high-rate phase OS - 1 (so down() lines up whole).
            let (first, skip) = if j == os - 1 { (0, 0) } else { (j + 1, 1) };
            let mut acc = 0.;
            let mut t = first;
            let mut q = skip;
            while t < self.taps {
                acc += self.h[t] * xs[q];
                t += os;
                q += 1;
            }
            *o = acc;
        }
        out
    }

    /// `factor()` high-rate samples in, one base-rate sample out.
    pub fn down(&mut self, x: &[f32; MAX_OS]) -> f32 {
        let taps = self.taps;
        for &v in &x[..self.os] {
            self.down_pos = (self.down_pos + taps - 1) % taps;
            self.down[self.down_pos] = v;
            self.down[self.down_pos + taps] = v;
        }
        let d = &self.down[self.down_pos..self.down_pos + taps];
        self.h[..taps].iter().zip(d).map(|(a, b)| a * b).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knees_are_in_order() {
        assert!(Kind::Germanium.knee() < Kind::Silicon.knee());
        assert!(Kind::Silicon.knee() < Kind::Led.knee());
        assert!((Kind::Silicon.knee() - 0.58).abs() < 0.05);
    }

    #[test]
    fn chebyshev_makes_the_harmonic() {
        // T_k(cos a) = cos(k a)
        for k in [3, 5, 11] {
            let a = 0.37f32;
            assert!((cheby(k, a.cos()) - (k as f32 * a).cos()).abs() < 1e-4);
        }
    }

    #[test]
    fn lopsided_diodes_clip_the_sides_differently() {
        let up = Side { kind: Kind::Germanium, cap: 22e-9 };
        let down = Side { kind: Kind::Led, cap: 22e-9 };
        let mut c = Clipper::default();
        let dt = 1. / 192_000.;
        let (mut hi, mut lo) = (0f32, 0f32);
        for t in 0..19_200 {
            let v = c.process(8. * (std::f32::consts::TAU * 100. * t as f32 * dt).sin(), &up, &down, dt);
            hi = hi.max(v);
            lo = lo.min(v);
        }
        assert!(hi > 0.15 && hi < 0.5, "germanium top {hi}");
        assert!(lo < -1.4 && lo > -2.2, "LED bottom {lo}");
    }

    #[test]
    fn oversampler_passes_a_low_tone_with_its_latency_in_both_qualities() {
        for q in [Quality::Low, Quality::High] {
            let mut o = Oversampler::new(q);
            let mut out = Vec::new();
            let input: Vec<f32> = (0..2000).map(|t| (std::f32::consts::TAU * 1000. * t as f32 / 48_000.).sin()).collect();
            for &x in &input {
                let hi = o.up(x);
                out.push(o.down(&hi));
            }
            for t in 500..1500 {
                assert!((out[t] - input[t - LATENCY]).abs() < 0.01, "{q:?} at {t}: {} vs {}", out[t], input[t - LATENCY]);
            }
        }
    }

    #[test]
    fn polyphase_up_matches_zero_stuffing() {
        for q in [Quality::Low, Quality::High] {
            let mut o = Oversampler::new(q);
            let (os, taps) = (o.os, o.taps);
            let h = o.h;
            let input: Vec<f32> = (0..300).map(|t| ((t * 7919) % 97) as f32 / 48. - 1.).collect();
            let mut stuffed = Vec::new();
            for &x in &input {
                for j in 0..os {
                    stuffed.push(if j == os - 1 { x * os as f32 } else { 0. });
                }
            }
            for (n, &x) in input.iter().enumerate() {
                let got = o.up(x);
                for j in 0..os {
                    let k = n * os + j;
                    let want: f32 = (0..taps).filter(|&t| t <= k).map(|t| h[t] * stuffed[k - t]).sum();
                    assert!((got[j] - want).abs() < 1e-4, "{q:?} n {n} j {j}: {} vs {want}", got[j]);
                }
            }
        }
    }
}
