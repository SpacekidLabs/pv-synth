//! The plugin's egui editor: waveform scrubber, knob sections, an on-screen piano and
//! computer-keyboard ("musical typing") note input.
//!
//! Keyboard focus: clicking anywhere in the editor gives it keyboard focus (patched in
//! `vendor/egui-baseview`), so you can keep playing notes from the QWERTY keyboard while
//! turning knobs. Keys the editor doesn't use — Space, arrows, Cmd/Ctrl shortcuts — are passed
//! back to the host, so DAW transport and save shortcuts keep working.

use crate::library::{self, Library};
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
use nih_plug_egui::EguiState;
use crate::update_check::{BannerStyle, UpdateCheck};
use std::f32::consts::PI;
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[cfg(test)]
mod screenshots;

/// The editor is laid out at this size and zoomed to fit the window.
pub const WIDTH: u32 = 960;
pub const HEIGHT: u32 = 600;
const MIN_WIDTH: f32 = 720.;
const MAX_WIDTH: f32 = 1920.;

/// How much the editor is zoomed in a window this wide.
pub fn zoom_for(window_width: u32) -> f32 {
    (window_width as f32).clamp(MIN_WIDTH, MAX_WIDTH) / WIDTH as f32
}

/// The window size for a wanted width, in the editor's shape and within the limits.
pub fn window_size_for(width: f32) -> (u32, u32) {
    let width = width.clamp(MIN_WIDTH, MAX_WIDTH);
    (width.round() as u32, (width * HEIGHT as f32 / WIDTH as f32).round() as u32)
}

/// "Lab paper": warm paper, ink outlines, flat colour.
mod palette {
    use super::Color32;
    /// The paper the panels sit on.
    pub const BG: Color32 = Color32::from_rgb(242, 238, 228);
    /// Panels, buttons and the waveform's well.
    pub const PANEL: Color32 = Color32::from_rgb(255, 253, 248);
    pub const WELL: Color32 = Color32::from_rgb(255, 253, 248);
    /// Ink: outlines and text.
    pub const EDGE: Color32 = Color32::from_rgb(22, 22, 26);
    pub const TEXT: Color32 = Color32::from_rgb(22, 22, 26);
    pub const DIM: Color32 = Color32::from_rgb(84, 80, 74);
    pub const FAINT: Color32 = Color32::from_rgb(128, 121, 110);
    /// Knob tracks, grid lines, keys out of the typing range.
    pub const TRACK: Color32 = Color32::from_rgb(228, 222, 209);
    pub const GRID: Color32 = Color32::from_rgb(236, 231, 220);
    pub const ACCENT: Color32 = Color32::from_rgb(31, 95, 209);
    pub const ACCENT_SOFT: Color32 = Color32::from_rgb(160, 184, 230);
    pub const WARM: Color32 = Color32::from_rgb(224, 83, 31);
    pub const ICE: Color32 = Color32::from_rgb(14, 138, 110);
    pub const VIOLET: Color32 = Color32::from_rgb(122, 63, 208);
    pub const VIOLET_SOFT: Color32 = Color32::from_rgb(200, 180, 236);
    /// Outline width.
    pub const LINE: f32 = 1.5;
}
use palette::*;

