//! The plugin's egui editor: waveform scrubber, knob sections, an on-screen piano and
//! computer-keyboard ("musical typing") note input.
//!
//! Keyboard focus: clicking anywhere in the editor gives it keyboard focus (patched in
//! `vendor/egui-baseview`), so you can keep playing notes from the QWERTY keyboard while
//! turning knobs. Keys the editor doesn't use — Space, arrows, Cmd/Ctrl shortcuts — are passed
//! back to the host, so DAW transport and save shortcuts keep working.

use crate::{
    gesture, is_audio_file, GuiNote, LoopMode, PlayMode, PvParams, PvSynth, Shared, Task, ALL_NOTES_OFF,
    AUDIO_EXTENSIONS,
};
use nih_plug::prelude::*;
use nih_plug_egui::{
    create_egui_editor,
    egui::{
        self, epaint::PathShape, Align2, Color32, CornerRadius, FontId, Key, Pos2, Rect,
        RichText, Sense, Stroke, StrokeKind, Vec2,
    },
};
use std::f32::consts::PI;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[cfg(test)]
mod screenshots;

pub const WIDTH: u32 = 880;
pub const HEIGHT: u32 = 524;

mod palette {
    use super::Color32;
    pub const BG: Color32 = Color32::from_rgb(16, 18, 22);
    pub const PANEL: Color32 = Color32::from_rgb(26, 29, 36);
    pub const WELL: Color32 = Color32::from_rgb(12, 14, 17);
    pub const EDGE: Color32 = Color32::from_rgb(44, 49, 60);
    pub const TEXT: Color32 = Color32::from_rgb(226, 230, 236);
    pub const DIM: Color32 = Color32::from_rgb(130, 138, 152);
    pub const FAINT: Color32 = Color32::from_rgb(70, 76, 90);
    pub const ACCENT: Color32 = Color32::from_rgb(94, 230, 193);
    pub const WARM: Color32 = Color32::from_rgb(255, 179, 71);
    pub const ICE: Color32 = Color32::from_rgb(130, 200, 255);
    pub const VIOLET: Color32 = Color32::from_rgb(176, 140, 255);
}
use palette::*;

/// Musical-typing layout (same as most DAWs): the home row is the white keys from C, the row
/// above holds the sharps.
const KEYMAP: [(Key, i32, &str); 18] = [
    (Key::A, 0, "A"),
    (Key::W, 1, "W"),
    (Key::S, 2, "S"),
    (Key::E, 3, "E"),
    (Key::D, 4, "D"),
    (Key::F, 5, "F"),
    (Key::T, 6, "T"),
    (Key::G, 7, "G"),
    (Key::Y, 8, "Y"),
    (Key::H, 9, "H"),
    (Key::U, 10, "U"),
    (Key::J, 11, "J"),
    (Key::K, 12, "K"),
    (Key::O, 13, "O"),
    (Key::L, 14, "L"),
    (Key::P, 15, "P"),
    (Key::Semicolon, 16, ";"),
    (Key::Quote, 17, "'"),
];
const MIN_OCTAVE: i32 = -1;
const MAX_OCTAVE: i32 = 8;

/// GUI-thread state that lives as long as the editor.
pub struct EditorState {
    /// Octave of the `A` key; C4 = MIDI 60 when this is 4.
    octave: i32,
    velocity: f32,
    /// Physical key -> the note it started (so octave changes mid-press still release correctly).
    held_keys: Vec<(Key, u8)>,
    mouse_note: Option<u8>,
    /// The scrub being recorded, as (seconds, position).
    recording: Vec<(f64, f32)>,
}

impl EditorState {
    fn base_note(&self) -> i32 {
        12 * (self.octave + 1)
    }

    fn release_everything(&mut self, shared: &Shared) {
        if !self.held_keys.is_empty() || self.mouse_note.is_some() {
            self.held_keys.clear();
            self.mouse_note = None;
            shared.send_note(GuiNote {
                note: ALL_NOTES_OFF,
                velocity: 0.0,
                on: false,
            });
        }
    }
}

pub fn create(
    params: Arc<PvParams>,
    shared: Arc<Shared>,
    executor: AsyncExecutor<PvSynth>,
) -> Option<Box<dyn Editor>> {
    let state = EditorState {
        octave: 4,
        velocity: 0.8,
        held_keys: Vec::with_capacity(16),
        mouse_note: None,
        recording: Vec::new(),
    };
    shared.gesture_armed.store(false, Ordering::Relaxed);
    create_egui_editor(
        params.editor_state.clone(),
        state,
        |ctx, _| apply_style(ctx),
        move |ctx, setter, st| {
            draw(ctx, setter, &params, &shared, &|task| executor.execute_background(task), st)
        },
    )
}

fn apply_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = WELL;
    visuals.selection.bg_fill = ACCENT.linear_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(36, 40, 50);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(36, 40, 50);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(48, 54, 66);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(58, 66, 80);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, DIM);
    ctx.set_visuals(visuals);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.button_padding = Vec2::new(10.0, 4.0);
    });
}

