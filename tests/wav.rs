//! Loads a WAV file the way the plugin does (decode, resample, analyse) and renders it in NOTES and DRONE mode.
use pvsynth::{
    analysis::Analysis,
    engine::{Engine, EnvParams, HopParams},
    loader::{decode_file, resample},
};
use std::f32::consts::TAU;
use std::path::PathBuf;

const FILE_RATE: u32 = 44_100;
const HOST_RATE: f32 = 48_000.0;
const BLOCK: usize = 512;

/// Half a second of 16-bit stereo: 330 Hz left, 440 Hz right. Deleted when dropped.
struct TempWav(PathBuf);
impl TempWav {
    fn new(name: &str) -> Self {
        let mut data = Vec::new();
        for i in 0..FILE_RATE / 2 {
            let t = i as f32 / FILE_RATE as f32;
            for hz in [330.0, 440.0] {
                let sample = (0.5 * (TAU * hz * t).sin() * i16::MAX as f32) as i16;
                data.extend(sample.to_le_bytes());
            }
        }
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // PCM
        wav.extend(2u16.to_le_bytes()); // channels
        wav.extend(FILE_RATE.to_le_bytes());
        wav.extend((FILE_RATE * 4).to_le_bytes());
        wav.extend(4u16.to_le_bytes()); // bytes per frame
        wav.extend(16u16.to_le_bytes()); // bits
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        let path = std::env::temp_dir().join(format!("pvsynth-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, wav).unwrap();
        Self(path)
    }
}
impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn load(wav: &TempWav) -> Engine {
    let decoded = decode_file(&wav.0).unwrap();
    assert_eq!(decoded.channels.len(), 2);
    assert_eq!(decoded.sample_rate, FILE_RATE as f32);
    assert!(!decoded.truncated);
    let channels: Vec<Vec<f32>> = decoded
        .channels
        .iter()
        .map(|c| resample(c, decoded.sample_rate, HOST_RATE))
        .collect();
    let mut engine = Engine::new();
    assert!(!engine.has_sample());
    engine.set_analysis(Box::new(Analysis::compute(&channels, 2048, HOST_RATE)));
    assert!(engine.has_sample());
    engine
}

fn params() -> HopParams {
    HopParams {
        speed: 1.0,
        freeze: false,
        transient_preserve: 0.5,
        noise_threshold: 0.0,
        incoherence: 0.0,
        ..Default::default()
    }
}

/// Renders blocks, checks every sample is finite, and returns each channel's loudest one.
fn render(engine: &mut Engine, blocks: usize) -> [f32; 2] {
    let (p, env) = (params(), EnvParams::from_ms(5.0, 50.0, HOST_RATE));
    let mut peak = [0.0f32; 2];
    for i in 0..blocks * BLOCK {
        let frame = engine.next_frame(&p, &env);
        for (peak, sample) in peak.iter_mut().zip(frame) {
            assert!(sample.is_finite(), "not finite at sample {i}");
            *peak = peak.max(sample.abs());
        }
    }
    peak
}

#[test]
fn a_wav_plays_in_notes_mode() {
    let mut engine = load(&TempWav::new("notes"));
    assert_eq!(render(&mut engine, 4), [0.0; 2], "sound before a note");
    engine.note_on(60, 0, None, 0.8, 1.0, Some(0.0), &params());
    assert_eq!(engine.active_voices(), 1);
    let peak = render(&mut engine, 20);
    assert!(peak.iter().all(|p| (0.05..=1.0).contains(p)), "peak {peak:?}");
    engine.note_off(60, 0, None);
    render(&mut engine, 20);
    assert_eq!(engine.active_voices(), 0);
}

#[test]
fn a_wav_plays_in_drone_mode() {
    let mut engine = load(&TempWav::new("drone"));
    engine.set_drone(true, &params());
    let peak = render(&mut engine, 40);
    assert!(peak.iter().all(|p| (0.05..=1.0).contains(p)), "peak {peak:?}");
}
