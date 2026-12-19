//! Drive: a basic ODD DIODE on the reverb's tail only. ODD DIODE's diode pair (its own diode on
//! each side of the wave) and odd harmonics, 4x oversampled, a DC block, then an automatic level
//! match (slow, like the ear test's) so the tail stays about as loud as the clean one. The dry
//! sound never goes through it. At Drive 0 the circuit doesn't run; the clean tail is only delayed
//! by the oversampling latency, so turning Drive up from 0 never jumps.
//! Two modes, from ear test round 6: SI·SI (silicon both sides) and GE·LED (germanium up, LED
//! down, a bigger cap: darker).

use crate::diode::{harmonics, Clipper, Kind, Oversampler, Quality, Side, LATENCY, MAX_OS};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiodeSettings {
    pub on: bool,
    pub up: Kind,
    pub down: Kind,
    /// Farads, both sides.
    pub cap: f32,
    /// Gain into the diodes.
    pub drive: f32,
    /// Odd harmonics 3rd..11th, 0..1, and the gain into them.
    pub levels: [f32; 5],
    pub h_drive: f32,
    /// 0 = all diode, 1 = all harmonics.
    pub blend: f32,
    /// 0..1: clean tail against the driven one (the bottom of the Drive knob fades it in).
    pub amount: f32,
    /// Match the driven tail's level to the clean one, slowly.
    pub level_match: bool,
    /// Polish: lows under 150 Hz skip the diodes (no farting), and a gentle top cut after them
    /// (no fizz).
    pub polish: bool,
}

/// The two diode modes the Drive knob can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiodeMode {
    /// Silicon both sides: even, firm.
    SiSi,
    /// Germanium up, LED down, 68 nF: lopsided and darker.
    GeLed,
}

impl DiodeSettings {
    /// Drive 0..1 on the knob, in one of the two modes.
    pub fn knob(drive: f32, mode: DiodeMode) -> Self {
        let drive = drive.clamp(0., 1.);
        let (up, down, cap) = match mode {
            DiodeMode::SiSi => (Kind::Silicon, Kind::Silicon, 22e-9),
            DiodeMode::GeLed => (Kind::Germanium, Kind::Led, 68e-9),
        };
        Self {
            on: drive > 0.,
            up,
            down,
            cap,
            // 0..50 dB into the diodes; the starred ear-test settings sit at about 60-70 %.
            drive: 10f32.powf(50. * drive / 20.),
            amount: (drive / 0.08).min(1.),
            // Ear test round 7: clean lows, less fizz.
            polish: true,
            ..Self::default()
        }
    }
}

impl Default for DiodeSettings {
    fn default() -> Self {
        Self { on: false, up: Kind::Germanium, down: Kind::Led, cap: 22e-9, drive: 1., levels: [0.8, 0.7, 0.6, 0.45, 0.35], h_drive: 4., blend: 0., amount: 1., level_match: true, polish: false }
    }
}

struct Chan {
    /// Polish: the lows split off before the diodes, and the top cut after.
    split: crate::dsp::Biquad,
    lows: crate::dsp::Biquad,
    fizz: crate::dsp::Biquad,
    os: Oversampler,
    clip: Clipper,
    dc_x: f32,
    dc_y: f32,
    /// The clean tail, late by the oversampling latency.
    late: [f32; LATENCY],
}

pub struct WetDiode {
    sr: f32,
    ch: [Chan; 2],
    dc_r: f32,
    pos: usize,
    /// Slow power of the clean and the driven tail, and the gain that matches them.
    env_clean: f32,
    env_driven: f32,
    gain: f32,
    env_a: f32,
    gain_a: f32,
    running: bool,
}

impl WetDiode {
    pub fn new(sr: f32) -> Self {
        use crate::dsp::{Biquad, Kind};
        let chan = || Chan {
            // Q 0.5 pair: low pass minus high pass sums back to an allpass (no hole at 150 Hz).
            split: Biquad::new(Kind::Hp, sr, 150., 0.5, 0.),
            lows: Biquad::new(Kind::Lp, sr, 150., 0.5, 0.),
            fizz: Biquad::new(Kind::Lp, sr, 5_000., 0.6, 0.),
            os: Oversampler::new(Quality::Low), clip: Clipper::default(), dc_x: 0., dc_y: 0., late: [0.; LATENCY] };
        Self {
            sr,
            ch: [chan(), chan()],
            dc_r: 1. - std::f32::consts::TAU * 10. / sr,
            pos: 0,
            env_clean: 0.,
            env_driven: 0.,
            gain: 1.,
            env_a: 1. - (-1. / (0.3 * sr)).exp(),
            gain_a: 1. - (-1. / (0.05 * sr)).exp(),
            running: false,
        }
    }

    pub fn reset(&mut self) {
        for c in &mut self.ch {
            c.late = [0.; LATENCY];
        }
        self.stop();
    }

    /// The circuit's own state (not the clean delay).
    fn stop(&mut self) {
        for c in &mut self.ch {
            c.os.reset();
            c.clip.reset();
            c.split.reset();
            c.lows.reset();
            c.fizz.reset();
            c.dc_x = 0.;
            c.dc_y = 0.;
        }
        self.env_clean = 0.;
        self.env_driven = 0.;
        self.gain = 1.;
        self.running = false;
    }