fn draw(
    ctx: &egui::Context,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
    st: &mut EditorState,
) {
    // Free buffers the audio thread has finished with (cheap when empty).
    if let Ok(mut g) = shared.garbage.try_lock() {
        while g.pop().is_ok() {}
    }

    handle_file_drop(ctx, shared, load);
    handle_typing(ctx, shared, st);

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::same(12)))
        .show(ctx, |ui| {
            header(ui, setter, params, shared, load);
            ui.add_space(6.0);
            waveform(ui, setter, params, shared, st);
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                let spread = |ui: &mut egui::Ui| {
                    mini(ui, setter, &params.spread, "SPREAD", VIOLET);
                };
                section(ui, "TIME", spread, |ui| {
                    knob(ui, setter, &params.position, "POSITION", WARM, false);
                    knob(ui, setter, &params.speed, "SPEED", ICE, true);
                    ui.vertical(|ui| {
                        ui.add_space(14.0);
                        toggle(ui, setter, &params.freeze, "❄ FREEZE", ICE);
                        loop_mode_button(ui, setter, &params.loop_mode);
                    });
                });
                section(ui, "PHASE", |_| {}, |ui| {
                    knob(ui, setter, &params.transient_preserve, "TRANSIENTS", WARM, false);
                    knob(ui, setter, &params.noise_threshold, "NOISE", VIOLET, false);
                    knob(ui, setter, &params.incoherence, "SMEAR", VIOLET, false);
                });
                let tuning = |ui: &mut egui::Ui| {
                    mini(ui, setter, &params.fine, "FINE", ACCENT);
                    root_suggestion(ui, setter, params, shared);
                };
                section(ui, "VOICE", tuning, |ui| {
                    knob(ui, setter, &params.attack, "ATTACK", ACCENT, false);
                    knob(ui, setter, &params.release, "RELEASE", ACCENT, false);
                    if params.mode.value() == PlayMode::Drone {
                        knob(ui, setter, &params.drone_pitch, "PITCH", ACCENT, true);
                    } else {
                        knob(ui, setter, &params.root_note, "ROOT", ACCENT, false);
                    }
                    knob(ui, setter, &params.formant, "FORMANT", VIOLET, true);
                    knob(ui, setter, &params.bend_range, "BEND", ACCENT, false);
                    knob(ui, setter, &params.gain, "GAIN", TEXT, false);
                });
            });
            ui.add_space(8.0);
            piano(ui, params, shared, st);
            ui.add_space(4.0);
            footer(ui, params, shared, st);
        });

    drop_overlay(ctx);
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------------------------

fn header(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
) {
    let loading = shared.loading.load(Ordering::Acquire);
    ui.horizontal(|ui| {
        ui.label(RichText::new("PV SYNTH").size(20.0).strong().color(TEXT));
        ui.label(RichText::new("phase vocoder").size(12.0).color(DIM));
        ui.add_space(10.0);
        let load_button = ui.add_enabled(
            !loading,
            egui::Button::new(RichText::new("Load sample…").color(TEXT))
                .corner_radius(CornerRadius::same(5)),
        );
        if load_button.clicked() {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Audio", &AUDIO_EXTENSIONS)
                .pick_file()
            {
                load(Task::LoadFile(path));
            }
        }
        if loading {
            ui.spinner();
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            gesture_controls(ui, setter, params, shared);
        });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let current = params.sample.read().unwrap().fft_size;
            let sizes = crate::stft::FFT_SIZES;
            let sel = sizes.iter().position(|&n| n == current).unwrap_or(0);
            // Right-to-left layout: add in reverse so they read left-to-right.
            if let Some(i) = segmented(ui, &["4096", "2048"], 1 - sel, !loading) {
                let n = sizes[1 - i];
                if n != current {
                    params.sample.write().unwrap().fft_size = n;
                    load(Task::Load);
                }
            }
            ui.label(RichText::new("FFT").size(11.0).color(DIM));
            ui.add_space(10.0);
            let mode = params.mode.value();
            let idx = if mode == PlayMode::Notes { 1 } else { 0 };
            if let Some(i) = segmented(ui, &["DRONE", "NOTES"], idx, true) {
                let m = if i == 1 { PlayMode::Notes } else { PlayMode::Drone };
                if m != mode {
                    set(setter, &params.mode, m);
                }
            }
            ui.label(RichText::new("MODE").size(11.0).color(DIM));
        });
    });

    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = 0.0;
        let row = Vec2::new(ui.available_width(), 13.0);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            mini(ui, setter, &params.velocity_bright, "BRIGHT", VIOLET);
            mini(ui, setter, &params.velocity_smear, "SMEAR", VIOLET);
            mini(ui, setter, &params.velocity_start, "START", WARM);
            ui.label(RichText::new("VELOCITY").size(10.5).strong().color(DIM));
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let info = shared.info.lock().unwrap();
                ui.add(
                    egui::Label::new(
                        RichText::new(&info.status)
                            .size(11.5)
                            .color(if info.error { Color32::LIGHT_RED } else { DIM }),
                    )
                    .truncate(),
                );
            });
        });
    });
}

