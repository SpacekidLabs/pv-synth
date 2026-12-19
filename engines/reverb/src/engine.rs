//! The effect around the modes: the input summed to mono, Pre-delay, the chosen mode's tail
//! (a 40 ms crossfade when the mode changes, the new mode starting from silence), then Mix.

use crate::comp::{Comp, CompSettings};
use crate::dsp::{Biquad, Kind};
use crate::reverb::{Delay, Mode, Modes, Settings, BLK};
use crate::wet::{DiodeSettings, WetDiode};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    pub mode: Mode,
    pub s: Settings,
    /// Seconds.
    pub predelay: f32,
    /// 0..1
    pub mix: f32,
    /// A compressor on the tail only (ear test; off in the plugin).
    pub comp: CompSettings,
    /// Drive: a basic ODD DIODE on the tail only.
    pub diode: DiodeSettings,
}

/// Longest Pre-delay, seconds.
pub const MAX_PREDELAY: f32 = 0.25;
const FADE: f32 = 0.04;

pub struct Engine {
    sr: f32,
    modes: Modes,
    pre: Delay,
    pre_len: f32,
    now: Mode,
    /// The mode fading out, and how far the fade is (1 → 0).
    old: Option<Mode>,
    fade: f32,
    fade_step: f32,
    started: bool,
    diode: WetDiode,
    comp: Comp,
    /// Polish eq: low cut and box dip per side.
    eq: [[Biquad; 2]; 2],
    /// Polish duck: the input's level, and how fast it follows.
    duck_env: f32,
    duck_att: f32,
    duck_rel: f32,
}

