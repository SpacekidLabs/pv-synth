//! STFT building blocks: windows, phase wrapping, polar conversion and a thin
//! allocation-free wrapper around `realfft`.

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::f32::consts::{PI, TAU};
use std::sync::Arc;

/// FFT sizes the plugin supports. The engine pre-plans all of them so switching
/// sizes never allocates on the audio thread.
pub const FFT_SIZES: [usize; 2] = [2048, 4096];
pub const MAX_FFT_SIZE: usize = 4096;
/// Analysis and synthesis hop are both N / OVERLAP (75 % overlap).
pub const OVERLAP: usize = 4;

#[inline]
pub fn num_bins(fft_size: usize) -> usize {
    fft_size / 2 + 1
}

#[inline]
pub fn hop_size(fft_size: usize) -> usize {
    fft_size / OVERLAP
}

/// Periodic Hann window (sums to a constant under overlap-add, unlike the symmetric one).
pub fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| 0.5 - 0.5 * (TAU * i as f32 / n as f32).cos())
        .collect()
}

/// Gain that undoes analysis-window × synthesis-window overlap-add at the given hop:
/// `1 / (Σ w[i]² / hop)`. For a Hann window at 75 % overlap this is 1 / 1.5.
pub fn ola_compensation(window: &[f32], hop: usize) -> f32 {
    let energy: f32 = window.iter().map(|w| w * w).sum();
    hop as f32 / energy
}

/// Principal argument: wraps any angle into (-π, π].
#[inline]
pub fn princarg(phase: f32) -> f32 {
    let wrapped = phase - TAU * ((phase + PI) / TAU).floor();
    // `floor` maps exactly +π to -π; keep the half-open interval (-π, π].
    if wrapped <= -PI {
        wrapped + TAU
    } else {
        wrapped
    }
}

#[inline]
pub fn to_polar(c: Complex32) -> (f32, f32) {
    (c.norm(), c.im.atan2(c.re))
}

#[inline]
pub fn from_polar(mag: f32, phase: f32) -> Complex32 {
    let (s, c) = phase.sin_cos();
    Complex32::new(mag * c, mag * s)
}

/// Forward + inverse real FFT of one size, with its own scratch so neither
/// direction allocates after construction.
pub struct Fft {
    pub size: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    scratch: Vec<Complex32>,
}

impl Fft {
    pub fn new(planner: &mut RealFftPlanner<f32>, size: usize) -> Self {
        let forward = planner.plan_fft_forward(size);
        let inverse = planner.plan_fft_inverse(size);
        let scratch_len = forward
            .get_scratch_len()
            .max(inverse.get_scratch_len())
            .max(1);
        Self {
            size,
            forward,
            inverse,
            scratch: vec![Complex32::default(); scratch_len],
        }
    }

    /// `input` (len N) is used as scratch and destroyed; `output` has N/2+1 bins.
    pub fn forward(&mut self, input: &mut [f32], output: &mut [Complex32]) {
        self.forward
            .process_with_scratch(input, output, &mut self.scratch)
            .expect("forward FFT length mismatch");
    }

    /// Unnormalised inverse (result is N× too loud). `input` is destroyed.
    pub fn inverse(&mut self, input: &mut [Complex32], output: &mut [f32]) {
        // A real signal's DC and Nyquist bins have no imaginary part; realfft rejects them otherwise.
        input[0].im = 0.0;
        if let Some(last) = input.last_mut() {
            last.im = 0.0;
        }
        // Lengths are guaranteed by construction; ignore the (impossible) error instead of panicking on the audio thread.
        let _ = self
            .inverse
            .process_with_scratch(input, output, &mut self.scratch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn princarg_range() {
        for i in -1000..1000 {
            let x = i as f32 * 0.037;
            let w = princarg(x);
            assert!(w > -PI - 1e-6 && w <= PI + 1e-6, "{x} -> {w}");
            assert!(((x - w) / TAU - ((x - w) / TAU).round()).abs() < 1e-3);
        }
    }

    #[test]
    fn hann_ola_is_unity() {
        let n = 2048;
        let hop = hop_size(n);
        let w = hann(n);
        let g = ola_compensation(&w, hop);
        // Steady-state overlap-add of w² at this hop should be constant = 1/g.
        for offset in 0..hop {
            let s: f32 = (0..OVERLAP).map(|j| w[offset + j * hop].powi(2)).sum();
            assert!((s * g - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn fft_roundtrip() {
        let mut planner = RealFftPlanner::new();
        let mut fft = Fft::new(&mut planner, 1024);
        let signal: Vec<f32> = (0..1024).map(|i| (i as f32 * 0.1).sin()).collect();
        let mut buf = signal.clone();
        let mut spec = vec![Complex32::default(); num_bins(1024)];
        fft.forward(&mut buf, &mut spec);
        let mut out = vec![0.0; 1024];
        fft.inverse(&mut spec, &mut out);
        for (a, b) in signal.iter().zip(&out) {
            assert!((a - b / 1024.0).abs() < 1e-4);
        }
    }
}
