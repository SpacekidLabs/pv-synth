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
pub mod engine;
pub mod loader;
pub mod stft;

use analysis::Analysis;
use atomic_float::AtomicF32;
use engine::{Engine, EnvParams, HopParams, MAX_VOICES};
use nih_plug::prelude::*;
use nih_plug_egui::{
    create_egui_editor,
    egui::{self, Color32, Pos2, Sense, Stroke, Vec2},
    widgets, EguiState,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

const OVERVIEW_BUCKETS: usize = 1200;
const AUDIO_EXTENSIONS: [&str; 6] = ["wav", "flac", "aif", "aiff", "mp3", "ogg"];

#[derive(Enum, Debug, PartialEq, Eq, Clone, Copy)]
pub enum PlayMode {
    /// MIDI notes start voices, transposed relative to the root note.
    #[name = "MIDI Notes"]
    Notes,
    /// One voice plays continuously at original pitch; MIDI is ignored.
    #[name = "Drone"]
    Drone,
}

fn is_audio_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// What the user loaded; saved with the project so the sample comes back on reload.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SampleSettings {
    pub path: Option<String>,
    pub fft_size: usize,
}

impl Default for SampleSettings {
    fn default() -> Self {
        Self {
            path: None,
            fft_size: 2048,
        }
    }
}

#[derive(Params)]
pub struct PvParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
    #[persist = "sample"]
    pub sample: Arc<RwLock<SampleSettings>>,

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
}

fn note_name(note: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[note.rem_euclid(12) as usize], note.div_euclid(12) - 1)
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

