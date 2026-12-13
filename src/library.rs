//! Sounds: a sample together with every setting, picked from the header's browser.
//!
//! Factory sounds are listed in `Sounds/factory.json` (built into the plugin); their samples are
//! FLAC files the installer puts in the factory folder (see [`factory_dirs`]). A user sound is a
//! `.pvsound` file in [`user_dir`] that carries its own sample, so it never depends on the file
//! it was made from.

use crate::embed::EmbeddedAudio;
use crate::{gesture, PvParams, SampleSettings, Shared, Task};
use nih_plug::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The factory list, built into the plugin.
const FACTORY_JSON: &str = include_str!("../Sounds/factory.json");
pub const USER_EXTENSION: &str = "pvsound";
pub const USER_CATEGORY: &str = "User";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sound {
    pub name: String,
    #[serde(default)]
    pub category: String,
    /// A factory sound's sample: a file name in the factory folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample: Option<String>,
    /// A user sound's sample, stored in the sound itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<EmbeddedAudio>,
    /// The name of the file a user sound's sample came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_name: Option<String>,
    /// Sample B for Morph, the same three ways (pv-synth#25). None of them: no B.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_b: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_b: Option<EmbeddedAudio>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_b_name: Option<String>,
    #[serde(default = "default_fft")]
    pub fft_size: usize,
    /// Plain parameter values by parameter ID. Parameters left out take their defaults.
    #[serde(default)]
    pub params: BTreeMap<String, f32>,
    #[serde(default, skip_serializing_if = "is_empty_path")]
    pub gesture: gesture::Path,
}

fn default_fft() -> usize {
    2048
}

fn is_empty_path(p: &gesture::Path) -> bool {
    p.points().is_none()
}

/// Factory sounds first (in the list's order), then the user's (by name).
pub struct Library {
    pub sounds: Vec<Entry>,
}

pub struct Entry {
    pub sound: Sound,
    /// The `.pvsound` file of a user sound.
    pub file: Option<PathBuf>,
}

impl Entry {
    pub fn is_factory(&self) -> bool {
        self.file.is_none()
    }
}

impl Library {
    pub fn load() -> Self {
        // Init first: no sample, every control at its default.
        let mut sounds: Vec<Entry> = std::iter::once(init_sound())
            .chain(factory())
            .map(|sound| Entry { sound, file: None })
            .collect();
        sounds.extend(user_sounds());
        Self { sounds }
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.sounds.iter().position(|e| e.sound.name == name)
    }

    /// The categories in the order they first appear, then "User" if there are user sounds.
    pub fn categories(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.sounds {
            if !e.sound.category.is_empty() && !out.contains(&e.sound.category) {
                out.push(e.sound.category.clone());
            }
        }
        out
    }
}

/// The name of the empty sound at the top of the list.
pub const INIT: &str = "Init";

/// Init: no sample, every control at its default, no gesture.
pub fn init_sound() -> Sound {
    serde_json::from_str(r#"{"name":"Init","category":""}"#).expect("Init is valid")
}

pub fn factory() -> Vec<Sound> {
    serde_json::from_str(FACTORY_JSON).expect("Sounds/factory.json is valid")
}

fn user_sounds() -> Vec<Entry> {
    let Some(dir) = user_dir() else { return Vec::new() };
    let Ok(read) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<Entry> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some(USER_EXTENSION))
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            let mut sound: Sound = serde_json::from_str(&text).ok()?;
            sound.category = USER_CATEGORY.into();
            Some(Entry { sound, file: Some(p) })
        })
        .collect();
    out.sort_by_key(|e| e.sound.name.to_lowercase());
    out
}