/// Record a scrub, switch it on and set its length.
fn gesture_controls(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared) {
    ui.add_space(6.0);
    let armed = shared.gesture_armed.load(Ordering::Relaxed);
    if small_button(ui, "⏺ REC", armed, Color32::LIGHT_RED)
        .on_hover_text_at_pointer("Record a gesture\nThen drag across the waveform and let go")
        .clicked()
    {
        shared.gesture_armed.store(!armed, Ordering::Relaxed);
    }
    if params.gesture_path.read().unwrap().points().is_none() {
        return;
    }
    let on = params.gesture.value();
    if small_button(ui, "GESTURE", on, VIOLET)
        .on_hover_text_at_pointer("Notes and the drone follow the recorded gesture")
        .clicked()
    {
        set(setter, &params.gesture, !on);
    }
    let synced = params.gesture_sync.value();
    let unit = RichText::new(if synced { "SYNC" } else { "FREE" }).size(10.0).color(DIM);
    if ui
        .add(egui::Label::new(unit).sense(Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text_at_pointer("Length of the gesture in beats (sync) or seconds (free)\nClick to switch")
        .clicked()
    {
        set(setter, &params.gesture_sync, !synced);
    }
    if synced {
        mini(ui, setter, &params.gesture_beats, "", VIOLET);
    } else {
        mini(ui, setter, &params.gesture_seconds, "", VIOLET);
    }
}

fn small_button(ui: &mut egui::Ui, label: &str, on: bool, color: Color32) -> egui::Response {
    let text = RichText::new(label)
        .size(11.0)
        .strong()
        .color(if on { BG } else { DIM });
    ui.add(
        egui::Button::new(text)
            .fill(if on { color } else { PANEL })
            .stroke(Stroke::new(1.0, if on { color } else { EDGE }))
            .corner_radius(CornerRadius::same(4)),
    )
}

/// A row of mutually exclusive pill buttons. Returns the clicked index.
fn segmented(ui: &mut egui::Ui, labels: &[&str], selected: usize, enabled: bool) -> Option<usize> {
    let mut clicked = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (i, label) in labels.iter().enumerate() {
            let on = i == selected;
            let text = RichText::new(*label)
                .size(11.0)
                .strong()
                .color(if on { BG } else { DIM });
            let button = egui::Button::new(text)
                .fill(if on { ACCENT } else { PANEL })
                .stroke(Stroke::new(1.0, if on { ACCENT } else { EDGE }))
                .corner_radius(CornerRadius::same(4));
            if ui.add_enabled(enabled, button).clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

// ---------------------------------------------------------------------------------------------
// Waveform
// ---------------------------------------------------------------------------------------------

fn waveform(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    st: &mut EditorState,
) {
    let size = Vec2::new(ui.available_width(), 172.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 8.0, WELL);
    painter.rect_stroke(rect, 8.0, Stroke::new(1.0, EDGE), StrokeKind::Inside);

    let ruler_h = 16.0;
    let wave = Rect::from_min_max(
        Pos2::new(rect.left() + 6.0, rect.top() + ruler_h + 4.0),
        Pos2::new(rect.right() - 6.0, rect.bottom() - 6.0),
    );
    let x_at = |t: f32| wave.left() + wave.width() * t.clamp(0.0, 1.0);
    let mid = wave.center().y;
    let half = wave.height() * 0.46;

    let info = shared.info.lock().unwrap();
    if info.overview.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Drop an audio file here  ·  or click Load sample…",
            FontId::proportional(15.0),
            DIM,
        );
        painter.text(
            rect.center() + Vec2::new(0.0, 22.0),
            Align2::CENTER_CENTER,
            AUDIO_EXTENSIONS.join("  ").to_uppercase(),
            FontId::monospace(10.0),
            FAINT,
        );
        return;
    }

    // Time ruler.
    let duration = info.duration_secs.max(1e-3);
    let step = [0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0]
        .into_iter()
        .find(|s| duration / s <= 10.0)
        .unwrap_or(120.0);
    let mut t = 0.0f32;
    while t <= duration + 1e-4 {
        let x = x_at(t / duration);
        painter.line_segment(
            [Pos2::new(x, rect.top() + ruler_h - 4.0), Pos2::new(x, rect.top() + ruler_h)],
            Stroke::new(1.0, FAINT),
        );
        painter.line_segment(
            [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
            Stroke::new(1.0, Color32::from_rgb(24, 27, 33)),
        );
        painter.text(
            Pos2::new(x + 3.0, rect.top() + 2.0),
            Align2::LEFT_TOP,
            format_time(t, step),
            FontId::monospace(9.5),
            FAINT,
        );
        t += step;
    }

    // Waveform body.
    painter.line_segment(
        [Pos2::new(wave.left(), mid), Pos2::new(wave.right(), mid)],
        Stroke::new(1.0, EDGE),
    );
    let n = info.overview.len() as f32;
    let playhead = shared.playhead.load(Ordering::Relaxed);
    for (i, &(mn, mx)) in info.overview.iter().enumerate() {
        let pos = (i as f32 + 0.5) / n;
        let x = x_at(pos);
        // Brighter left of the playhead: shows what's been played in this pass.
        let color = if pos <= playhead {
            ACCENT
        } else {
            Color32::from_rgb(52, 128, 108)
        };
        painter.line_segment(
            [
                Pos2::new(x, mid - mx.clamp(-1.0, 1.0) * half),
                Pos2::new(x, mid - mn.clamp(-1.0, 1.0) * half + 0.6),
            ],
            Stroke::new(1.0, color),
        );
    }

    // Onsets: bright when they'll re-align phase at the current Transients setting.
    let tp = params.transient_preserve.value();
    for &(pos, strength) in &info.onsets {
        let x = x_at(pos);
        let active = tp > 0.0 && strength >= 1.0 - tp;
        let (color, h) = if active { (WARM, 7.0) } else { (FAINT, 4.0) };
        painter.line_segment(
            [Pos2::new(x, wave.bottom() - h), Pos2::new(x, wave.bottom())],
            Stroke::new(1.5, color),
        );
    }
    drop(info);

    // Outside the loop region, and the region's handles.
    let (loop_a, loop_b) = (params.loop_start.value(), params.loop_end.value());
    let (xa, xb) = (x_at(loop_a.min(loop_b)), x_at(loop_a.max(loop_b)));
    let shade = Color32::from_black_alpha(150);
    for (from, to) in [(wave.left(), xa), (xb, wave.right())] {
        let outside = Rect::from_min_max(Pos2::new(from, wave.top()), Pos2::new(to, wave.bottom()));
        painter.rect_filled(outside, 0.0, shade);
    }
    let bar_y = wave.top() - 4.0;
    painter.line_segment([Pos2::new(xa, bar_y), Pos2::new(xb, bar_y)], Stroke::new(1.0, ICE.linear_multiply(0.5)));
    for (x, dir) in [(xa, 1.0), (xb, -1.0)] {
        painter.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(x, wave.top() - 9.0),
                Pos2::new(x + 7.0 * dir, bar_y),
                Pos2::new(x, wave.top() + 1.0),
            ],
            ICE,
            Stroke::NONE,
        ));
        if x > wave.left() + 0.5 && x < wave.right() - 0.5 {
            painter.line_segment(
                [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
                Stroke::new(1.0, ICE.linear_multiply(0.5)),
            );
        }
    }

    // The gesture: time runs downwards.
    let curve = |points: &mut dyn Iterator<Item = (f32, f32)>| -> Vec<Pos2> {
        points
            .map(|(pos, t)| Pos2::new(x_at(pos), wave.top() + wave.height() * t))
            .collect()
    };
    let shown = if st.recording.len() > 1 {
        let start = st.recording[0].0;
        let seconds = (st.recording[st.recording.len() - 1].0 - start).max(1e-3);
        Some(curve(&mut st.recording.iter().map(|&(t, pos)| (pos, ((t - start) / seconds) as f32))))
    } else if params.gesture.value() {
        let path = params.gesture_path.read().unwrap();
        path.points().map(|points| {
            let (lo, hi) = (loop_a.min(loop_b), loop_a.max(loop_b));
            let last = (points.len() - 1) as f32;
            curve(&mut points.iter().enumerate().map(|(i, p)| (lo + (hi - lo) * p, i as f32 / last)))
        })
    } else {
        None
    };
    if let Some(points) = shown {
        painter.add(PathShape::line(points, Stroke::new(1.5, VIOLET)));
    }

    // Position marker (where retriggered notes start).
    let px = x_at(params.position.value());
    painter.line_segment(
        [Pos2::new(px, wave.top()), Pos2::new(px, wave.bottom())],
        Stroke::new(1.0, WARM.linear_multiply(0.6)),
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(px - 5.0, rect.top() + ruler_h),
            Pos2::new(px + 5.0, rect.top() + ruler_h),
            Pos2::new(px, rect.top() + ruler_h + 7.0),
        ],
        WARM,
        Stroke::NONE,
    ));

    // Note voices' playheads.
    for vp in &shared.voice_playheads {
        let pos = vp.load(Ordering::Relaxed);
        if pos >= 0.0 {
            let x = x_at(pos);
            painter.line_segment(
                [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
                Stroke::new(1.5, ACCENT),
            );
            painter.circle_filled(Pos2::new(x, wave.top()), 2.5, ACCENT);
        }
    }

    // Master playhead.
    let frozen = params.freeze.value();
    let head_color = if frozen { ICE } else { TEXT };
    let hx = x_at(playhead);
    painter.line_segment(
        [Pos2::new(hx, wave.top()), Pos2::new(hx, wave.bottom())],
        Stroke::new(2.0, head_color),
    );
    if frozen {
        let badge = Rect::from_min_size(Pos2::new(rect.right() - 76.0, rect.top() + 22.0), Vec2::new(66.0, 18.0));
        painter.rect_filled(badge, 4.0, ICE.linear_multiply(0.18));
        painter.text(badge.center(), Align2::CENTER_CENTER, "❄ FROZEN", FontId::proportional(11.0), ICE);
    }

    // Hover readout.
    if let Some(p) = response.hover_pos() {
        let t = ((p.x - wave.left()) / wave.width()).clamp(0.0, 1.0);
        painter.line_segment(
            [Pos2::new(p.x, wave.top()), Pos2::new(p.x, wave.bottom())],
            Stroke::new(1.0, Color32::from_rgb(70, 76, 90)),
        );
        painter.text(
            Pos2::new(p.x + 5.0, wave.bottom() - 12.0),
            Align2::LEFT_CENTER,
            format!("{:.2}s", t * duration),
            FontId::monospace(10.0),
            DIM,
        );
    }

    // Drag a handle above the waveform to set the loop region; anywhere else, click or drag to
    // scrub (sets Position).
    let to_norm = |p: Pos2| ((p.x - wave.left()) / wave.width()).clamp(0.0, 1.0);
    let armed = shared.gesture_armed.load(Ordering::Relaxed);
    let handle = |p: Pos2| -> Option<&FloatParam> {
        let (da, db) = ((p.x - x_at(loop_a)).abs(), (p.x - x_at(loop_b)).abs());
        if armed || p.y > wave.top() || da.min(db) > 10.0 {
            None
        } else if da < db || (da == db && p.x < x_at(loop_a)) {
            Some(&params.loop_start)
        } else {
            Some(&params.loop_end)
        }
    };
    if response.hover_pos().and_then(handle).is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    // Which parameter the drag moves is settled where it began.
    let id = response.id;
    if response.drag_started() {
        let grabbed = ui.input(|i| i.pointer.press_origin()).and_then(handle);
        let kind = match grabbed {
            None => 0u8,
            Some(p) if std::ptr::eq(p, &params.loop_start) => 1,
            Some(_) => 2,
        };
        ui.data_mut(|d| d.insert_temp(id, kind));
        setter.begin_set_parameter(grabbed.unwrap_or(&params.position));
    }
    let dragging = match ui.data(|d| d.get_temp::<u8>(id)).unwrap_or(0) {
        0 => &params.position,
        1 => &params.loop_start,
        _ => &params.loop_end,
    };
    if response.dragged() {
        if let Some(p) = response.interact_pointer_pos() {
            setter.set_parameter(dragging, to_norm(p));
        }
    }
    if response.drag_stopped() {
        setter.end_set_parameter(dragging);
    }
    // While armed, the press, its movement and the release are the gesture.
    if armed && response.is_pointer_button_down_on() {
        if let Some(p) = response.interact_pointer_pos() {
            st.recording.push((ui.input(|i| i.time), to_norm(p)));
        }
    } else if !st.recording.is_empty() {
        let drag = std::mem::take(&mut st.recording);
        if let Some(r) = gesture::record(&drag) {
            shared.publish_path(&r.path);
            *params.gesture_path.write().unwrap() = r.path;
            // The path fills the loop region.
            set(setter, &params.loop_start, r.low);
            set(setter, &params.loop_end, r.high);
            let beats = r.seconds * shared.tempo.load(Ordering::Relaxed) / 60.0;
            set(setter, &params.gesture_beats, ((beats * 4.0).round() / 4.0).clamp(0.25, 64.0));
            set(setter, &params.gesture_seconds, r.seconds.clamp(0.05, 60.0));
            set(setter, &params.gesture, true);
            shared.gesture_armed.store(false, Ordering::Relaxed);
        }
    }
    if response.clicked() {
        if let Some(p) = response.interact_pointer_pos().filter(|&p| handle(p).is_none()) {
            set(setter, &params.position, to_norm(p));
        }
    }
}

