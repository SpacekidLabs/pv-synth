//! PV Synth — a real-time phase vocoder instrument.
//!
//! Load a sample, scrub through it, freeze it into a drone, and dial phase coherence from
//! crisp (horizontal + vertical phase locking) to a diffuse PaulStretch-style wash.
//!
//! Threading:
//! * GUI / host thread: parameters, file picker, waveform display.
//! * Background task: decode → resample → [`analysis::Analysis::compute`] → push `Box<Analysis>`
//!   through a lock-free `rtrb` queue.
//! * Audio thread: pops the new analysis, swaps it into the [`engine::Engine`] and pushes the old
//!   one back through a second queue so it is freed off the audio thread. No allocation, locks or
//!   I/O happen in `process()` (enable the `assert_process_allocs` feature to verify).

pub mod analysis;
pub mod editor;
pub mod embed;
pub mod engine;
pub mod fx;
mod fx_page;
pub mod gesture;
mod folders;
pub mod library;
pub mod loader;
mod mod_page;
pub mod modulation;
pub mod pitch;
pub mod stft;
pub mod tuning;
mod update_check;

use analysis::Analysis;
use atomic_float::AtomicF32;
use embed::EmbeddedAudio;
use engine::{Engine, EnvParams, HopParams, MAX_VOICES};
use gesture::{BeatClock, PATH_POINTS};
use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// For hosts that don't say.
const DEFAULT_TEMPO: f32 = 120.0;
const OVERVIEW_BUCKETS: usize = 1200;
const AUDIO_EXTENSIONS: [&str; 6] = ["wav", "flac", "aif", "aiff", "mp3", "ogg"];

#[derive(Enum, Debug, PartialEq, Eq, Clone, Copy)]
pub enum VoiceMode {
    /// Every note gets its own voice.
    #[name = "Poly"]
    Poly,
    /// One voice; a new note while one is held moves it there (legato).
    #[name = "Mono"]
    Mono,
}

/// The output never goes over this (-0.3 dBFS).
const CEILING: f32 = 0.966;

/// Into the FX chain 12 dB down, and back up after it. PV Synth's factory samples sit around
/// −15 to −9 dBFS RMS per voice (and chords sum higher), while MULTI's signature effects are
/// calibrated for −18 dBFS RMS. Padding by 0.25 (−12 dB, an exact power of 2 in float) keeps
/// DIODE, PHASER, CHORUS, DELAY and REVERB in their sweet spot without premature saturation.
const FX_PAD: f32 = 0.25;

/// Safety limiter on the output: never over the ceiling. It turns down at once (both channels
/// together) and comes back slowly. `gain` is its state, 1 = not limiting.
pub(crate) fn limit(gain: &mut f32, l: f32, r: f32, release: f32) -> (f32, f32) {
    let peak = l.abs().max(r.abs());
    if peak * *gain > CEILING {
        *gain = CEILING / peak;
    } else {
        *gain += (1.0f32.min(CEILING / peak.max(1e-9)) - *gain).max(0.0) * release;
    }
    if !gain.is_finite() {
        *gain = 1.0;
    }
    let g = *gain;
    let l = if l.is_finite() { (l * g).clamp(-CEILING, CEILING) } else { 0.0 };
    let r = if r.is_finite() { (r * g).clamp(-CEILING, CEILING) } else { 0.0 };
    (l, r)
}

#[derive(Enum, Debug, PartialEq, Eq, Clone, Copy)]
pub enum PlayMode {
    /// MIDI notes start voices, transposed relative to the root note.
    #[name = "MIDI Notes"]
    Notes,
    /// One voice plays continuously; MIDI notes are ignored.
    #[name = "Drone"]
    Drone,
}

/// How Morph moves from sample A to sample B.
#[derive(Enum, Debug, PartialEq, Eq, Clone, Copy)]
pub enum MorphMode {
    /// Both samples' partials, A's fading as B's come in, under formants that glide.
    #[name = "Blend"]
    Blend,
    /// A's partials and motion, coloured by B's formants.
    #[name = "Colour"]
    Colour,
}

/// What the playhead does at the end of the loop region.
#[derive(Enum, Debug, PartialEq, Eq, Clone, Copy)]
pub enum LoopMode {
    #[name = "Loop"]
    Loop,
    #[name = "Ping-pong"]
    PingPong,
    #[name = "One-shot"]
    OneShot,
}

fn is_audio_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// What the user loaded; saved with the project so the sample comes back on reload.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SampleSettings {
    /// Where the sample came from. Only its name matters once `audio` is there.
    pub path: Option<String>,
    pub fft_size: usize,
    /// The sample itself. Projects saved by version 0.2 and earlier have only the path.
    #[serde(default)]
    pub audio: Option<EmbeddedAudio>,
}

impl Default for SampleSettings {
    fn default() -> Self {
        Self {
            path: None,
            fft_size: 2048,
            audio: None,
        }
    }
}

fn title_case(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_string() + &c.as_str().to_lowercase())
        .unwrap_or_default()
}

/// One effect on the FX tab (the five free SpaceKidLabs signature effects).
#[derive(Params)]
pub struct FxParams {
    #[id = "on"]
    pub on: BoolParam,
    #[id = "mode"]
    pub mode: IntParam,
    #[id = "k1"]
    pub k1: FloatParam,
    #[id = "k2"]
    pub k2: FloatParam,
    #[id = "k3"]
    pub k3: FloatParam,
    #[id = "k4"]
    pub k4: FloatParam,
    #[id = "mix"]
    pub mix: FloatParam,
}

impl FxParams {
    fn new(i: usize) -> Self {
        let s = &fx::SPECS[i];
        let knob = |j: usize| {
            let k = s.knobs[j];
            let fmt = k.fmt;
            let mut p = FloatParam::new(
                format!("{} {}", s.name, title_case(k.name)),
                k.def,
                fx::knob_range(&k),
            )
            .with_smoother(SmoothingStyle::Linear(30.))
            .with_value_to_string(Arc::new(move |v| fx::text(fmt, v)));
            if k.step > 0. {
                p = p.with_step_size(k.step);
            }
            p
        };
        let modes = s.modes;
        Self {
            // Active when slotted; unslotted effects stay off until added to a slot.
            on: BoolParam::new(format!("{} on", s.name), true),
            mode: IntParam::new(
                format!("{} mode", s.name),
                s.def_mode as i32,
                IntRange::Linear {
                    min: 0,
                    max: s.modes.len() as i32 - 1,
                },
            )
            .with_value_to_string(Arc::new(move |v| {
                modes[(v.max(0) as usize).min(modes.len() - 1)].to_string()
            })),
            k1: knob(0),
            k2: knob(1),
            k3: knob(2),
            k4: knob(3),
            mix: FloatParam::new(
                format!("{} mix", s.name),
                s.mix,
                FloatRange::Linear { min: 0., max: 100. },
            )
            .with_smoother(SmoothingStyle::Linear(30.))
            .with_step_size(0.1)
            .with_value_to_string(Arc::new(|v| format!("{v:.0}%"))),
        }
    }

    pub fn knob(&self, j: usize) -> &FloatParam {
        match j {
            0 => &self.k1,
            1 => &self.k2,
            2 => &self.k3,
            _ => &self.k4,
        }
    }
}

#[derive(Params)]
pub struct PvParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
    #[persist = "sample"]
    pub sample: Arc<RwLock<SampleSettings>>,
    /// Sample B, for Morph. Its FFT size follows A's.
    #[persist = "sample-b"]
    pub sample_b: Arc<RwLock<SampleSettings>>,
    #[persist = "gesture"]
    pub gesture_path: Arc<RwLock<gesture::Path>>,
    /// The library sound last picked or saved (shown in the header). Empty if none.
    #[persist = "sound-name"]
    pub sound_name: Arc<RwLock<String>>,
    /// Which signature effect sits in each of the five FX slots (0 = empty, 1..=N = effect + 1).
    #[persist = "fx-slots"]
    pub fx_slots: Arc<RwLock<[u8; fx::SLOTS]>>,
    /// The five free SpaceKidLabs signature effects (DIODE, CHORUS, DELAY, REVERB, PHASER).
    #[nested(array, group = "FX")]
    pub fx: [FxParams; fx::N],
    /// The MOD page: its sources, and an amount for every pair of a source and a target.
    #[nested(id_prefix = "mod", group = "MOD")]
    pub modulation: modulation::ModParams,

    #[id = "position"]
    pub position: FloatParam,
    #[id = "speed"]
    pub speed: FloatParam,
    #[id = "freeze"]
    pub freeze: BoolParam,
    #[id = "transient"]
    pub transient_preserve: FloatParam,
    #[id = "noise"]
    pub noise_threshold: FloatParam,
    #[id = "incoherence"]
    pub incoherence: FloatParam,
    #[id = "gain"]
    pub gain: FloatParam,

    #[id = "mode"]
    pub mode: EnumParam<PlayMode>,
    #[id = "root"]
    pub root_note: IntParam,
    #[id = "retrigger"]
    pub retrigger: BoolParam,
    #[id = "attack"]
    pub attack: FloatParam,
    #[id = "release"]
    pub release: FloatParam,
    #[id = "bend"]
    pub bend_range: IntParam,
    #[id = "drone_pitch"]
    pub drone_pitch: FloatParam,
    #[id = "loop_start"]
    pub loop_start: FloatParam,
    #[id = "loop_end"]
    pub loop_end: FloatParam,
    #[id = "loop_mode"]
    pub loop_mode: EnumParam<LoopMode>,
    #[id = "fine"]
    pub fine: FloatParam,
    #[id = "vel_start"]
    pub velocity_start: FloatParam,
    #[id = "vel_smear"]
    pub velocity_smear: FloatParam,
    #[id = "vel_bright"]
    pub velocity_bright: FloatParam,
    #[id = "formant"]
    pub formant: FloatParam,
    #[id = "gesture"]
    pub gesture: BoolParam,
    #[id = "gesture_sync"]
    pub gesture_sync: BoolParam,
    #[id = "gesture_beats"]
    pub gesture_beats: FloatParam,
    #[id = "gesture_secs"]
    pub gesture_seconds: FloatParam,
    #[id = "spread"]
    pub spread: FloatParam,
    #[id = "unison"]
    pub unison: IntParam,
    #[id = "detune"]
    pub detune: FloatParam,
    #[id = "width"]
    pub width: FloatParam,
    #[id = "morph"]
    pub morph: FloatParam,
    #[id = "morph_mode"]
    pub morph_mode: EnumParam<MorphMode>,
    #[id = "vel_morph"]
    pub velocity_morph: FloatParam,
    #[id = "voice_mode"]
    pub voice_mode: EnumParam<VoiceMode>,
    #[id = "glide"]
    pub glide: FloatParam,
    /// Hidden, not automatable: the editor bumps it when something that isn't a knob changes
    /// (a sample, sample B, the FFT size, a sound, the gesture), so the host marks the project
    /// as changed and saves it (pv-synth#27).
    #[id = "edits"]
    pub edits: IntParam,
}

