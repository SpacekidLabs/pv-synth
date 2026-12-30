//! Sounds: a sample together with every setting, picked from the header's browser.
//!
//! Factory sounds are listed in `Sounds/factory.json` (built into the plugin); their samples are
//! FLAC files the installer puts in the factory folder (see [`factory_dirs`]). A user sound is a
//! `.pvsound` file in [`user_dir`] that carries its own sample, so it never depends on the file
//! it was made from.

use crate::embed::EmbeddedAudio;
use crate::folders;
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
    #[serde(default, skip_serializing_if = "is_empty_slots")]
    pub fx_slots: [u8; crate::fx::SLOTS],
}

fn is_empty_slots(s: &[u8; crate::fx::SLOTS]) -> bool {
    s.iter().all(|&v| v == 0)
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
    /// When no factory sample was found: the folders that were searched (to tell the user).
    /// Empty when the factory sounds are there.
    pub factory_missing: Vec<PathBuf>,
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
        Self::build(factory(), &factory_dirs(), user_sounds())
    }

    /// Init, the factory sounds whose samples are in one of `dirs`, then `user`. A factory sound
    /// without its sample isn't listed (picking it could only fail); when none is found the
    /// library says where it looked (pv-synth#34).
    fn build(factory: Vec<Sound>, dirs: &[PathBuf], user: Vec<Entry>) -> Self {
        let installed = |name: &String| dirs.iter().any(|d| d.join(name).is_file());
        let found: Vec<Sound> =
            factory.into_iter().filter(|s| s.sample.iter().chain(&s.sample_b).all(installed)).collect();
        let factory_missing = if found.is_empty() {
            // The source tree is only there for a build made from it: not worth showing.
            let source = Path::new(env!("CARGO_MANIFEST_DIR"));
            dirs.iter().filter(|d| !d.starts_with(source)).cloned().collect()
        } else {
            Vec::new()
        };
        // Init first: no sample, every control at its default.
        let mut sounds: Vec<Entry> = std::iter::once(init_sound())
            .chain(found)
            .map(|sound| Entry { sound, file: None })
            .collect();
        sounds.extend(user);
        Self { sounds, factory_missing }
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
    let mut out: Vec<Entry> = user_dirs()
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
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
    // The same name in both folders (see `user_dirs`): the first one, from the folder saved to.
    let mut seen = std::collections::HashSet::new();
    out.retain(|e| seen.insert(e.sound.name.clone()));
    out
}

/// The folder inside `SpaceKidLabs/PV Synth` that holds the factory samples.
const SOUNDS: &str = "Sounds";

/// An environment variable holding a path, if it's set and absolute (XDG says to ignore
/// relative ones; an empty one means unset).
fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Where the installer puts the factory samples, most likely first.
pub fn factory_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("PVSYNTH_SOUNDS").filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(dir));
    }
    let ours = |base: PathBuf| base.join("SpaceKidLabs").join("PV Synth").join(SOUNDS);
    #[cfg(target_os = "macos")]
    {
        dirs.push(ours(PathBuf::from("/Library/Application Support")));
        if let Some(home) = env_dir("HOME") {
            dirs.push(ours(home.join("Library/Application Support")));
        }
    }
    #[cfg(target_os = "windows")]
    {
        // ProgramData is where INSTALL.txt says; it's never moved by OneDrive. The fallback is
        // its usual place, for a host started without the variable.
        dirs.push(ours(env_dir("PROGRAMDATA").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))));
        if let Some(appdata) = env_dir("APPDATA") {
            dirs.push(ours(appdata));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // In a Flatpak host XDG_DATA_HOME is the app's own ~/.var/app/<id>/data (pv-synth#35).
        if let Some(data) = env_dir("XDG_DATA_HOME") {
            dirs.push(ours(data));
        }
        if let Some(home) = env_dir("HOME") {
            dirs.push(ours(home.join(".local/share")));
        }
    }
    // Inside the plugin's own bundle: a host can always read the plugin it loaded, sandboxed
    // or not. The Linux archive ships the samples in PV Synth.vst3/Contents/Resources/Sounds.
    #[cfg(unix)]
    for binary in own_binary() {
        if let Some(contents) = binary.parent().and_then(Path::parent) {
            let dir = contents.join("Resources").join(SOUNDS);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // The CLAP is a single file on Linux: it uses the samples in the VST3 next door.
        let in_vst3 = |base: PathBuf| base.join("PV Synth.vst3/Contents/Resources").join(SOUNDS);
        if let Some(home) = env_dir("HOME") {
            dirs.push(in_vst3(home.join(".vst3")));
        }
        dirs.push(in_vst3(PathBuf::from("/usr/lib/vst3")));
        dirs.push(in_vst3(PathBuf::from("/usr/local/lib/vst3")));
        dirs.push(ours(PathBuf::from("/usr/share")));
        dirs.push(PathBuf::from("/opt/SpaceKidLabs/PV Synth").join(SOUNDS));
    }
    // A build run from the source tree.
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SOUNDS));
    dirs
}