/// A grip in the bottom-right corner (as in BIRD and GENDY). Dragging it shows the new size;
/// letting go asks the host for it, and the zoom follows. The window doesn't change while the
/// pointer is down, because hosts answer a resize at different times and some (Live) keep the
/// bottom edge rather than the top, so the pointer's place in the view would jump with every
/// step. Only the horizontal drag counts; the editor's shape gives the height.
fn resize_corner(ctx: &egui::Context, state: &EguiState) {
    let size = 18.0;
    let screen = ctx.screen_rect();
    let corner = Rect::from_min_size(screen.max - Vec2::splat(size), Vec2::splat(size));
    // This frame's zoom (`zoom_factor()` may already hold the next frame's).
    let zoom = ctx.pixels_per_point() / ctx.native_pixels_per_point().unwrap_or(1.0);
    egui::Area::new(egui::Id::new("resize_corner"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let response = ui.interact(corner, egui::Id::new("resize_grip"), Sense::drag());
            let grab = egui::Id::new("resize_grab");
            let mut wanted = None;
            if let Some(pointer) = response.interact_pointer_pos() {
                // Points times the zoom are window pixels; the window starts at 0, 0.
                let pixels = pointer.x * zoom;
                if response.drag_started() {
                    // Where on the grip the drag began, so the size follows the pointer.
                    let offset = state.size().0 as f32 - pixels;
                    ctx.data_mut(|d| d.insert_temp(grab, offset));
                }
                let offset = ctx.data(|d| d.get_temp::<f32>(grab)).unwrap_or_default();
                wanted = Some(window_size_for(pixels + offset));
            }
            let painter = ui.painter();
            if let Some((w, h)) = wanted.filter(|_| response.dragged()) {
                // The new size, as an outline (it may reach past the window) and in numbers.
                let outline = Rect::from_min_size(screen.min, Vec2::new(w as f32, h as f32) / zoom);
                painter.rect_stroke(outline.shrink(1.0), 4.0, Stroke::new(2.0, EDGE), StrokeKind::Inside);
                let label = format!("{w} × {h}  ·  {:.0}%", zoom_for(w) * 100.0);
                let at = outline.max.min(screen.max) - Vec2::splat(28.0);
                let text = painter.layout_no_wrap(label, FontId::monospace(13.0), TEXT);
                let back = Rect::from_min_size(at - text.size(), text.size()).expand(6.0);
                painter.rect_filled(back, 3.0, PANEL);
                painter.rect_stroke(back, 3.0, Stroke::new(LINE, EDGE), StrokeKind::Inside);
                painter.galley(back.min + Vec2::splat(6.0), text, TEXT);
            }
            if response.drag_stopped() {
                if let Some(wanted) = wanted.filter(|&w| w != state.size()) {
                    state.set_requested_size(wanted);
                }
            }
            if response.hovered() || response.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeNwSe);
            }
            let color = if response.hovered() || response.dragged() { TEXT } else { FAINT };
            for i in 1..=3 {
                let d = i as f32 * 4.0;
                painter.line_segment(
                    [corner.max - Vec2::new(d + 3.0, 3.0), corner.max - Vec2::new(3.0, d + 3.0)],
                    Stroke::new(1.5, color),
                );
            }
        });
}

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
    library: Library,
    browser: Browser,
}

/// The sound browser's state.
#[derive(Default)]
struct Browser {
    open: bool,
    /// The category shown; None = all.
    category: Option<String>,
    /// The name being typed for a new user sound.
    saving: Option<String>,
    /// The last thing that went wrong (true), or a confirmation.
    message: Option<(String, bool)>,
    /// Where the name in the header is, so clicking it doesn't count as a click outside.
    anchor: Option<Rect>,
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
        library: Library::load(),
        browser: Browser::default(),
    };
    shared.gesture_armed.store(false, Ordering::Relaxed);
    let window = params.editor_state.clone();
    let reshaped = std::sync::atomic::AtomicBool::new(false);
    create_egui_editor(
        params.editor_state.clone(),
        (state, UpdateCheck::new("pv-synth", "PV Synth", env!("CARGO_PKG_VERSION"))),
        |ctx, _| apply_style(ctx),
        move |ctx, setter, (st, update)| {
            // A size saved by an older version (880 × 524) or out of range: ask for the
            // nearest one in today's shape, so nothing is cut off.
            let shaped = window_size_for(window.size().0 as f32);
            // Once per editor, so a host that refuses isn't asked every frame.
            if window.size() != shaped && !reshaped.swap(true, Ordering::Relaxed) {
                window.set_requested_size(shaped);
            }
            let zoom = zoom_for(window.size().0);
            if (ctx.zoom_factor() - zoom).abs() > f32::EPSILON {
                ctx.set_zoom_factor(zoom);
            }
            draw(ctx, setter, &params, &shared, &|task| executor.execute_background(task), st);
            resize_corner(ctx, &window);
            // "Update available" banner (website#110).
            update.show(
                ctx,
                BannerStyle {
                    fill: PANEL,
                    ink: TEXT,
                    accent: ACCENT,
                    line: EDGE,
                },
            );
        },
    )
}