fn format_time(t: f32, step: f32) -> String {
    if step >= 1.0 {
        if t >= 60.0 {
            format!("{}:{:02}", (t / 60.0) as u32, (t % 60.0).round() as u32)
        } else {
            format!("{t:.0}s")
        }
    } else if step >= 0.1 {
        format!("{t:.1}")
    } else {
        format!("{t:.2}")
    }
}

// ---------------------------------------------------------------------------------------------
// Controls
// ---------------------------------------------------------------------------------------------

/// `beside` goes on the title's line.
fn section(
    ui: &mut egui::Ui,
    title: &str,
    beside: impl FnOnce(&mut egui::Ui),
    add: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, EDGE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = 0.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        ui.label(RichText::new(title).size(10.5).strong().color(DIM));
                        beside(ui);
                    });
                });
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    add(ui)
                });
            });
        });
}

const KNOB_SIZE: Vec2 = Vec2::new(58.0, 88.0);
const KNOB_R: f32 = 21.0;
const ARC_START: f32 = 0.75 * PI;
const ARC_SWEEP: f32 = 1.5 * PI;

/// Rotary knob bound to a parameter.
fn knob<P: Param>(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    param: &P,
    label: &str,
    color: Color32,
    bipolar: bool,
) {
    let (rect, response) = ui.allocate_exact_size(KNOB_SIZE, Sense::click_and_drag());
    turn(ui, setter, param, &response);

    let painter = ui.painter();
    let center = Pos2::new(rect.center().x, rect.top() + 28.0);
    let shown = param.modulated_normalized_value();
    let angle = |t: f32| ARC_START + ARC_SWEEP * t;
    let arc = |from: f32, to: f32, r: f32| -> Vec<Pos2> {
        let (a, b) = if from <= to { (from, to) } else { (to, from) };
        let steps = ((b - a) * 40.0).ceil().max(1.0) as usize;
        (0..=steps)
            .map(|i| {
                let th = angle(a + (b - a) * i as f32 / steps as f32);
                center + Vec2::new(th.cos(), th.sin()) * r
            })
            .collect()
    };

    let active = response.hovered() || response.dragged();
    painter.add(PathShape::line(arc(0.0, 1.0, KNOB_R), Stroke::new(4.0, EDGE)));
    let from = if bipolar { 0.5 } else { 0.0 };
    if (shown - from).abs() > 0.002 {
        painter.add(PathShape::line(arc(from, shown, KNOB_R), Stroke::new(4.0, color)));
    }
    painter.circle_filled(center, KNOB_R - 6.0, if active { Color32::from_rgb(48, 54, 66) } else { Color32::from_rgb(38, 42, 52) });
    let th = angle(shown);
    let dir = Vec2::new(th.cos(), th.sin());
    painter.line_segment(
        [center + dir * 5.0, center + dir * (KNOB_R - 8.0)],
        Stroke::new(2.0, TEXT),
    );

    painter.text(
        Pos2::new(rect.center().x, rect.top() + 58.0),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.0),
        if active { TEXT } else { DIM },
    );
    painter.text(
        Pos2::new(rect.center().x, rect.top() + 73.0),
        Align2::CENTER_CENTER,
        param.normalized_value_to_string(shown, true),
        FontId::monospace(10.5),
        if active { color } else { TEXT },
    );

    knob_hint(response, param);
}

