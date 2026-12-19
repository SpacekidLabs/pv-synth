//! The effect around the two engines, per channel: 4x (Low) or 8x (High) up, then the diode circuit and the odd
//! harmonics side by side (Blend between them), down again, a DC block, Tone, then Mix against the
//! dry sound delayed by the same latency, and Output.

use crate::diode::{harmonics, harmonics4, Clipper, DiodeLut, Kind as DKind, Oversampler, Quality, Side, LATENCY, MAX_OS};
use crate::dsp::{Biquad, Kind};

#[derive(Clone, Copy, Debug)]
pub struct Controls {
    pub up: Side,
    pub down: Side,
    /// Gain into the diodes.
    pub drive: f32,
    /// Volts added before the diodes (taken out again after).
    pub bias: f32,
    /// 3rd, 5th, 7th, 9th, 11th, 0..1.
    pub levels: [f32; 5],
    /// Gain into the harmonics.
    pub h_drive: f32,
    /// 0 = all diode, 1 = all harmonics.
    pub blend: f32,
    /// Hz.
    pub tone: f32,
    /// 0..1
    pub mix: f32,
    /// Gain.
    pub output: f32,
}

struct Channel {
    os: Oversampler,
    clip: Clipper,
    dc_x: f32,
    dc_y: f32,
    tone: Biquad,
    dry: [f32; LATENCY],
    pos: usize,
}

impl Channel {
    fn new() -> Self {
        Self { os: Oversampler::default(), clip: Clipper::default(), dc_x: 0., dc_y: 0., tone: Biquad::flat(), dry: [0.; LATENCY], pos: 0 }
    }

    fn reset(&mut self) {
        self.os.reset();
        self.clip.reset();
        self.dc_x = 0.;
        self.dc_y = 0.;
        self.tone.reset();
        self.dry = [0.; LATENCY];
    }
}

pub struct Engine {
    sr: f32,
    ch: [Channel; 2],
    dc_r: f32,
    tone_hz: f32,
    /// The diode output scaled to about ±0.5 (from the two knees), near a full-scale input's level.
    norm: f32,
    quality: Quality,
    /// MULTI's auto-gain: scales the fuzzed sound only (1 = as it was), before Mix.
    pub trim: f32,
    /// ALIAS (from ODD DIODE 0.0.3): the auto-gain glides to a new value instead of stepping.
    trim_step: f32,
    trim_left: usize,
    lut_pos: DiodeLut,
    lut_neg: DiodeLut,
    same_cap: bool,
    dt: f32,
    lut_key: (DKind, DKind, f32, f32, usize),
}