/// The file this code was loaded from (the plugin's .so / Mach-O inside its bundle), as the
/// dynamic loader has it, and its real path if that's a symlink. `current_exe` would be the host.
#[cfg(unix)]
fn own_binary() -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: dladdr only reads the address and fills `info`; dli_fname, when set, is a
    // NUL-terminated string owned by the loader that lives as long as the library.
    let path = unsafe {
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(own_binary as *const libc::c_void, &mut info) == 0 || info.dli_fname.is_null() {
            return Vec::new();
        }
        PathBuf::from(std::ffi::OsStr::from_bytes(std::ffi::CStr::from_ptr(info.dli_fname).to_bytes()))
    };
    let mut out = vec![path.clone()];
    if let Ok(real) = path.canonicalize() {
        if real != path {
            out.push(real);
        }
    }
    out
}

pub fn find_factory_sample(name: &str) -> Option<PathBuf> {
    factory_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// Where the user's own sounds are saved.
pub fn user_dir() -> Option<PathBuf> {
    user_dirs().into_iter().next()
}

/// Where user sounds are read from: the folder they're saved to first (see `folders`). On Linux also
/// ~/.local/share when XDG_DATA_HOME points elsewhere (pv-synth#35), where 0.3.2 and older saved them.
fn user_dirs() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        env_dir("HOME").map_or(Vec::new(), |h| folders::mac(&h, "Library/Application Support/SpaceKidLabs/PV Synth/User Sounds"))
    } else if cfg!(target_os = "windows") {
        env_dir("APPDATA")
            .or_else(|| env_dir("USERPROFILE").map(|p| p.join("AppData").join("Roaming")))
            .map(|b| b.join("SpaceKidLabs").join("PV Synth").join("User Sounds"))
            .into_iter()
            .collect()
    } else {
        let sub = "SpaceKidLabs/PV Synth/User Sounds";
        let mut dirs = folders::linux(sub);
        if let Some(home) = env_dir("HOME").map(|h| h.join(".local/share").join(sub)) {
            if !dirs.contains(&home) {
                dirs.push(home);
            }
        }
        dirs
    }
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
    *params.fx_slots.write().unwrap() = crate::fx::clean_slots(sound.fx_slots);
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
        fx_slots: crate::fx::clean_slots(*params.fx_slots.read().unwrap()),
    })
}

