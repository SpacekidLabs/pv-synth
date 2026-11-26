//! Offline (background-thread) analysis of a loaded sample: STFT, polar decomposition,
//! horizontal / vertical phase gradients and onset detection.
//!
//! Everything here may allocate freely. The finished [`Analysis`] is moved, boxed,
//! to the audio thread where it is only read.

use crate::stft::{self, Fft};
use realfft::num_complex::Complex32;
use realfft::RealFftPlanner;
use std::f32::consts::TAU;

/// Longest sample we analyse. The spectral tables are large (3 × frames × bins × channels
/// floats), so this bounds memory to a few hundred MB.
pub const MAX_SECONDS: f32 = 180.0;
pub const MAX_CHANNELS: usize = 2;

pub struct Analysis {
    pub fft_size: usize,
    pub hop: usize,
    pub num_bins: usize,
    pub num_frames: usize,
    pub num_channels: usize,
    pub sample_rate: f32,
    /// Magnitude M[c][m][k].
    mag: Vec<f32>,
    /// Horizontal phase gradient Δθ_t[c][m][k]: phase advance over one analysis hop.
    ///
    /// Stored *unwrapped* around the bin's centre frequency (ω_k·R_a + princarg(Δθ − ω_k·R_a)).
    /// Modulo 2π this is exactly princarg(θ[m] − θ[m−1]); keeping the unwrapped value means it
    /// can be rescaled if the synthesis hop ever differs from the analysis hop.
    dphi_t: Vec<f32>,
    /// Vertical phase gradient Δθ_f[c][m][k] = princarg(θ[m,k] − θ[m,k−1]); bin 0 holds θ[m,0].
    dphi_f: Vec<f32>,
    /// Loudest bin per frame, M_max[c][m] (for the relative noise threshold).
    frame_peak: Vec<f32>,
    /// Peak-picked onset strength per frame in [0, 1]; 0 = not an onset.
    pub onset: Vec<f32>,
}

impl Analysis {
    /// Analyse de-interleaved channels (1 or 2, equal length) at `fft_size`.
    pub fn compute(channels: &[Vec<f32>], fft_size: usize, sample_rate: f32) -> Self {
        assert!(!channels.is_empty() && channels.len() <= MAX_CHANNELS);
        let hop = stft::hop_size(fft_size);
        let num_bins = stft::num_bins(fft_size);
        let len = channels[0].len();
        // Frame m covers samples [m·hop, m·hop + N): frame 0 is the first *full* window, so a
        // vertical phase reset there sees the real signal rather than half zero-padding.
        let num_frames = len.saturating_sub(fft_size).div_ceil(hop) + 1;
        let num_channels = channels.len();
        let table = num_channels * num_frames * num_bins;

        let mut mag = vec![0.0f32; table];
        let mut dphi_t = vec![0.0f32; table];
        let mut dphi_f = vec![0.0f32; table];
        let mut frame_peak = vec![0.0f32; num_channels * num_frames];

        let window = stft::hann(fft_size);
        let mut planner = RealFftPlanner::new();
        let mut fft = Fft::new(&mut planner, fft_size);
        let mut frame = vec![0.0f32; fft_size];
        let mut spectrum = vec![Complex32::default(); num_bins];
        let mut prev_phase = vec![0.0f32; num_bins];
        let mut phase = vec![0.0f32; num_bins];
        // Expected phase advance of bin k over one hop: ω_k · R_a.
        let expected: Vec<f32> = (0..num_bins)
            .map(|k| TAU * k as f32 * hop as f32 / fft_size as f32)
            .collect();

        for (c, signal) in channels.iter().enumerate() {
            for m in 0..num_frames {
                let start = (m * hop) as isize;
                for (i, (f, w)) in frame.iter_mut().zip(&window).enumerate() {
                    let idx = start + i as isize;
                    *f = if idx >= 0 && (idx as usize) < len {
                        signal[idx as usize] * w
                    } else {
                        0.0
                    };
                }
                fft.forward(&mut frame, &mut spectrum);

                let row = (c * num_frames + m) * num_bins;
                let mut peak = 0.0f32;
                for k in 0..num_bins {
                    let (mk, pk) = stft::to_polar(spectrum[k]);
                    mag[row + k] = mk;
                    peak = peak.max(mk);
                    phase[k] = pk;

                    // Horizontal gradient (heterodyned so the unwrapped value is the true advance).
                    dphi_t[row + k] = if m == 0 {
                        expected[k]
                    } else {
                        expected[k] + stft::princarg(pk - prev_phase[k] - expected[k])
                    };
                    // Vertical gradient; bin 0 stores its absolute phase as the anchor.
                    dphi_f[row + k] = if k == 0 {
                        pk
                    } else {
                        stft::princarg(pk - phase[k - 1])
                    };
                }
                frame_peak[c * num_frames + m] = peak;
                prev_phase.copy_from_slice(&phase);
            }
            // Frame 0 has no predecessor, so its advance was only the bin-centre guess. Bins of
            // one partial would then spin at different rates and drift apart (audible as a
            // permanent level drop after starting at frame 0). Borrow frame 1's measured advance.
            if num_frames > 1 {
                let row0 = c * num_frames * num_bins;
                dphi_t.copy_within(row0 + num_bins..row0 + 2 * num_bins, row0);
            }
        }

        let onset = detect_onsets(&mag, num_channels, num_frames, num_bins);

        Self {
            fft_size,
            hop,
            num_bins,
            num_frames,
            num_channels,
            sample_rate,
            mag,
            dphi_t,
            dphi_f,
            frame_peak,
            onset,
        }
    }