fn note_name(note: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[note.rem_euclid(12) as usize], note.div_euclid(12) - 1)
}

/// Name of a note that needn't be a whole semitone, like "D#4 +20 ct" (for the factory tools).
#[cfg(test)]
fn pitch_name(semitones: f32) -> String {
    let note = semitones.round();
    let cents = ((semitones - note) * 100.0).round() as i32;
    if cents == 0 {
        note_name(note as i32)
    } else {
        format!("{} {cents:+} ct", note_name(note as i32))
    }
}

fn ms_param(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(
        name,
        default,
        FloatRange::Skewed {
            min,
            max,
            factor: FloatRange::skew_factor(-2.0),
        },
    )
    .with_unit(" ms")
    .with_value_to_string(Arc::new(|v| format!("{v:.0}")))
}

/// A place in the sample.
fn position_param(name: &str, default: f32) -> FloatParam {
    FloatParam::new(name, default, FloatRange::Linear { min: 0.0, max: 1.0 })
        .with_unit(" %")
        .with_value_to_string(formatters::v2s_f32_percentage(1))
        .with_string_to_value(formatters::s2v_f32_percentage())
}

/// An amount from -100 % to +100 %.
fn bipolar_param(name: &str, default: f32) -> FloatParam {
    FloatParam::new(name, default, FloatRange::Linear { min: -1.0, max: 1.0 })
        .with_step_size(0.01)
        .with_unit(" %")
        .with_value_to_string(Arc::new(|v| format!("{:+.0}", v * 100.0)))
        .with_string_to_value(formatters::s2v_f32_percentage())
}

/// Initial parameter values. `PvParams::default()` uses `ParamDefaults::default()`; the README
/// screenshot renderer builds other looks from it (nih-plug has no public way to set a
/// parameter outside a host).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ParamDefaults {
    pub position: f32,
    pub speed: f32,
    pub freeze: bool,
    pub transient_preserve: f32,
    pub noise_threshold: f32,
    pub incoherence: f32,
    pub gain_db: f32,
    pub mode: PlayMode,
    pub root_note: i32,
    pub retrigger: bool,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub bend_range: i32,
    pub drone_pitch: f32,
    pub loop_start: f32,
    pub loop_end: f32,
    pub loop_mode: LoopMode,
    pub fine_cents: f32,
    pub velocity_start: f32,
    pub velocity_smear: f32,
    pub velocity_bright: f32,
    pub formant: f32,
    pub gesture: bool,
    pub gesture_sync: bool,
    pub gesture_beats: f32,
    pub gesture_seconds: f32,
    pub spread: f32,
    pub unison: i32,
    pub detune_cents: f32,
    pub width: f32,
    pub morph: f32,
    pub morph_mode: MorphMode,
    pub velocity_morph: f32,
    pub voice_mode: VoiceMode,
    pub glide_ms: f32,
}

impl Default for ParamDefaults {
    fn default() -> Self {
        Self {
            position: 0.0,
            speed: 1.0,
            freeze: false,
            transient_preserve: 0.5,
            noise_threshold: 0.0,
            incoherence: 0.0,
            gain_db: 0.0,
            mode: PlayMode::Notes,
            root_note: 60,
            retrigger: true,
            attack_ms: 10.0,
            release_ms: 400.0,
            bend_range: 2,
            drone_pitch: 0.0,
            loop_start: 0.0,
            loop_end: 1.0,
            loop_mode: LoopMode::Loop,
            fine_cents: 0.0,
            velocity_start: 0.0,
            velocity_smear: 0.0,
            velocity_bright: 0.0,
            formant: 0.0,
            gesture: false,
            gesture_sync: false,
            gesture_beats: 4.0,
            gesture_seconds: 2.0,
            spread: 0.0,
            unison: 1,
            detune_cents: 12.0,
            width: 0.5,
            morph: 0.0,
            morph_mode: MorphMode::Blend,
            velocity_morph: 0.0,
            voice_mode: VoiceMode::Poly,
            glide_ms: 0.0,
        }
    }
}

impl Default for PvParams {
    fn default() -> Self {
        Self::from_defaults(ParamDefaults::default())
    }
}

