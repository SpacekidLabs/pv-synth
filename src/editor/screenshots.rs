//! Renders the editor offscreen to PNG for the README — no window, GPU or screen-capture
//! permission needed. egui already turns every frame into anti-aliased triangle meshes, so a
//! small software rasterizer is enough to reproduce what the plugin draws.
//!
//! Regenerate with:
//! `cargo test --release render_readme_screenshots -- --ignored`

use super::*;
use crate::analysis::Analysis;
use crate::{loader, ParamDefaults, PvParams, PvSynth, SampleInfo};
use egui::epaint::{ClippedPrimitive, ImageData, Primitive, TextureId};
use nih_plug::wrapper::state::PluginState;
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

const PIXELS_PER_POINT: f32 = 2.0;

/// A host stand-in: parameter changes from the editor are simply ignored.
/// Remembers them for the tests, though.
#[derive(Default)]
struct NullContext {
    sets: std::sync::Mutex<Vec<(ParamPtr, f32)>>,
}

impl GuiContext for NullContext {
    fn plugin_api(&self) -> PluginApi {
        PluginApi::Clap
    }
    fn request_resize(&self) -> bool {
        false
    }
    unsafe fn raw_begin_set_parameter(&self, _: ParamPtr) {}
    unsafe fn raw_set_parameter_normalized(&self, param: ParamPtr, value: f32) {
        self.sets.lock().unwrap().push((param, value));
    }
    unsafe fn raw_end_set_parameter(&self, _: ParamPtr) {}
    fn get_state(&self) -> PluginState {
        PluginState {
            version: String::new(),
            params: Default::default(),
            fields: Default::default(),
        }
    }
    fn set_state(&self, _: PluginState) {}
}

/// A 12-second stereo demo sample: a slowly breathing chord pad with plucked notes on top.
fn demo_sample(sr: f32) -> Vec<Vec<f32>> {
    let n = (sr * 12.0) as usize;
    let mut seed = 0x1234_5678u32;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    };
    let chord = [110.0, 164.81, 220.0, 277.18, 329.63];
    let plucks = [440.0, 659.25, 554.37, 493.88, 880.0, 659.25, 739.99, 587.33];
    let mut left = Vec::with_capacity(n);
    let mut right = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / sr;
        let swell = 0.55 + 0.45 * (TAU * 0.11 * t - 1.2).sin();
        let pad: f32 = chord
            .iter()
            .enumerate()
            .map(|(j, f)| 0.07 * (TAU * f * t + j as f32).sin())
            .sum::<f32>()
            * swell;
        let step = 1.5;
        let k = (t / step) as usize;
        let local = t - k as f32 * step;
        let pluck = 0.45 * (-local * 5.0).exp() * (TAU * plucks[k % plucks.len()] * t).sin();
        let air = 0.02 * noise();
        left.push(pad + pluck + air);
        right.push(pad * 0.95 + pluck * 0.85 - air);
    }
    vec![left, right]
}

const MOD_ROUTES: [(usize, usize, f32); 10] = {
    use crate::modulation::{source::*, target};
    [
        (LFO1, target::POSITION, 0.4),
        (LFO1, target::WIDTH, 0.25),
        (LFO2, target::FORMANT, 0.15),
        (ENV, target::SMEAR, 0.6),
        (STEPS, target::MORPH, 0.5),
        (RANDOM, target::DETUNE, 0.2),
        (RANDOM, target::SPEED, -0.15),
        (GESTURE, target::MORPH, 0.35),
        (VELOCITY, target::TRANSIENTS, 0.3),
        (WHEEL, target::DELAY, 0.5),
    ]
};

fn routed(params: &mut PvParams, routes: &[(usize, usize, f32)]) {
    let mut amounts = [[0.0; crate::modulation::TARGETS]; crate::modulation::SOURCES];
    for &(s, t, a) in routes {
        amounts[s][t] = a;
    }
    params.modulation = crate::modulation::ModParams::new(&amounts);
}