impl Engine {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sr: sample_rate,
            ch: [Channel::new(), Channel::new()],
            dc_r: 1. - std::f32::consts::TAU * 10. / sample_rate,
            tone_hz: 0.,
            norm: 1.,
            quality: Quality::Low,
            trim: 1.,
            trim_step: 0.,
            trim_left: 0,
            lut_pos: DiodeLut::default(),
            lut_neg: DiodeLut::default(),
            same_cap: true,
            dt: 1. / (sample_rate * 4.),
            lut_key: (DKind::Silicon, DKind::Silicon, -1., -1., 0),
        }
    }

    pub fn reset(&mut self) {
        for c in &mut self.ch {
            c.reset();
        }
    }

    /// Low (4x) or High (8x) oversampling. Both have the same latency, so only the filters change.
    pub fn set_quality(&mut self, q: Quality) {
        if q != self.quality {
            self.quality = q;
            for ch in &mut self.ch {
                ch.os = Oversampler::new(q);
            }
        }
    }

    /// Call once per block (or when the controls move): sets Tone and the level scaling.
    pub fn prepare(&mut self, c: &Controls) {
        if (c.tone - self.tone_hz).abs() > 1. {
            self.tone_hz = c.tone;
            for ch in &mut self.ch {
                ch.tone.set(Kind::Lp, self.sr, c.tone, 0.707, 0.);
            }
        }
        self.norm = 1. / (c.up.kind.knee() + c.down.kind.knee());
        let os = self.ch[0].os.factor();
        let key = (c.up.kind, c.down.kind, c.up.cap, c.down.cap, os);
        if key != self.lut_key {
            self.lut_key = key;
            let dt = 1. / (self.sr * os as f32);
            self.dt = dt;
            self.lut_pos.build(c.up.kind, c.down.kind, c.up.cap, dt);
            self.same_cap = c.down.cap == c.up.cap;
            if !self.same_cap {
                self.lut_neg.build(c.up.kind, c.down.kind, c.down.cap, dt);
            }
        }
    }

    /// Moves the auto-gain to `gain` in a straight line over `over` frames (no steps when the
    /// knobs, or a MOD route, move). As ODD DIODE's.
    pub fn set_trim(&mut self, gain: f32, over: usize) {
        if over == 0 {
            self.trim = gain;
            self.trim_left = 0;
        } else {
            self.trim_step = (gain - self.trim) / over as f32;
            self.trim_left = over;
        }
    }

    /// One frame. `n` channels in use (1 or 2).
    pub fn process(&mut self, x: [f32; 2], n: usize, c: &Controls) -> [f32; 2] {
        if self.trim_left > 0 {
            self.trim += self.trim_step;
            self.trim_left -= 1;
        }
        if self.quality == Quality::Two {
            return self.process_light(x, n, c);
        }
        let os = self.ch[0].os.factor();
        let dt = self.dt;
        let chans = n.min(2);
        let mut outs = [[0f32; MAX_OS]; 2];
        if chans == 2 && os == 4 {
            // Fast 4x stereo path: shared polyphase up, zero-div LUT clipper, 4-wide NEON harmonics.
            let [a, b] = &mut self.ch;
            let hi = Oversampler::up2_os4(&mut a.os, &mut b.os, x[0], x[1]);
            let diode_on = c.blend < 1.;
            let harm_on = c.blend > 0.;
            let drive_half = c.drive * 0.5;
            let one_minus_blend = 1. - c.blend;
            let norm_b = self.norm * one_minus_blend;
            let half_blend = 0.5 * c.blend;
            let h0 = if harm_on {
                let inv_sum = 1. / (0.5 + c.levels[0] + c.levels[1] + c.levels[2] + c.levels[3] + c.levels[4]);
                harmonics4(hi[0], c.h_drive, &c.levels, inv_sum)
            } else {
                [0.; 4]
            };
            let h1 = if harm_on {
                let inv_sum = 1. / (0.5 + c.levels[0] + c.levels[1] + c.levels[2] + c.levels[3] + c.levels[4]);
                harmonics4(hi[1], c.h_drive, &c.levels, inv_sum)
            } else {
                [0.; 4]
            };
            if diode_on {
                let lut_neg = if self.same_cap { &self.lut_pos } else { &self.lut_neg };
                for j in 0..4 {
                    let d = Clipper::process2_lut(
                        [&mut a.clip, &mut b.clip],
                        [hi[0][j] * drive_half + c.bias, hi[1][j] * drive_half + c.bias],
                        &c.up,
                        &c.down,
                        dt,
                        &self.lut_pos,
                        lut_neg,
                    );
                    outs[0][j] = d[0] * norm_b + h0[j] * half_blend;
                    outs[1][j] = d[1] * norm_b + h1[j] * half_blend;
                }
            } else {
                for j in 0..4 {
                    outs[0][j] = h0[j] * half_blend;
                    outs[1][j] = h1[j] * half_blend;
                }
            }
        } else if chans == 2 {
            // MULTI speed-up: both channels' solvers side by side (each exactly as alone).
            let [a, b] = &mut self.ch;
            let hi = [a.os.up(x[0]), b.os.up(x[1])];
            let diode_on = c.blend < 1.;
            let harm_on = c.blend > 0.;
            let drive_half = c.drive * 0.5;
            let one_minus_blend = 1. - c.blend;
            for j in 0..os {
                let s = [hi[0][j], hi[1][j]];
                let d = if diode_on {
                    let lut_neg = if self.same_cap { &self.lut_pos } else { &self.lut_neg };
                    Clipper::process2_lut(
                        [&mut a.clip, &mut b.clip],
                        [s[0] * drive_half + c.bias, s[1] * drive_half + c.bias],
                        &c.up,
                        &c.down,
                        dt,
                        &self.lut_pos,
                        lut_neg,
                    )
                } else {
                    [0., 0.]
                };
                for k in 0..2 {
                    let dk = d[k] * self.norm;
                    let hk = if harm_on { 0.5 * harmonics(s[k] * c.h_drive, &c.levels) } else { 0. };
                    outs[k][j] = dk * one_minus_blend + hk * c.blend;
                }
            }
        } else {
            let ch = &mut self.ch[0];
            let hi = ch.os.up(x[0]);
            for (o, &s) in outs[0].iter_mut().zip(hi.iter()).take(os) {
                // Volts: full scale in at 0 dB drive is ±0.5 V, below every knee but germanium's.
                let d = ch.clip.process(s * c.drive * 0.5 + c.bias, &c.up, &c.down, dt) * self.norm;
                let h = 0.5 * harmonics(s * c.h_drive, &c.levels);
                *o = d * (1. - c.blend) + h * c.blend;
            }
        }
        // MULTI speed-up: both channels' down filters side by side (the same sums).
        let wets = if chans == 2 {
            let [a, b] = &mut self.ch;
            Oversampler::down2(&mut a.os, &mut b.os, &outs[0], &outs[1])
        } else {
            [self.ch[0].os.down(&outs[0]), 0.]
        };
        let mut y = [0.; 2];
        for i in 0..chans {
            let ch = &mut self.ch[i];
            let wet = wets[i];
            // DC block (bias and lopsided diodes both leave some).
            let b = wet - ch.dc_x + self.dc_r * ch.dc_y;
            ch.dc_x = wet;
            ch.dc_y = if b.abs() < 1e-20 { 0. } else { b };
            let wet = ch.tone.run(b) * self.trim;
            let late = ch.dry[ch.pos];
            ch.dry[ch.pos] = x[i];
            ch.pos = (ch.pos + 1) & (LATENCY - 1);
            y[i] = (late * (1. - c.mix) + wet * c.mix) * c.output;
        }
        y
    }
}