/// Where the installer puts the factory samples, most likely first.
pub fn factory_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("PVSYNTH_SOUNDS") {
        dirs.push(PathBuf::from(dir));
    }
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/Library/Application Support/SpaceKidLabs/PV Synth/Sounds"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join("Library/Application Support/SpaceKidLabs/PV Synth/Sounds"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(data) = std::env::var_os("PROGRAMDATA") {
            dirs.push(PathBuf::from(data).join("SpaceKidLabs").join("PV Synth").join("Sounds"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join(".local/share/SpaceKidLabs/PV Synth/Sounds"));
        }
    }
    // A build run from the source tree.
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Sounds"));
    dirs
}

pub fn find_factory_sample(name: &str) -> Option<PathBuf> {
    factory_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// Where the user's own sounds are saved.
pub fn user_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"));
    base.map(|b| b.join("SpaceKidLabs").join("PV Synth").join("User Sounds"))
}

/// Set every parameter, the gesture and the sample from `sound`. The sample loads in the
/// background; the parameters change at once (and the host hears about each).
pub fn apply(
    sound: &Sound,
    params: &PvParams,
    setter: &ParamSetter,
    shared: &Shared,
    load: &dyn Fn(Task),
) -> Result<(), String> {
    // Find the sample before changing anything, so a missing file leaves the sound as it was.
    let factory_file = match &sound.sample {
        Some(name) => Some(find_factory_sample(name).ok_or_else(|| {
            format!("{}: its sample {name} isn't installed. Reinstall PV Synth to get it back.", sound.name)
        })?),
        None => None,
    };
    let init = sound.name == INIT && sound.sample.is_none() && sound.audio.is_none();
    if factory_file.is_none() && sound.audio.is_none() && !init {
        return Err(format!("{} has no sample", sound.name));
    }
    let factory_b = match &sound.sample_b {
        Some(name) => Some(find_factory_sample(name).ok_or_else(|| {
            format!("{}: its sample {name} isn't installed. Reinstall PV Synth to get it back.", sound.name)
        })?),
        None => None,
    };

    let ctx = setter.raw_context;
    for (id, ptr, _) in params.param_map() {
        if id == "edits" {
            continue;
        }
        // SAFETY: the pointers come from `params`, which outlives this call.
        unsafe {
            let normalized = match sound.params.get(&id) {
                Some(&plain) => ptr.preview_normalized(plain),
                None => ptr.default_normalized_value(),
            };
            if (normalized - ptr.unmodulated_normalized_value()).abs() > f32::EPSILON {
                ctx.raw_begin_set_parameter(ptr);
                ctx.raw_set_parameter_normalized(ptr, normalized);
                ctx.raw_end_set_parameter(ptr);
            }
        }
    }

    *params.gesture_path.write().unwrap() = sound.gesture.clone();
    shared.publish_path(&sound.gesture);
    *params.sound_name.write().unwrap() = sound.name.clone();

    // B loads after A (whichever way A loads), from what's set here.
    *params.sample_b.write().unwrap() = match (&factory_b, &sound.audio_b) {
        (Some(file), _) => SampleSettings { path: Some(file.to_string_lossy().into()), audio: None, ..Default::default() },
        (None, Some(audio)) => SampleSettings {
            path: sound.sample_b_name.clone(),
            audio: Some(audio.clone()),
            ..Default::default()
        },
        (None, None) => SampleSettings::default(),
    };
    {
        let mut sample = params.sample.write().unwrap();
        sample.fft_size = sound.fft_size;
        if factory_file.is_none() {
            sample.path = sound.sample_name.clone();
            sample.audio = sound.audio.clone();
        }
    }
    if init {
        load(Task::Clear);
        return Ok(());
    }
    match factory_file {
        Some(path) => load(Task::LoadFile(path)),
        None => load(Task::Load),
    }
    Ok(())
}