struct Scene {
    file: &'static str,
    defaults: ParamDefaults,
    playhead: f32,
    voices: &'static [(f32, u8)],
    hovered_file: Option<&'static str>,
    focused: bool,
    /// The library sound shown in the header, and whether the browser is open.
    sound: &'static str,
    browser: bool,
    tab: Tab,
    fx_slots: [u8; crate::fx::SLOTS],
    /// The MOD page's amounts: source, target, amount.
    routes: &'static [(usize, usize, f32)],
    /// Which source it shows.
    source: usize,
}

#[test]
#[ignore = "writes docs/*.png; run explicitly to refresh README screenshots"]
fn render_readme_screenshots() {
    let sr = 48_000.0;
    let channels = demo_sample(sr);
    let analysis = Analysis::compute(&channels, 2048, sr);
    let denom = (analysis.num_frames - 1) as f32;
    let info = SampleInfo {
        status: format!(
            "Ambient Pad.wav — {:.2} s, 2 ch, 48000 Hz · {} frames · {} onsets",
            channels[0].len() as f32 / sr,
            analysis.num_frames,
            analysis.onset_count()
        ),
        error: false,
        overview: loader::overview(&channels, crate::OVERVIEW_BUCKETS),
        duration_secs: channels[0].len() as f32 / sr,
        onsets: analysis
            .onset
            .iter()
            .enumerate()
            .filter(|(_, s)| **s > 0.0)
            .map(|(m, s)| (m as f32 / denom, *s))
            .collect(),
        pitch: Some(57.12),
    };

    let scenes = [
        Scene {
            file: "screenshot-notes.png",
            defaults: ParamDefaults {
                position: 0.25,
                speed: 0.5,
                transient_preserve: 0.7,
                loop_start: 0.16,
                loop_end: 0.86,
                loop_mode: LoopMode::PingPong,
                gesture: true,
                gesture_sync: true,
                spread: 0.3,
                unison: 3,
                detune_cents: 14.0,
                width: 0.7,
                morph: 0.4,
                attack_ms: 40.0,
                release_ms: 1200.0,
                ..Default::default()
            },
            playhead: 0.47,
            voices: &[(0.31, 60), (0.36, 64), (0.42, 67)],
            hovered_file: None,
            focused: true,
            sound: "Weather",
            browser: false,
            tab: Tab::Synth,
            fx_slots: [0; crate::fx::SLOTS],
            routes: &[],
            source: 0,
        },
        Scene {
            file: "screenshot-fx.png",
            defaults: ParamDefaults::default(),
            playhead: 0.47,
            voices: &[(0.31, 60), (0.36, 64), (0.42, 67)],
            hovered_file: None,
            focused: true,
            sound: "Weather",
            browser: false,
            tab: Tab::Fx,
            fx_slots: [1, 5, 2, 3, 0], // DIODE, PHASER, CHORUS, DELAY + empty slot
            routes: &[],
            source: 0,
        },
        Scene {
            file: "screenshot-mod.png",
            defaults: ParamDefaults { unison: 3, ..Default::default() },
            playhead: 0.47,
            voices: &[(0.31, 60), (0.36, 64), (0.42, 67)],
            hovered_file: None,
            focused: true,
            sound: "Weather",
            browser: false,
            tab: Tab::Mod,
            fx_slots: [1, 5, 2, 3, 0],
            routes: &MOD_ROUTES,
            source: 0,
        },
        Scene {
            file: "screenshot-freeze.png",
            defaults: ParamDefaults {
                position: 0.62,
                speed: 0.0,
                freeze: true,
                transient_preserve: 0.0,
                noise_threshold: 0.02,
                incoherence: 0.55,
                mode: PlayMode::Drone,
                gain_db: -3.0,
                ..Default::default()
            },
            playhead: 0.62,
            voices: &[],
            hovered_file: None,
            focused: false,
            sound: "Long Hold",
            browser: false,
            tab: Tab::Synth,
            fx_slots: [0; crate::fx::SLOTS],
            routes: &[],
            source: 0,
        },
        Scene {
            file: "screenshot-drop.png",
            defaults: ParamDefaults::default(),
            playhead: 0.2,
            voices: &[],
            hovered_file: Some("/Users/me/Samples/Field Recording — Rain.flac"),
            focused: true,
            sound: "",
            browser: false,
            tab: Tab::Synth,
            fx_slots: [0; crate::fx::SLOTS],
            routes: &[],
            source: 0,
        },
        Scene {
            file: "screenshot-library.png",
            defaults: ParamDefaults {
                position: 0.25,
                speed: 0.35,
                incoherence: 0.45,
                loop_mode: LoopMode::PingPong,
                ..Default::default()
            },
            playhead: 0.4,
            voices: &[],
            hovered_file: None,
            focused: true,
            sound: "Weather",
            browser: true,
            tab: Tab::Synth,
            fx_slots: [0; crate::fx::SLOTS],
            routes: &[],
            source: 0,
        },
    ];

    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    std::fs::create_dir_all(&out_dir).unwrap();
    for scene in &scenes {
        let plugin = PvSynth::default();
        let shared = plugin.shared.clone();
        *shared.info.lock().unwrap() = SampleInfo {
            status: info.status.clone(),
            error: false,
            overview: info.overview.clone(),
            duration_secs: info.duration_secs,
            onsets: info.onsets.clone(),
            pitch: info.pitch,
        };
        shared.playhead.store(scene.playhead, Ordering::Relaxed);
        if scene.file == "screenshot-notes.png" || scene.tab == Tab::Mod {
            // A struck metal bar as sample B, to morph into.
            let bell: Vec<f32> = (0..(sr * 4.0) as usize)
                .map(|i| {
                    let t = i as f32 / sr;
                    [523.0, 1414.0, 2731.0].iter().map(|f| 0.3 * (TAU * f * t).sin()).sum::<f32>() * (-t * 1.3).exp()
                })
                .collect();
            *shared.info_b.lock().unwrap() = SampleInfo {
                status: "Metal Bar.wav — 4.00 s, 1 ch, 48000 Hz".into(),
                overview: loader::overview(&[bell], crate::OVERVIEW_BUCKETS),
                duration_secs: 4.0,
                ..Default::default()
            };
        }
        let mut held = 0u128;
        for (slot, &(pos, note)) in shared.voice_playheads.iter().zip(scene.voices) {
            slot.store(pos, Ordering::Relaxed);
            held |= 1u128 << note;
        }
        shared.held_notes[0].store(held as u64, Ordering::Relaxed);
        shared.held_notes[1].store((held >> 64) as u64, Ordering::Relaxed);
        shared.active_voices.store(scene.voices.len(), Ordering::Relaxed);

        let mut params = PvParams::from_defaults(scene.defaults);
        routed(&mut params, scene.routes);
        *params.fx_slots.write().unwrap() = scene.fx_slots;
        if scene.tab == Tab::Mod {
            playing(&shared);
        }
        if scene.defaults.gesture || scene.tab == Tab::Mod {
            let drag: Vec<(f64, f32)> = (0..200)
                .map(|i| {
                    let t = i as f32 / 199.0;
                    (t as f64 * 4.0, 0.5 + 0.3 * t * (t * 13.0).sin() - 0.2 * (1.0 - t))
                })
                .collect();
            *params.gesture_path.write().unwrap() = gesture::record(&drag).unwrap().path;
        }
        let image = render(&params, &shared, scene);
        let path = out_dir.join(scene.file);
        write_png(&path, &image);
        println!("wrote {}", path.display());
    }
}

