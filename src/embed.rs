//! The sample's audio as it's stored in the project, so a project never depends on the file.
//!
//! Compressed files (MP3, Ogg, FLAC) are stored as they are. Everything else is packed without
//! loss: fixed linear prediction and Rice codes, as in FLAC, on the samples as integers (or on the
//! float bit patterns, when the file isn't 24-bit or less).

use crate::analysis::{MAX_CHANNELS, MAX_SECONDS};
use crate::loader::{self, Decoded};
use base64::prelude::{Engine as _, BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct EmbeddedAudio {
    format: Format,
    /// Base64.
    data: Arc<str>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Format {
    /// An audio file, with its extension.
    File(String),
    Packed,
}

impl std::fmt::Debug for EmbeddedAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "EmbeddedAudio({:?}, {} bytes)", self.format, self.data.len())
    }
}

impl EmbeddedAudio {
    /// Decode an audio file and prepare it for the project.
    pub fn from_file(path: &Path) -> Result<(Self, Decoded), String> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if matches!(ext.as_str(), "mp3" | "ogg" | "flac") {
            let bytes = std::fs::read(path).map_err(|e| format!("Can't open file: {e}"))?;
            let decoded = loader::decode_bytes(bytes.clone(), &ext)?;
            // Unless it's a long file cut to a short sample.
            let samples = decoded.channels.len() * decoded.channels[0].len();
            let audio = if bytes.len() < samples * 2 {
                Self::new(Format::File(ext), &bytes)
            } else {
                Self::new(Format::Packed, &pack(&decoded))
            };
            return Ok((audio, decoded));
        }
        let decoded = loader::decode_file(path)?;
        Ok((Self::new(Format::Packed, &pack(&decoded)), decoded))
    }

    fn new(format: Format, bytes: &[u8]) -> Self {
        Self {
            format,
            data: BASE64_STANDARD.encode(bytes).into(),
        }
    }

    pub fn decode(&self) -> Result<Decoded, String> {
        let damaged = || "The sample saved in the project is damaged".to_string();
        let bytes = BASE64_STANDARD.decode(self.data.as_bytes()).map_err(|_| damaged())?;
        match &self.format {
            Format::File(ext) => loader::decode_bytes(bytes, ext),
            Format::Packed => unpack(&bytes).ok_or_else(damaged),
        }
    }
}

/// Samples per block; each block picks its own predictor and Rice parameter.
const BLOCK: usize = 4096;
/// Unary prefixes this long introduce a raw 32-bit value.
const ESCAPE: u32 = 32;
const INT_SCALE: f32 = 8_388_608.0; // 2^23: every 24-bit sample is a whole number of these.

fn pack(audio: &Decoded) -> Vec<u8> {
    let exact = |x: f32| {
        let i = (x * INT_SCALE) as i32;
        (i as f32 / INT_SCALE).to_bits() == x.to_bits()
    };
    let int = audio.channels.iter().flatten().all(|&x| x.abs() <= 1.0 && exact(x));
    let mapped: Vec<Vec<i32>> = audio
        .channels
        .iter()
        .map(|c| c.iter().map(|&x| if int { (x * INT_SCALE) as i32 } else { float_to_int(x) }).collect())
        .collect();
    // 16-bit files leave the low bits empty.
    let used = mapped.iter().flatten().fold(0, |used, &x| used | x);
    let shift = if int && used != 0 { used.trailing_zeros() } else { 0 };

    let mut out = vec![1, int as u8, shift as u8, audio.channels.len() as u8, audio.truncated as u8];
    out.extend(audio.sample_rate.to_le_bytes());
    out.extend((mapped[0].len() as u64).to_le_bytes());
    let mut bits = BitWriter { out, acc: 0, n: 0 };
    for channel in &mapped {
        let mut history = [0i32; 3];
        for block in channel.chunks(BLOCK) {
            // The predictor that leaves the least to code.
            let (order, total) = (0..4)
                .map(|order| {
                    let mut h = history;
                    let total: u64 = block.iter().map(|&x| zigzag(residual(&mut h, order, x >> shift)) as u64).sum();
                    (order, total)
                })
                .min_by_key(|&(_, total)| total)
                .unwrap();
            let k = (total / block.len() as u64).max(1).ilog2().min(31);
            bits.write(order as u64, 2);
            bits.write(k as u64, 5);
            for &x in block {
                bits.rice(zigzag(residual(&mut history, order, x >> shift)), k);
            }
        }
    }
    bits.finish()
}