/// The current state as a user sound named `name`. None without a sample.
pub fn capture(name: &str, params: &PvParams) -> Option<Sound> {
    let sample = params.sample.read().unwrap().clone();
    let audio = sample.audio?;
    let sample_name = sample
        .path
        .as_deref()
        .and_then(|p| Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let b = params.sample_b.read().unwrap().clone();
    let sample_b_name = b
        .path
        .as_deref()
        .and_then(|p| Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let values = params
        .param_map()
        .into_iter()
        .filter(|(id, _, _)| id != "edits")
        // SAFETY: as in `apply`.
        .map(|(id, ptr, _)| (id, unsafe { ptr.unmodulated_plain_value() }))
        .collect();
    Some(Sound {
        name: name.trim().to_string(),
        category: USER_CATEGORY.into(),
        sample: None,
        audio: Some(audio),
        sample_name,
        sample_b: None,
        sample_b_name: b.audio.as_ref().and(sample_b_name),
        audio_b: b.audio,
        fft_size: sample.fft_size,
        params: values,
        gesture: params.gesture_path.read().unwrap().clone(),
    })
}

/// Save a user sound, replacing one of the same name. Returns its file.
pub fn save_user(sound: &Sound) -> Result<PathBuf, String> {
    let dir = user_dir().ok_or("no folder for user sounds")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let safe: String = sound
        .name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '-' } else { c })
        .collect();
    let file = dir.join(format!("{}.{USER_EXTENSION}", safe.trim()));
    let text = serde_json::to_string(sound).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| format!("can't save {}: {e}", file.display()))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_list_parses_and_names_are_unique() {
        let sounds = factory();
        let mut names: Vec<_> = sounds.iter().map(|s| s.name.clone()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), sounds.len(), "duplicate factory sound names");
        for s in &sounds {
            assert!(s.sample.is_some(), "{} has no sample", s.name);
            assert!(!s.category.is_empty(), "{} has no category", s.name);
        }
    }

    #[test]
    fn factory_params_are_known_ids() {
        let params = PvParams::default();
        let ids: Vec<String> = params.param_map().into_iter().map(|(id, _, _)| id).collect();
        for s in factory() {
            for id in s.params.keys() {
                assert!(ids.contains(id), "{}: unknown parameter {id}", s.name);
            }
        }
    }

    #[test]
    fn every_factory_sample_is_in_the_repo() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("Sounds");
        for s in factory() {
            for name in s.sample.iter().chain(&s.sample_b) {
                assert!(dir.join(name).is_file(), "{}: Sounds/{name} is missing", s.name);
            }
        }
    }
}

/// Tools for making the factory sounds, run by hand:
/// `PVSYNTH_RENDER=<folder> cargo test --release --lib factory_tools -- --ignored --nocapture`
/// prints each factory sample's detected pitch and, with `PVSYNTH_RENDER`, renders every factory
/// sound (a held root, then a chord) to a WAV in that folder for listening.
#[cfg(test)]
mod factory_tools {
    use super::*;
    use crate::analysis::Analysis;
    use crate::engine::{Engine, EnvParams, HopParams};
    use crate::{loader, pitch, LoopMode, PlayMode};

    const RATE: f32 = 48_000.0;

    fn plain(sound: &Sound, params: &PvParams, id: &str) -> f32 {
        if let Some(v) = sound.params.get(id) {
            return *v;
        }
        let (_, ptr, _) = params.param_map().into_iter().find(|(i, _, _)| i == id).unwrap();
        unsafe { ptr.default_plain_value() }
    }

    fn p_root(sound: &Sound, params: &PvParams) -> f32 {
        plain(sound, params, "root")
    }

    fn load(file: &Path, fft: usize) -> (Vec<Vec<f32>>, Analysis) {
        let decoded = loader::decode_file(file).unwrap();
        let channels: Vec<Vec<f32>> =
            decoded.channels.iter().map(|c| loader::resample(c, decoded.sample_rate, RATE)).collect();
        let analysis = Analysis::compute(&channels, fft, RATE);
        (channels, analysis)
    }