/// The MOD page's sources somewhere in the middle of a note.
fn playing(shared: &Shared) {
    use crate::modulation::source::*;
    for (s, now, turns) in [
        (LFO1, 0.5, 0.68),
        (LFO2, 0.2, 1.3),
        (ENV, 0.6, 0.3),
        (STEPS, 0.1, 5.4),
        (RANDOM, 0.2, 12.6),
        (GESTURE, 0.5, 0.4),
        (VELOCITY, 0.72, 0.0),
        (WHEEL, 0.35, 0.0),
    ] {
        shared.mods.now[s].store(now, Ordering::Relaxed);
        shared.mods.turns[s].store(f64::to_bits(turns), Ordering::Relaxed);
    }
}

/// Every source's screen: `PVSYNTH_SHOTS=<folder> cargo test --release --lib render_mod_sources -- --ignored`
#[test]
#[ignore = "writes PNGs to look at"]
fn render_mod_sources() {
    let out = PathBuf::from(std::env::var("PVSYNTH_SHOTS").expect("PVSYNTH_SHOTS=<folder>"));
    for source in 0..crate::modulation::SOURCES {
        let plugin = loaded_plugin();
        playing(&plugin.shared);
        plugin.shared.active_voices.store(1, Ordering::Relaxed);
        let mut params = PvParams::default();
        routed(&mut params, &MOD_ROUTES);
        let drag: Vec<(f64, f32)> = (0..200).map(|i| (i as f64 * 0.02, 0.5 + 0.3 * (i as f32 * 0.05).sin())).collect();
        *params.gesture_path.write().unwrap() = gesture::record(&drag).unwrap().path;
        let scene = Scene {
            file: "",
            defaults: ParamDefaults::default(),
            playhead: 0.4,
            voices: &[],
            hovered_file: None,
            focused: true,
            sound: "Weather",
            browser: false,
            tab: Tab::Mod,
            fx_slots: [0; crate::fx::SLOTS],
            routes: &[],
            source,
        };
        write_png(&out.join(format!("mod-{source}.png")), &render(&params, &plugin.shared, &scene));
    }
}