/// A parameter as a short line of text, turned like a knob.
fn mini<P: Param>(ui: &mut egui::Ui, setter: &ParamSetter, param: &P, label: &str, color: Color32) {
    let value = param.normalized_value_to_string(param.modulated_normalized_value(), true);
    // Wide enough for any value, so the text beside it stays put.
    let widest = [0.0, 1.0].map(|v| param.normalized_value_to_string(v, true).chars().count());
    let label_font = FontId::proportional(10.0);
    let value_font = FontId::monospace(10.5);
    let width = |text: &str, font: &FontId| {
        ui.fonts(|f| f.layout_no_wrap(text.into(), font.clone(), TEXT).size().x)
    };
    let label_w = if label.is_empty() { 0.0 } else { width(label, &label_font) + 5.0 };
    let value_w = width("0", &value_font) * widest[0].max(widest[1]).max(value.chars().count()) as f32;
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(label_w + value_w, 12.0), Sense::click_and_drag());
    turn(ui, setter, param, &response);
    let active = response.hovered() || response.dragged();
    let painter = ui.painter();
    painter.text(rect.left_center(), Align2::LEFT_CENTER, label, label_font, if active { TEXT } else { DIM });
    painter.text(
        rect.left_center() + Vec2::new(label_w, 0.0),
        Align2::LEFT_CENTER,
        value,
        value_font,
        if active { color } else { TEXT },
    );
    knob_hint(response, param);
}