fn apply_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.window_stroke = Stroke::new(LINE, EDGE);
    visuals.extreme_bg_color = PANEL;
    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    for w in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        w.bg_fill = PANEL;
        w.weak_bg_fill = PANEL;
        w.bg_stroke = Stroke::new(LINE, EDGE);
        w.fg_stroke = Stroke::new(1.0, TEXT);
        w.corner_radius = CornerRadius::same(3);
        w.expansion = 0.0;
    }
    visuals.widgets.hovered.weak_bg_fill = TRACK;
    visuals.widgets.active.weak_bg_fill = ACCENT_SOFT;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, DIM);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(LINE, EDGE);
    ctx.set_visuals(visuals);
    // The zoom follows the window size; Cmd +/- must not change it on its own.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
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
        .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::same(14)))
        .show(ctx, |ui| {
            header(ui, setter, params, shared, load, st);
            ui.add_space(6.0);
            waveform(ui, setter, params, shared, st);
            ui.add_space(6.0);
            sample_b(ui, setter, params, shared, load);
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
                    knob(ui, setter, &params.gain, "GAIN", TEXT, false);
                });
                section(ui, "UNISON", |_| {}, |ui| unison(ui, setter, params));
            });
            ui.add_space(8.0);
            piano(ui, params, shared, st);
            ui.add_space(4.0);
            footer(ui, setter, params, shared, st);
        });

    browser(ctx, setter, params, shared, load, st);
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
    st: &mut EditorState,
) {
    let loading = shared.loading.load(Ordering::Acquire);
    ui.horizontal(|ui| {
        ui.label(RichText::new("PV SYNTH").size(20.0).strong().color(TEXT));
        ui.label(RichText::new("phase vocoder").size(12.0).color(DIM));
        ui.add_space(8.0);
        sound_picker(ui, setter, params, shared, load, st, loading);
        ui.add_space(4.0);
        let load_button = ui.add_enabled(
            !loading,
            egui::Button::new(RichText::new("Load sample…").color(TEXT))
                .min_size(Vec2::new(0.0, 26.0)),
        );
        if load_button.clicked() {
            open_dialog(ui.ctx(), false);
        }
        if let Some((path, for_b)) = PICKED.lock().unwrap().take() {
            load(if for_b { Task::LoadFileB(path) } else { Task::LoadFile(path) });
        }
        if loading {
            ui.spinner();
        }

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
            ui.add_space(4.0);
            let (sep, _) = ui.allocate_exact_size(Vec2::new(1.5, 14.0), Sense::hover());
            ui.painter().rect_filled(sep, 0.0, TRACK);
            ui.add_space(4.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                gesture_controls(ui, setter, params, shared);
            });
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let info = shared.info.lock().unwrap();
                ui.add(
                    egui::Label::new(
                        RichText::new(&info.status)
                            .size(11.5)
                            .color(if info.error { WARM } else { DIM }),
                    )
                    .truncate(),
                );
            });
        });
    });
}

