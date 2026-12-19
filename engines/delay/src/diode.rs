//! ODD DIODE's diode circuit (from ~/Documents/odd-diode/src/diode.rs, the same author), cut down
//! to what DELAY needs: an RC low-pass into a pair of diodes to ground, solved per sample
//! (backward Euler + Newton), one diode per side of the wave, 4x oversampled.
//!
//! `Stage` puts it in a delay loop (ear-test round 5: BBD, Dub and Reverse starred it there).
//! It is calibrated so a quiet repeat passes at the same level: only loud repeats are clipped,
//! so the loop keeps its feedback and the grit builds pass after pass.

/// Thermal voltage at room temperature.
const VT: f32 = 0.025_85;
/// The series resistor.
const R: f32 = 2_200.;
/// Each side's capacitor. ODD DIODE's 22 nF is a ~3.3 kHz low-pass, which would stack up on
/// every pass of a loop; 4.7 nF sits near 15 kHz.
const CAP: f32 = 4.7e-9;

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

/// Which diode clips the top of the wave and which the bottom, and how hard the starred sound
/// drives them (Diode at 50%).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pair {
    pub up: Kind,
    pub down: Kind,
    pub drive: f32,
}

/// BBD: soft germanium on both sides (round 5, 55).
pub const SOFT: Pair = Pair { up: Kind::Germanium, down: Kind::Germanium, drive: 1.6 };
/// Dub and Reverse: ODD DIODE's lopsided germanium / LED (round 5, 56 and 57).
pub const LOPSIDED: Pair = Pair { up: Kind::Germanium, down: Kind::Led, drive: 5. };

#[derive(Default)]
struct Clipper {
    v: f32,
}

impl Clipper {
    /// `vin` in volts, `dt` the (oversampled) sample time. Returns the voltage across the diodes.
    fn process(&mut self, vin: f32, p: &Pair, dt: f32) -> f32 {
        let (is_p, n_p) = p.up.model();
        let (is_n, n_n) = p.down.model();
        let vp = self.v;
        let rc = R * CAP;
        let mut v = vp;
        for _ in 0..8 {
            let ep = (v / (n_p * VT)).min(80.).exp();
            let en = (-v / (n_n * VT)).min(80.).exp();
            let i = is_p * (ep - 1.) - is_n * (en - 1.);
            let di = is_p * ep / (n_p * VT) + is_n * en / (n_n * VT);
            let f = (v - vp) - dt * ((vin - v) / rc - i / CAP);
            let df = 1. + dt * (1. / rc + di / CAP);
            let step = f / df;
            v -= step;
            if step.abs() < 1e-7 {
                break;
            }
        }
        // No denormals once the repeats have gone.
        if !v.is_finite() || v.abs() < 1e-20 {
            v = 0.;
        }
        self.v = v;
        v
    }
}

pub const OS: usize = 4;
const TAPS: usize = 16 * OS + 1;
/// Up then down adds exactly this many samples.
pub const LATENCY: usize = 16;

/// 4x up and down with a linear-phase windowed sinc (65 taps at the high rate), polyphase.
struct Oversampler {
    h: [f32; TAPS],
    hist: [f32; 2 * (TAPS / OS + 1)],
    hist_pos: usize,
    down: [f32; 2 * TAPS],
    down_pos: usize,
}

impl Oversampler {
    fn new() -> Self {
        let mut h = [0f32; TAPS];
        let fc = 0.45 / OS as f64;
        let mid = (TAPS - 1) as f64 / 2.;
        let tau = std::f64::consts::TAU;
        let mut sum = 0.;
        for (i, v) in h.iter_mut().enumerate() {
            let t = i as f64 - mid;
            let sinc = if t == 0. { 2. * fc } else { (tau * fc * t).sin() / (std::f64::consts::PI * t) };
            let n = (TAPS - 1) as f64;
            let w = 0.42 - 0.5 * (tau * i as f64 / n).cos() + 0.08 * (2. * tau * i as f64 / n).cos();
            *v = (sinc * w) as f32;
            sum += sinc * w;
        }
        for v in h.iter_mut() {
            *v = (*v as f64 / sum) as f32;
        }
        Self { h, hist: [0.; 2 * (TAPS / OS + 1)], hist_pos: 0, down: [0.; 2 * TAPS], down_pos: 0 }
    }

