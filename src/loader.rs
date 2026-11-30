//! Audio file decoding (symphonia) and sample-rate conversion. Runs on a background thread.

use crate::analysis::{MAX_CHANNELS, MAX_SECONDS};
use std::fs::File;
use std::io::Cursor;
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub struct Decoded {
    /// De-interleaved, at most [`MAX_CHANNELS`] channels.
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: f32,
    /// True if the file was longer than [`MAX_SECONDS`] and got cut.
    pub truncated: bool,
}

/// Decode any format symphonia knows (WAV, FLAC, AIFF, MP3, Ogg Vorbis) to f32.
pub fn decode_file(path: &Path) -> Result<Decoded, String> {
    let file = File::open(path).map_err(|e| format!("Can't open file: {e}"))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    decode(Box::new(file), ext)
}

/// Decode the contents of an audio file.
pub fn decode_bytes(bytes: Vec<u8>, ext: &str) -> Result<Decoded, String> {
    decode(Box::new(Cursor::new(bytes)), ext)
}

fn decode(source: Box<dyn MediaSource>, ext: &str) -> Result<Decoded, String> {
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("Unsupported or corrupt audio file: {e}"))?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or("File has no audio track")?
        .clone();
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or("Unknown sample rate")? as f32;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("No decoder for this codec: {e}"))?;

    let max_frames = (MAX_SECONDS * sample_rate) as usize;
    let mut interleaved: Vec<f32> = Vec::new();
    let mut num_channels = 0usize;
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut truncated = false;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(format!("Read error: {e}")),
        };
        if packet.track_id() != track.id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // Skip a corrupt packet rather than failing the whole file.
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(format!("Decode error: {e}")),
        };
        let buf = sample_buf.get_or_insert_with(|| {
            num_channels = decoded.spec().channels.count();
            SampleBuffer::new(decoded.capacity() as u64, *decoded.spec())
        });
        buf.copy_interleaved_ref(decoded);
        interleaved.extend_from_slice(buf.samples());
        if num_channels > 0 && interleaved.len() / num_channels >= max_frames {
            interleaved.truncate(max_frames * num_channels);
            truncated = true;
            break;
        }
    }

    if num_channels == 0 || interleaved.is_empty() {
        return Err("File contains no audio".into());
    }

    let frames = interleaved.len() / num_channels;
    let out_channels = num_channels.min(MAX_CHANNELS);
    let mut channels = vec![Vec::with_capacity(frames); out_channels];
    for frame in interleaved.chunks_exact(num_channels) {
        if num_channels > MAX_CHANNELS {
            // Surround etc.: fold odd channels left and even channels right.
            let (mut l, mut r) = (0.0, 0.0);
            for (i, s) in frame.iter().enumerate() {
                if i % 2 == 0 { l += s } else { r += s }
            }
            let scale = 2.0 / num_channels as f32;
            channels[0].push(l * scale);
            channels[1].push(r * scale);
        } else {
            for (c, s) in frame.iter().enumerate() {
                channels[c].push(*s);
            }
        }
    }

    Ok(Decoded {
        channels,
        sample_rate,
        truncated,
    })
}

/// Band-limited resampling with a Kaiser-windowed sinc, one filter row per output phase.
/// Flat to about 20 kHz at 44.1 kHz, with everything past the lower Nyquist down by 80 dB or more.
pub fn resample(input: &[f32], from_sr: f32, to_sr: f32) -> Vec<f32> {
    /// Zero crossings on each side of the sinc.
    const ZEROS: f64 = 64.0;
    const KAISER_BETA: f64 = 9.0;
    /// Puts the filter's transition band just below the lower of the two Nyquist rates.
    const CUTOFF: f64 = 0.955;

    if (from_sr - to_sr).abs() < 0.5 {
        return input.to_vec();
    }
    let (from, to) = (from_sr.round() as usize, to_sr.round() as usize);
    let div = gcd(from, to);
    let (step, phases) = (from / div, to / div);

    let scale = (to as f64 / from as f64).min(1.0);
    let half = ZEROS / scale;
    let reach = half.ceil() as usize;
    let taps = 2 * reach;
    let cutoff = scale * CUTOFF;
    let mut rows = Vec::with_capacity(phases * taps);
    for phase in 0..phases {
        let frac = phase as f64 / phases as f64;
        let row = (0..taps).map(|i| {
            // Distance from the output sample to this input sample.
            let d = i as f64 - (reach as f64 - 1.0) - frac;
            let w = (d / half).clamp(-1.0, 1.0);
            let window = bessel_i0(KAISER_BETA * (1.0 - w * w).sqrt()) / bessel_i0(KAISER_BETA);
            let x = std::f64::consts::PI * cutoff * d;
            let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
            (cutoff * sinc * window) as f32
        });
        rows.extend(row);
    }

    let mut padded = vec![0.0f32; input.len() + taps + 1];
    padded[reach..reach + input.len()].copy_from_slice(input);
    let out_len = (input.len() * phases / step).max(1);
    (0..out_len)
        .map(|j| {
            let pos = j * step;
            // In `padded`, input sample i sits at i + reach; the row starts reach - 1 before it.
            let start = pos / phases + 1;
            let row = &rows[pos % phases * taps..][..taps];
            dot(&padded[start..start + taps], row)
        })
        .collect()
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..60 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
        if term < sum * 1e-12 {
            break;
        }
    }
    sum
}