fn unpack(bytes: &[u8]) -> Option<Decoded> {
    let (header, body) = bytes.split_at_checked(17)?;
    let [version, int, shift, channels, truncated] = header[..5].try_into().unwrap();
    let sample_rate = f32::from_le_bytes(header[5..9].try_into().unwrap());
    let frames = u64::from_le_bytes(header[9..17].try_into().unwrap());
    let sane = version == 1
        && shift < 32
        && (1..=MAX_CHANNELS).contains(&(channels as usize))
        && (1_000.0..1_000_000.0).contains(&sample_rate)
        && (1..=(MAX_SECONDS * sample_rate) as u64 + 1).contains(&frames);
    if !sane {
        return None;
    }
    let mut bits = BitReader { bytes: body, acc: 0, n: 0 };
    let channels = (0..channels)
        .map(|_| {
            let mut out = Vec::new();
            let mut history = [0i32; 3];
            while out.len() < frames as usize {
                let order = bits.read(2)? as usize;
                let k = bits.read(5)?;
                for _ in 0..BLOCK.min(frames as usize - out.len()) {
                    let x = restore(&mut history, order, unzigzag(bits.rice(k)?)).wrapping_shl(shift as u32);
                    out.push(if int != 0 { x as f32 / INT_SCALE } else { int_to_float(x) });
                }
            }
            Some(out)
        })
        .collect::<Option<_>>()?;
    Some(Decoded {
        channels,
        sample_rate,
        truncated: truncated != 0,
    })
}

/// Reorders float bit patterns so that close values give close integers.
fn float_to_int(x: f32) -> i32 {
    let bits = x.to_bits() as i32;
    if bits < 0 { bits ^ i32::MAX } else { bits }
}

fn int_to_float(x: i32) -> f32 {
    f32::from_bits(if x < 0 { x ^ i32::MAX } else { x } as u32)
}

fn predict(h: &[i32; 3], order: usize) -> i32 {
    match order {
        0 => 0,
        1 => h[0],
        2 => h[0].wrapping_mul(2).wrapping_sub(h[1]),
        _ => h[0].wrapping_sub(h[1]).wrapping_mul(3).wrapping_add(h[2]),
    }
}

fn residual(h: &mut [i32; 3], order: usize, x: i32) -> i32 {
    let r = x.wrapping_sub(predict(h, order));
    *h = [x, h[0], h[1]];
    r
}

fn restore(h: &mut [i32; 3], order: usize, r: i32) -> i32 {
    let x = r.wrapping_add(predict(h, order));
    *h = [x, h[0], h[1]];
    x
}

fn zigzag(x: i32) -> u32 {
    ((x << 1) ^ (x >> 31)) as u32
}