/// Record a scrub, switch it on and set its length. Laid out right to left, so the controls
/// are added last first.
fn gesture_controls(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared) {
    if params.gesture_path.read().unwrap().points().is_some() {
        let synced = params.gesture_sync.value();
        if synced {
            mini(ui, setter, &params.gesture_beats, "", VIOLET);
        } else {
            mini(ui, setter, &params.gesture_seconds, "", VIOLET);
        }
        let unit = RichText::new(if synced { "SYNC" } else { "FREE" }).size(10.0).color(DIM);
        if ui
            .add(egui::Label::new(unit).sense(Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text_at_pointer("Length of the gesture in beats (sync) or seconds (free)\nClick to switch")
            .clicked()
        {
            set(setter, &params.gesture_sync, !synced);
        }
        let on = params.gesture.value();
        if small_button(ui, "GESTURE", on, VIOLET)
            .on_hover_text_at_pointer("Notes and the drone follow the recorded gesture")
            .clicked()
        {
            set(setter, &params.gesture, !on);
        }
    }
    let armed = shared.gesture_armed.load(Ordering::Relaxed);
    if small_button(ui, "⏺ REC", armed, WARM)
        .on_hover_text_at_pointer("Record a gesture\nThen drag across the waveform and let go")
        .clicked()
    {
        shared.gesture_armed.store(!armed, Ordering::Relaxed);
    }
}

fn small_button(ui: &mut egui::Ui, label: &str, on: bool, color: Color32) -> egui::Response {
    let text = RichText::new(label)
        .size(11.0)
        .strong()
        .color(if on { PANEL } else { TEXT });
    ui.add(
        egui::Button::new(text)
            .fill(if on { color } else { PANEL })
            .stroke(Stroke::new(LINE, EDGE))
            .corner_radius(CornerRadius::same(3)),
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
                .color(if on { PANEL } else { TEXT });
            let button = egui::Button::new(text)
                .fill(if on { ACCENT } else { PANEL })
                .stroke(Stroke::new(LINE, EDGE))
                .corner_radius(CornerRadius::same(3))
                .min_size(Vec2::new(0.0, 24.0));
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
    let size = Vec2::new(ui.available_width(), 178.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, WELL);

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
            Stroke::new(1.0, GRID),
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
        Stroke::new(1.0, TRACK),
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
            ACCENT_SOFT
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
    let shade = Color32::from_rgba_unmultiplied(242, 238, 228, 200);
    for (from, to) in [(wave.left(), xa), (xb, wave.right())] {
        let outside = Rect::from_min_max(Pos2::new(from, wave.top()), Pos2::new(to, wave.bottom()));
        painter.rect_filled(outside, 0.0, shade);
    }
    let bar_y = wave.top() - 4.0;
    painter.line_segment([Pos2::new(xa, bar_y), Pos2::new(xb, bar_y)], Stroke::new(1.5, EDGE));
    for (x, dir) in [(xa, 1.0), (xb, -1.0)] {
        painter.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(x, wave.top() - 9.0),
                Pos2::new(x + 7.0 * dir, bar_y),
                Pos2::new(x, wave.top() + 1.0),
            ],
            EDGE,
            Stroke::NONE,
        ));
        if x > wave.left() + 0.5 && x < wave.right() - 0.5 {
            painter.line_segment(
                [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
                Stroke::new(1.5, EDGE),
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
        Stroke::new(1.0, WARM),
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
        painter.rect_filled(badge, 3.0, PANEL);
        painter.rect_stroke(badge, 3.0, Stroke::new(LINE, ICE), StrokeKind::Inside);
        painter.text(badge.center(), Align2::CENTER_CENTER, "❄ FROZEN", FontId::proportional(11.0), ICE);
    }

    // Hover readout.
    if let Some(p) = response.hover_pos() {
        let t = ((p.x - wave.left()) / wave.width()).clamp(0.0, 1.0);
        painter.line_segment(
            [Pos2::new(p.x, wave.top()), Pos2::new(p.x, wave.bottom())],
            Stroke::new(1.0, FAINT),
        );
        painter.text(
            Pos2::new(p.x + 5.0, wave.bottom() - 12.0),
            Align2::LEFT_CENTER,
            format!("{:.2}s", t * duration),
            FontId::monospace(10.0),
            DIM,
        );
    }

    painter.rect_stroke(rect, 4.0, Stroke::new(LINE, EDGE), StrokeKind::Inside);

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
        .stroke(Stroke::new(LINE, EDGE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(12, 9))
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
    painter.add(PathShape::line(arc(0.0, 1.0, KNOB_R), Stroke::new(5.0, TRACK)));
    let from = if bipolar { 0.5 } else { 0.0 };
    if (shown - from).abs() > 0.002 {
        painter.add(PathShape::line(arc(from, shown, KNOB_R), Stroke::new(5.0, color)));
    }
    painter.circle(
        center,
        KNOB_R - 7.0,
        if active { TRACK } else { PANEL },
        Stroke::new(LINE, EDGE),
    );
    let th = angle(shown);
    let dir = Vec2::new(th.cos(), th.sin());
    painter.line_segment(
        [center + dir * 3.0, center + dir * (KNOB_R - 7.0)],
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
    let button = egui::Button::new(RichText::new(label).size(11.0).color(TEXT))
        .fill(PANEL)
        .stroke(Stroke::new(LINE, EDGE))
        .corner_radius(CornerRadius::same(3))
        .min_size(Vec2::new(90.0, 22.0));
    if ui
        .add(button)
        .on_hover_text_at_pointer("Loop Mode\nClick for the next one")
        .clicked()
    {
        set(setter, param, next);
    }
}

/// Copies per note (1 = off), how far they're detuned and how wide they're panned.
fn unison(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams) {
    ui.vertical(|ui| {
        ui.add_space(6.0);
        ui.scope(|ui| {
            ui.spacing_mut().button_padding.x = 7.0;
            let n = params.unison.value();
            let picked = ui.horizontal(|ui| segmented(ui, &["1", "2", "3", "4"], (n - 1) as usize, true));
            picked.response.on_hover_text_at_pointer("Unison\nCopies each note plays (1 = off)");
            if let Some(i) = picked.inner {
                set(setter, &params.unison, i as i32 + 1);
            }
        });
        ui.add_space(10.0);
        mini(ui, setter, &params.detune, "DETUNE", VIOLET);
        ui.add_space(8.0);
        mini(ui, setter, &params.width, "WIDTH", VIOLET);
    });
}

/// Sample B and the Morph controls, under the waveform (pv-synth#25).
fn sample_b(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared, load: &dyn Fn(Task)) {
    let loading = shared.loading.load(Ordering::Acquire);
    let frame = egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(LINE, EDGE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(10, 4));
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(RichText::new("B").size(13.0).strong().color(VIOLET));
            let info = shared.info_b.lock().unwrap();
            let has_b = !info.overview.is_empty();
            // B's waveform, with where it's read (it follows A's playhead by relative position).
            let (rect, _) = ui.allocate_exact_size(Vec2::new(300.0, 22.0), Sense::hover());
            let painter = ui.painter_at(rect);
            if has_b {
                let n = info.overview.len() as f32;
                let mid = rect.center().y;
                let half = rect.height() * 0.48;
                let playhead = shared.playhead.load(Ordering::Relaxed);
                for (i, &(mn, mx)) in info.overview.iter().enumerate() {
                    let pos = (i as f32 + 0.5) / n;
                    let x = rect.left() + rect.width() * pos;
                    let color = if pos <= playhead { VIOLET } else { VIOLET_SOFT };
                    painter.line_segment(
                        [Pos2::new(x, mid - mx.clamp(-1.0, 1.0) * half), Pos2::new(x, mid - mn.clamp(-1.0, 1.0) * half + 0.6)],
                        Stroke::new(1.0, color),
                    );
                }
            } else {
                painter.text(
                    rect.left_center(),
                    Align2::LEFT_CENTER,
                    "Morph: drop a second sample here",
                    FontId::proportional(11.5),
                    FAINT,
                );
            }
            let status = info.status.clone();
            let error = info.error;
            drop(info);
            if !status.is_empty() {
                let name = status.split(" — ").next().unwrap_or(&status).to_string();
                ui.add(
                    egui::Label::new(RichText::new(name).size(11.0).color(if error { WARM } else { DIM }))
                        .truncate(),
                )
                .on_hover_text(status);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                mini(ui, setter, &params.velocity_morph, "VEL", VIOLET);
                let colour = params.morph_mode.value() == crate::MorphMode::Colour;
                ui.scope(|ui| {
                    ui.spacing_mut().button_padding.x = 7.0;
                    let picked = ui.horizontal(|ui| segmented(ui, &["COLOUR", "BLEND"], if colour { 0 } else { 1 }, true));
                    picked.response.on_hover_text_at_pointer(
                        "Blend: both samples' partials, under formants that glide\nColour: A's partials, coloured by B's formants",
                    );
                    if let Some(i) = picked.inner {
                        set(setter, &params.morph_mode, if i == 0 { crate::MorphMode::Colour } else { crate::MorphMode::Blend });
                    }
                });
                mini(ui, setter, &params.morph, "MORPH", VIOLET);
                ui.add_space(6.0);
                if shared.has_sample_b() {
                    let clear = egui::Button::new(RichText::new("Remove").size(11.0).color(TEXT))
                        .fill(PANEL)
                        .stroke(Stroke::new(LINE, EDGE))
                        .corner_radius(CornerRadius::same(3));
                    if ui.add_enabled(!loading, clear).on_hover_text_at_pointer("Take sample B away").clicked() {
                        load(Task::ClearB);
                    }
                }
                let button = egui::Button::new(RichText::new("Load B…").size(11.0).color(TEXT))
                    .fill(PANEL)
                    .stroke(Stroke::new(LINE, EDGE))
                    .corner_radius(CornerRadius::same(3));
                if ui.add_enabled(!loading, button).clicked() {
                    open_dialog(ui.ctx(), true);
                }
            });
        });
    });
    let rect = shown.response.rect;
    ui.ctx().data_mut(|d| d.insert_temp(b_strip_id(), rect));
    if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) && over_b_strip(ui.ctx()) {
        ui.painter().rect_stroke(rect, 4.0, Stroke::new(2.0, VIOLET), StrokeKind::Outside);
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
        .color(if on { PANEL } else { TEXT });
    let button = egui::Button::new(text)
        .fill(if on { color } else { PANEL })
        .stroke(Stroke::new(LINE, EDGE))
        .corner_radius(CornerRadius::same(3))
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
    let size = Vec2::new(ui.available_width(), 96.0);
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
            ACCENT_SOFT
        } else if in_range {
            PANEL
        } else {
            TRACK
        };
        let r = r.expand2(Vec2::new(0.75, 0.0));
        painter.rect_filled(r, 0.0, fill);
        painter.rect_stroke(r, 0.0, Stroke::new(1.0, EDGE), StrokeKind::Middle);
        if let Some(l) = label_for(note) {
            painter.text(
                Pos2::new(r.center().x, r.bottom() - 26.0),
                Align2::CENTER_CENTER,
                l,
                FontId::monospace(11.0),
                DIM,
            );
        }
        if note % 12 == 0 {
            painter.text(
                Pos2::new(r.center().x, r.bottom() - 9.0),
                Align2::CENTER_CENTER,
                crate::note_name(note),
                FontId::proportional(9.5),
                FAINT,
            );
        }
        if note == root {
            painter.circle_filled(Pos2::new(r.center().x, r.bottom() - 40.0), 3.0, WARM);
        }
    }
    for note in (first..last).filter(|n| is_black(*n)) {
        let r = black_rect(note);
        let fill = if lit(note) { ACCENT } else { EDGE };
        painter.rect_filled(r, CornerRadius { nw: 0, ne: 0, sw: 2, se: 2 }, fill);
        if let Some(l) = label_for(note) {
            painter.text(
                Pos2::new(r.center().x, r.bottom() - 10.0),
                Align2::CENTER_CENTER,
                l,
                FontId::monospace(10.0),
                TRACK,
            );
        }
        if note == root {
            painter.circle_filled(Pos2::new(r.center().x, r.bottom() - 22.0), 3.0, WARM);
        }
    }

    painter.rect_stroke(rect, 0.0, Stroke::new(LINE, EDGE), StrokeKind::Inside);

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