impl PvParams {
    pub(crate) fn from_defaults(d: ParamDefaults) -> Self {
        Self {
            // A new instance opens at the size the user last set; a saved one at its own.
            editor_state: {
                let (w, h) = editor::last_window_size();
                EguiState::from_size(w, h)
            },
            sample: Arc::new(RwLock::new(SampleSettings::default())),
            sample_b: Arc::new(RwLock::new(SampleSettings::default())),
            gesture_path: Arc::new(RwLock::new(gesture::Path::default())),
            sound_name: Arc::new(RwLock::new(String::new())),

            position: position_param("Position", d.position),
            speed: FloatParam::new("Speed", d.speed, FloatRange::Linear { min: -4.0, max: 4.0 })
                .with_step_size(0.01)
                .with_unit("x"),
            freeze: BoolParam::new("Freeze", d.freeze),
            transient_preserve: FloatParam::new(
                "Transient Preserve",
                d.transient_preserve,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
            noise_threshold: FloatParam::new(
                "Noise Threshold",
                d.noise_threshold,
                modulation::noise_range(),
            )
            .with_value_to_string(Arc::new(|v| format!("{v:.4}"))),
            incoherence: FloatParam::new(
                "Incoherence",
                d.incoherence,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
            gain: FloatParam::new(
                "Gain",
                util::db_to_gain(d.gain_db),
                // The bottom of the knob is silence (it stopped at -36 dB).
                modulation::gain_range(),
            )
            // Linear: a logarithmic smoother cannot reach a gain of 0.
            .with_smoother(SmoothingStyle::Linear(50.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_gain_to_db(1))
            .with_string_to_value(formatters::s2v_f32_gain_to_db()),

            mode: EnumParam::new("Mode", d.mode),
            root_note: IntParam::new("Root Note", d.root_note, IntRange::Linear { min: 0, max: 127 })
                .with_value_to_string(Arc::new(note_name)),
            retrigger: BoolParam::new("Retrigger", d.retrigger),
            attack: ms_param("Attack", d.attack_ms, 1.0, 5_000.0),
            release: ms_param("Release", d.release_ms, 5.0, 10_000.0),
            bend_range: IntParam::new("Bend Range", d.bend_range, IntRange::Linear { min: 0, max: 24 })
                .with_unit(" st"),
            drone_pitch: FloatParam::new(
                "Drone Pitch",
                d.drone_pitch,
                FloatRange::Linear { min: -24.0, max: 24.0 },
            )
            .with_step_size(0.01)
            .with_unit(" st")
            .with_value_to_string(Arc::new(|v| format!("{v:+.2}"))),
            loop_start: position_param("Loop Start", d.loop_start),
            loop_end: position_param("Loop End", d.loop_end),
            loop_mode: EnumParam::new("Loop Mode", d.loop_mode),
            fine: FloatParam::new(
                "Fine Tune",
                d.fine_cents,
                FloatRange::Linear { min: -100.0, max: 100.0 },
            )
            .with_step_size(0.1)
            .with_unit(" ct")
            .with_value_to_string(Arc::new(|v| format!("{v:+.1}"))),
            velocity_start: bipolar_param("Velocity to Start", d.velocity_start),
            velocity_smear: bipolar_param("Velocity to Smear", d.velocity_smear),
            velocity_bright: bipolar_param("Velocity to Brightness", d.velocity_bright),
            gesture: BoolParam::new("Gesture", d.gesture),
            gesture_sync: BoolParam::new("Gesture Sync", d.gesture_sync)
                .with_value_to_string(Arc::new(|v| if v { "Beats" } else { "Seconds" }.into()))
                .with_string_to_value(Arc::new(|s| match s.trim().to_ascii_lowercase().as_str() {
                    "beats" => Some(true),
                    "seconds" => Some(false),
                    _ => None,
                })),
            gesture_beats: FloatParam::new(
                "Gesture Length (Beats)",
                d.gesture_beats,
                FloatRange::Skewed { min: 0.25, max: 64.0, factor: FloatRange::skew_factor(-2.0) },
            )
            .with_step_size(0.25)
            .with_unit(" beats")
            .with_value_to_string(formatters::v2s_f32_rounded(2)),
            gesture_seconds: FloatParam::new(
                "Gesture Length (Seconds)",
                d.gesture_seconds,
                FloatRange::Skewed { min: 0.05, max: 60.0, factor: FloatRange::skew_factor(-2.0) },
            )
            .with_unit(" s")
            .with_value_to_string(formatters::v2s_f32_rounded(2)),
            spread: FloatParam::new("Spread", d.spread, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit(" %")
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            unison: IntParam::new(
                "Unison",
                d.unison,
                IntRange::Linear { min: 1, max: engine::MAX_UNISON as i32 },
            )
            .with_value_to_string(Arc::new(|v| if v == 1 { "Off".into() } else { format!("{v}x") }))
            .with_string_to_value(Arc::new(|s| {
                let s = s.trim().trim_end_matches(['x', 'X']);
                if s.eq_ignore_ascii_case("off") { Some(1) } else { s.trim().parse().ok() }
            })),
            detune: FloatParam::new("Detune", d.detune_cents, FloatRange::Linear { min: 0.0, max: 50.0 })
                .with_step_size(0.1)
                .with_unit(" ct")
                .with_value_to_string(formatters::v2s_f32_rounded(1)),
            width: FloatParam::new("Width", d.width, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit(" %")
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            morph: FloatParam::new("Morph", d.morph, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_smoother(SmoothingStyle::Linear(30.0))
                .with_unit(" %")
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            morph_mode: EnumParam::new("Morph Mode", d.morph_mode),
            velocity_morph: bipolar_param("Velocity to Morph", d.velocity_morph),
            edits: IntParam::new("Edits", 0, IntRange::Linear { min: 0, max: 1_000_000 })
                .non_automatable()
                .hide_in_generic_ui(),
            voice_mode: EnumParam::new("Voice Mode", d.voice_mode),
            glide: FloatParam::new(
                "Glide",
                d.glide_ms,
                FloatRange::Skewed { min: 0.0, max: 2000.0, factor: FloatRange::skew_factor(-2.0) },
            )
            .with_step_size(1.0)
            .with_unit(" ms"),
            formant: FloatParam::new("Formant", d.formant, FloatRange::Linear { min: -24.0, max: 24.0 })
                .with_step_size(0.01)
                .with_unit(" st")
                .with_value_to_string(Arc::new(|v| format!("{v:+.2}"))),
            fx_slots: Arc::new(RwLock::new([0; fx::SLOTS])),
            fx: std::array::from_fn(FxParams::new),
            modulation: modulation::ModParams::default(),
        }
    }
}

/// Information about the loaded sample for the GUI.
#[derive(Default)]
pub struct SampleInfo {
    pub status: String,
    pub error: bool,
    pub overview: Vec<(f32, f32)>,
    pub duration_secs: f32,
    /// (normalised position, strength) of each detected onset.
    pub onsets: Vec<(f32, f32)>,
    /// The sample's pitch as a fractional MIDI note, if it seems to have one.
    pub pitch: Option<f32>,
}

/// State shared between the GUI, background loader and audio thread.
pub struct Shared {
    pub playhead: AtomicF32,
    /// Per-voice playheads for the GUI; negative = voice idle or following the master playhead.
    pub voice_playheads: [AtomicF32; MAX_VOICES],
    pub host_sample_rate: AtomicF32,
    pub loading: AtomicBool,
    /// Notes held right now (bit n = MIDI note n, split over two words), from any source.
    pub held_notes: [AtomicU64; 2],
    pub active_voices: AtomicUsize,
    /// Notes are tuned by an MTS-ESP master.
    pub mts_connected: AtomicBool,
    /// The recorded scrub on its way to the audio thread; `path_version` goes up with every new
    /// one, 0 is none.
    path: [AtomicF32; PATH_POINTS],
    path_version: AtomicU32,
    /// A scrub is about to be recorded, or being recorded: the gesture rests so it can be heard.
    pub gesture_armed: AtomicBool,
    /// The host's tempo.
    pub tempo: AtomicF32,
    /// The MOD page's sources, for the editor.
    pub mods: ModView,
    /// Notes played from the editor (computer keyboard / on-screen piano) to the audio thread.
    gui_notes: Mutex<rtrb::Producer<GuiNote>>,
    pub info: Mutex<SampleInfo>,
    /// The same for sample B (`status` empty when there's none).
    pub info_b: Mutex<SampleInfo>,
    /// Each sample's detected pitch as a MIDI note, NaN if it has none: B moves to A's.
    pitch_a: AtomicF32,
    pitch_b: AtomicF32,
    /// (audio, fft size, sample rate) of what's loaded, to skip redundant reloads.
    loaded_key: Mutex<Option<(EmbeddedAudio, usize, u32)>>,
    /// Set by Init: the audio thread drops sample A.
    clear_a: AtomicBool,
    loaded_key_b: Mutex<Option<(EmbeddedAudio, usize, u32)>>,
    /// Held while loading: the host and the user may both ask at once.
    load_lock: Mutex<()>,
    to_audio: Mutex<rtrb::Producer<Box<Analysis>>>,
    /// Sample B, or None to clear it.
    to_audio_b: Mutex<rtrb::Producer<Option<Box<Analysis>>>>,
    garbage: Mutex<rtrb::Consumer<Box<Analysis>>>,
}

/// Where the MOD page's sources are: the newest note's, or the shared ones where a source is set
/// to ALL. They stay where they were once nothing sounds.
#[derive(Default)]
pub struct ModView {
    pub now: [AtomicF32; modulation::SOURCES],
    /// Cycles, steps, values and passes since the start, by source (`f64` bits). ENV: seconds,
    /// below zero since the note was let go.
    turns: [AtomicU64; modulation::SOURCES],
    /// Which movement RANDOM is on.
    pub seed: AtomicU64,
}

impl ModView {
    pub fn turns(&self, source: usize) -> f64 {
        f64::from_bits(self.turns[source].load(Ordering::Relaxed))
    }

    fn show(&self, m: &modulation::Modulation, own: &modulation::Runner, all: &modulation::Runner) {
        use modulation::source as s;
        for (to, v) in self.now.iter().zip(own.now) {
            to.store(v, Ordering::Relaxed);
        }
        self.now[s::WHEEL].store(m.wheel, Ordering::Relaxed);
        let of = |per_note: bool| if per_note { own } else { all };
        let random = of(m.random.per_note);
        for (i, turns) in [
            (s::LFO1, of(m.lfo[0].per_note).lfo[0]),
            (s::LFO2, of(m.lfo[1].per_note).lfo[1]),
            (s::ENV, own.let_go().map_or(own.age, |t| -t - f32::MIN_POSITIVE) as f64),
            (s::STEPS, of(m.steps.per_note).steps),
            (s::RANDOM, random.random),
            (s::GESTURE, of(m.gesture_per_note).gesture),
        ] {
            self.turns[i].store(turns.to_bits(), Ordering::Relaxed);
        }
        self.seed.store(random.seed, Ordering::Relaxed);
    }
}

impl Shared {
    /// Semitones sample B moves by to match A: A's detected pitch (or the root note if it has
    /// none) less B's. Zero if B has no clear pitch.
    pub fn morph_shift(&self, root: f32) -> f32 {
        let a = self.pitch_a.load(Ordering::Relaxed);
        let b = self.pitch_b.load(Ordering::Relaxed);
        if b.is_nan() {
            return 0.0;
        }
        (if a.is_nan() { root } else { a }) - b
    }

    pub fn has_sample_b(&self) -> bool {
        self.info_b.lock().map(|i| !i.overview.is_empty()).unwrap_or(false)
    }
}

/// A note event from the editor. `note == ALL_NOTES_OFF` releases every editor-played note.
#[derive(Clone, Copy, Debug)]
pub struct GuiNote {
    pub note: u8,
    pub velocity: f32,
    pub on: bool,
}
pub const ALL_NOTES_OFF: u8 = 255;
/// MIDI channel used for editor-played notes, outside 0..=15 so they never collide with
/// (or get released by) notes coming from the host.
const GUI_CHANNEL: u8 = 16;

impl Shared {
    /// Send a note from the GUI thread. Silently dropped if the queue is full.
    pub fn send_note(&self, note: GuiNote) {
        if let Ok(mut q) = self.gui_notes.lock() {
            let _ = q.push(note);
        }
    }

    /// Hand a recorded scrub to the audio thread.
    pub fn publish_path(&self, path: &gesture::Path) {
        if let Some(points) = path.points() {
            for (slot, p) in self.path.iter().zip(points) {
                slot.store(*p, Ordering::Relaxed);
            }
            self.path_version.fetch_add(1, Ordering::Release);
        }
    }

    pub fn is_note_held(&self, note: u8) -> bool {
        note < 128
            && self.held_notes[(note / 64) as usize].load(Ordering::Relaxed) & (1u64 << (note % 64))
                != 0
    }
}

pub enum Task {
    /// Load the sample saved in `PvParams::sample` at the current host rate, unless it's already
    /// there (the host re-initialises plugins often).
    Load,
    /// Replace the sample with a file the user picked. If it can't be loaded, the old one stays.
    LoadFile(PathBuf),
    /// The same for sample B.
    LoadFileB(PathBuf),
    /// Take sample B away.
    ClearB,
    /// Init: no samples at all.
    Clear,
}

/// Which sample a load is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    A,
    B,
}

pub struct PvSynth {
    params: Arc<PvParams>,
    shared: Arc<Shared>,
    engine: Engine,
    from_loader: rtrb::Consumer<Box<Analysis>>,
    from_loader_b: rtrb::Consumer<Option<Box<Analysis>>>,
    to_garbage: rtrb::Producer<Box<Analysis>>,
    from_gui: rtrb::Consumer<GuiNote>,
    last_position: f32,
    path_version: u32,
    beat_clock: BeatClock,
    /// Gesture length the beat clock was started with.
    beat_length: f32,
    sample_rate: f32,
    /// Last pitch-bend wheel value in -1..1 (re-scaled whenever the bend range changes).
    bend: f32,
    /// Last mod-wheel value, 0..1.
    wheel: f32,
    /// The output limiter's gain (1 = not limiting).
    limit_gain: f32,
    /// Post-output signature effects chain (DIODE, PHASER, CHORUS, DELAY, REVERB).
    fx_chain: fx::Chain,
    /// Cached slot assignment read from `params.fx_slots`.
    fx_slots: [u8; fx::SLOTS],
    /// Last reported FX latency in samples.
    fx_latency: u32,
    /// Dropped last: says the instance is gone (PVSYNTH_DIAG).
    _gone: Gone,
}

struct Gone;

impl Drop for Gone {
    fn drop(&mut self) {
        #[cfg(test)]
        tests::DROPPED.set(tests::DROPPED.get() + 1);
        diag("drop: done");
    }
}

impl Drop for PvSynth {
    fn drop(&mut self) {
        diag("drop: start");
    }
}

impl PvSynth {
    fn read_fx_slots(&mut self) {
        if let Ok(slots) = self.params.fx_slots.try_read() {
            self.fx_slots = fx::clean_slots(*slots);
        }
    }

    fn fx_settings(&self, steps: u32) -> ([fx::Setting; fx::N], [usize; fx::N]) {
        let mut order = [0usize; fx::N];
        let mut slotted = [false; fx::N];
        let mut n = 0;
        for i in self.fx_slots.iter().filter_map(|&s| fx::slot_fx(s)) {
            order[n] = i;
            slotted[i] = true;
            n += 1;
        }
        for i in 0..fx::N {
            if !slotted[i] {
                order[n] = i;
                n += 1;
            }
        }
        let settings = std::array::from_fn(|i| {
            let f = &self.params.fx[i];
            let k = std::array::from_fn(|j| f.knob(j).smoothed.next_step(steps));
            let mix = f.mix.smoothed.next_step(steps);
            fx::Setting {
                on: slotted[i] && f.on.value(),
                mode: f.mode.value().max(0) as usize,
                k,
                mix,
            }
        });
        (settings, order)
    }
}

impl Default for PvSynth {
    fn default() -> Self {
        diag("default: start");
        let (to_audio, from_loader) = rtrb::RingBuffer::new(4);
        let (to_audio_b, from_loader_b) = rtrb::RingBuffer::new(4);
        let (to_garbage, garbage) = rtrb::RingBuffer::new(16);
        let (gui_notes, from_gui) = rtrb::RingBuffer::new(256);
        let params = PvParams::default();
        diag("default: params made");
        // Standalone builds only: preload a sample given on the environment (handy for testing).
        #[cfg(feature = "standalone")]
        if let Ok(path) = std::env::var("PVSYNTH_SAMPLE") {
            params.sample.write().unwrap().path = Some(path);
        }
        Self {
            params: Arc::new(params),
            shared: Arc::new(Shared {
                playhead: AtomicF32::new(0.0),
                voice_playheads: std::array::from_fn(|_| AtomicF32::new(-1.0)),
                host_sample_rate: AtomicF32::new(48_000.0),
                loading: AtomicBool::new(false),
                held_notes: [AtomicU64::new(0), AtomicU64::new(0)],
                active_voices: AtomicUsize::new(0),
                mts_connected: AtomicBool::new(false),
                path: std::array::from_fn(|_| AtomicF32::new(0.0)),
                path_version: AtomicU32::new(0),
                gesture_armed: AtomicBool::new(false),
                tempo: AtomicF32::new(DEFAULT_TEMPO),
                mods: ModView::default(),
                gui_notes: Mutex::new(gui_notes),
                info: Mutex::new(SampleInfo {
                    status: "No sample loaded".into(),
                    ..Default::default()
                }),
                info_b: Mutex::new(SampleInfo::default()),
                pitch_a: AtomicF32::new(f32::NAN),
                pitch_b: AtomicF32::new(f32::NAN),
                loaded_key: Mutex::new(None),
                clear_a: AtomicBool::new(false),
                loaded_key_b: Mutex::new(None),
                load_lock: Mutex::new(()),
                to_audio: Mutex::new(to_audio),
                to_audio_b: Mutex::new(to_audio_b),
                garbage: Mutex::new(garbage),
            }),
            engine: {
                diag("default: engine");
                let engine = Engine::new();
                diag("default: engine made");
                engine
            },
            from_loader,
            from_loader_b,
            to_garbage,
            from_gui,
            last_position: f32::NAN,
            path_version: 0,
            beat_clock: BeatClock::default(),
            beat_length: 0.0,
            sample_rate: 48_000.0,
            bend: 0.0,
            wheel: 0.0,
            limit_gain: 1.0,
            fx_chain: fx::Chain::new(48_000.0),
            fx_slots: [0; fx::SLOTS],
            fx_latency: 0,
            _gone: Gone,
        }
    }
}

/// Start-up steps on stderr when `PVSYNTH_DIAG` is set, to find where a host crashes
/// (pv-synth#19: pluginval on Windows). Silent otherwise.
fn diag(step: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("PVSYNTH_DIAG").is_some()) {
        eprintln!("[pvsynth] {step}");
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Decode, resample and analyse `file`, or the saved sample if there is none, then hand it to the
/// audio thread. The saved sample changes only when that worked.
/// Runs on a background thread (or synchronously from `initialize()` when restoring a project).
fn run_load(shared: &Shared, params: &PvParams, file: Option<&Path>, slot: Slot) {
    // Free whatever the audio thread has handed back.
    if let Ok(mut g) = shared.garbage.lock() {
        while g.pop().is_ok() {}
    }

    let _busy = shared.load_lock.lock().unwrap();
    let (slot_settings, slot_info, slot_key, slot_pitch) = match slot {
        Slot::A => (&params.sample, &shared.info, &shared.loaded_key, &shared.pitch_a),
        Slot::B => (&params.sample_b, &shared.info_b, &shared.loaded_key_b, &shared.pitch_b),
    };
    let mut settings = slot_settings.read().map(|s| s.clone()).unwrap_or_default();
    // B is analysed at A's size, so their frames line up.
    settings.fft_size = params.sample.read().map(|s| s.fft_size).unwrap_or(settings.fft_size);
    let host_sr = shared.host_sample_rate.load(Ordering::Relaxed);
    let key = |audio: EmbeddedAudio| (audio, settings.fft_size, host_sr as u32);
    let saved = settings.path.as_ref().map(PathBuf::from);
    if file.is_none() {
        match &settings.audio {
            Some(audio) => {
                if slot_key.lock().unwrap().as_ref() == Some(&key(audio.clone())) {
                    return;
                }
            }
            None if saved.is_none() => {
                // A project without a B, after one with: take B away.
                if slot == Slot::B && slot_key.lock().unwrap().is_some() {
                    clear_b(shared);
                }
                return;
            }
            None => {}
        }
    }
    let source = file.map(Path::to_path_buf).or_else(|| saved.clone()).unwrap_or_default();
    let name = file_name(&source);

    shared.loading.store(true, Ordering::Release);
    {
        let mut info = slot_info.lock().unwrap();
        info.status = format!("Analysing {name}…");
        info.error = false;
    }

    let result = match (&settings.audio, file) {
        (Some(audio), None) => audio.decode().map(|decoded| (audio.clone(), decoded)),
        (_, Some(path)) => EmbeddedAudio::from_file(path),
        (None, None) if !source.exists() => Err(format!(
            "the file is missing from {}. Load the sample again to save it in the project.",
            source.parent().unwrap_or(&source).display()
        )),
        (None, None) => EmbeddedAudio::from_file(&source),
    };
    let result = result.map(|(audio, decoded)| {
        let channels: Vec<Vec<f32>> = decoded
            .channels
            .iter()
            .map(|c| loader::resample(c, decoded.sample_rate, host_sr))
            .collect();
        let analysis = Analysis::compute(&channels, settings.fft_size, host_sr);
        let overview = loader::overview(&channels, OVERVIEW_BUCKETS);
        let pitch = pitch::detect(&channels, &analysis);
        (audio, decoded, channels[0].len(), analysis, overview, pitch)
    });

    match result {
        Ok((audio, decoded, len, analysis, overview, pitch)) => {
            let denom = (analysis.num_frames - 1).max(1) as f32;
            let onsets = analysis
                .onset
                .iter()
                .enumerate()
                .filter(|(_, s)| **s > 0.0)
                .map(|(m, s)| (m as f32 / denom, *s))
                .collect();
            let status = format!(
                "{name} — {:.2} s, {} ch, {} Hz{} · {} frames · {} onsets{}",
                len as f32 / host_sr,
                decoded.channels.len(),
                decoded.sample_rate as u32,
                if (decoded.sample_rate - host_sr).abs() > 0.5 {
                    format!(" → {}", host_sr as u32)
                } else {
                    String::new()
                },
                analysis.num_frames,
                analysis.onset_count(),
                if decoded.truncated {
                    format!(" · truncated to {} s", analysis::MAX_SECONDS)
                } else {
                    String::new()
                },
            );

            let pushed = match slot {
                Slot::A => shared.to_audio.lock().unwrap().push(Box::new(analysis)).is_ok(),
                Slot::B => shared.to_audio_b.lock().unwrap().push(Some(Box::new(analysis))).is_ok(),
            };
            let mut info = slot_info.lock().unwrap();
            if pushed {
                slot_pitch.store(pitch.unwrap_or(f32::NAN), Ordering::Relaxed);
                info.status = status;
                info.error = false;
                info.overview = overview;
                info.duration_secs = len as f32 / host_sr;
                info.onsets = onsets;
                info.pitch = pitch;
                *slot_key.lock().unwrap() = Some(key(audio.clone()));
                // Leave the settings alone if the host restored a project meanwhile; its own load
                // comes next.
                let mut sample = slot_settings.write().unwrap();
                if sample.path == settings.path && sample.audio == settings.audio {
                    sample.path = Some(source.to_string_lossy().into());
                    sample.audio = Some(audio);
                }
            } else {
                info.status = "Audio engine busy (is the plugin processing?) — try again".into();
                info.error = true;
            }
        }
        Err(e) => {
            let mut info = slot_info.lock().unwrap();
            let kept = if file.is_some() && !info.overview.is_empty() {
                ". The old sample stays."
            } else {
                ""
            };
            info.status = format!("{name}: {e}{kept}");
            info.error = true;
        }
    }
    shared.loading.store(false, Ordering::Release);
}

/// Take sample B away, everywhere.
fn clear_b(shared: &Shared) {
    if shared.to_audio_b.lock().unwrap().push(None).is_ok() {
        *shared.loaded_key_b.lock().unwrap() = None;
        *shared.info_b.lock().unwrap() = SampleInfo::default();
        shared.pitch_b.store(f32::NAN, Ordering::Relaxed);
    }
}

impl Plugin for PvSynth {
    const NAME: &'static str = "PV Synth";
    const VENDOR: &'static str = "SpaceKidLabs";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: None,
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: None,
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type SysExMessage = ();
    type BackgroundTask = Task;

    fn params(&self) -> Arc<dyn Params> {
        diag("params");
        self.params.clone()
    }

    fn task_executor(&mut self) -> TaskExecutor<Self> {
        diag("task executor");
        let shared = self.shared.clone();
        let params = self.params.clone();
        Box::new(move |task| match task {
            Task::Load => {
                run_load(&shared, &params, None, Slot::A);
                run_load(&shared, &params, None, Slot::B);
            }
            Task::LoadFile(path) => {
                run_load(&shared, &params, Some(&path), Slot::A);
                // A new size for A means B again.
                run_load(&shared, &params, None, Slot::B);
            }
            Task::LoadFileB(path) => run_load(&shared, &params, Some(&path), Slot::B),
            Task::ClearB => {
                let _busy = shared.load_lock.lock().unwrap();
                *params.sample_b.write().unwrap() = SampleSettings::default();
                clear_b(&shared);
            }
            Task::Clear => {
                let _busy = shared.load_lock.lock().unwrap();
                *params.sample.write().unwrap() = SampleSettings::default();
                *params.sample_b.write().unwrap() = SampleSettings::default();
                clear_b(&shared);
                *shared.loaded_key.lock().unwrap() = None;
                *shared.info.lock().unwrap() = SampleInfo::default();
                shared.clear_a.store(true, Ordering::Release);
            }
        })
    }

    fn editor(&mut self, async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        editor::create(self.params.clone(), self.shared.clone(), async_executor)
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        diag("initialize: start");
        self.shared
            .host_sample_rate
            .store(buffer_config.sample_rate, Ordering::Relaxed);
        self.sample_rate = buffer_config.sample_rate;
        if !self.engine.has_tuning() {
            diag("initialize: MTS-ESP");
            if let Some(client) = tuning::MtsClient::new() {
                self.engine.set_tuning(Box::new(client));
            }
            diag("initialize: MTS-ESP done");
        }
        // Restoring a project (or a sample-rate change): load synchronously so offline bounces
        // have the sample from the very first block. `run_load` skips work if nothing changed.
        context.execute(Task::Load);
        diag("initialize: loaded");
        self.shared.publish_path(&self.params.gesture_path.read().unwrap());
        self.fx_chain = fx::Chain::new(buffer_config.sample_rate);
        self.read_fx_slots();
        let (settings, _) = self.fx_settings(1);
        self.fx_chain.settle(
            &settings,
            &fx::Clock { tempo: DEFAULT_TEMPO, beat: None },
        );
        self.fx_latency = self.fx_chain.latency();
        context.set_latency_samples(self.fx_latency);
        diag("initialize: done");
        true
    }

    fn reset(&mut self) {
        diag("reset");
        self.engine.reset();
        self.fx_chain.reset();
        self.limit_gain = 1.0;
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        static FIRST_BLOCK: AtomicBool = AtomicBool::new(true);
        if FIRST_BLOCK.swap(false, Ordering::Relaxed) {
            diag("process: first block");
        }
        // Init: drop sample A (before picking up any sample loaded after it).
        if self.shared.clear_a.swap(false, Ordering::Acquire) {
            if let Some(old) = self.engine.clear_analysis() {
                if let Err(rtrb::PushError::Full(old)) = self.to_garbage.push(old) {
                    std::mem::forget(old);
                }
            }
        }
        // Pick up a freshly analysed sample; send the old one away to be freed elsewhere.
        while let Ok(analysis) = self.from_loader.pop() {
            if let Some(old) = self.engine.set_analysis(analysis) {
                if let Err(rtrb::PushError::Full(old)) = self.to_garbage.push(old) {
                    // Never free on the audio thread; leaking is the lesser evil (and the queue
                    // only fills if a dozen samples are loaded without the GUI ever draining it).
                    std::mem::forget(old);
                }
            }
            self.engine.seek(self.params.position.value());
        }
        while let Ok(b) = self.from_loader_b.pop() {
            if let Some(old) = self.engine.set_analysis_b(b) {
                if let Err(rtrb::PushError::Full(old)) = self.to_garbage.push(old) {
                    std::mem::forget(old);
                }
            }
        }

        // Moving the Position knob (or automating it) scrubs the playhead.
        let pos = self.params.position.value();
        if pos != self.last_position {
            if !self.last_position.is_nan() {
                self.engine.seek(pos);
            }
            self.last_position = pos;
        }

        // A newly recorded scrub, or one from the project.
        let version = self.shared.path_version.load(Ordering::Acquire);
        if version != self.path_version {
            self.path_version = version;
            let points = std::array::from_fn(|i| self.shared.path[i].load(Ordering::Relaxed));
            self.engine.set_path(&points);
        }
        let armed = self.params.editor_state.is_open()
            && self.shared.gesture_armed.load(Ordering::Relaxed);
        let transport = context.transport();
        let tempo = transport.tempo.filter(|t| *t > 0.0).unwrap_or(DEFAULT_TEMPO as f64);
        self.shared.tempo.store(tempo as f32, Ordering::Relaxed);
        let beats_per_sample = tempo / 60.0 / self.sample_rate as f64;
        let synced = self.params.gesture_sync.value();
        let gesture_rate = if synced {
            beats_per_sample / self.params.gesture_beats.value() as f64
        } else {
            1.0 / (self.params.gesture_seconds.value() as f64 * self.sample_rate as f64)
        };
        let gesture = self.params.gesture.value() && !armed;
        // Keep the shared playhead on the host's beats. Notes run from where they start.
        let beats = (gesture && synced && transport.playing)
            .then(|| transport.pos_beats())
            .flatten();
        let block_beats = buffer.samples() as f64 * beats_per_sample;
        let length = self.params.gesture_beats.value();
        if length != self.beat_length {
            self.beat_length = length;
            self.beat_clock = BeatClock::default();
        }
        if let Some(beats) = self.beat_clock.jumped_to(beats, block_beats) {
            let phase = match self.params.loop_mode.value() {
                LoopMode::OneShot => 0.0,
                _ => beats * (self.params.speed.value() / length) as f64,
            };
            self.engine.set_master_phase(phase);
        }

        let hop = HopParams {
            speed: self.params.speed.value(),
            freeze: self.params.freeze.value(),
            transient_preserve: self.params.transient_preserve.value(),
            noise_threshold: self.params.noise_threshold.value(),
            incoherence: self.params.incoherence.value(),
            drone_pitch: self.params.drone_pitch.value(),
            fine: self.params.fine.value(),
            formant: self.params.formant.value(),
            gesture,
            gesture_rate,
            spread: self.params.spread.value(),
            unison: self.params.unison.value() as usize,
            detune: self.params.detune.value(),
            width: self.params.width.value(),
            morph: self.params.morph.smoothed.next_step(buffer.samples() as u32),
            morph_colour: self.params.morph_mode.value() == MorphMode::Colour,
            velocity_morph: self.params.velocity_morph.value(),
            morph_shift: self.shared.morph_shift(self.params.root_note.value() as f32),
            loop_start: self.params.loop_start.value(),
            loop_end: self.params.loop_end.value(),
            loop_mode: self.params.loop_mode.value(),
            velocity_start: self.params.velocity_start.value(),
            velocity_smear: self.params.velocity_smear.value(),
            velocity_bright: self.params.velocity_bright.value(),
            // The MOD page's, per voice.
            pitch: 0.0,
            position_offset: 0.0,
        };
        let mut mods = self.params.modulation.value();
        mods.wheel = self.wheel;
        mods.gesture_rate = gesture_rate;
        mods.gesture_beats = synced.then_some(length as f64);
        self.engine.set_modulation(&mods);

        let env = EnvParams::from_ms(
            self.params.attack.value(),
            self.params.release.value(),
            self.sample_rate,
        );
        let notes_mode = self.params.mode.value() == PlayMode::Notes;
        self.engine.set_drone_key(self.params.root_note.value() as f32 + hop.drone_pitch);
        self.engine.set_drone(!notes_mode, &hop);
        if !notes_mode {
            // Leaving Notes mode releases anything still held.
            self.engine.all_notes_off();
        }
        let mts = self.engine.refresh_tuning();
        self.shared.mts_connected.store(mts, Ordering::Relaxed);
        let bend_range = self.params.bend_range.value() as f32;
        self.engine.set_pitch_bend(self.bend * bend_range);
        self.engine.set_voice_mode(
            self.params.voice_mode.value() == VoiceMode::Mono,
            self.params.glide.value() / 1000.0,
        );
        // Limiter release: back to full level in about 150 ms.
        let release = 1.0 - (-1.0 / (0.05 * self.sample_rate)).exp();

        let root = self.params.root_note.value() as f32;
        let retrigger = self.params.retrigger.value();

        // Notes from the editor (computer keyboard / on-screen piano), applied at block start.
        while let Ok(n) = self.from_gui.pop() {
            if n.note == ALL_NOTES_OFF {
                self.engine.release_channel(GUI_CHANNEL);
            } else if n.on {
                if notes_mode {
                    let ratio = 2f32.powf((n.note as f32 - root) / 12.0);
                    let start = retrigger.then(|| self.params.position.value());
                    self.engine
                        .note_on(n.note, GUI_CHANNEL, None, n.velocity, ratio, start, &hop);
                }
            } else {
                self.engine.note_off(n.note, GUI_CHANNEL, None);
            }
        }

        // Editor closed while keys were held: its key-ups will never arrive.
        if !self.params.editor_state.is_open() {
            self.engine.release_channel(GUI_CHANNEL);
        }

        if !self.engine.has_sample() && !self.fx_chain.any_running() {
            while context.next_event().is_some() {}
            for ch in buffer.as_slice() {
                ch.fill(0.0);
            }
            return ProcessStatus::KeepAlive;
        }

        self.read_fx_slots();
        let fx_start_beat = transport.playing.then(|| transport.pos_beats()).flatten();
        let fx_tempo = tempo as f32;
        let total_samples = buffer.samples();
        let channels = buffer.as_slice();
        let num_channels = channels.len();

        // Sample-accurate MIDI + 32-sample block FX processing.
        let mut next_event = context.next_event();
        let mut block = [[0.0f32; 2]; fx::FX_BLOCK];
        let mut idx = 0usize;
        while idx < total_samples {
            let chunk = (total_samples - idx).min(fx::FX_BLOCK);
            let chunk_beat = fx_start_beat.map(|b| b + idx as f64 * beats_per_sample);
            let fx_clock = fx::Clock { tempo: fx_tempo, beat: chunk_beat };
            self.engine.modulate(
                chunk,
                &modulation::Clock { sample_rate: self.sample_rate, beats_per_sample, beat: chunk_beat },
                hop.loop_mode,
            );
            let (mut settings, fx_order) = self.fx_settings(chunk as u32);
            modulation::move_fx(self.engine.fx_by(), &mut settings);
            self.fx_chain.update(&settings, &fx_clock);
            let latency = self.fx_chain.latency();
            if latency != self.fx_latency {
                self.fx_latency = latency;
                context.set_latency_samples(latency);
            }

            let has_sample = self.engine.has_sample();
            for s in 0..chunk {
                let sample_idx = idx + s;
                while let Some(event) = next_event {
                    if event.timing() > sample_idx as u32 {
                        break;
                    }
                    match event {
                        NoteEvent::NoteOn { note, velocity, channel, voice_id, .. } if notes_mode => {
                            let ratio = 2f32.powf((note as f32 - root) / 12.0);
                            let start = retrigger.then(|| self.params.position.value());
                            self.engine
                                .note_on(note, channel, voice_id, velocity, ratio, start, &hop);
                        }
                        NoteEvent::NoteOff { note, channel, voice_id, .. } => {
                            self.engine.note_off(note, channel, voice_id);
                        }
                        NoteEvent::Choke { note, channel, voice_id, .. } => {
                            self.engine.choke(note, channel, voice_id);
                        }
                        NoteEvent::MidiPitchBend { value, .. } => {
                            // 0..1 with 0.5 at rest.
                            self.bend = (value - 0.5) * 2.0;
                            self.engine.set_pitch_bend(self.bend * bend_range);
                        }
                        // CC 120 (all sound off) / 123 (all notes off).
                        NoteEvent::MidiCC { cc: 120 | 123, .. } => self.engine.all_notes_off(),
                        // The mod wheel, for the MOD page.
                        NoteEvent::MidiCC { cc: 1, value, .. } => {
                            self.wheel = value;
                            self.engine.set_wheel(value);
                        }
                        _ => {}
                    }
                    next_event = context.next_event();
                }

                block[s] = if has_sample {
                    self.engine.next_frame(&hop, &env)
                } else {
                    [0.0, 0.0]
                };
            }

            if self.fx_chain.any_running() {
                for frame in &mut block[..chunk] {
                    frame[0] *= FX_PAD;
                    frame[1] *= FX_PAD;
                }
                self.fx_chain.process_block(
                    &mut block[..chunk],
                    &fx_order,
                    fx_tempo,
                    chunk_beat,
                    beats_per_sample,
                );
                const INV_PAD: f32 = 1.0 / FX_PAD;
                for frame in &mut block[..chunk] {
                    frame[0] *= INV_PAD;
                    frame[1] *= INV_PAD;
                }
            }

            for s in 0..chunk {
                let gain = self.params.gain.smoothed.next();
                let (l, r) = limit(&mut self.limit_gain, block[s][0] * gain, block[s][1] * gain, release);
                let out_idx = idx + s;
                if num_channels == 1 {
                    channels[0][out_idx] = 0.5 * (l + r);
                } else {
                    channels[0][out_idx] = l;
                    channels[1][out_idx] = r;
                }
            }

            idx += chunk;
        }

        self.shared
            .playhead
            .store(self.engine.position(), Ordering::Relaxed);
        mods.wheel = self.wheel;
        let (own, all) = self.engine.sources();
        self.shared.mods.show(&mods, own, all);
        let held = self.engine.held_notes();
        self.shared.held_notes[0].store(held as u64, Ordering::Relaxed);
        self.shared.held_notes[1].store((held >> 64) as u64, Ordering::Relaxed);
        self.shared
            .active_voices
            .store(self.engine.active_voices(), Ordering::Relaxed);
        let mut positions = [-1.0f32; MAX_VOICES];
        self.engine.voice_positions(&mut positions);
        for (slot, p) in self.shared.voice_playheads.iter().zip(positions) {
            slot.store(p, Ordering::Relaxed);
        }
        ProcessStatus::KeepAlive
    }
}

impl ClapPlugin for PvSynth {
    const CLAP_ID: &'static str = "com.pvsynth.pv-synth";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Real-time phase vocoder: scrub, freeze and smear the phase of a sample");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Synthesizer,
        ClapFeature::Sampler,
        ClapFeature::Stereo,
        ClapFeature::Mono,
    ];
}

impl Vst3Plugin for PvSynth {
    const VST3_CLASS_ID: [u8; 16] = *b"PVSynthPhaseVoc1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Instrument,
        Vst3SubCategory::Synth,
        Vst3SubCategory::Sampler,
    ];
}

nih_export_clap!(PvSynth);
nih_export_vst3!(PvSynth);
// The AU: scripts/bundle-au.py puts this same library in PV Synth.component.
#[cfg(target_os = "macos")]
clap_wrapper::export_auv2!();

#[cfg(test)]
mod tests {
    thread_local! {
        /// Instances of the plugin freed on this thread; the other tests free theirs meanwhile.
        pub static DROPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// A host creates the CLAP and destroys it again: nothing of the instance may stay behind.
    /// One that did kept its window and thread alive after the host unloaded the plugin, which
    /// crashed pluginval on Windows (website#269). The VST3 wrapper has the same code.
    #[test]
    fn destroying_an_instance_frees_it() {
        use clap_sys::{factory::plugin_factory::*, host::clap_host, version::CLAP_VERSION};
        use std::ptr::{null, null_mut};

        unsafe extern "C" fn extension(_: *const clap_host, _: *const std::ffi::c_char) -> *const std::ffi::c_void {
            null()
        }
        unsafe extern "C" fn request(_: *const clap_host) {}
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: null_mut(),
            name: c"test".as_ptr(),
            vendor: c"test".as_ptr(),
            url: c"".as_ptr(),
            version: c"1".as_ptr(),
            get_extension: Some(extension),
            request_restart: Some(request),
            request_process: Some(request),
            request_callback: Some(request),
        };
        unsafe {
            let entry = &crate::clap_entry;
            assert!(entry.init.unwrap()(c"".as_ptr()));
            let factory = entry.get_factory.unwrap()(CLAP_PLUGIN_FACTORY_ID.as_ptr()) as *const clap_plugin_factory;
            let id = (*(*factory).get_plugin_descriptor.unwrap()(factory, 0)).id;
            let before = DROPPED.get();
            let plugin = (*factory).create_plugin.unwrap()(factory, &host, id);
            assert!((*plugin).init.unwrap()(plugin));
            (*plugin).destroy.unwrap()(plugin);
            assert_eq!(DROPPED.get(), before + 1, "the destroyed instance is still alive");
            entry.deinit.unwrap()();
        }
    }


    #[test]
    fn gain_knob_bottom_is_silence() {
        let params = super::PvParams::default();
        assert_eq!(params.gain.preview_plain(0.0), 0.0);
        assert_eq!(params.gain.normalized_value_to_string(0.0, true), "-inf dB");
    }

    #[test]
    fn the_limiter_never_goes_over_and_lets_quiet_sound_through() {
        let sr = 48_000.0f32;
        let release = 1.0 - (-1.0 / (0.05 * sr)).exp();
        let mut g = 1.0f32;
        // Quiet: untouched.
        for i in 0..4_800 {
            let x = 0.5 * (i as f32 * 0.05).sin();
            let (l, r) = limit(&mut g, x, -x, release);
            assert_eq!((l, r), (x, -x));
        }
        // Far too loud (+12 dB over), and a NaN: never over the ceiling.
        for i in 0..48_000 {
            let x = 4.0 * (i as f32 * 0.05).sin();
            let (l, r) = limit(&mut g, x, 0.3 * x, release);
            assert!(l.abs() <= CEILING && r.abs() <= CEILING, "{l} {r}");
        }
        assert_eq!(limit(&mut g, f32::NAN, 0.1, release).0, 0.0);
        // Then it comes back up.
        for _ in 0..48_000 {
            limit(&mut g, 0.1, 0.1, release);
        }
        assert!(g > 0.99, "{g}");
    }
    use super::*;

    /// A temporary 16-bit mono WAV file, deleted when dropped.
    struct TempWav(PathBuf);

    impl TempWav {
        fn new(name: &str, sine_hz: f32) -> Self {
            let wav = Self(std::env::temp_dir().join(format!("pvsynth-{name}-{}.wav", std::process::id())));
            wav.write(sine_hz);
            wav
        }

        fn write(&self, sine_hz: f32) {
            let data: Vec<u8> = (0..24_000)
                .flat_map(|i| {
                    let x = 0.5 * (std::f32::consts::TAU * sine_hz * i as f32 / 48_000.0).sin();
                    ((x * 32_767.0) as i16).to_le_bytes()
                })
                .collect();
            let mut wav = b"RIFF".to_vec();
            wav.extend((36 + data.len() as u32).to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16u32.to_le_bytes());
            wav.extend(1u16.to_le_bytes()); // PCM
            wav.extend(1u16.to_le_bytes()); // channels
            wav.extend(48_000u32.to_le_bytes());
            wav.extend(96_000u32.to_le_bytes());
            wav.extend(2u16.to_le_bytes()); // bytes per frame
            wav.extend(16u16.to_le_bytes()); // bits
            wav.extend(b"data");
            wav.extend((data.len() as u32).to_le_bytes());
            wav.extend(data);
            std::fs::write(&self.0, wav).unwrap();
        }
    }

    impl Drop for TempWav {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Frequency of the loudest bin mid-sample.
    fn loudest_hz(a: &Analysis) -> f32 {
        let mags = a.mag(0, a.num_frames / 2);
        let k = (0..a.num_bins).max_by(|&x, &y| mags[x].total_cmp(&mags[y])).unwrap();
        k as f32 * a.sample_rate / a.fft_size as f32
    }

    fn next_hz(plugin: &mut PvSynth) -> Option<f32> {
        plugin.from_loader.pop().ok().map(|a| loudest_hz(&a))
    }

    /// Runs a load task and returns the loudest frequency of what reached the audio thread.
    fn load(plugin: &mut PvSynth, file: Option<&Path>) -> Option<f32> {
        run_load(&plugin.shared.clone(), &plugin.params.clone(), file, Slot::A);
        next_hz(plugin)
    }

    fn near(got: Option<f32>, hz: f32) -> bool {
        got.is_some_and(|got| (got - hz).abs() < 30.0)
    }

    /// What the host would do with the project: save the plugin's state and open it in a new one.
    fn reopened(plugin: &PvSynth) -> PvSynth {
        let state = plugin.params.serialize_fields();
        let other = PvSynth::default();
        other.params.deserialize_fields(&state);
        other
    }

    #[test]
    fn init_clears_both_samples_and_the_saved_audio() {
        let mut plugin = PvSynth::default();
        let wav = TempWav::new("init", 1_000.0);
        assert!(near(load(&mut plugin, Some(&wav.0)), 1_000.0));
        (plugin.task_executor())(Task::Clear);
        assert!(plugin.params.sample.read().unwrap().audio.is_none());
        assert!(plugin.params.sample_b.read().unwrap().audio.is_none());
        assert!(plugin.shared.clear_a.load(Ordering::Acquire));
        // A reopened project has no sample either.
        assert!(reopened(&plugin).params.sample.read().unwrap().audio.is_none());
    }

    #[test]
    fn loading_an_edited_file_again_plays_the_new_audio() {
        let mut plugin = PvSynth::default();
        let wav = TempWav::new("edited", 1_000.0);
        assert!(near(load(&mut plugin, Some(&wav.0)), 1_000.0));

        wav.write(3_000.0);
        // The host re-initialising changes nothing…
        assert_eq!(load(&mut plugin, None), None);
        // …but the user loading the file again does.
        assert!(near(load(&mut plugin, Some(&wav.0)), 3_000.0));
    }

    #[test]
    fn a_pitched_sample_suggests_its_root_and_changes_nothing() {
        let mut plugin = PvSynth::default();
        let wav = TempWav::new("pitched", 233.6);
        load(&mut plugin, Some(&wav.0));
        // A#3 is 233.08 Hz; this is 3.8 cents sharp.
        let pitch = plugin.shared.info.lock().unwrap().pitch.unwrap();
        assert!((pitch - 58.04).abs() < 0.02, "{pitch}");
        assert_eq!(plugin.params.root_note.value(), 60);
        assert_eq!(plugin.params.fine.value(), 0.0);
    }

    #[test]
    fn the_gesture_is_saved_with_the_project() {
        let plugin = PvSynth::default();
        let drag: Vec<(f64, f32)> = (0..50).map(|i| (i as f64 * 0.02, 0.3 + (i as f32 * 0.2).sin() * 0.2)).collect();
        let path = gesture::record(&drag).unwrap().path;
        *plugin.params.gesture_path.write().unwrap() = path.clone();
        let other = reopened(&plugin);
        assert_eq!(*other.params.gesture_path.read().unwrap(), path);
        other.shared.publish_path(&other.params.gesture_path.read().unwrap());
        assert_eq!(other.shared.path_version.load(Ordering::Relaxed), 1);
        assert_eq!(other.shared.path[100].load(Ordering::Relaxed), path.points().unwrap()[100]);
        // Projects from before have none.
        let old = reopened(&PvSynth::default());
        old.shared.publish_path(&old.params.gesture_path.read().unwrap());
        assert_eq!(old.shared.path_version.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_project_reopens_after_the_file_is_deleted() {
        let mut plugin = PvSynth::default();
        let wav = TempWav::new("deleted", 1_000.0);
        load(&mut plugin, Some(&wav.0));
        drop(wav);
        let mut other = reopened(&plugin);
        assert!(near(load(&mut other, None), 1_000.0));
        assert!(!other.shared.info.lock().unwrap().error);
        // Also at another sample rate and FFT size.
        other.shared.host_sample_rate.store(44_100.0, Ordering::Relaxed);
        other.params.sample.write().unwrap().fft_size = 4096;
        assert!(near(load(&mut other, None), 1_000.0));
        let name = other.shared.info.lock().unwrap().status.clone();
        assert!(name.starts_with("pvsynth-deleted"), "{name}");
    }

    #[test]
    fn a_broken_file_leaves_the_saved_sample_alone() {
        let mut plugin = PvSynth::default();
        let wav = TempWav::new("good", 1_000.0);
        load(&mut plugin, Some(&wav.0));
        let before = plugin.params.serialize_fields();

        let broken = TempWav::new("broken", 1_000.0);
        std::fs::write(&broken.0, b"RIFF, or so it says").unwrap();
        assert_eq!(load(&mut plugin, Some(&broken.0)), None);
        assert!(plugin.shared.info.lock().unwrap().error);
        assert_eq!(plugin.params.serialize_fields(), before);
        assert_eq!(load(&mut plugin, Some(Path::new("/no/such/file.flac"))), None);
        assert_eq!(plugin.params.serialize_fields(), before);
        assert!(near(load(&mut reopened(&plugin), None), 1_000.0));
    }

    #[test]
    fn a_project_with_only_a_path_loads_and_then_embeds() {
        let wav = TempWav::new("old-project", 1_000.0);
        let path = serde_json_string(&wav.0.to_string_lossy());
        let state = [("sample".to_string(), format!(r#"{{"path":{path},"fft_size":4096}}"#))].into();
        let mut plugin = PvSynth::default();
        plugin.params.deserialize_fields(&state);
        assert_eq!(plugin.params.sample.read().unwrap().fft_size, 4096);
        assert!(near(load(&mut plugin, None), 1_000.0));
        // The next save has the audio.
        drop(wav);
        assert!(near(load(&mut reopened(&plugin), None), 1_000.0));

        // With the file gone before it was ever embedded, say so and keep the path.
        let mut plugin = PvSynth::default();
        plugin.params.deserialize_fields(&state);
        assert_eq!(load(&mut plugin, None), None);
        let info = plugin.shared.info.lock().unwrap();
        assert!(info.error && info.status.contains("missing"), "{}", info.status);
        assert!(plugin.params.sample.read().unwrap().path.is_some());
    }

    fn serde_json_string(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    #[test]
    fn fx_gain_staging_keeps_silence_silent_and_levels_clean() {
        let mut chain = fx::Chain::new(48_000.0);
        let clock = fx::Clock { tempo: 120.0, beat: Some(0.0) };
        let settings: [fx::Setting; fx::N] = std::array::from_fn(|i| {
            let s = &fx::SPECS[i];
            fx::Setting {
                on: true,
                mode: s.def_mode,
                k: std::array::from_fn(|j| s.knobs[j].def),
                mix: s.mix,
            }
        });
        chain.settle(&settings, &clock);
        assert!(chain.any_running());

        // Silence stays silent.
        let mut max_sil = 0.0f32;
        for _ in 0..1024 {
            let y = chain.process([0.0, 0.0], &fx::DEFAULT_ORDER, &clock);
            assert!(y[0].is_finite() && y[1].is_finite());
            max_sil = max_sil.max(y[0].abs().max(y[1].abs()));
        }
        assert!(max_sil < 1e-4, "silence leaked: {max_sil}");

        // Hot PV Synth chord (-9 dBFS RMS) through FX_PAD -> chain -> 1/FX_PAD stays finite and audible.
        let mut max_sig = 0.0f32;
        for n in 0..2048 {
            let x = (n as f32 * 220.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
            let y = chain.process([x * FX_PAD, x * FX_PAD], &fx::DEFAULT_ORDER, &clock);
            let out = [y[0] / FX_PAD, y[1] / FX_PAD];
            assert!(out[0].is_finite() && out[1].is_finite());
            max_sig = max_sig.max(out[0].abs().max(out[1].abs()));
        }
        assert!(max_sig > 0.1 && max_sig < 4.0, "unexpected FX output peak: {max_sig}");
    }

    #[test]
    fn fx_slots_roundtrip_and_old_sessions_stay_clean() {
        // Old 0.3.2 session without `fx-slots` loads cleanly with all slots empty.
        let old_state = [("sound-name".to_string(), r#""Weather""#.to_string())].into();
        let plugin = PvSynth::default();
        plugin.params.deserialize_fields(&old_state);
        assert_eq!(*plugin.params.fx_slots.read().unwrap(), [0; fx::SLOTS]);

        // New session with populated slots round-trips cleanly.
        *plugin.params.fx_slots.write().unwrap() = [1, 5, 0, 3, 4];
        let saved = plugin.params.serialize_fields();
        let other = PvSynth::default();
        other.params.deserialize_fields(&saved);
        assert_eq!(*other.params.fx_slots.read().unwrap(), [1, 5, 0, 3, 4]);
    }

    #[test]
    #[ignore]
    fn bench_cpu() {
        use std::time::Instant;
        let sr = 48_000.0f32;
        let secs = 4;
        let samples = (sr as usize) * secs;
        let clock = fx::Clock { tempo: 120.0, beat: Some(0.0) };

        // Benchmark each effect individually + all 5 together.
        for idx in 0..=fx::N {
            let mut chain = fx::Chain::new(sr);
            let settings: [fx::Setting; fx::N] = std::array::from_fn(|i| {
                let s = &fx::SPECS[i];
                fx::Setting {
                    on: idx == fx::N || i == idx,
                    mode: s.def_mode,
                    k: std::array::from_fn(|j| s.knobs[j].def),
                    mix: s.mix,
                }
            });
            chain.settle(&settings, &clock);
            let t0 = Instant::now();
            let mut acc = 0.0f32;
            let mut buf = [[0.0f32; 2]; fx::FX_BLOCK];
            let per_beat = 120.0 / 60.0 / sr as f64;
            for n in (0..samples).step_by(fx::FX_BLOCK) {
                chain.update(&settings, &clock);
                for (s, f) in buf.iter_mut().enumerate() {
                    let x = (((n + s) as f32 * 0.03).sin()) * 0.12;
                    *f = [x, x];
                }
                chain.process_block(&mut buf, &fx::DEFAULT_ORDER, 120.0, Some(n as f64 * per_beat), per_beat);
                for f in &buf {
                    acc += f[0] + f[1];
                }
            }
            let dt = t0.elapsed().as_secs_f64();
            let ns_per_sample = dt * 1e9 / samples as f64;
            let cpu_pct = (dt / secs as f64) * 100.0;
            let name = if idx == fx::N { "ALL 5" } else { fx::SPECS[idx].name };
            eprintln!("FX {name:<8}: {ns_per_sample:7.1} ns/sample  ({cpu_pct:5.2}% of 1 core @ 48 kHz) [acc={acc:.1}]");
        }

        // Benchmark PV Synth's own phase vocoder engine (1 voice, 4 voices, 4 voices x 3 unison).
        let wav_len = (sr as usize) * 2;
        let ch: Vec<f32> = (0..wav_len)
            .map(|i| {
                let t = i as f32 / sr;
                0.3 * (std::f32::consts::TAU * 220.0 * t).sin()
                    + 0.2 * (std::f32::consts::TAU * 440.0 * t).sin()
                    + 0.1 * (std::f32::consts::TAU * 660.0 * t).sin()
            })
            .collect();
        let analysis = Analysis::compute(&[ch.clone(), ch], 2048, sr);
        let mut eng = Engine::new();
        eng.set_analysis(Box::new(analysis));
        let env = EnvParams::from_ms(5.0, 200.0, sr);
        for &(label, voices, unison, ratio_pitch) in &[
            ("ENGINE 1v u1 (1.0x)", 1usize, 1usize, 0i32),
            ("ENGINE 1v u1 (+7st)", 1, 1, 7),
            ("ENGINE 4v u1 (+chrd)", 4, 1, 5),
            ("ENGINE 4v u3 (+chrd)", 4, 3, 5),
        ] {
            eng.reset();
            let hop = HopParams {
                speed: 1.0,
                freeze: false,
                transient_preserve: 0.5,
                noise_threshold: 0.0,
                incoherence: 0.0,
                drone_pitch: 0.0,
                fine: 0.0,
                formant: 0.0,
                gesture: false,
                gesture_rate: 0.0,
                spread: 0.0,
                unison,
                detune: 15.0,
                width: 0.7,
                morph: 0.0,
                morph_colour: false,
                velocity_morph: 0.0,
                morph_shift: 0.0,
                loop_start: 0.0,
                loop_end: 1.0,
                loop_mode: LoopMode::Loop,
                velocity_start: 0.0,
                velocity_smear: 0.0,
                velocity_bright: 0.0,
                ..Default::default()
            };
            for v in 0..voices {
                let semi = ratio_pitch + (v as i32) * 4;
                let r = 2f32.powf(semi as f32 / 12.0);
                eng.note_on(60 + semi as u8, 0, None, 0.8, r, Some(0.1), &hop);
            }
            let t0 = Instant::now();
            let mut acc = 0.0f32;
            for _ in 0..samples {
                let y = eng.next_frame(&hop, &env);
                acc += y[0] + y[1];
            }
            let dt = t0.elapsed().as_secs_f64();
            let ns_per_sample = dt * 1e9 / samples as f64;
            let cpu_pct = (dt / secs as f64) * 100.0;
            eprintln!("{label:<22}: {ns_per_sample:7.1} ns/sample  ({cpu_pct:5.2}% of 1 core @ 48 kHz) [acc={acc:.1}]");
        }
    }
}
