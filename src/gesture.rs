//! A recorded scrub: the movement of a drag across the waveform, which notes play back.

use serde::{Deserialize, Serialize};

pub const PATH_POINTS: usize = 256;

/// Positions at evenly spaced times, 0 at the lowest place the drag went to and 1 at the highest.
/// Empty until something was recorded.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Path(Vec<f32>);

/// A finished recording.
pub struct Recorded {
    pub path: Path,
    /// The stretch of the sample it covers, 0..1.
    pub low: f32,
    pub high: f32,
    pub seconds: f32,
}

impl Path {
    /// The points, if there's a usable path.
    pub fn points(&self) -> Option<&[f32; PATH_POINTS]> {
        let points: &[f32; PATH_POINTS] = self.0.as_slice().try_into().ok()?;
        points.iter().all(|p| (0.0..=1.0).contains(p)).then_some(points)
    }
}

/// Turn the (seconds, position) points of a drag into a path. None if it barely moved.
pub fn record(drag: &[(f64, f32)]) -> Option<Recorded> {
    let (first, last) = (drag.first()?.0, drag.last()?.0);
    let seconds = last - first;
    let low = drag.iter().map(|d| d.1).fold(1.0, f32::min);
    let high = drag.iter().map(|d| d.1).fold(0.0, f32::max);
    if seconds < 0.05 || high - low < 0.002 {
        return None;
    }
    let mut i = 0;
    let points = (0..PATH_POINTS)
        .map(|n| {
            let t = first + seconds * n as f64 / (PATH_POINTS - 1) as f64;
            while i + 2 < drag.len() && drag[i + 1].0 <= t {
                i += 1;
            }
            let ((t0, p0), (t1, p1)) = (drag[i], drag[i + 1]);
            let f = if t1 > t0 { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) as f32 } else { 1.0 };
            ((p0 + (p1 - p0) * f - low) / (high - low)).clamp(0.0, 1.0)
        })
        .collect();
    Some(Recorded { path: Path(points), low, high, seconds: seconds as f32 })
}

/// Place on a path, for `phase` in 0..1.
#[inline]
pub fn at(points: &[f32; PATH_POINTS], phase: f64) -> f64 {
    let x = phase.clamp(0.0, 1.0) * (PATH_POINTS - 1) as f64;
    let i = (x as usize).min(PATH_POINTS - 2);
    let f = x - i as f64;
    points[i] as f64 * (1.0 - f) + points[i + 1] as f64 * f
}

/// Finds out when the host's transport starts or jumps.
pub struct BeatClock {
    expected: f64,
}

impl Default for BeatClock {
    fn default() -> Self {
        Self { expected: f64::NAN }
    }
}

impl BeatClock {
    /// Call once per block with the host's position in beats (None while stopped) and how many
    /// beats the block lasts. Returns the position if it isn't where the last block left off.
    pub fn jumped_to(&mut self, beats: Option<f64>, block: f64) -> Option<f64> {
        let Some(beats) = beats else {
            self.expected = f64::NAN;
            return None;
        };
        let on_track = (beats - self.expected).abs() < 0.02;
        self.expected = beats + block;
        (!on_track).then_some(beats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_becomes_a_path_with_its_timing() {
        // Up from 0.2 to 0.6 in one second, rest for a second, then back to 0.4 in half a second.
        let mut drag = vec![(10.0, 0.2)];
        drag.extend((1..=100).map(|i| (10.0 + i as f64 * 0.01, 0.2 + 0.004 * i as f32)));
        drag.push((12.0, 0.6));
        drag.push((12.5, 0.4));
        let r = record(&drag).unwrap();
        assert!((r.low - 0.2).abs() < 1e-6 && (r.high - 0.6).abs() < 1e-6 && (r.seconds - 2.5).abs() < 1e-6);
        let points = r.path.points().unwrap();
        for (seconds, expected) in [(0.0, 0.0), (0.5, 0.5), (1.0, 1.0), (1.7, 1.0), (2.25, 0.75), (2.5, 0.5)] {
            let got = at(points, seconds / 2.5);
            assert!((got - expected).abs() < 0.01, "{seconds} s: {got}");
        }
    }

    #[test]
    fn clicks_and_damaged_paths_are_not_gestures() {
        assert!(record(&[]).is_none());
        assert!(record(&[(0.0, 0.5)]).is_none());
        assert!(record(&[(0.0, 0.5), (1.0, 0.5)]).is_none());
        assert!(record(&[(0.0, 0.1), (0.01, 0.9)]).is_none());
        assert!(Path(vec![0.5; 3]).points().is_none());
        assert!(Path(vec![f32::NAN; PATH_POINTS]).points().is_none());
        assert!(Path::default().points().is_none());
    }

    #[test]
    fn the_clock_notices_starts_and_jumps_only() {
        let mut clock = BeatClock::default();
        assert_eq!(clock.jumped_to(None, 0.1), None);
        assert_eq!(clock.jumped_to(Some(4.0), 0.1), Some(4.0));
        assert_eq!(clock.jumped_to(Some(4.1), 0.1), None);
        // A tempo change within a block is close enough.
        assert_eq!(clock.jumped_to(Some(4.21), 0.1), None);
        assert_eq!(clock.jumped_to(Some(2.0), 0.1), Some(2.0));
        assert_eq!(clock.jumped_to(Some(2.1), 0.1), None);
        assert_eq!(clock.jumped_to(None, 0.1), None);
        assert_eq!(clock.jumped_to(Some(2.2), 0.1), Some(2.2));
    }
}