    /// Play a note list through a factory sound (showcase music ear tests).
    /// PVSYNTH_SONG = text file of "on off note velocity" lines (seconds), PVSYNTH_SONG_SOUND =
    /// sound name, PVSYNTH_SONG_OUT = wav. PVSYNTH_SONG_ENV = "attack_ms release_ms" (optional).
    /// PVSYNTH_SONG_MOVES (optional) = lines of knob moves "id t0 t1 from to" (seconds, plain
    /// values; ids: position speed transient noise incoherence formant spread freeze), and
    /// "gesture seconds p1 p2 …" (a path through those positions, looped from the start).
    #[test]
    #[ignore = "a tool for showcase ear tests"]
    fn render_song() {
        let (Ok(song), Ok(name), Ok(out)) = (
            std::env::var("PVSYNTH_SONG"),
            std::env::var("PVSYNTH_SONG_SOUND"),
            std::env::var("PVSYNTH_SONG_OUT"),
        ) else {
            return;
        };
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("Sounds");
        let params = PvParams::default();
        let sound = factory().into_iter().find(|s| s.name == name).expect("no such sound");
        let (_, analysis) = load(&dir.join(sound.sample.as_ref().unwrap()), sound.fft_size);
        let mut engine = Engine::new();
        engine.set_analysis(Box::new(analysis));
        let p = |id: &str| plain(&sound, &params, id);
        let loop_mode = [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot][p("loop_mode") as usize];
        let mut hop = HopParams {
            speed: p("speed"),
            freeze: p("freeze") > 0.5,
            transient_preserve: p("transient"),
            noise_threshold: p("noise"),
            incoherence: p("incoherence"),
            drone_pitch: p("drone_pitch"),
            fine: p("fine"),
            formant: p("formant"),
            gesture: false,
            gesture_rate: 0.0,
            spread: p("spread"),
            unison: p("unison") as usize,
            detune: p("detune"),
            width: p("width"),
            morph: 0.0,
            morph_colour: false,
            velocity_morph: 0.0,
            morph_shift: 0.0,
            loop_start: p("loop_start"),
            loop_end: p("loop_end"),
            loop_mode,
            velocity_start: p("vel_start"),
            velocity_smear: p("vel_smear"),
            velocity_bright: p("vel_bright"),
        };
        let (attack, release) = std::env::var("PVSYNTH_SONG_ENV")
            .ok()
            .and_then(|t| {
                let v: Vec<f32> = t.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                (v.len() == 2).then(|| (v[0], v[1]))
            })
            .unwrap_or((p("attack"), p("release")));
        let env = EnvParams::from_ms(attack, release, RATE);
        let gain = p("gain");
        let root = p("root");
        let start = (p("retrigger") > 0.5).then(|| p("position"));
        // Events sorted by time: (seconds, on, note, velocity).
        let mut events: Vec<(f32, bool, u8, f32)> = Vec::new();
        for line in std::fs::read_to_string(song).unwrap().lines() {
            let v: Vec<f32> = line.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if v.len() == 4 {
                events.push((v[0], true, v[2] as u8, v[3]));
                events.push((v[1], false, v[2] as u8, 0.0));
            }
        }
        events.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        // Knob moves, and an optional gesture.
        let mut moves: Vec<(String, f32, f32, f32, f32)> = Vec::new();
        if let Ok(file) = std::env::var("PVSYNTH_SONG_MOVES") {
            for line in std::fs::read_to_string(file).unwrap().lines() {
                let w: Vec<&str> = line.split_whitespace().collect();
                let n: Vec<f32> = w.iter().skip(1).filter_map(|x| x.parse().ok()).collect();
                match (w.first(), n.len()) {
                    (Some(&"gesture"), k) if k >= 3 => {
                        let keys = &n[1..];
                        let points: [f32; crate::gesture::PATH_POINTS] = std::array::from_fn(|i| {
                            let x = i as f32 / (crate::gesture::PATH_POINTS - 1) as f32 * (keys.len() - 1) as f32;
                            let j = (x as usize).min(keys.len() - 2);
                            let f = x - j as f32;
                            let f = f * f * (3.0 - 2.0 * f);
                            keys[j] + (keys[j + 1] - keys[j]) * f
                        });
                        engine.set_path(&points);
                        hop.gesture = true;
                        hop.gesture_rate = 1.0 / (n[0] as f64 * RATE as f64);
                    }
                    (Some(id), 4) => moves.push((id.to_string(), n[0], n[1], n[2], n[3])),
                    _ => {}
                }
            }
        }
        let mut position = f32::NAN;
        let end = events.last().map_or(0.0, |e| e.0) + release / 1000.0 + 1.0;
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let mut next = 0;
        let mut limit_gain = 1.0f32;
        let lim_release = 1.0 - (-1.0 / (0.05 * RATE)).exp();
        for i in 0..(end * RATE) as usize {
            let t = i as f32 / RATE;
            if i % 256 == 0 {
                for (id, t0, t1, a, b) in &moves {
                    if t < *t0 || t > *t1 + 256.0 / RATE {
                        continue;
                    }
                    let f = ((t - t0) / (t1 - t0).max(1e-3)).clamp(0.0, 1.0);
                    let f = f * f * (3.0 - 2.0 * f);
                    let v = a + (b - a) * f;
                    match id.as_str() {
                        "position" => {
                            if v != position {
                                engine.seek(v);
                                position = v;
                            }
                        }
                        "speed" => hop.speed = v,
                        "transient" => hop.transient_preserve = v,
                        "noise" => hop.noise_threshold = v,
                        "incoherence" => hop.incoherence = v,
                        "formant" => hop.formant = v,
                        "spread" => hop.spread = v,
                        "freeze" => hop.freeze = v > 0.5,
                        other => panic!("no move for {other}"),
                    }
                }
            }
            while next < events.len() && events[next].0 <= t {
                let (_, on, note, vel) = events[next];
                if on {
                    engine.note_on(note, 0, None, vel, 2f32.powf((note as f32 - root) / 12.0), start, &hop);
                } else {
                    engine.note_off(note, 0, None);
                }
                next += 1;
            }
            let [l, r] = engine.next_frame(&hop, &env);
            let (l, r) = crate::limit(&mut limit_gain, l * gain, r * gain, lim_release);
            left.push(l);
            right.push(r);
        }
        write_wav(Path::new(&out), &left, &right);
    }