fn footer(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared, st: &EditorState) {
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
            ui.add_space(14.0);
            mini(ui, setter, &params.bend_range, "PITCH BEND", ACCENT);
            ui.add_space(14.0);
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
// Sound library
// ---------------------------------------------------------------------------------------------

/// Colour of a category's tag.
fn category_color(category: &str) -> Color32 {
    match category {
        "Pads" => ACCENT,
        "Drones" => ICE,
        "Keys" => WARM,
        "Textures" => VIOLET,
        library::USER_CATEGORY => TEXT,
        _ => DIM,
    }
}

/// Load library sound `i`, or say why it can't.
fn pick_sound(
    i: usize,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
    st: &mut EditorState,
) -> bool {
    let Some(entry) = st.library.sounds.get(i) else { return false };
    let sound = entry.sound.clone();
    match library::apply(&sound, params, setter, shared, load) {
        Ok(()) => {
            st.browser.message = None;
            true
        }
        Err(e) => {
            st.browser.message = Some((e.clone(), true));
            let mut info = shared.info.lock().unwrap();
            info.status = e;
            info.error = true;
            false
        }
    }
}

/// ‹ name › in the header. The name opens the browser.
fn sound_picker(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
    st: &mut EditorState,
    loading: bool,
) {
    let name = params.sound_name.read().unwrap().clone();
    let current = st.library.index_of(&name);
    let count = st.library.sounds.len();
    let frame = egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(LINE, EDGE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::same(2));
    frame.show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let arrow = |ui: &mut egui::Ui, text: &str, tip: &str| {
            ui.add_enabled(
                !loading && count > 0,
                egui::Button::new(RichText::new(text).size(14.0).color(TEXT))
                    .frame(false)
                    .min_size(Vec2::new(24.0, 24.0)),
            )
            .on_hover_text_at_pointer(tip)
            .clicked()
        };
        let step = |by: isize| -> usize {
            match current {
                Some(i) => (i as isize + by).rem_euclid(count as isize) as usize,
                None if by > 0 => 0,
                None => count - 1,
            }
        };
        if arrow(ui, "‹", "Previous sound") {
            pick_sound(step(-1), setter, params, shared, load, st);
        }
        let (category, shown) = match current {
            Some(i) => (st.library.sounds[i].sound.category.clone(), name.clone()),
            None if name.is_empty() => (String::new(), "No sound — pick one".to_string()),
            None => (String::new(), name.clone()),
        };
        let (rect, response) = ui.allocate_exact_size(Vec2::new(236.0, 24.0), Sense::click());
        let painter = ui.painter();
        if response.hovered() || st.browser.open {
            painter.rect_filled(rect, 2.0, TRACK);
        }
        let mut x = rect.left() + 8.0;
        if !category.is_empty() {
            let tag = painter.layout_no_wrap(
                category.to_uppercase(),
                FontId::proportional(9.5),
                category_color(&category),
            );
            painter.galley(Pos2::new(x, rect.center().y - tag.size().y / 2.0), tag.clone(), TEXT);
            x += tag.size().x + 8.0;
        }
        let max = rect.right() - 20.0 - x;
        let mut job = egui::text::LayoutJob::simple_singleline(
            shown,
            FontId::proportional(13.5),
            if current.is_some() { TEXT } else { DIM },
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(max);
        let text = ui.fonts(|f| f.layout_job(job));
        painter.galley(Pos2::new(x, rect.center().y - text.size().y / 2.0), text, TEXT);
        let cx = rect.right() - 11.0;
        let cy = rect.center().y;
        painter.add(PathShape::line(
            vec![Pos2::new(cx - 4.0, cy - 2.0), Pos2::new(cx, cy + 2.0), Pos2::new(cx + 4.0, cy - 2.0)],
            Stroke::new(1.5, DIM),
        ));
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text_at_pointer("Factory and saved sounds");
        st.browser.anchor = Some(response.rect);
        if response.clicked() {
            st.browser.open = !st.browser.open;
            st.browser.saving = None;
        }
        if arrow(ui, "›", "Next sound") {
            pick_sound(step(1), setter, params, shared, load, st);
        }
    });
}