impl Engine {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sr: sample_rate,
            modes: Modes::new(sample_rate),
            pre: Delay::new((MAX_PREDELAY * sample_rate) as usize + 4),
            pre_len: 1.,
            now: Mode::Hall,
            old: None,
            fade: 0.,
            fade_step: 1. / (FADE * sample_rate),
            started: false,
            diode: WetDiode::new(sample_rate),
            comp: Comp::new(sample_rate),
            eq: std::array::from_fn(|_| [Biquad::new(Kind::Hp, sample_rate, 90., 0.6, 0.), Biquad::new(Kind::Peak, sample_rate, 350., 0.8, -2.5)]),
            duck_env: 0.,
            duck_att: crate::dsp::coef(sample_rate, 0.008),
            duck_rel: crate::dsp::coef(sample_rate, 0.35),
        }
    }

    pub fn reset(&mut self) {
        for m in Mode::ALL {
            self.modes.reset(m);
        }
        self.pre.reset();
        self.diode.reset();
        self.comp.reset();
        for b in self.eq.iter_mut().flatten() {
            b.reset();
        }
        self.duck_env = 0.;
        self.old = None;
    }

    /// Call every 32 samples or so (not per sample: it works out gains with `powf`).
    pub fn prepare(&mut self, c: &Controls) {
        if !self.started || c.mode != self.now {
            if self.started {
                self.old = Some(self.now);
                self.fade = 1.;
            }
            self.modes.reset(c.mode);
            self.now = c.mode;
            self.started = true;
        }
        self.modes.prepare(self.now, &c.s);
        if let Some(o) = self.old {
            self.modes.prepare(o, &c.s);
        }
        self.pre_len = (c.predelay.clamp(0., MAX_PREDELAY) * self.sr).max(1.);
    }

    #[inline]
    pub fn process(&mut self, x: [f32; 2], channels: usize, c: &Controls) -> [f32; 2] {
        let mono = if channels > 1 { 0.5 * (x[0] + x[1]) } else { x[0] };
        self.pre.push(mono);
        let d = self.pre.frac(self.pre_len);
        let mut wet = self.modes.run(self.now, d, c.s.drive);
        if let Some(o) = self.old {
            let w = self.modes.run(o, d, c.s.drive);
            let (a, b) = (self.fade, 1. - self.fade);
            wet = [w[0] * a + wet[0] * b, w[1] * a + wet[1] * b];
            self.fade -= self.fade_step;
            if self.fade <= 0. {
                self.old = None;
            }
        }
        let p = c.s.polish;
        if p.eq {
            for (k, w) in wet.iter_mut().enumerate() {
                for b in &mut self.eq[k] {
                    *w = b.run(*w);
                }
            }
        }
        if c.comp.on {
            wet = self.comp.process(wet, &c.comp);
        }
        if p.duck {
            // Up to about 6 dB under loud playing; full again ~0.3 s after it stops.
            let lvl = if channels > 1 { 0.5 * (x[0].abs() + x[1].abs()) } else { x[0].abs() };
            let a = if lvl > self.duck_env { self.duck_att } else { self.duck_rel };
            self.duck_env += a * (lvl - self.duck_env);
            let g = 1. / (1. + 4. * self.duck_env);
            wet = [wet[0] * g, wet[1] * g];
        }
        // Drive (off at 0: then only the clean tail's 16-sample latency).
        wet = self.diode.process(wet, &c.diode);
        let dry = if channels > 1 { x } else { [x[0], x[0]] };
        let out = [dry[0] * (1. - c.mix) + wet[0] * c.mix, dry[1] * (1. - c.mix) + wet[1] * c.mix];
        if channels > 1 {
            out
        } else {
            [0.5 * (out[0] + out[1]), 0.]
        }
    }

    /// Block-process stereo frames in chunks of up to `BLK` (32) samples, using cache-hot
    /// line-major FDN / Early / Allpass streaming.
    pub fn process_block(&mut self, buf: &mut [[f32; 2]], c: &Controls) {
        let p = c.s.polish;
        let mix = c.mix;
        let one_minus_mix = 1. - mix;
        let drive = c.s.drive;
        let pre_len = self.pre_len;
        for chunk in buf.chunks_mut(BLK) {
            let len = chunk.len();
            let mut d_buf = [0f32; BLK];
            for t in 0..len {
                let mono = 0.5 * (chunk[t][0] + chunk[t][1]);
                self.pre.push(mono);
                d_buf[t] = self.pre.frac(pre_len);
            }
            let mut wet = [[0f32; 2]; BLK];
            self.modes.run_block(self.now, &d_buf[..len], drive, &mut wet[..len]);
            if let Some(o) = self.old {
                let mut old_wet = [[0f32; 2]; BLK];
                self.modes.run_block(o, &d_buf[..len], drive, &mut old_wet[..len]);
                for t in 0..len {
                    if self.old.is_some() {
                        let a = self.fade;
                        let b = 1. - a;
                        wet[t] = [
                            old_wet[t][0] * a + wet[t][0] * b,
                            old_wet[t][1] * a + wet[t][1] * b,
                        ];
                        self.fade -= self.fade_step;
                        if self.fade <= 0. {
                            self.old = None;
                        }
                    }
                }
            }
            if p.eq {
                for t in 0..len {
                    for k in 0..2 {
                        let w0 = self.eq[k][0].run(wet[t][k]);
                        wet[t][k] = self.eq[k][1].run(w0);
                    }
                }
            }
            if c.comp.on {
                for t in 0..len {
                    wet[t] = self.comp.process(wet[t], &c.comp);
                }
            }
            if p.duck {
                for t in 0..len {
                    let lvl = 0.5 * (chunk[t][0].abs() + chunk[t][1].abs());
                    let a = if lvl > self.duck_env { self.duck_att } else { self.duck_rel };
                    self.duck_env += a * (lvl - self.duck_env);
                    let g = 1. / (1. + 4. * self.duck_env);
                    wet[t] = [wet[t][0] * g, wet[t][1] * g];
                }
            }
            for t in 0..len {
                let w = self.diode.process(wet[t], &c.diode);
                chunk[t] = [
                    chunk[t][0] * one_minus_mix + w[0] * mix,
                    chunk[t][1] * one_minus_mix + w[1] * mix,
                ];
            }
        }
    }
}
