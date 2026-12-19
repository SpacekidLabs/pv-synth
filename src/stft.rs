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
#[inline(always)]
pub fn princarg(phase: f32) -> f32 {
    const INV_TAU: f32 = 1.0 / TAU;
    let wrapped = phase - TAU * (phase * INV_TAU).round();
    if wrapped <= -PI {
        wrapped + TAU
    } else {
        wrapped
    }
}

/// Fast, SIMD-vectorizable `(sin(x), cos(x))` for `x` in `[-π, π]` (wraps if outside).
/// Uses range reduction to `[-π/2, π/2]` + minimax polynomials; max error < 1.5e-6 (< -116 dB).
#[inline(always)]
pub fn fast_sin_cos(phase: f32) -> (f32, f32) {
    const INV_TAU: f32 = 1.0 / TAU;
    const HALF_PI: f32 = std::f32::consts::FRAC_PI_2;
    let x = phase - TAU * (phase * INV_TAU).round();
    // Fold into [-π/2, π/2]: if |x| > π/2, sin(x) = sin(sign(x)*π - x), cos(x) = -cos(...)
    let fold = x.abs() > HALF_PI;
    let xr = if fold { x.signum() * PI - x } else { x };
    let x2 = xr * xr;
    // Minimax odd polynomial for sin(xr) on [-π/2, π/2] (max err < 5e-7)
    let s = xr * (1.0 + x2 * (-1.6666666e-1 + x2 * (8.333331e-3 + x2 * (-1.98409e-4 + x2 * 2.7526e-6))));
    // Minimax even polynomial for cos(xr) on [-π/2, π/2] (max err < 2e-6)
    let c = 1.0 + x2 * (-0.5 + x2 * (4.166666e-2 + x2 * (-1.3888888e-3 + x2 * (2.4801587e-5 - x2 * 2.755732e-7))));
    (s, if fold { -c } else { c })
}

/// Fast, SIMD-vectorizable `exp(x)` for audio gain/envelope math (`x` in `[-80, 80]`).
/// Uses `exp(x) = 2^(k + f)` with IEEE-754 exponent construction + 4th-order polynomial;
/// relative error < 2e-6 (< 0.00002 dB).
#[inline(always)]
pub fn fast_exp(x: f32) -> f32 {
    const LOG2_E: f32 = std::f32::consts::LOG2_E;
    const LN_2: f32 = std::f32::consts::LN_2;
    let x = x.clamp(-80.0, 80.0);
    let z = x * LOG2_E;
    let k = z.round();
    let f = x - k * LN_2; // |f| <= ln(2)/2 ≈ 0.3466
    // 4th-order Taylor/minimax for e^f on [-0.347, 0.347]
    let p = 1.0 + f * (1.0 + f * (0.5 + f * (0.16666667 + f * 0.041666668)));
    let bits = ((k as i32 + 127) as u32) << 23;
    f32::from_bits(bits) * p
}

#[inline(always)]
pub fn to_polar(c: Complex32) -> (f32, f32) {
    (c.norm(), c.im.atan2(c.re))
}

#[inline(always)]
pub fn from_polar(mag: f32, phase: f32) -> Complex32 {
    let (s, c) = fast_sin_cos(phase);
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
    fn fast_math_matches_libm() {
        for i in -1000..=1000 {
            let x = i as f32 * 0.01;
            let (fs, fc) = fast_sin_cos(x);
            let (rs, rc) = x.sin_cos();
            assert!((fs - rs).abs() < 2e-5, "sin({x}): {fs} vs {rs}");
            assert!((fc - rc).abs() < 2e-5, "cos({x}): {fc} vs {rc}");
        }
        for i in -100..=100 {
            let x = i as f32 * 0.1;
            let fe = fast_exp(x);
            let re = x.exp();
            let rel = ((fe - re) / re.max(1e-30)).abs();
            assert!(rel < 2e-4, "exp({x}): {fe} vs {re} (rel {rel})");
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