fn unzigzag(x: u32) -> i32 {
    (x >> 1) as i32 ^ -((x & 1) as i32)
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    /// `count` is at most 32.
    fn write(&mut self, value: u64, count: u32) {
        self.acc = (self.acc << count) | value;
        self.n += count;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
        self.acc &= (1 << self.n) - 1;
    }

    fn rice(&mut self, value: u32, k: u32) {
        let q = value >> k;
        if q < ESCAPE {
            // q ones, a zero, then the low bits.
            self.write((1 << q) - 1, q);
            self.write(0, 1);
            self.write((value as u64) & ((1 << k) - 1), k);
        } else {
            self.write((1 << ESCAPE) - 1, ESCAPE);
            self.write(value as u64, 32);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.write(0, 8 - self.n);
        }
        self.out
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    acc: u64,
    n: u32,
}

impl BitReader<'_> {
    /// `count` is at most 32.
    fn read(&mut self, count: u32) -> Option<u32> {
        while self.n < count {
            let (&byte, rest) = self.bytes.split_first()?;
            self.bytes = rest;
            self.acc = (self.acc << 8) | byte as u64;
            self.n += 8;
        }
        self.n -= count;
        let value = self.acc >> self.n;
        self.acc &= (1 << self.n) - 1;
        Some(value as u32)
    }

    fn rice(&mut self, k: u32) -> Option<u32> {
        let mut q = 0;
        while q < ESCAPE && self.read(1)? == 1 {
            q += 1;
        }
        if q == ESCAPE {
            return self.read(32);
        }
        Some(q.wrapping_shl(k) | self.read(k)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as f32 / u32::MAX as f32 * 2.0 - 1.0
            })
            .collect()
    }

    /// A decaying tone with a little noise.
    fn music(len: usize, seed: u32) -> Vec<f32> {
        noise(len, seed)
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let t = i as f32 / 48_000.0;
                (t * 2_000.0).sin() * 0.5 * (-t).exp() + n * 0.002
            })
            .collect()
    }

    fn roundtrip(channels: Vec<Vec<f32>>) -> usize {
        let audio = Decoded { channels, sample_rate: 48_000.0, truncated: true };
        let packed = pack(&audio);
        let back = unpack(&packed).unwrap();
        assert_eq!((back.sample_rate, back.truncated), (48_000.0, true));
        assert_eq!(back.channels.len(), audio.channels.len());
        for (a, b) in audio.channels.iter().zip(&back.channels) {
            assert_eq!(a.len(), b.len());
            assert!(a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits()));
        }
        packed.len()
    }

    fn quantised(x: Vec<f32>, bits: u32) -> Vec<f32> {
        let scale = (1 << (bits - 1)) as f32;
        x.iter().map(|v| (v * scale).floor() / scale).collect()
    }

    #[test]
    fn packing_is_lossless() {
        let n = 3 * BLOCK + 17;
        roundtrip(vec![noise(n, 1)]);
        roundtrip(vec![noise(n, 1), music(n, 2)]);
        for bits in [8, 16, 24] {
            roundtrip(vec![quantised(noise(n, 3), bits), quantised(music(n, 4), bits)]);
        }
        roundtrip(vec![vec![0.0; n]]);
        roundtrip(vec![vec![-0.0, 0.0, 1.0, -1.0, 1.5, -7.0e30, 1.0e-42, f32::MAX]]);
        roundtrip(vec![vec![1.0, -1.0, 1.0, -1.0, 0.0, 1.0 - 1.0 / 32_768.0]]);
        roundtrip(vec![vec![0.25]]);
    }

    #[test]
    fn packing_makes_16_bit_music_smaller() {
        let n = 48_000;
        let size = roundtrip(vec![quantised(music(n, 5), 16)]);
        assert!(size < n * 2 * 3 / 4, "{size} bytes for {n} samples");
        // Noise doesn't grow.
        let size = roundtrip(vec![quantised(noise(n, 6), 16)]);
        assert!(size < n * 2 * 21 / 20, "{size} bytes for {n} samples");
    }

    #[test]
    fn damaged_data_is_an_error() {
        let audio = Decoded { channels: vec![music(9_000, 7)], sample_rate: 48_000.0, truncated: false };
        let packed = pack(&audio);
        for len in [0, 5, 17, packed.len() / 2] {
            assert!(unpack(&packed[..len]).is_none());
        }
        let mut huge = packed.clone();
        huge[9..17].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(unpack(&huge).is_none());
        let bad = EmbeddedAudio { format: Format::Packed, data: "not base64!".into() };
        assert!(bad.decode().is_err());
    }
}