impl Default for PvParams {
    fn default() -> Self {
        Self {
            editor_state: EguiState::from_size(740, 640),
            sample: Arc::new(RwLock::new(SampleSettings::default())),

            position: FloatParam::new("Position", 0.0, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit(" %")
                .with_value_to_string(formatters::v2s_f32_percentage(1))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            speed: FloatParam::new("Speed", 1.0, FloatRange::Linear { min: -4.0, max: 4.0 })
                .with_step_size(0.01)
                .with_unit("x"),
            freeze: BoolParam::new("Freeze", false),
            transient_preserve: FloatParam::new(
                "Transient Preserve",
                0.5,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
            noise_threshold: FloatParam::new(
                "Noise Threshold",
                0.0,
                FloatRange::Skewed {
                    min: 0.0,
                    max: 0.2,
                    factor: FloatRange::skew_factor(-1.5),
                },
            )
            .with_value_to_string(Arc::new(|v| format!("{v:.4}"))),
            incoherence: FloatParam::new(
                "Incoherence",
                0.0,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
            gain: FloatParam::new(
                "Gain",
                util::db_to_gain(0.0),
                FloatRange::Skewed {
                    min: util::db_to_gain(-36.0),
                    max: util::db_to_gain(12.0),
                    factor: FloatRange::gain_skew_factor(-36.0, 12.0),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(50.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_gain_to_db(1))
            .with_string_to_value(formatters::s2v_f32_gain_to_db()),

            mode: EnumParam::new("Mode", PlayMode::Notes),
            root_note: IntParam::new("Root Note", 60, IntRange::Linear { min: 0, max: 127 })
                .with_value_to_string(Arc::new(|v| note_name(v))),
            retrigger: BoolParam::new("Retrigger", true),
            attack: ms_param("Attack", 10.0, 1.0, 5_000.0),
            release: ms_param("Release", 400.0, 5.0, 10_000.0),
            bend_range: IntParam::new("Bend Range", 2, IntRange::Linear { min: 0, max: 24 })
                .with_unit(" st"),
        }
    }
}

/// Information about the loaded sample for the GUI.
#[derive(Default)]
pub struct SampleInfo {
    pub status: String,
    pub error: bool,
    pub overview: Vec<(f32, f32)>,
    /// (normalised position, strength) of each detected onset.
    pub onsets: Vec<(f32, f32)>,
}

/// State shared between the GUI, background loader and audio thread.
pub struct Shared {
    pub playhead: AtomicF32,
    /// Per-voice playheads for the GUI; negative = voice idle or following the master playhead.
    pub voice_playheads: [AtomicF32; MAX_VOICES],
    pub host_sample_rate: AtomicF32,
    pub loading: AtomicBool,
    pub info: Mutex<SampleInfo>,
    /// (path, fft size, sample rate) of what's loaded, to skip redundant reloads.
    loaded_key: Mutex<Option<(String, usize, u32)>>,
    to_audio: Mutex<rtrb::Producer<Box<Analysis>>>,
    garbage: Mutex<rtrb::Consumer<Box<Analysis>>>,
}

pub enum Task {
    /// (Re)load the sample described by `PvParams::sample` at the current host rate.
    Load,
}

pub struct PvSynth {
    params: Arc<PvParams>,
    shared: Arc<Shared>,
    engine: Engine,
    from_loader: rtrb::Consumer<Box<Analysis>>,
    to_garbage: rtrb::Producer<Box<Analysis>>,
    last_position: f32,
    sample_rate: f32,
    /// Last pitch-bend wheel value in -1..1 (re-scaled whenever the bend range changes).
    bend: f32,
}

impl Default for PvSynth {
    fn default() -> Self {
        let (to_audio, from_loader) = rtrb::RingBuffer::new(4);
        let (to_garbage, garbage) = rtrb::RingBuffer::new(16);
        Self {
            params: Arc::new(PvParams::default()),
            shared: Arc::new(Shared {
                playhead: AtomicF32::new(0.0),
                voice_playheads: std::array::from_fn(|_| AtomicF32::new(-1.0)),
                host_sample_rate: AtomicF32::new(48_000.0),
                loading: AtomicBool::new(false),
                info: Mutex::new(SampleInfo {
                    status: "No sample loaded".into(),
                    ..Default::default()
                }),
                loaded_key: Mutex::new(None),
                to_audio: Mutex::new(to_audio),
                garbage: Mutex::new(garbage),
            }),
            engine: Engine::new(),
            from_loader,
            to_garbage,
            last_position: f32::NAN,
            sample_rate: 48_000.0,
            bend: 0.0,
        }
    }
}

/// Decode, resample and analyse the configured sample, then hand it to the audio thread.
/// Runs on a background thread (or synchronously from `initialize()` when restoring a project).
fn run_load(shared: &Shared, params: &PvParams) {
    // Free whatever the audio thread has handed back.
    if let Ok(mut g) = shared.garbage.lock() {
        while g.pop().is_ok() {}
    }

    let settings = params.sample.read().map(|s| s.clone()).unwrap_or_default();
    let Some(path) = settings.path.clone() else {
        return;
    };
    let host_sr = shared.host_sample_rate.load(Ordering::Relaxed);
    let key = (path.clone(), settings.fft_size, host_sr as u32);
    if shared.loaded_key.lock().unwrap().as_ref() == Some(&key) {
        return;
    }

    shared.loading.store(true, Ordering::Release);
    let name = PathBuf::from(&path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    {
        let mut info = shared.info.lock().unwrap();
        info.status = format!("Analysing {name}…");
        info.error = false;
    }

    let result = loader::decode_file(PathBuf::from(&path).as_path()).map(|decoded| {
        let channels: Vec<Vec<f32>> = decoded
            .channels
            .iter()
            .map(|c| loader::resample(c, decoded.sample_rate, host_sr))
            .collect();
        let analysis = Analysis::compute(&channels, settings.fft_size, host_sr);
        let overview = loader::overview(&channels, OVERVIEW_BUCKETS);
        (decoded, channels[0].len(), analysis, overview)
    });

    match result {
        Ok((decoded, len, analysis, overview)) => {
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

            let pushed = shared
                .to_audio
                .lock()
                .unwrap()
                .push(Box::new(analysis))
                .is_ok();
            let mut info = shared.info.lock().unwrap();
            if pushed {
                info.status = status;
                info.error = false;
                info.overview = overview;
                info.onsets = onsets;
                *shared.loaded_key.lock().unwrap() = Some(key);
            } else {
                info.status = "Audio engine busy (is the plugin processing?) — try again".into();
                info.error = true;
            }
        }
        Err(e) => {
            let mut info = shared.info.lock().unwrap();
            info.status = format!("{name}: {e}");
            info.error = true;
        }
    }
    shared.loading.store(false, Ordering::Release);
}

impl Plugin for PvSynth {
    const NAME: &'static str = "PV Synth";
    const VENDOR: &'static str = "PVSYNTH";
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
        self.params.clone()
    }

    fn task_executor(&mut self) -> TaskExecutor<Self> {
        let shared = self.shared.clone();
        let params = self.params.clone();
        Box::new(move |task| match task {
            Task::Load => run_load(&shared, &params),
        })
    }

    fn editor(&mut self, async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        let params = self.params.clone();
        let shared = self.shared.clone();
        create_egui_editor(
            self.params.editor_state.clone(),
            (),
            |_, _| {},
            move |ctx, setter, _| {
                draw_editor(ctx, setter, &params, &shared, &async_executor);
            },
        )
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        self.shared
            .host_sample_rate
            .store(buffer_config.sample_rate, Ordering::Relaxed);
        self.sample_rate = buffer_config.sample_rate;
        // Restoring a project (or a sample-rate change): load synchronously so offline bounces
        // have the sample from the very first block. `run_load` skips work if nothing changed.
        context.execute(Task::Load);
        true
    }

    fn reset(&mut self) {
        self.engine.reset();
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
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

        // Moving the Position knob (or automating it) scrubs the playhead.
        let pos = self.params.position.value();
        if pos != self.last_position {
            if !self.last_position.is_nan() {
                self.engine.seek(pos);
            }
            self.last_position = pos;
        }

        let hop = HopParams {
            speed: self.params.speed.value(),
            freeze: self.params.freeze.value(),
            transient_preserve: self.params.transient_preserve.value(),
            noise_threshold: self.params.noise_threshold.value(),
            incoherence: self.params.incoherence.value(),
        };

        let env = EnvParams::from_ms(
            self.params.attack.value(),
            self.params.release.value(),
            self.sample_rate,
        );
        let notes_mode = self.params.mode.value() == PlayMode::Notes;
        self.engine.set_drone(!notes_mode, &hop);
        if !notes_mode {
            // Leaving Notes mode releases anything still held.
            self.engine.all_notes_off();
        }
        let bend_range = self.params.bend_range.value() as f32;
        self.engine.set_pitch_bend(self.bend * bend_range);
        let root = self.params.root_note.value() as f32;
        let retrigger = self.params.retrigger.value();

        if !self.engine.has_sample() {
            while context.next_event().is_some() {}
            for ch in buffer.as_slice() {
                ch.fill(0.0);
            }
            return ProcessStatus::KeepAlive;
        }

        // Sample-accurate MIDI: handle every event due at or before the current sample.
        let mut next_event = context.next_event();
        for (sample_idx, mut frame) in buffer.iter_samples().enumerate() {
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
                    _ => {}
                }
                next_event = context.next_event();
            }

            let gain = self.params.gain.smoothed.next();
            let out = self.engine.next_frame(&hop, &env);
            let n = frame.len();
            for (c, sample) in frame.iter_mut().enumerate() {
                *sample = if n == 1 {
                    0.5 * (out[0] + out[1]) * gain
                } else {
                    out[c.min(1)] * gain
                };
            }
        }

        self.shared
            .playhead
            .store(self.engine.position(), Ordering::Relaxed);
        let mut positions = [-1.0f32; MAX_VOICES];
        self.engine.voice_positions(&mut positions);
        for (slot, p) in self.shared.voice_playheads.iter().zip(positions) {
            slot.store(p, Ordering::Relaxed);
        }
        ProcessStatus::KeepAlive
    }
}

fn draw_editor(
    ctx: &egui::Context,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    executor: &AsyncExecutor<PvSynth>,
) {
    // Drain buffers the audio thread has finished with (cheap when empty).
    if let Ok(mut g) = shared.garbage.try_lock() {
        while g.pop().is_ok() {}
    }

    // Drag-and-drop: files dropped anywhere on the window.
    let (hovered, dropped) = ctx.input(|i| {
        (
            i.raw.hovered_files.iter().find_map(|f| f.path.clone()),
            i.raw.dropped_files.iter().find_map(|f| f.path.clone()),
        )
    });
    if let Some(path) = dropped {
        if is_audio_file(&path) {
            params.sample.write().unwrap().path = Some(path.to_string_lossy().into());
            executor.execute_background(Task::Load);
        } else {
            let mut info = shared.info.lock().unwrap();
            info.status = format!(
                "Can't load {}: expected {}",
                path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into()),
                AUDIO_EXTENSIONS.join(" / ")
            );
            info.error = true;
        }
    }

    egui::CentralPanel::default().show(ctx, |ui| {
        ui.horizontal(|ui| {
            ui.heading("PV Synth");
            ui.add_space(12.0);
            let loading = shared.loading.load(Ordering::Acquire);
            if ui
                .add_enabled(!loading, egui::Button::new("Load sample…"))
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Audio", &AUDIO_EXTENSIONS)
                    .pick_file()
                {
                    params.sample.write().unwrap().path = Some(path.to_string_lossy().into());
                    executor.execute_background(Task::Load);
                }
            }
            ui.add_space(12.0);
            ui.label("FFT");
            let current = params.sample.read().unwrap().fft_size;
            for &n in &stft::FFT_SIZES {
                if ui
                    .add_enabled(!loading, egui::SelectableLabel::new(current == n, n.to_string()))
                    .clicked()
                    && current != n
                {
                    params.sample.write().unwrap().fft_size = n;
                    executor.execute_background(Task::Load);
                }
            }
            if loading {
                ui.spinner();
            }
        });

        let info = shared.info.lock().unwrap();
        ui.colored_label(
            if info.error { Color32::LIGHT_RED } else { Color32::GRAY },
            &info.status,
        );
        ui.add_space(4.0);

        // Waveform + onsets + playhead. Click or drag to scrub.
        let size = Vec2::new(ui.available_width(), 150.0);
        let (response, painter) = ui.allocate_painter(size, Sense::click_and_drag());
        let rect = response.rect;
        painter.rect_filled(rect, 4.0, Color32::from_gray(24));
        let mid = rect.center().y;
        let half = rect.height() * 0.45;
        if !info.overview.is_empty() {
            let n = info.overview.len() as f32;
            for (i, &(mn, mx)) in info.overview.iter().enumerate() {
                let x = rect.left() + rect.width() * (i as f32 + 0.5) / n;
                painter.line_segment(
                    [
                        Pos2::new(x, mid - mx.clamp(-1.0, 1.0) * half),
                        Pos2::new(x, mid - mn.clamp(-1.0, 1.0) * half + 0.5),
                    ],
                    Stroke::new(1.0, Color32::from_rgb(90, 140, 200)),
                );
            }
            let threshold = 1.0 - params.transient_preserve.value();
            let active = params.transient_preserve.value() > 0.0;
            for &(pos, strength) in &info.onsets {
                let x = rect.left() + rect.width() * pos;
                let color = if active && strength >= threshold {
                    Color32::from_rgba_unmultiplied(255, 190, 60, 200)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 30)
                };
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.top() + 10.0)],
                    Stroke::new(1.0, color),
                );
            }
            // Master playhead (drone / non-retriggered notes) plus one line per retriggered voice.
            let x = rect.left() + rect.width() * shared.playhead.load(Ordering::Relaxed);
            painter.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(2.0, Color32::WHITE),
            );
            for vp in &shared.voice_playheads {
                let pos = vp.load(Ordering::Relaxed);
                if pos >= 0.0 {
                    let x = rect.left() + rect.width() * pos;
                    painter.line_segment(
                        [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                        Stroke::new(1.5, Color32::from_rgb(120, 230, 160)),
                    );
                }
            }
        } else {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop a WAV / FLAC / AIFF / MP3 / OGG file here, or click Load sample…",
                egui::FontId::proportional(14.0),
                Color32::GRAY,
            );
        }
        drop(info);

        let to_norm = |p: Pos2| ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        if response.drag_started() {
            setter.begin_set_parameter(&params.position);
        }
        if response.dragged() {
            if let Some(p) = response.interact_pointer_pos() {
                setter.set_parameter(&params.position, to_norm(p));
            }
        }
        if response.drag_stopped() {
            setter.end_set_parameter(&params.position);
        }
        if response.clicked() {
            if let Some(p) = response.interact_pointer_pos() {
                setter.begin_set_parameter(&params.position);
                setter.set_parameter(&params.position, to_norm(p));
                setter.end_set_parameter(&params.position);
            }
        }

        ui.add_space(10.0);
        egui::Grid::new("params")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("Position");
                ui.add(widgets::ParamSlider::for_param(&params.position, setter).with_width(420.0));
                ui.end_row();
                ui.label("Speed");
                ui.horizontal(|ui| {
                    ui.add(widgets::ParamSlider::for_param(&params.speed, setter).with_width(330.0));
                    let frozen = params.freeze.value();
                    if ui
                        .add(egui::SelectableLabel::new(frozen, "  ❄ Freeze  "))
                        .clicked()
                    {
                        setter.begin_set_parameter(&params.freeze);
                        setter.set_parameter(&params.freeze, !frozen);
                        setter.end_set_parameter(&params.freeze);
                    }
                });
                ui.end_row();
                ui.label("Transient Preserve");
                ui.add(
                    widgets::ParamSlider::for_param(&params.transient_preserve, setter)
                        .with_width(420.0),
                );
                ui.end_row();
                ui.label("Noise Threshold");
                ui.add(
                    widgets::ParamSlider::for_param(&params.noise_threshold, setter)
                        .with_width(420.0),
                );
                ui.end_row();
                ui.label("Incoherence");
                ui.add(
                    widgets::ParamSlider::for_param(&params.incoherence, setter).with_width(420.0),
                );
                ui.end_row();
                ui.label("Gain");
                ui.add(widgets::ParamSlider::for_param(&params.gain, setter).with_width(420.0));
                ui.end_row();
            });

        ui.add_space(8.0);
        ui.separator();
        egui::Grid::new("midi")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                ui.label("Mode");
                ui.horizontal(|ui| {
                    let mode = params.mode.value();
                    for (m, label) in [(PlayMode::Notes, "MIDI Notes"), (PlayMode::Drone, "Drone")] {
                        if ui.add(egui::SelectableLabel::new(mode == m, label)).clicked() && mode != m {
                            setter.begin_set_parameter(&params.mode);
                            setter.set_parameter(&params.mode, m);
                            setter.end_set_parameter(&params.mode);
                        }
                    }
                    ui.add_space(16.0);
                    let retrig = params.retrigger.value();
                    if ui
                        .add(egui::SelectableLabel::new(retrig, "Retrigger at Position"))
                        .on_hover_text(
                            "On: each note starts its own playhead at Position.\n\
                             Off: notes join the free-running playhead.",
                        )
                        .clicked()
                    {
                        setter.begin_set_parameter(&params.retrigger);
                        setter.set_parameter(&params.retrigger, !retrig);
                        setter.end_set_parameter(&params.retrigger);
                    }
                });
                ui.end_row();
                ui.label("Root Note");
                ui.horizontal(|ui| {
                    ui.add(widgets::ParamSlider::for_param(&params.root_note, setter).with_width(200.0));
                    ui.label("Bend");
                    ui.add(widgets::ParamSlider::for_param(&params.bend_range, setter).with_width(150.0));
                });
                ui.end_row();
                ui.label("Attack");
                ui.horizontal(|ui| {
                    ui.add(widgets::ParamSlider::for_param(&params.attack, setter).with_width(200.0));
                    ui.label("Release");
                    ui.add(widgets::ParamSlider::for_param(&params.release, setter).with_width(150.0));
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.small(
            "Speed 0 = scrub manually · Freeze keeps phases spinning at each bin's true frequency · \
             orange ticks = onsets that will re-align phase · green lines = note playheads",
        );
    });

    // Drop-target overlay while a file is dragged over the window.
    if let Some(path) = hovered {
        let screen = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("drop-overlay"),
        ));
        let ok = is_audio_file(&path);
        painter.rect_filled(screen, 0.0, Color32::from_black_alpha(190));
        painter.rect_stroke(
            screen.shrink(8.0),
            8.0,
            Stroke::new(2.0, if ok { Color32::from_rgb(120, 230, 160) } else { Color32::LIGHT_RED }),
            egui::StrokeKind::Inside,
        );
        let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        painter.text(
            screen.center(),
            egui::Align2::CENTER_CENTER,
            if ok { format!("Drop to load {name}") } else { format!("{name} isn't a supported audio file") },
            egui::FontId::proportional(20.0),
            Color32::WHITE,
        );
    }

    // Keep the playhead animating.
    ctx.request_repaint();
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