#[test]
fn the_matrix_takes_clicks_and_drags() {
    use crate::modulation::{source, target};
    let plugin = loaded_plugin();
    let mut params = PvParams::default();
    routed(&mut params, &[(source::RANDOM, target::PITCH, 0.2)]);
    let at = |ptr: ParamPtr, sets: &[(ParamPtr, f32)]| {
        assert!(!sets.is_empty() && sets.iter().all(|(p, _)| *p == ptr), "{sets:?}");
        sets[sets.len() - 1].1 * 2.0 - 1.0
    };
    let press = |st: &mut EditorState, points: &[Pos2]| drag(&params, &plugin.shared, st, points);
    let mut st = new_state();
    st.tab = Tab::Mod;
    // LFO 2 › SPEED: a click puts +50 there.
    let lfo2 = params.modulation.routes[source::LFO2].all()[target::SPEED].as_ptr();
    let cell = Pos2::new(238.0, 174.0);
    assert!((at(lfo2, &press(&mut st, &[cell])) - 0.5).abs() < 1e-4);
    // Up by 30 points is +30 %, down is the other way round.
    for (dy, want) in [(-30.0, 0.3), (30.0, -0.3)] {
        let sets = press(&mut st, &[cell, cell + Vec2::new(0.0, dy / 2.0), cell + Vec2::new(0.0, dy)]);
        assert!((at(lfo2, &sets) - want).abs() < 0.011, "{sets:?}");
    }
    // A cell with something in it doesn't jump when it is clicked.
    assert!(press(&mut st, &[Pos2::new(480.0, 247.0)]).is_empty());
    // The sources' names only choose what is shown below.
    assert!(press(&mut st, &[Pos2::new(60.0, 223.0)]).is_empty());
    // STEPS is open now: one stroke over the first four bars.
    let x = |i: f32| 154.0 + 492.0 * (i + 0.5) / 16.0;
    let sets = press(&mut st, &[Pos2::new(x(0.0), 403.0), Pos2::new(x(1.0), 380.5), Pos2::new(x(3.0), 358.0)]);
    let last = |i: usize| {
        let ptr = params.modulation.steps[i].value.as_ptr();
        sets.iter().rfind(|s| s.0 == ptr).map(|s| s.1)
    };
    for (i, want) in [(0, 0.5), (1, 0.75), (2, 1.0), (3, 1.0)] {
        assert!((last(i).unwrap() - want).abs() < 0.01, "{i}: {sets:?}");
    }
    assert_eq!(last(4), None);
}

#[test]
fn recording_a_gesture_from_the_mod_page_goes_to_the_waveform() {
    let plugin = loaded_plugin();
    let params = PvParams::default();
    let mut st = new_state();
    st.tab = Tab::Mod;
    st.mod_ui = crate::mod_page::State::showing(crate::modulation::source::GESTURE);
    drag(&params, &plugin.shared, &mut st, &[Pos2::new(400.0, 403.0)]);
    assert!(st.tab == Tab::Synth && plugin.shared.gesture_armed.load(Ordering::Relaxed));
}