/// Drag up/down (Shift = fine), scroll, double-click = reset.
fn turn<P: Param>(ui: &egui::Ui, setter: &ParamSetter, param: &P, response: &egui::Response) {
    let id = response.id;
    let current = param.unmodulated_normalized_value();

    if response.drag_started() {
        setter.begin_set_parameter(param);
        ui.data_mut(|d| d.insert_temp(id, current));
    }
    if response.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        let delta = response.drag_delta();
        let speed = if fine { 0.0008 } else { 0.005 };
        // Accumulate privately so stepped (integer) params still move smoothly under the mouse.
        let v = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(current);
        let v = (v + (delta.x - delta.y) * speed).clamp(0.0, 1.0);
        ui.data_mut(|d| d.insert_temp(id, v));
        setter.set_parameter_normalized(param, v);
    }
    if response.drag_stopped() {
        setter.end_set_parameter(param);
    }
    if response.double_clicked() {
        setter.begin_set_parameter(param);
        setter.set_parameter_normalized(param, param.default_normalized_value());
        setter.end_set_parameter(param);
    }
    if response.hovered() && !response.dragged() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll != 0.0 {
            setter.begin_set_parameter(param);
            setter.set_parameter_normalized(param, (current + scroll * 0.0015).clamp(0.0, 1.0));
            setter.end_set_parameter(param);
        }
    }
}

fn knob_hint<P: Param>(response: egui::Response, param: &P) {
    response.on_hover_text_at_pointer(format!(
        "{}\nDrag ↕ · Shift = fine · Scroll · Double-click = reset",
        param.name()
    ));
}

/// Offers the note the sample seems to have, until Root and Fine are set to it.
fn root_suggestion(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared) {
    let Some(pitch) = shared.info.lock().unwrap().pitch else {
        return;
    };
    let root = pitch.round();
    // A sharp sample has to be tuned down.
    let fine = ((root - pitch) * 1000.0).round() / 10.0;
    if params.root_note.value() == root as i32 && (params.fine.value() - fine).abs() < 1.0 {
        return;
    }
    let text = RichText::new(format!("Sounds like {} — use", crate::pitch_name(pitch)))
        .size(10.5)
        .color(WARM);
    let clicked = ui
        .add(egui::Label::new(text).sense(Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text_at_pointer("Set Root and Fine so that keys play in tune")
        .clicked();
    if clicked {
        set(setter, &params.root_note, root as i32);
        set(setter, &params.fine, fine);
    }
}

/// Steps through the loop modes.
fn loop_mode_button(ui: &mut egui::Ui, setter: &ParamSetter, param: &EnumParam<LoopMode>) {
    let (label, next) = match param.value() {
        LoopMode::Loop => ("LOOP", LoopMode::PingPong),
        LoopMode::PingPong => ("PING-PONG", LoopMode::OneShot),
        LoopMode::OneShot => ("ONE-SHOT", LoopMode::Loop),
    };
    let button = egui::Button::new(RichText::new(label).size(11.0).color(DIM))
        .fill(PANEL)
        .stroke(Stroke::new(1.0, EDGE))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(90.0, 22.0));
    if ui
        .add(button)
        .on_hover_text_at_pointer("Loop Mode\nClick for the next one")
        .clicked()
    {
        set(setter, param, next);
    }
}

fn set<P: Param>(setter: &ParamSetter, param: &P, value: P::Plain) {
    setter.begin_set_parameter(param);
    setter.set_parameter(param, value);
    setter.end_set_parameter(param);
}

fn toggle(ui: &mut egui::Ui, setter: &ParamSetter, param: &BoolParam, label: &str, color: Color32) {
    let on = param.value();
    let text = RichText::new(label)
        .size(12.0)
        .strong()
        .color(if on { BG } else { DIM });
    let button = egui::Button::new(text)
        .fill(if on { color } else { Color32::from_rgb(36, 40, 50) })
        .stroke(Stroke::new(1.0, if on { color } else { EDGE }))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(90.0, 30.0));
    if ui.add(button).clicked() {
        set(setter, param, !on);
    }
}

