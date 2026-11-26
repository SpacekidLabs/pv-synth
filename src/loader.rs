//! Audio file decoding (symphonia) and sample-rate conversion. Runs on a background thread.

use crate::analysis::{MAX_CHANNELS, MAX_SECONDS};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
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
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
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

/// Catmull-Rom resampling. Good enough for pre-processing material that is about to be
/// spectrally smeared anyway, and avoids another dependency.
pub fn resample(input: &[f32], from_sr: f32, to_sr: f32) -> Vec<f32> {
    if (from_sr - to_sr).abs() < 0.5 || input.len() < 4 {
        return input.to_vec();
    }
    let ratio = from_sr as f64 / to_sr as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let at = |i: isize| -> f32 { input[i.clamp(0, input.len() as isize - 1) as usize] };
    (0..out_len)
        .map(|j| {
            let pos = j as f64 * ratio;
            let i = pos.floor() as isize;
            let t = (pos - i as f64) as f32;
            let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
            p1 + 0.5
                * t
                * (p2 - p0
                    + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
        })
        .collect()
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
}