/// Presses at the first point, drags through the rest and lets go. Returns the parameter changes.
fn drag(params: &PvParams, shared: &Shared, state: &mut EditorState, points: &[Pos2]) -> Vec<(ParamPtr, f32)> {
    let ctx = egui::Context::default();
    apply_style(&ctx);
    let null = NullContext::default();
    let setter = ParamSetter::new(&null);
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(WIDTH as f32, HEIGHT as f32));
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let mut frames: Vec<Vec<egui::Event>> = vec![vec![], vec![egui::Event::PointerMoved(points[0])]];
    frames.push(vec![button(points[0], true)]);
    frames.extend(points.iter().map(|&p| vec![egui::Event::PointerMoved(p)]));
    frames.push(vec![button(points[points.len() - 1], false)]);
    frames.push(vec![]);
    for (i, events) in frames.into_iter().enumerate() {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            focused: true,
            time: Some(i as f64 * 0.1),
            events,
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| draw(ctx, &setter, params, shared, &|_| {}, state));
    }
    let sets = null.sets.lock().unwrap().clone();
    sets
}

fn loaded_plugin() -> PvSynth {
    let plugin = PvSynth::default();
    let mut info = plugin.shared.info.lock().unwrap();
    info.overview = vec![(-0.5, 0.5); crate::OVERVIEW_BUCKETS];
    info.duration_secs = 2.0;
    drop(info);
    plugin
}

fn new_state() -> EditorState {
    EditorState {
        saved_size: None,
        mouse_note: None,
        recording: Vec::new(),
        library: Library::load(),
        browser: Browser::default(),
        tab: Tab::Synth,
        fx_ui: crate::fx_page::FxUiState::default(),
        mod_ui: crate::mod_page::State::default(),
    }
}

/// Picking a factory sound sets every control it names to just that value.
#[test]
fn factory_sounds_arrive_as_they_were_made() {
    for sound in library::factory() {
        let plugin = PvSynth::default();
        let params = PvParams::default();
        let null = NullContext::default();
        library::apply(&sound, &params, &ParamSetter::new(&null), &plugin.shared, &|_| {}).unwrap();
        let sets = null.sets.lock().unwrap();
        for (id, ptr, _) in params.param_map() {
            let set = sets.iter().rfind(|s| s.0 == ptr).map(|s| s.1);
            let now = unsafe { ptr.preview_plain(set.unwrap_or(ptr.default_normalized_value())) };
            let want = sound.params.get(&id).copied().unwrap_or(unsafe { ptr.default_plain_value() });
            assert!((now - want).abs() <= 1e-3 * want.abs().max(1.0), "{}: {id} is {now}, not {want}", sound.name);
        }
        assert_eq!(*params.fx_slots.read().unwrap(), sound.fx_slots, "{}", sound.name);
        assert_eq!(params.sample_b.read().unwrap().path.is_some(), sound.sample_b.is_some(), "{}", sound.name);
    }
}

#[test]
fn dragging_the_waveform_moves_the_handles_or_the_position() {
    let plugin = loaded_plugin();
    let params = PvParams::from_defaults(ParamDefaults {
        loop_start: 0.25,
        loop_end: 0.75,
        ..Default::default()
    });
    // The waveform spans x = 20..940, with the handles just above y = 105.
    let x = |t: f32| 20.0 + 920.0 * t;
    let path = |from: f32, to: f32, y: f32| [Pos2::new(x(from), y), Pos2::new(x((from + to) / 2.0), y), Pos2::new(x(to), y)];
    for (from, to, y, expected) in [
        (0.25, 0.4, 101.0, params.loop_start.as_ptr()),
        (0.755, 0.5, 99.0, params.loop_end.as_ptr()),
        (0.25, 0.4, 149.0, params.position.as_ptr()),
        (0.5, 0.6, 101.0, params.position.as_ptr()),
    ] {
        let sets = drag(&params, &plugin.shared, &mut new_state(), &path(from, to, y));
        assert!(!sets.is_empty() && sets.iter().all(|(p, _)| *p == expected), "{from} -> {to}: {sets:?}");
        assert!((sets[sets.len() - 1].1 - to).abs() < 0.01, "{from} -> {to}: {sets:?}");
    }
}