// ---------------------------------------------------------------------------------------------
// Keyboard: computer keys and on-screen piano
// ---------------------------------------------------------------------------------------------

fn handle_typing(ctx: &egui::Context, shared: &Shared, st: &mut EditorState) {
    // Losing focus would otherwise leave notes hanging (the key-up goes to another window).
    if !ctx.input(|i| i.focused) {
        st.release_everything(shared);
        return;
    }
    if ctx.wants_keyboard_input() {
        return;
    }

    let events = ctx.input(|i| i.events.clone());
    for event in events {
        let egui::Event::Key {
            key,
            physical_key,
            pressed,
            repeat,
            modifiers,
        } = event
        else {
            continue;
        };
        if modifiers.command || modifiers.ctrl || modifiers.mac_cmd {
            continue;
        }
        let key = physical_key.unwrap_or(key);

        if !pressed {
            if let Some(i) = st.held_keys.iter().position(|(k, _)| *k == key) {
                let (_, note) = st.held_keys.swap_remove(i);
                shared.send_note(GuiNote { note, velocity: 0.0, on: false });
            }
            continue;
        }
        if repeat {
            continue;
        }
        match key {
            Key::Z => st.octave = (st.octave - 1).max(MIN_OCTAVE),
            Key::X => st.octave = (st.octave + 1).min(MAX_OCTAVE),
            Key::C => st.velocity = (st.velocity - 0.1).max(0.1),
            Key::V => st.velocity = (st.velocity + 0.1).min(1.0),
            _ => {
                if let Some(&(_, offset, _)) = KEYMAP.iter().find(|(k, _, _)| *k == key) {
                    let note = st.base_note() + offset;
                    if (0..128).contains(&note) && !st.held_keys.iter().any(|(k, _)| *k == key) {
                        st.held_keys.push((key, note as u8));
                        shared.send_note(GuiNote {
                            note: note as u8,
                            velocity: st.velocity,
                            on: true,
                        });
                    }
                }
            }
        }
    }
}

fn is_black(note: i32) -> bool {
    matches!(note.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

fn piano(ui: &mut egui::Ui, params: &PvParams, shared: &Shared, st: &mut EditorState) {
    const OCTAVES: i32 = 4;
    let size = Vec2::new(ui.available_width(), 92.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // Show one octave below the typing range and two above it.
    let first = (st.base_note() - 12).clamp(0, 128 - 12 * OCTAVES);
    let last = first + 12 * OCTAVES; // exclusive
    let whites: Vec<i32> = (first..last).filter(|n| !is_black(*n)).collect();
    let white_w = rect.width() / whites.len() as f32;
    let black_w = white_w * 0.62;
    let black_h = rect.height() * 0.6;

    let white_rect = |i: usize| {
        Rect::from_min_size(
            Pos2::new(rect.left() + i as f32 * white_w, rect.top()),
            Vec2::new(white_w, rect.height()),
        )
        .shrink2(Vec2::new(0.75, 0.0))
    };
    let black_rect = |note: i32| -> Rect {
        // A black key sits on the boundary after the white key just below it.
        let below = whites.iter().position(|&w| w == note - 1).unwrap_or(0);
        let x = rect.left() + (below as f32 + 1.0) * white_w - black_w / 2.0;
        Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(black_w, black_h))
    };

    let typing_lo = st.base_note();
    let typing_hi = typing_lo + 17;
    let label_for = |note: i32| -> Option<&'static str> {
        KEYMAP
            .iter()
            .find(|(_, off, _)| typing_lo + off == note)
            .map(|(_, _, l)| *l)
    };
    let root = params.root_note.value();
    let lit = |note: i32| shared.is_note_held(note as u8) || st.mouse_note == Some(note as u8);

    for (i, &note) in whites.iter().enumerate() {
        let r = white_rect(i);
        let in_range = (typing_lo..=typing_hi).contains(&note);
        let fill = if lit(note) {
            ACCENT
        } else if in_range {
            Color32::from_rgb(232, 236, 242)
        } else {
            Color32::from_rgb(190, 196, 206)
        };
        painter.rect_filled(r, CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 }, fill);
        if let Some(l) = label_for(note) {
            painter.text(
                Pos2::new(r.center().x, r.bottom() - 26.0),
                Align2::CENTER_CENTER,
                l,
                FontId::monospace(11.0),
                Color32::from_rgb(60, 66, 80),
            );
        }
        if note % 12 == 0 {
            painter.text(
                Pos2::new(r.center().x, r.bottom() - 9.0),
                Align2::CENTER_CENTER,
                crate::note_name(note),
                FontId::proportional(9.5),
                Color32::from_rgb(110, 116, 130),
            );
        }
        if note == root {
            painter.circle_filled(Pos2::new(r.center().x, r.bottom() - 40.0), 3.0, WARM);
        }
    }
    for note in (first..last).filter(|n| is_black(*n)) {
        let r = black_rect(note);
        let fill = if lit(note) {
            ACCENT.linear_multiply(0.8)
        } else {
            Color32::from_rgb(24, 26, 32)
        };
        painter.rect_filled(r, CornerRadius { nw: 0, ne: 0, sw: 3, se: 3 }, fill);
        if let Some(l) = label_for(note) {
            painter.text(
                Pos2::new(r.center().x, r.bottom() - 10.0),
                Align2::CENTER_CENTER,
                l,
                FontId::monospace(10.0),
                Color32::from_rgb(170, 176, 190),
            );
        }
        if note == root {
            painter.circle_filled(Pos2::new(r.center().x, r.bottom() - 22.0), 3.0, WARM);
        }
    }

    // Mouse playing: press, glide across keys, release. Lower on the key = louder.
    let hit = |p: Pos2| -> Option<(i32, f32)> {
        if !rect.contains(p) {
            return None;
        }
        for note in (first..last).filter(|n| is_black(*n)) {
            let r = black_rect(note);
            if r.contains(p) {
                return Some((note, (p.y - r.top()) / r.height()));
            }
        }
        let i = ((p.x - rect.left()) / white_w) as usize;
        whites
            .get(i)
            .map(|&n| (n, (p.y - rect.top()) / rect.height()))
    };
    let down = response.is_pointer_button_down_on();
    let target = if down {
        response.interact_pointer_pos().and_then(hit)
    } else {
        None
    };
    let target_note = target.map(|(n, _)| n as u8);
    if target_note != st.mouse_note {
        if let Some(old) = st.mouse_note.take() {
            shared.send_note(GuiNote { note: old, velocity: 0.0, on: false });
        }
        if let Some((n, depth)) = target {
            st.mouse_note = Some(n as u8);
            shared.send_note(GuiNote {
                note: n as u8,
                velocity: (0.35 + 0.65 * depth).clamp(0.05, 1.0),
                on: true,
            });
        }
    }
}