    /// The tail with Drive applied (always late by `LATENCY`).
    #[inline]
    pub fn process(&mut self, x: [f32; 2], d: &DiodeSettings) -> [f32; 2] {
        let mut clean = [0.; 2];
        for (i, ch) in self.ch.iter_mut().enumerate() {
            clean[i] = ch.late[self.pos];
            ch.late[self.pos] = x[i];
        }
        self.pos = (self.pos + 1) & (LATENCY - 1);
        if !d.on {
            if self.running {
                self.stop();
            }
            return clean;
        }
        self.running = true;
        let y = self.drive(x, clean, d);
        let g = if d.level_match {
            let pc = 0.5 * (clean[0] * clean[0] + clean[1] * clean[1]);
            let pd = 0.5 * (y[0] * y[0] + y[1] * y[1]);
            self.env_clean += self.env_a * (pc - self.env_clean);
            self.env_driven += self.env_a * (pd - self.env_driven);
            // Only follow while there's a tail to measure; hold the gain through silence.
            if self.env_clean > 1e-10 && self.env_driven > 1e-12 {
                let want = (self.env_clean / self.env_driven).sqrt().clamp(0.125, 8.);
                self.gain += self.gain_a * (want - self.gain);
            }
            self.gain
        } else {
            1.
        };
        let a = d.amount;
        [clean[0] * (1. - a) + y[0] * g * a, clean[1] * (1. - a) + y[1] * g * a]
    }

    /// The circuit alone: diodes and harmonics, down again, DC blocked.
    #[inline]
    fn drive(&mut self, x: [f32; 2], clean: [f32; 2], d: &DiodeSettings) -> [f32; 2] {
        let up = Side { kind: d.up, cap: d.cap };
        let down = Side { kind: d.down, cap: d.cap };
        let os = self.ch[0].os.factor();
        let dt = 1. / (self.sr * os as f32);
        // Below the knees the circuit passes the volts through (gain drive/2); once a typical tail
        // (about 0.1) is pushed past the knees, the output sits near the knees instead. Undo
        // whichever is smaller; the slow level match does the rest.
        let knee = 0.5 * (d.up.knee() + d.down.knee());
        let back = 1. / (d.drive * 0.5).min(knee / 0.1).max(1e-3);
        let h_back = 1. / d.h_drive.max(1e-3).sqrt();
        let mut y = [0.; 2];
        for (i, ch) in self.ch.iter_mut().enumerate() {
            let into = if d.polish { ch.split.run(x[i]) } else { x[i] };
            let hi = ch.os.up(into);
            let mut out = [0.; MAX_OS];
            for (o, &s) in out.iter_mut().zip(hi.iter()).take(os) {
                let dd = if d.blend < 1. { ch.clip.process(s * d.drive * 0.5, &up, &down, dt) * back } else { 0. };
                let h = if d.blend > 0. { harmonics(s * d.h_drive, &d.levels) * h_back } else { 0. };
                *o = dd * (1. - d.blend) + h * d.blend;
            }
            let w = ch.os.down(&out);
            let b = w - ch.dc_x + self.dc_r * ch.dc_y;
            ch.dc_x = w;
            ch.dc_y = if b.abs() < 1e-20 { 0. } else { b };
            y[i] = if d.polish {
                // The lows come from the clean tail, already as late as the diode path.
                ch.lows.run(clean[i]) - ch.fizz.run(b)
            } else {
                b
            };
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail(t: usize) -> [f32; 2] {
        // A decaying noisy tail, about reverb-loud.
        let x = ((t as f32 * 0.37).sin() * 0.6 + (t as f32 * 1.91).sin() * 0.4) * 0.2 * (-(t as f32) / 30_000.).exp();
        [x, -x]
    }

    #[test]
    fn drive_zero_is_the_clean_tail_late_by_the_latency() {
        let mut w = WetDiode::new(48_000.);
        let d = DiodeSettings::knob(0., DiodeMode::SiSi);
        let out: Vec<[f32; 2]> = (0..2_000).map(|t| w.process(tail(t), &d)).collect();
        for t in LATENCY..2_000 {
            assert_eq!(out[t], tail(t - LATENCY));
        }
    }

    #[test]
    fn driven_tails_stay_about_as_loud_and_finite() {
        for mode in [DiodeMode::SiSi, DiodeMode::GeLed] {
            for drive in [0.05, 0.3, 0.64, 1.] {
                let mut w = WetDiode::new(48_000.);
                let d = DiodeSettings::knob(drive, mode);
                let out: Vec<[f32; 2]> = (0..48_000).map(|t| w.process(tail(t), &d)).collect();
                assert!(out.iter().all(|f| f[0].is_finite() && f[1].is_finite()));
                let rms = |a: usize, b: usize, f: &dyn Fn(usize) -> f32| ((a..b).map(|t| f(t).powi(2)).sum::<f32>() / (b - a) as f32).sqrt();
                let clean = rms(12_000, 24_000, &|t| tail(t)[0]);
                let got = rms(12_000 + LATENCY, 24_000 + LATENCY, &|t| out[t][0]);
                let ratio = got / clean;
                assert!(ratio > 0.6 && ratio < 1.6, "{mode:?} {drive}: {ratio}");
            }
        }
    }
}