#[test]
fn a_drag_while_armed_becomes_the_gesture() {
    let plugin = loaded_plugin();
    let shared = &plugin.shared;
    let params = PvParams::default();
    let mut state = new_state();
    let x = |t: f32| Pos2::new(20.0 + 920.0 * t, 169.0);
    let path: Vec<Pos2> = [0.3, 0.4, 0.5, 0.6, 0.5, 0.4].map(x).to_vec();
    let last_of = |sets: &[(ParamPtr, f32)], p: ParamPtr| sets.iter().rfind(|s| s.0 == p).map(|s| s.1);

    // Not armed: only Position moves.
    let sets = drag(&params, shared, &mut state, &path);
    assert!(sets.iter().all(|s| s.0 == params.position.as_ptr()));
    assert!(params.gesture_path.read().unwrap().points().is_none());

    // A plain click while armed records nothing and stays armed.
    shared.gesture_armed.store(true, Ordering::Relaxed);
    drag(&params, shared, &mut state, &[x(0.5)]);
    assert!(shared.gesture_armed.load(Ordering::Relaxed));
    assert!(params.gesture_path.read().unwrap().points().is_none());

    // The frames are 0.1 s apart, and the press holds still for one more.
    let sets = drag(&params, shared, &mut state, &path);
    assert!(!shared.gesture_armed.load(Ordering::Relaxed));
    assert_eq!(shared.path_version.load(Ordering::Relaxed), 1);
    let stored = params.gesture_path.read().unwrap().clone();
    let points = stored.points().unwrap();
    assert!(points[0] == 0.0 && points.iter().any(|p| *p > 0.98) && (points[255] - 1.0 / 3.0).abs() < 0.02);
    let start = last_of(&sets, params.loop_start.as_ptr()).unwrap();
    let end = last_of(&sets, params.loop_end.as_ptr()).unwrap();
    assert!((start - 0.3).abs() < 0.01 && (end - 0.6).abs() < 0.01, "{start} {end}");
    assert_eq!(last_of(&sets, params.gesture.as_ptr()), Some(1.0));
    let seconds = params.gesture_seconds.preview_plain(last_of(&sets, params.gesture_seconds.as_ptr()).unwrap());
    let beats = params.gesture_beats.preview_plain(last_of(&sets, params.gesture_beats.as_ptr()).unwrap());
    assert!((seconds - 0.6).abs() < 0.11 && (beats - 1.25).abs() < 0.26, "{seconds} s, {beats} beats");
    // The scrub was heard while it was recorded.
    assert!(sets.iter().any(|s| s.0 == params.position.as_ptr()));
}

struct Canvas {
    w: usize,
    h: usize,
    /// Premultiplied RGBA in gamma (sRGB) space, 0..1 — the same space egui's GL painter blends in.
    px: Vec<[f32; 4]>,
}

struct Texture {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Texture {
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        // Bilinear, clamped.
        let x = (u * self.w as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let y = (v * self.h as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |x: usize, y: usize| self.px[y * self.w + x];
        let mut out = [0.0; 4];
        for (c, o) in out.iter_mut().enumerate() {
            let top = p(x0, y0)[c] * (1.0 - fx) + p(x1, y0)[c] * fx;
            let bot = p(x0, y1)[c] * (1.0 - fx) + p(x1, y1)[c] * fx;
            *o = top * (1.0 - fy) + bot * fy;
        }
        out
    }
}

fn to_f(c: Color32) -> [f32; 4] {
    let [r, g, b, a] = c.to_array();
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0]
}

fn render(params: &PvParams, shared: &Shared, scene: &Scene) -> Canvas {
    let ctx = egui::Context::default();
    apply_style(&ctx);
    let null = NullContext::default();
    let setter = ParamSetter::new(&null);
    let mut state = new_state();
    state.browser.open = scene.browser;
    state.tab = scene.tab;
    state.mod_ui = crate::mod_page::State::showing(scene.source);
    *params.sound_name.write().unwrap() = scene.sound.into();
    let mut textures: HashMap<TextureId, Texture> = HashMap::new();
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(WIDTH as f32, HEIGHT as f32));