/// The browser: categories, the sounds, and saving the current one.
fn browser(
    ctx: &egui::Context,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
    st: &mut EditorState,
) {
    if !st.browser.open {
        return;
    }
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        st.browser.open = false;
        return;
    }
    let Some(anchor) = st.browser.anchor else { return };
    let pos = anchor.left_bottom() + Vec2::new(-30.0, 6.0);
    let area = egui::Area::new(egui::Id::new("sound_browser"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(PANEL)
                .stroke(Stroke::new(LINE, EDGE))
                .corner_radius(CornerRadius::same(4))
                .shadow(egui::Shadow { offset: [4, 4], blur: 0, spread: 0, color: EDGE })
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(540.0);
                    browser_contents(ui, setter, params, shared, load, st);
                });
        });
    // A click outside closes it (the name in the header toggles it itself).
    let clicked_outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p))
    });
    if clicked_outside {
        st.browser.open = false;
    }
}

fn browser_contents(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
    st: &mut EditorState,
) {
    // Categories.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        let mut cats = vec![None];
        cats.extend(st.library.categories().into_iter().map(Some));
        for cat in cats {
            let on = st.browser.category == cat;
            let count = st
                .library
                .sounds
                .iter()
                .filter(|e| cat.as_ref().is_none_or(|c| &e.sound.category == c))
                .count();
            let label = format!("{} {count}", cat.as_deref().unwrap_or("All"));
            if small_button(ui, &label, on, ACCENT).clicked() {
                st.browser.category = cat;
            }
        }
    });
    ui.add_space(8.0);

    // The sounds.
    let current = params.sound_name.read().unwrap().clone();
    let mut picked = None;
    egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let shown: Vec<usize> = (0..st.library.sounds.len())
            .filter(|&i| {
                st.browser
                    .category
                    .as_ref()
                    .is_none_or(|c| &st.library.sounds[i].sound.category == c)
            })
            .collect();
        if shown.is_empty() {
            ui.label(RichText::new("Nothing here yet.").color(DIM));
        }
        for i in shown {
            let entry = &st.library.sounds[i];
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::click());
            let painter = ui.painter();
            let selected = entry.sound.name == current;
            if selected {
                painter.rect_filled(rect, 2.0, ACCENT_SOFT);
            } else if response.hovered() {
                painter.rect_filled(rect, 2.0, TRACK);
            }
            let y = rect.center().y;
            let cat = &entry.sound.category;
            painter.text(
                Pos2::new(rect.left() + 8.0, y),
                Align2::LEFT_CENTER,
                cat.to_uppercase(),
                FontId::proportional(9.5),
                category_color(cat),
            );
            painter.text(
                Pos2::new(rect.left() + 86.0, y),
                Align2::LEFT_CENTER,
                &entry.sound.name,
                FontId::proportional(13.5),
                TEXT,
            );
            // The key the sample plays at, for factory sounds; the sample's file for user ones.
            let meta = match (&entry.sound.sample_name, entry.sound.params.get("root")) {
                (Some(file), _) if !entry.is_factory() => file.clone(),
                (_, Some(&root)) => format!("in {}", crate::note_name(root.round() as i32)),
                _ => String::new(),
            };
            painter.text(
                Pos2::new(rect.right() - 8.0, y),
                Align2::RIGHT_CENTER,
                meta,
                FontId::proportional(11.0),
                FAINT,
            );
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                picked = Some(i);
            }
        }
    });
    if let Some(i) = picked {
        if pick_sound(i, setter, params, shared, load, st) {
            st.browser.open = false;
        }
    }

    // Saving.
    ui.add_space(8.0);
    let (line, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.5), Sense::hover());
    ui.painter().rect_filled(line, 0.0, TRACK);
    ui.add_space(8.0);
    let has_sample = params.sample.read().unwrap().audio.is_some();
    ui.horizontal(|ui| {
        if let Some(name) = st.browser.saving.as_mut() {
            ui.label(RichText::new("NAME").size(10.5).strong().color(DIM));
            let edit = ui.add(egui::TextEdit::singleline(name).desired_width(260.0).hint_text("My sound"));
            if st.browser.message.is_none() && !edit.has_focus() && name.is_empty() {
                edit.request_focus();
            }
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let save = ui.add_enabled(!name.trim().is_empty(), egui::Button::new("Save")).clicked() || enter;
            let cancel = ui.button("Cancel").clicked();
            if save && !name.trim().is_empty() {
                let name = name.trim().to_string();
                let result = library::capture(&name, params)
                    .ok_or_else(|| "Load a sample first".to_string())
                    .and_then(|sound| library::save_user(&sound));
                match result {
                    Ok(_) => {
                        *params.sound_name.write().unwrap() = name.clone();
                        st.library = Library::load();
                        st.browser.saving = None;
                        st.browser.message = Some((format!("Saved “{name}”"), false));
                    }
                    Err(e) => st.browser.message = Some((e, true)),
                }
            } else if cancel {
                st.browser.saving = None;
            }
        } else {
            let save = ui
                .add_enabled(has_sample, egui::Button::new("Save current sound…"))
                .on_disabled_hover_text("Load a sample first");
            if save.clicked() {
                st.browser.saving = Some(String::new());
                st.browser.message = None;
            }
            ui.label(RichText::new("Saved sounds keep their sample").size(11.0).color(FAINT));
        }
    });
    if let Some((text, error)) = &st.browser.message {
        ui.add_space(4.0);
        ui.label(RichText::new(text).size(11.5).color(if *error { WARM } else { ICE }));
    }
}