    fn reset(&mut self) {
        self.hist = [0.; 2 * (TAPS / OS + 1)];
        self.down = [0.; 2 * TAPS];
    }

    fn up(&mut self, x: f32) -> [f32; OS] {
        let len = TAPS / OS + 1;
        self.hist_pos = (self.hist_pos + len - 1) % len;
        self.hist[self.hist_pos] = x * OS as f32;
        self.hist[self.hist_pos + len] = x * OS as f32;
        let xs = &self.hist[self.hist_pos..self.hist_pos + len];
        let mut out = [0.; OS];
        for (j, o) in out.iter_mut().enumerate() {
            let (mut t, mut q) = if j == OS - 1 { (0, 0) } else { (j + 1, 1) };
            let mut acc = 0.;
            while t < TAPS {
                acc += self.h[t] * xs[q];
                t += OS;
                q += 1;
            }
            *o = acc;
        }
        out
    }

    fn down(&mut self, x: &[f32; OS]) -> f32 {
        for &v in x {
            self.down_pos = (self.down_pos + TAPS - 1) % TAPS;
            self.down[self.down_pos] = v;
            self.down[self.down_pos + TAPS] = v;
        }
        let d = &self.down[self.down_pos..self.down_pos + TAPS];
        self.h.iter().zip(d).map(|(a, b)| a * b).sum()
    }
}

/// Make-up gain at Diode = k / STEPS, so a quiet repeat passes at unity.
const STEPS: usize = 8;

/// For one pair at one sample rate: the make-up gains (worked out once, off the audio thread).
#[derive(Clone, Copy, Debug)]
pub struct Calibration {
    pub pair: Pair,
    gain: [f32; STEPS + 1],
}

impl Calibration {
    pub fn new(pair: Pair, sr: f32) -> Self {
        let mut gain = [1f32; STEPS + 1];
        for (k, g) in gain.iter_mut().enumerate().skip(1) {
            let drive = drive_for(pair, k as f32 / STEPS as f32);
            let mut s = Stage::new();
            let n = (sr * 0.08) as usize;
            let (mut a, mut b) = (0f32, 0f32);
            for t in 0..n + LATENCY {
                let x = 0.0316 * (std::f32::consts::TAU * 1_000. * t as f32 / sr).sin();
                let y = s.raw(x, &pair, drive, 1. / (sr * OS as f32));
                if t >= n / 2 + LATENCY {
                    let xi = 0.0316 * (std::f32::consts::TAU * 1_000. * (t - LATENCY) as f32 / sr).sin();
                    a += xi * xi;
                    b += y * y;
                }
            }
            *g = (a / b.max(1e-20)).sqrt();
        }
        gain[0] = gain[1];
        Self { pair, gain }
    }

    fn make_up(&self, amount: f32) -> f32 {
        let p = amount.clamp(0., 1.) * STEPS as f32;
        let i = (p as usize).min(STEPS - 1);
        let f = p - i as f32;
        self.gain[i] + (self.gain[i + 1] - self.gain[i]) * f
    }
}

/// Both pairs' calibrations for a sample rate, worked out once and kept (the window builds a
/// fresh engine for its picture whenever a control moves). Never called on the audio thread.
pub fn calibrations(sr: f32) -> (Calibration, Calibration) {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<Vec<(u32, Calibration, Calibration)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let mut list = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, a, b)) = list.iter().find(|e| e.0 == sr.to_bits()) {
        return (a, b);
    }
    let (a, b) = (Calibration::new(SOFT, sr), Calibration::new(LOPSIDED, sr));
    list.push((sr.to_bits(), a, b));
    (a, b)
}

/// Diode 0..1 to the drive into the circuit: 50% is the starred sound, 100% twice as hard.
fn drive_for(p: Pair, amount: f32) -> f32 {
    (p.drive * 2. * amount).max(0.05)
}

