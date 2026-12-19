//! A compressor for the reverb's tail only (ear test round 8: which style, if any).
//! Stereo-linked, soft knee, gain smoothed in dB. Styles: plain (peak or RMS detector),
//! opto-like release (slower the harder it works), parallel blend, and an optional gate after it
//! (the 80s gated tail).

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompSettings {
    pub on: bool,
    /// dBFS.
    pub threshold: f32,
    pub ratio: f32,
    /// Seconds.
    pub attack: f32,
    pub release: f32,
    /// Detector: RMS over ~10 ms (smooth) or peak (grabby).
    pub rms: bool,
    /// Release grows with the gain reduction, like an opto cell.
    pub opto: bool,
    /// 1 = all compressed; below, the clean tail is blended back (New York style).
    pub amount: f32,
    /// Gate after the compressor: closes once the tail has fallen this far (dB) under its last
    /// peak and stayed there for the hold (seconds). None = no gate.
    pub gate: Option<(f32, f32)>,
    /// Gain after it all, dB (auto make-up for the knob).
    pub makeup: f32,
}

/// The two styles starred in ear test round 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompStyle {
    /// Smooth 3:1 on the tail's body; lets go slower the harder it works.
    Opto,
    /// A fast 6:1 squash blended 50/50 with the clean tail.
    NewYork,
}

/// The tail level the make-up is worked out for (a 100 % wet tail of a mix-level source).
const TYPICAL: f32 = -21.;
/// How far down N.Y.'s fully squashed tail sits, dB (measured on the round 8 clip).
const NY_SQUASHED: f32 = -13.5;

impl CompSettings {
    /// The Comp knob, 0..1 (0 = off). Round 8's starred settings sit at 50 %.
    pub fn knob(k: f32, style: CompStyle) -> Self {
        let k = k.clamp(0., 1.);
        let base = Self { on: k > 0., ..Self::default() };
        let mut s = match style {
            // The knob lowers the threshold.
            CompStyle::Opto => Self { rms: true, opto: true, ratio: 3., attack: 0.01, release: 0.08, threshold: -14. - 30. * k, ..base },
            // The knob blends the squashed tail in (100 % = all squashed).
            CompStyle::NewYork => Self { rms: false, ratio: 6., attack: 0.001, release: 0.12, amount: k, threshold: -31., ..base },
        };
        // Put back about what it takes off a typical tail.
        s.makeup = match style {
            CompStyle::Opto => {
                let over = TYPICAL - s.threshold;
                if over > 0. { over * (1. - 1. / s.ratio) } else { 0. }
            }
            // What the blend loses: the squashed tail sits about NY_SQUASHED dB down.
            CompStyle::NewYork => -20. * (1. - k + k * 10f32.powf(NY_SQUASHED / 20.)).log10(),
        };
        s
    }
}

impl Default for CompSettings {
    fn default() -> Self {
        Self { on: false, threshold: -30., ratio: 2., attack: 0.03, release: 0.3, rms: true, opto: false, amount: 1., gate: None, makeup: 0. }
    }
}

pub struct Comp {
    sr: f32,
    rms: f32,
    rms_a: f32,
    /// Gain reduction now, dB (≥ 0).
    gr: f32,
    gate: f32,
    hold: f32,
    /// The last peak, dB, falling slowly.
    peak: f32,
}

const KNEE: f32 = 6.;

impl Comp {
    pub fn new(sr: f32) -> Self {
        Self { sr, rms: 0., rms_a: 1. - (-1. / (0.01 * sr)).exp(), gr: 0., gate: 1., hold: 0., peak: -120. }
    }

    pub fn reset(&mut self) {
        self.rms = 0.;
        self.gr = 0.;
        self.gate = 1.;
        self.hold = 0.;
        self.peak = -120.;
    }

    fn coef(&self, t: f32) -> f32 {
        1. - (-1. / (t.max(1e-4) * self.sr)).exp()
    }

    /// How much gain reduction the compressor is applying, dB.
    pub fn reduction(&self) -> f32 {
        self.gr
    }

    #[inline]
    pub fn process(&mut self, x: [f32; 2], c: &CompSettings) -> [f32; 2] {
        if !c.on {
            return x;
        }
        let level = if c.rms {
            let p = 0.5 * (x[0] * x[0] + x[1] * x[1]);
            self.rms += self.rms_a * (p - self.rms);
            self.rms.max(1e-20).sqrt()
        } else {
            x[0].abs().max(x[1].abs())
        };
        let db = 20. * level.max(1e-9).log10();
        let over = db - c.threshold;
        let slope = 1. - 1. / c.ratio.max(1.);
        let want = if over <= -KNEE / 2. {
            0.
        } else if over >= KNEE / 2. {
            over * slope
        } else {
            slope * (over + KNEE / 2.).powi(2) / (2. * KNEE)
        };
        let rel = if c.opto { c.release * (1. + 0.25 * self.gr) } else { c.release };
        let a = if want > self.gr { self.coef(c.attack) } else { self.coef(rel) };
        self.gr += a * (want - self.gr);
        let g = 10f32.powf(-self.gr / 20.);
        let mut y = [x[0] * g, x[1] * g];
        if let Some((below, hold)) = c.gate {
            // The peak falls 6 dB a second, so each new hit sets it again.
            self.peak = (self.peak - 6. / self.sr).max(db);
            let open = db > self.peak - below && db > -80.;
            if open {
                self.hold = hold;
            } else {
                self.hold -= 1. / self.sr;
            }
            let target = if self.hold > 0. { 1. } else { 0. };
            let ga = if target > self.gate { self.coef(0.002) } else { self.coef(0.04) };
            self.gate += ga * (target - self.gate);
            y = [y[0] * self.gate, y[1] * self.gate];
        }
        if c.amount < 1. {
            // Blend the clean tail back.
            let a = c.amount;
            y = [x[0] * (1. - a) + y[0] * a, x[1] * (1. - a) + y[1] * a];
        }
        if c.makeup != 0. {
            let m = 10f32.powf(c.makeup / 20.);
            y = [y[0] * m, y[1] * m];
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_comes_down_quiet_passes_and_it_lets_go() {
        let mut c = Comp::new(48_000.);
        let s = CompSettings { on: true, threshold: -20., ratio: 4., attack: 0.005, release: 0.1, ..CompSettings::default() };
        for _ in 0..48_000 {
            c.process([0.5, 0.5], &s);
        }
        assert!(c.reduction() > 8., "{}", c.reduction());
        for _ in 0..48_000 {
            c.process([0.01, 0.01], &s);
        }
        assert!(c.reduction() < 0.1, "{}", c.reduction());
        let y = c.process([0.01, 0.01], &s);
        assert!((y[0] - 0.01).abs() < 1e-3);
    }
}