    #[test]
    #[ignore = "a tool for making factory sounds"]
    fn factory_tools() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("Sounds");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "flac"))
            .collect();
        files.sort();
        for f in &files {
            let (channels, analysis) = load(f, 2048);
            let pitch = pitch::detect(&channels, &analysis);
            let shown = pitch.map_or("-".to_string(), |p| {
                format!("{p:.2} = {} (root {}, fine {:+.0})", crate::pitch_name(p), p.round(), (p.round() - p) * 100.0)
            });
            println!("{:24} {shown}", f.file_stem().unwrap().to_string_lossy());
        }

        let Ok(out) = std::env::var("PVSYNTH_RENDER") else { return };
        let out = PathBuf::from(out);
        std::fs::create_dir_all(&out).unwrap();
        let params = PvParams::default();
        for sound in factory() {
            let file = dir.join(sound.sample.as_ref().unwrap());
            let (channels, analysis) = load(&file, sound.fft_size);
            let pitch_a = pitch::detect(&channels, &analysis);
            let mut engine = Engine::new();
            engine.set_analysis(Box::new(analysis));
            let mut shift = 0.0;
            if let Some(b) = &sound.sample_b {
                let (channels_b, analysis_b) = load(&dir.join(b), sound.fft_size);
                if let Some(pb) = pitch::detect(&channels_b, &analysis_b) {
                    shift = pitch_a.unwrap_or(p_root(&sound, &params)) - pb;
                }
                engine.set_analysis_b(Some(Box::new(analysis_b)));
            }
            let p = |id: &str| plain(&sound, &params, id);
            let loop_mode = [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot][p("loop_mode") as usize];
            let hop = HopParams {
                speed: p("speed"),
                freeze: p("freeze") > 0.5,
                transient_preserve: p("transient"),
                noise_threshold: p("noise"),
                incoherence: p("incoherence"),
                drone_pitch: p("drone_pitch"),
                fine: p("fine"),
                formant: p("formant"),
                gesture: false,
                gesture_rate: 0.0,
                spread: p("spread"),
                unison: p("unison") as usize,
                detune: p("detune"),
                width: p("width"),
                morph: p("morph"),
                morph_colour: p("morph_mode") > 0.5,
                velocity_morph: p("vel_morph"),
                morph_shift: 0.0,
                loop_start: p("loop_start"),
                loop_end: p("loop_end"),
                loop_mode,
                velocity_start: p("vel_start"),
                velocity_smear: p("vel_smear"),
                velocity_bright: p("vel_bright"),
            };
            let hop = HopParams { morph_shift: shift, ..hop };
            let env = EnvParams::from_ms(p("attack"), p("release"), RATE);
            let gain = p("gain"); // a linear gain
            let root = p("root");
            let start = (p("retrigger") > 0.5).then(|| p("position"));
            let drone = p("mode") as usize == PlayMode::Drone as usize;
            let mut left = Vec::new();
            let mut right = Vec::new();
            let mut run = |engine: &mut Engine, seconds: f32| {
                for _ in 0..(seconds * RATE) as usize {
                    let [l, r] = engine.next_frame(&hop, &env);
                    left.push(l * gain);
                    right.push(r * gain);
                }
            };
            let ratio = |note: f32| 2f32.powf((note - root) / 12.0);
            if drone {
                engine.set_drone(true, &hop);
                run(&mut engine, 12.0);
                engine.set_drone(false, &hop);
                run(&mut engine, 3.0);
            } else {
                // The root alone, then a minor chord a fourth up, then low and high.
                let r = root as u8;
                engine.note_on(r, 0, None, 0.8, ratio(root), start, &hop);
                run(&mut engine, 5.0);
                engine.note_off(r, 0, None);
                run(&mut engine, 0.6);
                for n in [5, 8, 12] {
                    engine.note_on(r + n, 0, None, 0.7, ratio(root + n as f32), start, &hop);
                }
                run(&mut engine, 5.0);
                for n in [5, 8, 12] {
                    engine.note_off(r + n, 0, None);
                }
                run(&mut engine, 0.6);
                for n in [-12i32, 19] {
                    let note = (r as i32 + n) as u8;
                    engine.note_on(note, 0, None, 0.9, ratio(note as f32), start, &hop);
                    run(&mut engine, 2.5);
                    engine.note_off(note, 0, None);
                    run(&mut engine, 0.4);
                }
                run(&mut engine, 2.5);
            }
            let peak = left.iter().chain(&right).fold(0f32, |m, s| m.max(s.abs()));
            let rms = (left.iter().chain(&right).map(|s| s * s).sum::<f32>() / (2 * left.len()) as f32).sqrt();
            println!(
                "{:22} peak {:6.1} dB  rms {:6.1} dB",
                sound.name,
                20.0 * peak.max(1e-9).log10(),
                20.0 * rms.max(1e-9).log10()
            );
            write_wav(&out.join(format!("{}.wav", sound.name)), &left, &right);
        }
    }

    fn write_wav(path: &Path, left: &[f32], right: &[f32]) {
        let mut data = Vec::with_capacity(left.len() * 8);
        for (l, r) in left.iter().zip(right) {
            data.extend(l.clamp(-1.0, 1.0).to_le_bytes());
            data.extend(r.clamp(-1.0, 1.0).to_le_bytes());
        }
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(3u16.to_le_bytes()); // float
        wav.extend(2u16.to_le_bytes());
        wav.extend((RATE as u32).to_le_bytes());
        wav.extend((RATE as u32 * 8).to_le_bytes());
        wav.extend(8u16.to_le_bytes());
        wav.extend(32u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(data);
        std::fs::write(path, wav).unwrap();
    }
}