fn footer(ui: &mut egui::Ui, params: &PvParams, shared: &Shared, st: &EditorState) {
    let focused = ui.ctx().input(|i| i.focused);
    let notes_mode = params.mode.value() == PlayMode::Notes;
    ui.horizontal(|ui| {
        if !notes_mode {
            let cents = params.drone_pitch.value() + params.fine.value() / 100.0;
            let pitch = params.root_note.value() as f32 + cents;
            ui.label(
                RichText::new(format!(
                    "Drone at {} — switch MODE to NOTES to play from the keyboard",
                    crate::pitch_name(pitch)
                ))
                .size(11.5)
                .color(DIM),
            );
        } else if focused {
            ui.label(RichText::new("⌨  KEYBOARD ON").size(11.5).strong().color(ACCENT));
            ui.label(
                RichText::new(format!(
                    "A–' play from {} · Z/X octave · C/V velocity {}",
                    crate::note_name(st.base_note()),
                    (st.velocity * 127.0).round() as u32
                ))
                .size(11.5)
                .color(DIM),
            );
        } else {
            ui.label(
                RichText::new("⌨  Click anywhere in the plugin to play it from your computer keyboard")
                    .size(11.5)
                    .color(DIM),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let voices = shared.active_voices.load(Ordering::Relaxed);
            ui.label(RichText::new(format!("VOICES {voices}/{}", crate::engine::MAX_VOICES)).monospace().size(11.0).color(if voices > 0 { ACCENT } else { FAINT }));
            if shared.mts_connected.load(Ordering::Relaxed) {
                ui.label(RichText::new("MTS-ESP").monospace().size(11.0).color(ACCENT));
            }
            ui.add_space(10.0);
            let retrig = params.retrigger.value();
            let gesture =
                params.gesture.value() && params.gesture_path.read().unwrap().points().is_some();
            let start = match (retrig, gesture) {
                (false, _) => "notes follow the playhead",
                (true, true) => "notes follow the gesture",
                (true, false) => "notes start at the orange marker",
            };
            ui.label(
                RichText::new(start)
                    .size(11.0)
                    .color(FAINT),
            );
        });
    });
}

// ---------------------------------------------------------------------------------------------
// Drag-and-drop
// ---------------------------------------------------------------------------------------------

fn handle_file_drop(ctx: &egui::Context, shared: &Shared, load: &dyn Fn(Task)) {
    let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
    let Some(path) = dropped else { return };
    if is_audio_file(&path) {
        load(Task::LoadFile(path));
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

fn drop_overlay(ctx: &egui::Context) {
    let Some(path) = ctx.input(|i| i.raw.hovered_files.iter().find_map(|f| f.path.clone())) else {
        return;
    };
    let screen = ctx.screen_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("drop-overlay"),
    ));
    let ok = is_audio_file(&path);
    let color = if ok { ACCENT } else { Color32::LIGHT_RED };
    painter.rect_filled(screen, 0.0, Color32::from_black_alpha(200));
    painter.rect_stroke(screen.shrink(10.0), 12.0, Stroke::new(2.0, color), StrokeKind::Inside);
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    painter.text(
        screen.center() - Vec2::new(0.0, 12.0),
        Align2::CENTER_CENTER,
        if ok { "Drop to load" } else { "Not a supported audio file" },
        FontId::proportional(22.0),
        color,
    );
    painter.text(
        screen.center() + Vec2::new(0.0, 16.0),
        Align2::CENTER_CENTER,
        name,
        FontId::proportional(14.0),
        TEXT,
    );
}