    let mut primitives: Vec<ClippedPrimitive> = Vec::new();
    // A few frames so layout (text sizes, right-aligned groups) settles.
    for _ in 0..4 {
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            focused: scene.focused,
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(PIXELS_PER_POINT);
        if let Some(f) = scene.hovered_file {
            raw.hovered_files.push(egui::HoveredFile {
                path: Some(PathBuf::from(f)),
                ..Default::default()
            });
        }
        let output = ctx.run(raw, |ctx| draw(ctx, &setter, params, shared, &|_| {}, &mut state));
        for (id, delta) in output.textures_delta.set {
            let (w, h, px): (usize, usize, Vec<[f32; 4]>) = match &delta.image {
                ImageData::Color(img) => (img.size[0], img.size[1], img.pixels.iter().map(|&c| to_f(c)).collect()),
                ImageData::Font(font) => (font.size[0], font.size[1], font.srgba_pixels(None).map(to_f).collect()),
            };
            match delta.pos {
                None => {
                    textures.insert(id, Texture { w, h, px });
                }
                Some([ox, oy]) => {
                    let tex = textures.get_mut(&id).expect("partial update of unknown texture");
                    for y in 0..h {
                        for x in 0..w {
                            tex.px[(oy + y) * tex.w + ox + x] = px[y * w + x];
                        }
                    }
                }
            }
        }
        primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
    }

    let (w, h) = (
        (WIDTH as f32 * PIXELS_PER_POINT) as usize,
        (HEIGHT as f32 * PIXELS_PER_POINT) as usize,
    );
    let mut canvas = Canvas {
        w,
        h,
        px: vec![to_f(BG); w * h],
    };
    for prim in &primitives {
        let Primitive::Mesh(mesh) = &prim.primitive else {
            continue;
        };
        let Some(tex) = textures.get(&mesh.texture_id) else {
            continue;
        };
        let clip = prim.clip_rect;
        let cx0 = (clip.min.x * PIXELS_PER_POINT).floor().max(0.0) as i64;
        let cy0 = (clip.min.y * PIXELS_PER_POINT).floor().max(0.0) as i64;
        let cx1 = ((clip.max.x * PIXELS_PER_POINT).ceil() as i64).min(w as i64);
        let cy1 = ((clip.max.y * PIXELS_PER_POINT).ceil() as i64).min(h as i64);
        for tri in mesh.indices.chunks_exact(3) {
            let v = [
                &mesh.vertices[tri[0] as usize],
                &mesh.vertices[tri[1] as usize],
                &mesh.vertices[tri[2] as usize],
            ];
            let p: [Pos2; 3] = std::array::from_fn(|i| {
                Pos2::new(v[i].pos.x * PIXELS_PER_POINT, v[i].pos.y * PIXELS_PER_POINT)
            });
            let area = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
            if area.abs() < 1e-9 {
                continue;
            }
            let x0 = (p.iter().map(|q| q.x).fold(f32::MAX, f32::min).floor() as i64).max(cx0);
            let x1 = (p.iter().map(|q| q.x).fold(f32::MIN, f32::max).ceil() as i64).min(cx1);
            let y0 = (p.iter().map(|q| q.y).fold(f32::MAX, f32::min).floor() as i64).max(cy0);
            let y1 = (p.iter().map(|q| q.y).fold(f32::MIN, f32::max).ceil() as i64).min(cy1);
            let colors = [to_f(v[0].color), to_f(v[1].color), to_f(v[2].color)];
            for y in y0..y1 {
                for x in x0..x1 {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let edge = |a: Pos2, b: Pos2| (b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x);
                    let w0 = edge(p[1], p[2]) / area;
                    let w1 = edge(p[2], p[0]) / area;
                    let w2 = edge(p[0], p[1]) / area;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let u = w0 * v[0].uv.x + w1 * v[1].uv.x + w2 * v[2].uv.x;
                    let t = w0 * v[0].uv.y + w1 * v[1].uv.y + w2 * v[2].uv.y;
                    let texel = tex.sample(u, t);
                    let dst = &mut canvas.px[y as usize * w + x as usize];
                    let mut src = [0.0f32; 4];
                    for c in 0..4 {
                        src[c] = (w0 * colors[0][c] + w1 * colors[1][c] + w2 * colors[2][c]) * texel[c];
                    }
                    for c in 0..4 {
                        dst[c] = src[c] + dst[c] * (1.0 - src[3]);
                    }
                }
            }
        }
    }
    canvas
}