/// A name a sound can be saved under: without the spaces and dots at its end, which Windows drops
/// from file names, and not one Windows keeps for itself. The same on every system, so that a
/// sound can move between them (pv-synth#37).
pub fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim().trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return Err("Type a name".into());
    }
    // CON, con and CON.old are all the console.
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_uppercase();
    let numbered = |s: &str| {
        let mut rest = s.chars();
        matches!((rest.next(), rest.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$")
        || ["COM", "LPT"].iter().any(|p| stem.strip_prefix(p).is_some_and(numbered))
    {
        return Err(format!("“{name}” can't be used on Windows"));
    }
    Ok(name.to_string())
}

/// A sound's file, without the folder.
fn file_name(name: &str) -> Result<String, String> {
    let safe: String = check_name(name)?
        .chars()
        .map(|c| if c.is_control() || r#"/\:*?"<>|"#.contains(c) { '-' } else { c })
        .collect();
    Ok(format!("{safe}.{USER_EXTENSION}"))
}

/// Save a user sound, replacing one of the same name. Returns its file.
pub fn save_user(sound: &Sound) -> Result<PathBuf, String> {
    save_in(&user_dir().ok_or("no folder for user sounds")?, sound)
}

fn save_in(dir: &Path, sound: &Sound) -> Result<PathBuf, String> {
    let file = path_for(dir, &sound.name)?;
    let text = serde_json::to_string(sound).map_err(|e| e.to_string())?;
    folders::write_whole(&file, &text).map_err(|e| format!("can't save {}: {e}", file.display()))?;
    Ok(file)
}

/// The file for this name: the one it has, or the first free one. Different names can ask for the
/// same file ("a?b" and "a-b"); the second one gets a number, so neither is lost.
fn path_for(dir: &Path, name: &str) -> Result<PathBuf, String> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    let first = file_name(name)?;
    let stem = first.trim_end_matches(USER_EXTENSION).trim_end_matches('.');
    let files: Vec<PathBuf> = (1..=99)
        .map(|n| dir.join(if n == 1 { first.clone() } else { format!("{stem} {n}.{USER_EXTENSION}") }))
        .collect();
    // Only the case differs: on most Macs and on Windows that is the same file.
    let named = |p: &Path| {
        let saved: Option<Named> = std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok());
        saved.is_some_and(|s| s.name.to_lowercase() == name.to_lowercase())
    };
    files
        .iter()
        .find(|p| named(p))
        .or_else(|| files.iter().find(|p| !p.exists()))
        .cloned()
        .ok_or_else(|| "too many sounds with this name".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As in fax#17: "a?b" and "a-b" are the same file name.
    #[test]
    fn names_that_share_a_file_name_are_both_kept() {
        let dir = std::env::temp_dir().join(format!("pvsynth-clash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut sound = init_sound();
        let mut save = |name: &str, category: &str| {
            (sound.name, sound.category) = (name.into(), category.into());
            save_in(&dir, &sound).unwrap()
        };
        let files = ["a-b", "a?b", "a*b"].map(|n| save(n, "one"));
        // The same name again replaces its own, and nothing else.
        assert_eq!(["a-b", "a?b", "a*b"].map(|n| save(n, "two")), files);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
        for (file, name) in files.iter().zip(["a-b", "a?b", "a*b"]) {
            let s: Sound = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
            assert_eq!((s.name.as_str(), s.category.as_str()), (name, "two"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
    fn names_work_as_files_on_every_system() {
        for (typed, file) in [
            ("Rain", "Rain.pvsound"),
            ("  Rain. . ", "Rain.pvsound"),
            ("Rain v1.2", "Rain v1.2.pvsound"),
            ("a/b\\c:d*?\"<>|\t!", "a-b-c-d-------!.pvsound"),
            ("Console", "Console.pvsound"),
            ("COM10", "COM10.pvsound"),
            ("COM", "COM.pvsound"),
            ("Null", "Null.pvsound"),
            ("Гроза ☂", "Гроза ☂.pvsound"),
        ] {
            assert_eq!(file_name(typed).as_deref(), Ok(file), "{typed:?}");
        }
        for typed in ["", " . ", "CON", "con", "Nul", "aux.old", "PRN .x", "COM1", "lpt9", "COM¹", "NUL.", " con "] {
            assert!(file_name(typed).is_err(), "{typed:?}");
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

    /// pv-synth#34: no factory samples anywhere. The library still opens: Init, the user's
    /// sounds, and the folders it looked in.
    #[test]
    fn library_without_factory_samples() {
        let empty = std::env::temp_dir().join(format!("pvsynth-no-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&empty).unwrap();
        let dirs = vec![empty.clone()];

        let lib = Library::build(factory(), &dirs, Vec::new());
        assert_eq!(lib.sounds.len(), 1, "only Init");
        assert_eq!(lib.sounds[0].sound.name, INIT);
        assert!(lib.categories().is_empty());
        assert_eq!(lib.factory_missing, dirs);

        let mut mine = init_sound();
        mine.name = "Mine".into();
        mine.category = USER_CATEGORY.into();
        let user = vec![Entry { sound: mine, file: Some(empty.join("Mine.pvsound")) }];
        let lib = Library::build(factory(), &dirs, user);
        assert_eq!(lib.sounds.len(), 2);
        assert_eq!(lib.categories(), vec![USER_CATEGORY.to_string()]);
        assert_eq!(lib.index_of("Mine"), Some(1));
        let _ = std::fs::remove_dir(&empty);
    }

    /// The factory folder inside the plugin's bundle comes from the loaded file's own path.
    #[cfg(unix)]
    #[test]
    fn finds_its_own_binary() {
        let found = own_binary();
        assert!(found.first().is_some_and(|p| p.is_file()), "{found:?}");
    }

    #[test]
    fn library_with_factory_samples() {
        let dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("Sounds")];
        let lib = Library::build(factory(), &dirs, Vec::new());
        assert_eq!(lib.sounds.len(), 1 + factory().len());
        assert!(lib.factory_missing.is_empty());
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
            ..Default::default()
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
                ..Default::default()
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