/// The file dialog, opened on the next turn of the main queue. Never from inside the
/// editor's frame: the dialog is modal, and when it takes focus the host tells the editor,
/// which is still in its frame. That re-entry aborted Live (same crash as datamos#2).
static DIALOG_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The file chosen in the dialog, picked up by the next frame.
/// The second field says it's for sample B.
static PICKED: std::sync::Mutex<Option<(std::path::PathBuf, bool)>> = std::sync::Mutex::new(None);

fn open_dialog(ctx: &egui::Context, for_b: bool) {
    use std::sync::atomic::Ordering::SeqCst;
    if DIALOG_OPEN.swap(true, SeqCst) {
        return;
    }
    let ctx = ctx.clone();
    let pick = move || {
        let path = rfd::FileDialog::new()
            .add_filter("Audio", &AUDIO_EXTENSIONS)
            .pick_file();
        if let Some(path) = path {
            *PICKED.lock().unwrap() = Some((path, for_b));
            ctx.request_repaint();
        }
        DIALOG_OPEN.store(false, SeqCst);
    };
    #[cfg(target_os = "macos")]
    dispatch2::DispatchQueue::main().exec_async(pick);
    #[cfg(not(target_os = "macos"))]
    std::thread::spawn(pick);
}

// ---------------------------------------------------------------------------------------------
// Drag-and-drop
// ---------------------------------------------------------------------------------------------