fn write_png(path: &Path, canvas: &Canvas) {
    let file = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), canvas.w as u32, canvas.h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().unwrap();
    let data: Vec<u8> = canvas
        .px
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]].map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8))
        .collect();
    writer.write_image_data(&data).unwrap();
}

/// The editor with a real factory sound loaded, for the website:
/// `PVSYNTH_SHOT=<file.png> cargo test --release --lib render_site_screenshot -- --ignored`
#[test]
#[ignore = "writes a PNG for the website"]
fn render_site_screenshot() {
    let name = std::env::var("PVSYNTH_SOUND").unwrap_or_else(|_| "Weather".into());
    let sound = crate::library::factory().into_iter().find(|s| s.name == name).expect("a factory sound");
    let p = |id: &str, default: f32| sound.params.get(id).copied().unwrap_or(default);
    let d = ParamDefaults::default();
    let defaults = ParamDefaults {
        position: p("position", d.position),
        speed: p("speed", d.speed),
        freeze: p("freeze", 0.0) > 0.5,
        transient_preserve: p("transient", d.transient_preserve),
        noise_threshold: p("noise", d.noise_threshold),
        incoherence: p("incoherence", d.incoherence),
        root_note: p("root", d.root_note as f32) as i32,
        retrigger: p("retrigger", 1.0) > 0.5,
        attack_ms: p("attack", d.attack_ms),
        release_ms: p("release", d.release_ms),
        loop_mode: [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot][p("loop_mode", 0.0) as usize],
        fine_cents: p("fine", d.fine_cents),
        velocity_start: p("vel_start", d.velocity_start),
        velocity_smear: p("vel_smear", d.velocity_smear),
        velocity_bright: p("vel_bright", d.velocity_bright),
        formant: p("formant", d.formant),
        spread: p("spread", d.spread),
        unison: p("unison", d.unison as f32) as i32,
        detune_cents: p("detune", d.detune_cents),
        width: p("width", d.width),
        ..d
    };
    let plugin = PvSynth::default();
    let shared = plugin.shared.clone();
    let params = PvParams::from_defaults(defaults);
    params.sample.write().unwrap().fft_size = sound.fft_size;
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Sounds").join(sound.sample.as_ref().unwrap());
    crate::run_load(&shared, &params, Some(&file), crate::Slot::A);
    assert!(!shared.info.lock().unwrap().error, "{}", shared.info.lock().unwrap().status);
    shared.playhead.store(0.46, Ordering::Relaxed);
    let voices: &[(f32, u8)] = &[(0.18, 48), (0.27, 55), (0.35, 60)];
    let mut held = 0u128;
    for (slot, &(pos, note)) in shared.voice_playheads.iter().zip(voices) {
        slot.store(pos, Ordering::Relaxed);
        held |= 1u128 << note;
    }
    shared.held_notes[0].store(held as u64, Ordering::Relaxed);
    shared.held_notes[1].store((held >> 64) as u64, Ordering::Relaxed);
    shared.active_voices.store(voices.len(), Ordering::Relaxed);
    let scene = Scene {
        file: "",
        defaults,
        playhead: 0.46,
        voices,
        hovered_file: None,
        focused: true,
        sound: Box::leak(sound.name.clone().into_boxed_str()),
        browser: false,
        tab: Tab::Synth,
        fx_slots: [0; crate::fx::SLOTS],
        routes: &[],
        source: 0,
    };
    let image = render(&params, &shared, &scene);
    let out = std::env::var("PVSYNTH_SHOT").expect("PVSYNTH_SHOT=<file.png>");
    write_png(Path::new(&out), &image);
}