impl Engine {
    /// MULTI's quality switch: LIGHT is 2x oversampling and the lighter solver (under half the
    /// work); otherwise the engine as it was (4x). The latency is the same.
    pub fn set_light(&mut self, light: bool) {
        self.set_quality(if light { Quality::Two } else { Quality::Low });
    }

    /// LIGHT: the same signal path at 2x; a side that Blend leaves out is not computed.
    fn process_light(&mut self, x: [f32; 2], n: usize, c: &Controls) -> [f32; 2] {
        let os = self.ch[0].os.factor();
        let dt = 1. / (self.sr * os as f32);
        let (diode_on, harm_on) = (c.blend < 1., c.blend > 0.);
        let mut y = [0.; 2];
        for i in 0..n.min(2) {
            let ch = &mut self.ch[i];
            let hi = ch.os.up(x[i]);
            let mut out = [0.; MAX_OS];
            for (o, &s) in out.iter_mut().zip(hi.iter()).take(os) {
                let d = if diode_on { ch.clip.process_light(s * c.drive * 0.5 + c.bias, &c.up, &c.down, dt) * self.norm } else { 0. };
                let h = if harm_on { 0.5 * harmonics(s * c.h_drive, &c.levels) } else { 0. };
                *o = d * (1. - c.blend) + h * c.blend;
            }
            let wet = ch.os.down(&out);
            let b = wet - ch.dc_x + self.dc_r * ch.dc_y;
            ch.dc_x = wet;
            ch.dc_y = if b.abs() < 1e-20 { 0. } else { b };
            let wet = ch.tone.run(b) * self.trim;
            let late = ch.dry[ch.pos];
            ch.dry[ch.pos] = x[i];
            ch.pos = (ch.pos + 1) & (LATENCY - 1);
            y[i] = (late * (1. - c.mix) + wet * c.mix) * c.output;
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diode::Kind as D;

    pub fn controls() -> Controls {
        Controls {
            up: Side { kind: D::Germanium, cap: 22e-9 },
            down: Side { kind: D::Led, cap: 22e-9 },
            drive: 8.,
            bias: 0.,
            levels: [0.8, 0.7, 0.6, 0.45, 0.35],
            h_drive: 4.,
            blend: 0.35,
            tone: 8_200.,
            mix: 1.,
            output: 1.,
        }
    }

    #[test]
    fn silence_in_silence_out_even_with_bias() {
        let mut e = Engine::new(48_000.);
        let mut c = controls();
        c.bias = 0.3;
        e.prepare(&c);
        let mut last = 1f32;
        for _ in 0..48_000 {
            last = e.process([0., 0.], 2, &c)[0];
        }
        assert!(last.abs() < 1e-4, "{last}");
    }

    #[test]
    fn dry_mix_is_the_input_late_by_the_latency() {
        let mut e = Engine::new(48_000.);
        let mut c = controls();
        c.mix = 0.;
        e.prepare(&c);
        let out: Vec<_> = (0..200).map(|t| e.process(if t == 10 { [0.5, -0.25] } else { [0., 0.] }, 2, &c)).collect();
        assert_eq!(out[10 + LATENCY], [0.5, -0.25]);
    }

    #[test]
    fn a_driven_tone_is_loud_finite_and_distorted() {
        let mut e = Engine::new(48_000.);
        let c = controls();
        e.prepare(&c);
        let mut out = Vec::new();
        for t in 0..48_000 {
            let s = 0.5 * (std::f32::consts::TAU * 110. * t as f32 / 48_000.).sin();
            out.push(e.process([s, s], 2, &c)[0]);
        }
        assert!(out.iter().all(|v| v.is_finite()));
        let tail = &out[24_000..];
        let peak = tail.iter().fold(0f32, |a, v| a.max(v.abs()));
        assert!(peak > 0.15 && peak < 1., "{peak}");
        // Lopsided: the top and the bottom differ.
        let hi = tail.iter().fold(0f32, |a, &v| a.max(v));
        let lo = tail.iter().fold(0f32, |a, &v| a.min(v));
        assert!((hi + lo).abs() > 0.05, "hi {hi} lo {lo}");
    }

    #[test]
    fn high_quality_sounds_the_same_and_keeps_the_latency() {
        let run = |q: Quality| {
            let mut e = Engine::new(48_000.);
            e.set_quality(q);
            let c = controls();
            e.prepare(&c);
            (0..9_600).map(|t| e.process([0.5 * (std::f32::consts::TAU * 110. * t as f32 / 48_000.).sin(); 2], 2, &c)[0]).collect::<Vec<_>>()
        };
        let (lo, hi) = (run(Quality::Low), run(Quality::High));
        let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        let diff: Vec<f32> = lo[4_800..].iter().zip(&hi[4_800..]).map(|(a, b)| a - b).collect();
        // Same sound at a low note (in time, about the same level); only the aliasing differs.
        assert!(rms(&diff) < 0.2 * rms(&lo[4_800..]), "diff {} of {}", rms(&diff), rms(&lo[4_800..]));
    }
}

#[cfg(test)]
mod trim_glide {
    use super::*;

    #[test]
    fn the_auto_gain_glides_then_holds() {
        let mut e = Engine::new(48_000.);
        let c = super::tests::controls();
        e.prepare(&c);
        e.set_trim(0.5, 32);
        let mut last = e.trim;
        for _ in 0..32 {
            e.process([0.1, 0.1], 2, &c);
            assert!(e.trim <= last + 1e-7 && last - e.trim < 0.02, "a step of {}", last - e.trim);
            last = e.trim;
        }
        assert!((e.trim - 0.5).abs() < 1e-5);
        e.process([0.1, 0.1], 2, &c);
        assert!((e.trim - 0.5).abs() < 1e-5);
    }
}