/// Summed in lanes so the compiler can vectorise it.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut lanes = [0.0f32; 8];
    let (ca, cb) = (a.chunks_exact(8), b.chunks_exact(8));
    let rest: f32 = ca.remainder().iter().zip(cb.remainder()).map(|(x, y)| x * y).sum();
    for (x, y) in ca.zip(cb) {
        for i in 0..8 {
            lanes[i] += x[i] * y[i];
        }
    }
    lanes.iter().sum::<f32>() + rest
}

/// Min/max pairs of the mono mix, for drawing the waveform.
pub fn overview(channels: &[Vec<f32>], buckets: usize) -> Vec<(f32, f32)> {
    let len = channels[0].len();
    let scale = 1.0 / channels.len() as f32;
    (0..buckets)
        .map(|b| {
            let lo = b * len / buckets;
            let hi = ((b + 1) * len / buckets).max(lo + 1).min(len);
            let (mut mn, mut mx) = (0.0f32, 0.0f32);
            for i in lo..hi {
                let s: f32 = channels.iter().map(|c| c[i]).sum::<f32>() * scale;
                mn = mn.min(s);
                mx = mx.max(s);
            }
            (mn, mx)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_preserves_sine_frequency() {
        let sig: Vec<f32> = (0..44_100)
            .map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / 44_100.0).sin())
            .collect();
        let out = resample(&sig, 44_100.0, 48_000.0);
        assert!((out.len() as i64 - 48_000).abs() <= 1);
        let zc = out.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((zc as i64 - 1000).abs() <= 2);
    }

    fn sine(freq: f32, sr: f32) -> Vec<f32> {
        (0..sr as usize)
            .map(|i| (std::f64::consts::TAU * freq as f64 * i as f64 / sr as f64).sin() as f32)
            .collect()
    }

    /// Level in dB re. a full-scale sine, away from the ends.
    fn level_db(x: &[f32]) -> f32 {
        let mid = &x[x.len() / 4..x.len() * 3 / 4];
        10.0 * (2.0 * mid.iter().map(|v| v * v).sum::<f32>() / mid.len() as f32).max(1e-20).log10()
    }

    #[test]
    fn downsampling_does_not_alias() {
        for (freq, from, to) in [(30_000.0, 96_000.0, 44_100.0), (25_000.0, 96_000.0, 48_000.0), (23_500.0, 48_000.0, 44_100.0)] {
            let db = level_db(&resample(&sine(freq, from), from, to));
            assert!(db < -80.0, "{freq} Hz at {from} -> {to}: {db} dB");
        }
    }

    #[test]
    fn resampling_keeps_audible_sines_exact() {
        for (freq, from, to) in [
            (440.0, 44_100.0, 48_000.0),
            (15_000.0, 44_100.0, 48_000.0),
            (15_000.0, 96_000.0, 44_100.0),
            (18_000.0, 48_000.0, 96_000.0),
            (19_000.0, 44_100.0, 192_000.0),
        ] {
            let out = resample(&sine(freq, from), from, to);
            let diff: Vec<f32> = out.iter().zip(sine(freq, to)).map(|(a, b)| a - b).collect();
            let db = level_db(&diff);
            assert!(db < -70.0, "{freq} Hz at {from} -> {to}: error {db} dB");
        }
    }
}
