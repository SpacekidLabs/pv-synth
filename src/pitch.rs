//! Guesses the note of a pitched sample when it loads, to suggest a Root.

use crate::analysis::Analysis;
use crate::loader::resample;
use std::f32::consts::TAU;

const MIN_HZ: f32 = 40.0;
const MAX_HZ: f32 = 2_000.0;
/// Rate at which the period search runs.
const SEARCH_RATE: f32 = 24_000.0;
/// Seconds per window, and how many of the loudest windows are looked at.
const WINDOW: f32 = 0.1;
const WINDOWS: usize = 32;

/// The sample's pitch as a fractional MIDI note, if most of its loud parts agree on one.
pub fn detect(channels: &[Vec<f32>], a: &Analysis) -> Option<f32> {
    let sr = a.sample_rate;
    let size = ((WINDOW * sr) as usize).min(channels[0].len());
    if size < (0.8 * WINDOW * sr) as usize {
        return None;
    }
    let mono = |range: std::ops::Range<usize>| -> Vec<f32> {
        range.map(|i| channels.iter().map(|c| c[i]).sum::<f32>()).collect()
    };
    let energy = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
    let mut starts: Vec<(usize, f32)> = (0..=channels[0].len() - size)
        .step_by(size)
        .map(|start| (start, energy(&mono(start..start + size))))
        .collect();
    starts.sort_by(|x, y| y.1.total_cmp(&x.1));
    starts.truncate(WINDOWS);
    let floor = starts[0].1 * 1e-3;
    starts.retain(|&(_, e)| e > floor);

    let mut notes: Vec<f32> = starts
        .iter()
        .filter_map(|&(start, _)| period_hz(&resample(&mono(start..start + size), sr, SEARCH_RATE)))
        .map(note_of)
        .collect();
    if notes.is_empty() {
        return None;
    }
    notes.sort_by(f32::total_cmp);
    let median = notes[notes.len() / 2];
    let agreeing = notes.iter().filter(|n| (*n - median).abs() < 0.7).count();
    if agreeing * 2 < starts.len() {
        return None;
    }
    Some(refine(a, median))
}

fn note_of(hz: f32) -> f32 {
    69.0 + 12.0 * (hz / 440.0).log2()
}

/// Fundamental of one window, after YIN (de Cheveigné & Kawahara 2002).
fn period_hz(x: &[f32]) -> Option<f32> {
    let max_lag = (SEARCH_RATE / MIN_HZ) as usize;
    let min_lag = (SEARCH_RATE / MAX_HZ) as usize;
    let n = x.len().checked_sub(max_lag + 1)?;
    let mut sum = 0.0;
    let d: Vec<f32> = (0..=max_lag)
        .map(|lag| {
            let diff: f32 = (0..n).map(|i| (x[i] - x[i + lag]).powi(2)).sum();
            sum += diff;
            if lag == 0 || sum <= 0.0 { 1.0 } else { diff * lag as f32 / sum }
        })
        .collect();
    // The first dip that's deep enough, followed to its bottom.
    let mut lag = (min_lag..max_lag).find(|&l| d[l] < 0.15)?;
    while lag + 1 < max_lag && d[lag + 1] < d[lag] {
        lag += 1;
    }
    let (l, m, r) = (d[lag - 1], d[lag], d[lag + 1]);
    let curve = l - 2.0 * m + r;
    let offset = if curve > 0.0 { 0.5 * (l - r) / curve } else { 0.0 };
    Some(SEARCH_RATE / (lag as f32 + offset.clamp(-0.5, 0.5)))
}

/// Sharpen the estimate with the partials' true frequencies from the analysis.
fn refine(a: &Analysis, note: f32) -> f32 {
    let f0 = 440.0 * 2f32.powf((note - 69.0) / 12.0);
    let bin_hz = a.sample_rate / a.fft_size as f32;
    if f0 < 4.0 * bin_hz {
        return note; // Partials blur into each other; the period is the better measure.
    }
    let loudest = (0..a.num_frames).map(|m| a.frame_peak(0, m)).fold(0.0, f32::max);
    let (mut sum, mut weight) = (0.0f64, 0.0f64);
    for m in (0..a.num_frames).filter(|&m| a.frame_peak(0, m) > 0.1 * loudest) {
        let (mag, adv) = (a.mag(0, m), a.dphi_t(0, m));
        for h in 1..=10 {
            let k = (h as f32 * f0 / bin_hz).round() as usize;
            if k == 0 || k + 1 >= a.num_bins {
                break;
            }
            let k = (k - 1..=k + 1).max_by(|&x, &y| mag[x].total_cmp(&mag[y])).unwrap();
            let hz = adv[k] * a.sample_rate / (TAU * a.hop as f32) / h as f32;
            let got = note_of(hz.max(1.0));
            if (got - note).abs() < 0.5 {
                sum += (got * mag[k]) as f64;
                weight += mag[k] as f64;
            }
        }
    }
    if weight > 0.0 { (sum / weight) as f32 } else { note }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn harmonic(note: f32, sr: f32, amps: &[f32]) -> Vec<f32> {
        let f0 = 440.0 * 2f32.powf((note - 69.0) / 12.0);
        (0..(sr * 0.5) as usize)
            .map(|i| {
                let t = i as f32 / sr;
                let x: f32 = amps
                    .iter()
                    .enumerate()
                    .map(|(h, a)| a * (TAU * ((f0 * (h + 1) as f32 * t) % 1.0)).sin())
                    .sum();
                x * 0.3 * (-t).exp()
            })
            .collect()
    }

    fn noise(len: usize) -> Vec<f32> {
        let mut s = 77u32;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as f32 / u32::MAX as f32 - 0.5
            })
            .collect()
    }

    fn guess(sig: Vec<f32>, sr: f32, n: usize) -> Option<f32> {
        let a = Analysis::compute(std::slice::from_ref(&sig), n, sr);
        detect(&[sig], &a)
    }

    #[test]
    fn pitched_samples_get_their_note_within_five_cents() {
        let saw: Vec<f32> = (1..20).map(|h| 1.0 / h as f32).collect();
        let hollow = [0.0, 1.0, 0.8, 0.6, 0.5, 0.3];
        for (sr, n) in [(44_100.0, 2048), (48_000.0, 4096), (96_000.0, 2048)] {
            for note in [36.0, 45.3, 60.0, 69.2, 83.75] {
                for amps in [&[1.0][..], &saw, &hollow] {
                    let got = guess(harmonic(note, sr, amps), sr, n);
                    let ok = got.is_some_and(|g| (g - note).abs() < 0.05);
                    assert!(ok, "{note} at {sr}/{n}, {} partials: {got:?}", amps.len());
                }
            }
        }
    }

    #[test]
    fn unpitched_or_tiny_samples_get_none() {
        assert_eq!(guess(noise(72_000), 48_000.0, 2048), None);
        assert_eq!(guess(vec![0.0; 72_000], 48_000.0, 2048), None);
        assert_eq!(guess(vec![0.5; 100], 48_000.0, 2048), None);
        let mut clicks = vec![0.0; 72_000];
        for (i, x) in noise(400).into_iter().enumerate() {
            clicks[10_000 + i] = x;
            clicks[40_321 + i] = x;
        }
        assert_eq!(guess(clicks, 48_000.0, 2048), None);
    }
}