    #[inline]
    fn row(&self, channel: usize, frame: usize) -> std::ops::Range<usize> {
        let c = channel.min(self.num_channels - 1);
        let start = (c * self.num_frames + frame) * self.num_bins;
        start..start + self.num_bins
    }

    /// Magnitudes of one frame. Channels beyond the file's channel count reuse the last one.
    #[inline]
    pub fn mag(&self, channel: usize, frame: usize) -> &[f32] {
        &self.mag[self.row(channel, frame)]
    }
    #[inline]
    pub fn dphi_t(&self, channel: usize, frame: usize) -> &[f32] {
        &self.dphi_t[self.row(channel, frame)]
    }
    #[inline]
    pub fn dphi_f(&self, channel: usize, frame: usize) -> &[f32] {
        &self.dphi_f[self.row(channel, frame)]
    }
    #[inline]
    pub fn frame_peak(&self, channel: usize, frame: usize) -> f32 {
        let c = channel.min(self.num_channels - 1);
        self.frame_peak[c * self.num_frames + frame]
    }

    pub fn onset_count(&self) -> usize {
        self.onset.iter().filter(|&&s| s > 0.0).count()
    }
}

/// Spectral-flux onset detector.
///
/// 1. Log-compressed, half-wave-rectified magnitude increase summed over bins and channels.
/// 2. Subtract a moving-average adaptive threshold.
/// 3. Keep local maxima only, normalised to [0, 1] by the strongest onset.
fn detect_onsets(mag: &[f32], channels: usize, frames: usize, bins: usize) -> Vec<f32> {
    let mut flux = vec![0.0f32; frames];
    for c in 0..channels {
        for m in 1..frames {
            let cur = &mag[(c * frames + m) * bins..][..bins];
            let prev = &mag[(c * frames + m - 1) * bins..][..bins];
            flux[m] += cur
                .iter()
                .zip(prev)
                .map(|(&a, &b)| ((1.0 + 100.0 * a).ln() - (1.0 + 100.0 * b).ln()).max(0.0))
                .sum::<f32>();
        }
    }

    const AVG_RADIUS: usize = 8;
    const PEAK_RADIUS: usize = 3;
    let novelty: Vec<f32> = (0..frames)
        .map(|m| {
            let lo = m.saturating_sub(AVG_RADIUS);
            let hi = (m + AVG_RADIUS + 1).min(frames);
            let mean = flux[lo..hi].iter().sum::<f32>() / (hi - lo) as f32;
            (flux[m] - 1.5 * mean).max(0.0)
        })
        .collect();

    let mut onset = vec![0.0f32; frames];
    for m in 0..frames {
        if novelty[m] <= 0.0 {
            continue;
        }
        let lo = m.saturating_sub(PEAK_RADIUS);
        let hi = (m + PEAK_RADIUS + 1).min(frames);
        // Strict on the left so plateaus mark only their first frame.
        let is_peak = novelty[lo..m].iter().all(|&v| v < novelty[m])
            && novelty[m + 1..hi].iter().all(|&v| v <= novelty[m]);
        if is_peak {
            onset[m] = novelty[m];
        }
    }
    let max = onset.iter().cloned().fold(0.0f32, f32::max);
    if max > 0.0 {
        onset.iter_mut().for_each(|v| *v /= max);
    }
    onset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_has_expected_phase_advance_and_no_onsets_mid_tone() {
        let sr = 48_000.0;
        let n = 2048;
        let freq = 1000.0;
        let sig: Vec<f32> = (0..48_000)
            .map(|i| (TAU * freq * i as f32 / sr).sin())
            .collect();
        let a = Analysis::compute(&[sig], n, sr);
        let k = (freq * n as f32 / sr).round() as usize;
        let m = a.num_frames / 2;
        let expected = TAU * freq * a.hop as f32 / sr;
        let got = a.dphi_t(0, m)[k];
        assert!((got - expected).abs() < 1e-2, "got {got}, expected {expected}");
        // Strongest bin really is the sine's bin.
        let mags = a.mag(0, m);
        let argmax = (0..a.num_bins)
            .max_by(|&x, &y| mags[x].total_cmp(&mags[y]))
            .unwrap();
        assert!(argmax.abs_diff(k) <= 1);
        assert!(a.onset[m] == 0.0);
    }

    #[test]
    fn click_track_onsets_found() {
        let sr = 48_000.0;
        let mut sig = vec![0.0f32; 48_000 * 2];
        // Short noise bursts every 0.5 s.
        let mut seed = 12345u32;
        for burst in 0..4 {
            let start = 12_000 + burst * 24_000;
            for s in &mut sig[start..start + 400] {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *s = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            }
        }
        let a = Analysis::compute(&[sig], 2048, sr);
        assert_eq!(a.onset_count(), 4, "onsets: {:?}", a.onset.iter().enumerate().filter(|(_, v)| **v > 0.0).collect::<Vec<_>>());
    }
}