/// Where the B strip was last drawn, to drop files on.
fn b_strip_id() -> egui::Id {
    egui::Id::new("sample-b-strip")
}

/// The pointer is over the B strip.
fn over_b_strip(ctx: &egui::Context) -> bool {
    let strip: Option<Rect> = ctx.data(|d| d.get_temp(b_strip_id()));
    let at = ctx.input(|i| i.pointer.latest_pos());
    matches!((strip, at), (Some(r), Some(p)) if r.contains(p))
}

fn handle_file_drop(ctx: &egui::Context, shared: &Shared, load: &dyn Fn(Task)) {
    let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
    let Some(path) = dropped else { return };
    if is_audio_file(&path) {
        load(if over_b_strip(ctx) { Task::LoadFileB(path) } else { Task::LoadFile(path) });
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
    let color = if ok { ACCENT } else { WARM };
    painter.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(242, 238, 228, 230));
    painter.rect_stroke(screen.shrink(10.0), 4.0, Stroke::new(2.0, color), StrokeKind::Inside);
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    painter.text(
        screen.center() - Vec2::new(0.0, 12.0),
        Align2::CENTER_CENTER,
        match (ok, over_b_strip(ctx)) {
            (false, _) => "Not a supported audio file",
            (true, true) => "Drop to load as sample B (Morph)",
            (true, false) => "Drop to load  ·  over the B strip: as sample B",
        },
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

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn sizes_keep_the_shape_and_limits() {
        assert_eq!(window_size_for(WIDTH as f32), (WIDTH, HEIGHT));
        assert_eq!(window_size_for(1440.0), (1440, 900));
        // An 0.2 project's window becomes the same width in today's shape.
        assert_eq!(window_size_for(880.0), (880, 550));
        assert_eq!(window_size_for(10.0), (720, 450));
        assert_eq!(window_size_for(9999.0), (1920, 1200));
        assert!((zoom_for(1920) - 2.0).abs() < 1e-6);
    }
}