/// One channel's diode stage in a loop. Always LATENCY samples late (the clean path too), so the
/// loop reads that much earlier and the repeats stay on time whatever the Diode setting.
pub struct Stage {
    os: Oversampler,
    clip: Clipper,
    dc_x: f32,
    dc_y: f32,
    late: [f32; LATENCY],
    pos: usize,
}

impl Stage {
    pub fn new() -> Self {
        Self { os: Oversampler::new(), clip: Clipper::default(), dc_x: 0., dc_y: 0., late: [0.; LATENCY], pos: 0 }
    }

    pub fn reset(&mut self) {
        self.os.reset();
        self.clip = Clipper::default();
        self.dc_x = 0.;
        self.dc_y = 0.;
        self.late = [0.; LATENCY];
    }

    /// The circuit alone, scaled by the two knees (no make-up, no DC block).
    fn raw(&mut self, x: f32, p: &Pair, drive: f32, dt: f32) -> f32 {
        let norm = 1. / (p.up.knee() + p.down.knee());
        let hi = self.os.up(x);
        let mut out = [0.; OS];
        for (o, &v) in out.iter_mut().zip(hi.iter()) {
            *o = self.clip.process(v * drive * 0.5, p, dt) * norm;
        }
        self.os.down(&out)
    }

    /// `amount` = the Diode control, 0..1. At 0 it is the clean repeat, LATENCY samples late.
    pub fn run(&mut self, x: f32, cal: &Calibration, amount: f32, sr: f32, dc_r: f32) -> f32 {
        let clean = self.late[self.pos];
        self.late[self.pos] = x;
        self.pos = (self.pos + 1) % LATENCY;
        if amount <= 0. {
            // Off: the clean repeat only. The circuit's state is let go so it starts fresh.
            if self.clip.v != 0. || self.dc_y != 0. {
                self.os.reset();
                self.clip = Clipper::default();
                self.dc_x = 0.;
                self.dc_y = 0.;
            }
            return clean;
        }
        let w = self.raw(x, &cal.pair, drive_for(cal.pair, amount), 1. / (sr * OS as f32)) * cal.make_up(amount);
        // DC block (the lopsided pair leaves some).
        let b = w - self.dc_x + dc_r * self.dc_y;
        self.dc_x = w;
        self.dc_y = if b.abs() < 1e-20 { 0. } else { b };
        // Fade in over the first tenth of the knob, where the diodes are still clean anyway.
        let m = (amount * 10.).clamp(0., 1.);
        clean + (b - clean) * m
    }
}

impl Default for Stage {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_repeats_pass_at_unity_and_on_time() {
        let sr = 48_000.;
        let cal = Calibration::new(LOPSIDED, sr);
        let dc_r = 1. - std::f32::consts::TAU * 10. / sr;
        for amount in [0., 0.5, 1.] {
            let mut s = Stage::new();
            let x: Vec<f32> = (0..9_600).map(|t| 0.02 * (std::f32::consts::TAU * 700. * t as f32 / sr).sin()).collect();
            let y: Vec<f32> = x.iter().map(|&v| s.run(v, &cal, amount, sr, dc_r)).collect();
            let err: f32 = (4_800..9_600).map(|t| (y[t] - x[t - LATENCY]).powi(2)).sum::<f32>() / 4_800.;
            let pow: f32 = (4_800..9_600).map(|t| x[t].powi(2)).sum::<f32>() / 4_800.;
            assert!(err < 0.05 * pow, "amount {amount}: error {err} of {pow}");
        }
    }

    #[test]
    fn loud_repeats_are_clipped_lopsided() {
        let sr = 48_000.;
        let cal = Calibration::new(LOPSIDED, sr);
        let dc_r = 1.;
        let mut s = Stage::new();
        let (mut hi, mut lo) = (0f32, 0f32);
        for t in 0..9_600 {
            let y = s.run(0.8 * (std::f32::consts::TAU * 200. * t as f32 / sr).sin(), &cal, 0.5, sr, dc_r);
            if t > 4_800 {
                hi = hi.max(y);
                lo = lo.min(y);
            }
        }
        assert!(hi < 0.75 && (hi + lo).abs() > 0.05, "hi {hi} lo {lo}");
    }
}
