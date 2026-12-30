//! The plugin's egui editor: waveform scrubber, knob sections, an on-screen piano and
//! computer-keyboard ("musical typing") note input.
//!
//! Keyboard focus: clicking anywhere in the editor gives it keyboard focus (patched in
//! `vendor/egui-baseview`), so you can keep playing notes from the QWERTY keyboard while
//! turning knobs. Keys the editor doesn't use — Space, arrows, Cmd/Ctrl shortcuts — are passed
//! back to the host, so DAW transport and save shortcuts keep working.

use crate::library::{self, Library};
use crate::{
    gesture, is_audio_file, GuiNote, LoopMode, PlayMode, PvParams, PvSynth, Shared, Task,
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
/// Bump the hidden Edits parameter so the host knows the project changed (pv-synth#27).
pub(crate) fn mark_edited(setter: &ParamSetter, params: &PvParams) {
    let next = (params.edits.value() + 1) % 1_000_000;
    setter.begin_set_parameter(&params.edits);
    setter.set_parameter(&params.edits, next);
    setter.end_set_parameter(&params.edits);
}

/// `…/SpaceKidLabs/PV Synth/window.txt`: the size last set by the user, as "w h".
fn window_size_file() -> Option<std::path::PathBuf> {
    crate::library::user_dir().and_then(|d| d.parent().map(|p| p.join("window.txt")))
}

/// The size a new instance opens at: the one last set, else the default.
pub fn last_window_size() -> (u32, u32) {
    window_size_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| {
            let mut it = t.split_whitespace().filter_map(|n| n.parse::<f32>().ok());
            Some(window_size_for(it.next()?))
        })
        .unwrap_or((WIDTH, HEIGHT))
}

/// Write the window size when it changes (not every frame).
fn remember_window_size(size: (u32, u32), saved: &mut Option<(u32, u32)>) {
    if saved.is_none() {
        // The size the editor opened at is not a choice the user just made.
        *saved = Some(size);
        return;
    }
    if *saved != Some(size) {
        *saved = Some(size);
        if let Some(f) = window_size_file() {
            if let Some(dir) = f.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(f, format!("{} {}", size.0, size.1));
        }
    }
}

pub fn window_size_for(width: f32) -> (u32, u32) {
    let width = width.clamp(MIN_WIDTH, MAX_WIDTH);
    (width.round() as u32, (width * HEIGHT as f32 / WIDTH as f32).round() as u32)
}

/// "Device": a grey instrument body, a black lit screen, coloured knob caps.
mod palette {
    use super::Color32;
    /// The body the controls sit on.
    pub const BG: Color32 = Color32::from_rgb(207, 207, 203);
    /// The controls panel, buttons and pop-ups.
    pub const PANEL: Color32 = Color32::from_rgb(226, 226, 222);
    /// Ink: outlines and text on the body.
    pub const EDGE: Color32 = Color32::from_rgb(27, 27, 30);
    pub const TEXT: Color32 = Color32::from_rgb(27, 27, 30);
    pub const DIM: Color32 = Color32::from_rgb(58, 58, 62);
    pub const FAINT: Color32 = Color32::from_rgb(102, 102, 106);
    /// Knob tracks, dividers, keys out of the typing range.
    pub const TRACK: Color32 = Color32::from_rgb(185, 185, 180);
    pub const ACCENT: Color32 = Color32::from_rgb(31, 95, 209);
    pub const ACCENT_SOFT: Color32 = Color32::from_rgb(160, 184, 230);
    pub const WARM: Color32 = Color32::from_rgb(214, 74, 28);
    pub const ICE: Color32 = Color32::from_rgb(14, 138, 110);
    pub const VIOLET: Color32 = Color32::from_rgb(107, 63, 208);
    /// The screen: waveform, sample B and the sound name.
    pub const SCREEN: Color32 = Color32::from_rgb(14, 16, 19);
    pub const SCREEN_LINE: Color32 = Color32::from_rgb(34, 40, 50);
    pub const SCREEN_GRID: Color32 = Color32::from_rgb(26, 30, 37);
    pub const SCREEN_TEXT: Color32 = Color32::from_rgb(232, 232, 232);
    pub const SCREEN_DIM: Color32 = Color32::from_rgb(138, 147, 163);
    pub const SCREEN_FAINT: Color32 = Color32::from_rgb(91, 99, 112);
    pub const LIT: Color32 = Color32::from_rgb(111, 178, 255);
    pub const LIT_SOFT: Color32 = Color32::from_rgb(47, 85, 130);
    pub const AMBER: Color32 = Color32::from_rgb(255, 178, 63);
    pub const LILAC: Color32 = Color32::from_rgb(180, 140, 255);
    pub const LILAC_SOFT: Color32 = Color32::from_rgb(77, 58, 115);
    pub const MINT: Color32 = Color32::from_rgb(63, 214, 176);
    /// Knob caps, one colour per section.
    pub const CAP_TIME: Color32 = Color32::from_rgb(242, 96, 58);
    pub const CAP_PHASE: Color32 = AMBER;
    pub const CAP_VOICE: Color32 = Color32::from_rgb(240, 240, 236);
    pub const CAP_SPACE: Color32 = LILAC;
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

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Synth,
    Fx,
    Mod,
}

/// GUI-thread state that lives as long as the editor.
pub struct EditorState {
    mouse_note: Option<u8>,
    /// The scrub being recorded, as (seconds, position).
    recording: Vec<(f64, f32)>,
    library: Library,
    browser: Browser,
    /// The window size last written to window.txt.
    saved_size: Option<(u32, u32)>,
    tab: Tab,
    fx_ui: crate::fx_page::FxUiState,
    mod_ui: crate::mod_page::State,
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

pub fn create(
    params: Arc<PvParams>,
    shared: Arc<Shared>,
    executor: AsyncExecutor<PvSynth>,
) -> Option<Box<dyn Editor>> {
    let state = EditorState {
        saved_size: None,
        mouse_note: None,
        recording: Vec::new(),
        library: Library::load(),
        browser: Browser::default(),
        tab: Tab::Synth,
        fx_ui: crate::fx_page::FxUiState::default(),
        mod_ui: crate::mod_page::State::default(),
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
            // Every task from the editor changes what the project holds: tell the host.
            let load = |task| {
                executor.execute_background(task);
                mark_edited(setter, &params);
            };
            draw(ctx, setter, &params, &shared, &load, st);
            remember_window_size(window.size(), &mut st.saved_size);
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
    // Space Mono, for the SpaceKidLabs logo only (assets/fonts, OFL 1.1).
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "logo".into(),
        Arc::new(egui::FontData::from_static(include_bytes!("../assets/fonts/space-mono-latin-400-normal.ttf"))),
    );
    fonts.families.insert(egui::FontFamily::Name("logo".into()), vec!["logo".into()]);
    ctx.set_fonts(fonts);
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.window_stroke = Stroke::new(LINE, EDGE);
    visuals.extreme_bg_color = PANEL;
    visuals.override_text_color = None;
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

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::same(14)))
        .show(ctx, |ui| {
            header(ui, setter, params, shared, load, st);
            ui.add_space(6.0);
            match st.tab {
                Tab::Synth => {
                    egui::Frame::new()
                        .fill(SCREEN)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            waveform(ui, setter, params, shared, st);
                            sample_b(ui, setter, params, shared, load);
                        });
                    ui.add_space(8.0);
                    controls(ui, setter, params);
                }
                Tab::Fx => {
                    crate::fx_page::draw(ui, setter, params, &mut st.fx_ui);
                }
                Tab::Mod => {
                    if crate::mod_page::draw(ui, setter, params, shared, &mut st.mod_ui) {
                        // A gesture is recorded on the waveform.
                        shared.gesture_armed.store(true, Ordering::Relaxed);
                        st.tab = Tab::Synth;
                    }
                }
            }
            ui.add_space(8.0);
            piano(ui, params, shared, st);
        });

    browser(ctx, setter, params, shared, load, st);
    drop_overlay(ctx);
    // Only repaint continuously when the waveform/playhead or the MOD page is moving, or loading.
    // On the FX tab (or when idle), egui repaints immediately on mouse/keyboard input with ~0% idle CPU.
    let moving = shared.loading.load(Ordering::Relaxed)
        || (st.tab == Tab::Mod && shared.active_voices.load(Ordering::Relaxed) > 0)
        || (st.tab == Tab::Synth
            && (shared.active_voices.load(Ordering::Relaxed) > 0
                || shared.gesture_armed.load(Ordering::Relaxed)));
    if moving {
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}

/// One grey panel with every knob, sections side by side with a line between them.
fn controls(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams) {
    egui::Frame::new()
        .fill(PANEL)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(4, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let spread = |ui: &mut egui::Ui| mini(ui, setter, &params.spread, "SPREAD", WARM);
                section(ui, "TIME", spread, |ui| {
                    knob(ui, setter, &params.position, "POSITION", CAP_TIME, false);
                    knob(ui, setter, &params.speed, "SPEED", CAP_TIME, true);
                });
                divider(ui);
                section(ui, "PHASE", |_| {}, |ui| {
                    knob(ui, setter, &params.transient_preserve, "TRANSIENTS", CAP_PHASE, false);
                    knob(ui, setter, &params.noise_threshold, "NOISE", CAP_PHASE, false);
                    knob(ui, setter, &params.incoherence, "SMEAR", CAP_PHASE, false);
                });
                divider(ui);
                section(ui, "VOICE", |ui| voice_mode_choice(ui, setter, params), |ui| {
                    knob(ui, setter, &params.attack, "ATTACK", CAP_VOICE, false);
                    knob(ui, setter, &params.release, "RELEASE", CAP_VOICE, false);
                    knob(ui, setter, &params.glide, "GLIDE", CAP_VOICE, false);
                    if params.mode.value() == PlayMode::Drone {
                        pitch_knob(ui, setter, &params.drone_pitch, &params.fine, "PITCH", CAP_VOICE, true);
                    } else {
                        pitch_knob(ui, setter, &params.root_note, &params.fine, "ROOT", CAP_VOICE, false);
                    }
                    knob(ui, setter, &params.formant, "FORMANT", CAP_VOICE, true);
                    knob(ui, setter, &params.gain, "GAIN", CAP_VOICE, false);
                });
                divider(ui);
                section(ui, "MORPH", |_| {}, |ui| {
                    knob(ui, setter, &params.morph, "MORPH", CAP_SPACE, false);
                });
                divider(ui);
                section(ui, "UNISON", |ui| unison_count(ui, setter, params), |ui| {
                    knob(ui, setter, &params.detune, "DETUNE", CAP_SPACE, false);
                    knob(ui, setter, &params.width, "WIDTH", CAP_SPACE, false);
                });
            });
        });
}

fn divider(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(1.0, 108.0), Sense::hover());
    ui.painter().rect_filled(r.shrink2(Vec2::new(0.0, 4.0)), 0.0, TRACK);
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
    let picked = PICKED.lock().unwrap_or_else(|e| e.into_inner()).take();
    match picked {
        Some(Ok((path, for_b))) => load(if for_b { Task::LoadFileB(path) } else { Task::LoadFile(path) }),
        Some(Err(DialogFailed)) => {
            let mut info = shared.info.lock().unwrap();
            info.status = "Couldn't open: drop the file here".into();
            info.error = true;
        }
        None => {}
    }
    const LEFT: f32 = 250.0;
    const H: f32 = 68.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        // Title and logo.
        {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(LEFT, H), Sense::hover());
            let painter = ui.painter();
            let title = painter.text(rect.left_center(), Align2::LEFT_CENTER, "PV SYNTH", FontId::monospace(19.0), TEXT);
            // As in ALIAS: a hairline, then the SpaceKidLabs logo in ink.
            let rule_x = title.right() + 10.0;
            painter.line_segment(
                [Pos2::new(rule_x, rect.center().y - 11.0), Pos2::new(rule_x, rect.center().y + 11.0)],
                Stroke::new(1.0, FAINT),
            );
            spacekidlabs(ui, Pos2::new(rule_x + 8.0, rect.center().y), 0.36, TEXT);
        }

        // The screen: the sound, then how notes play it.
        let screen_w = ui.available_width();
        egui::Frame::new()
            .fill(SCREEN)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(screen_w - 16.0);
                    ui.set_height(H - 12.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let info = shared.info.lock().unwrap();
                        let (text, error) = if info.error {
                            (info.status.clone(), true)
                        } else if info.duration_secs > 0.0 {
                            let root = crate::note_name(params.root_note.value());
                            (format!("{:.1} s · {root}", info.duration_secs), false)
                        } else {
                            (String::new(), false)
                        };
                        drop(info);
                        let font = FontId::monospace(10.0);
                        let w = ui
                            .fonts(|f| f.layout_no_wrap(text.clone(), font.clone(), SCREEN_DIM).size().x)
                            .min(200.0);
                        let tab_w = 148.0;
                        let picker_w = (ui.available_width() - w - tab_w - 28.0).max(160.0);
                        sound_picker(ui, setter, params, shared, load, st, loading, picker_w);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            lcd_tab_switcher(ui, st);
                            let color = if error { AMBER } else { SCREEN_DIM };
                            ui.add(egui::Label::new(RichText::new(text).font(font).color(color)).truncate());
                        });
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        ui.spacing_mut().interact_size.y = 0.0;
                        ui.add_space(8.0);
                        let on_screen = (SCREEN_DIM, AMBER);
                        mini_in(ui, setter, &params.velocity_start, "VEL START", AMBER, on_screen);
                        mini_in(ui, setter, &params.velocity_smear, "SMEAR", AMBER, on_screen);
                        mini_in(ui, setter, &params.velocity_bright, "BRIGHT", AMBER, on_screen);
                        mini_in(ui, setter, &params.bend_range, "BEND", AMBER, on_screen);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            fft_choice(ui, params, loading, load);
                            if shared.mts_connected.load(Ordering::Relaxed) {
                                ui.label(RichText::new("MTS-ESP").monospace().size(10.0).color(LIT));
                            }
                        });
                    });
                });
            });

    });
}

/// T2: `SYNTH | FX | MOD` switcher inside the header LCD (no effect numbers).
fn lcd_tab_switcher(ui: &mut egui::Ui, st: &mut EditorState) {
    let size = Vec2::new(142.0, 22.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), Color32::from_rgb(26, 30, 38));
    painter.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, Color32::from_rgb(48, 56, 70)), StrokeKind::Inside);

    let inner = rect.shrink(2.0);
    let mut x = inner.left();
    for (tab, w, label) in [(Tab::Synth, 54.0, "SYNTH"), (Tab::Fx, 34.0, "FX"), (Tab::Mod, 46.0, "MOD")] {
        let r = Rect::from_min_size(Pos2::new(x, inner.top()), Vec2::new(w, inner.height()));
        x += w + 2.0;
        let on = st.tab == tab;
        let resp = ui
            .interact(r, egui::Id::new(("lcd_tab", label)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if on {
            painter.rect_filled(r, CornerRadius::same(3), AMBER);
        } else if resp.hovered() {
            painter.rect_filled(r, CornerRadius::same(3), Color32::from_rgb(38, 44, 56));
        }
        painter.text(
            r.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::monospace(10.0),
            if on { SCREEN } else if resp.hovered() { SCREEN_TEXT } else { SCREEN_DIM },
        );
        if resp.clicked() && !on {
            st.tab = tab;
            st.fx_ui.close_popups();
        }
    }
}

/// FFT size on the screen: the sizes in a row, the one in use in amber. Laid out right to left.
fn fft_choice(ui: &mut egui::Ui, params: &PvParams, loading: bool, load: &dyn Fn(Task)) {
    let current = params.sample.read().unwrap().fft_size;
    for &n in crate::stft::FFT_SIZES.iter().rev() {
        let on = n == current;
        let text = RichText::new(n.to_string()).monospace().size(10.5).color(if on { AMBER } else { SCREEN_FAINT });
        let response = ui
            .add_enabled(!loading, egui::Label::new(text).sense(Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text_at_pointer("FFT size: 4096 = smoother, 2048 = sharper attacks");
        if response.clicked() && !on {
            params.sample.write().unwrap().fft_size = n;
            load(Task::Load);
        }
    }
    ui.label(RichText::new("FFT").size(10.5).color(SCREEN_DIM));
}

/// The SpaceKidLabs logo as in ALIAS (brand/logo.svg): the 3:2 Lissajous mark, SPACEKID over a
/// spaced-out LABS in Space Mono. `at` is the mark's left edge and centre; the logo's own units
/// (mark 48 high) times `s`. Returns its right edge.
fn spacekidlabs(ui: &egui::Ui, at: Pos2, s: f32, ink: Color32) -> f32 {
    let p = |x: f32, y: f32| Pos2::new(at.x + (x - 16.0) * s, at.y + (y - 40.0) * s);
    let mark: Vec<Pos2> = (0..=240)
        .map(|i| {
            let t = std::f32::consts::TAU * i as f32 / 240.0;
            p(40.0 + 24.0 * (3.0 * t).cos(), 40.0 + 24.0 * (2.0 * t).sin())
        })
        .collect();
    ui.painter().add(egui::Shape::line(mark, Stroke::new(1.25, ink)));
    let mut right = at.x;
    // (text, size, pitch per letter, baseline), in logo units; Space Mono's advance is 0.612 em.
    for (word, size, track, base) in [("SPACEKID", 32.0, 0.1, 41.92), ("LABS", 16.0, 1.15, 61.12)] {
        let pitch = size * (0.612 + track);
        for (i, c) in word.chars().enumerate() {
            let font = FontId::new(size * s, egui::FontFamily::Name("logo".into()));
            let g = ui.painter().layout_no_wrap(c.to_string(), font, ink);
            let baseline = g.rows.first().and_then(|r| r.glyphs.first()).map_or(0.0, |gl| gl.pos.y);
            let pos = p(91.2 + pitch * i as f32, base) - Vec2::new(0.0, baseline);
            right = right.max(pos.x + g.size().x);
            ui.painter().galley(pos, g, ink);
        }
    }
    right
}

/// The gesture, over the waveform's top right corner (laid out right to left): record one by
/// dragging across the waveform, switch it on, and its length.
fn gesture_controls(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared) {
    ui.spacing_mut().item_spacing.x = 6.0;
    if params.gesture_path.read().unwrap().points().is_some() {
        let synced = params.gesture_sync.value();
        let on_screen = (SCREEN_DIM, AMBER);
        if synced {
            mini_in(ui, setter, &params.gesture_beats, "", LILAC, on_screen);
        } else {
            mini_in(ui, setter, &params.gesture_seconds, "", LILAC, on_screen);
        }
        let unit = if synced { "SYNC" } else { "FREE" };
        if ui
            .add(egui::Label::new(RichText::new(unit).monospace().size(10.0).color(SCREEN_DIM)).sense(Sense::click()))
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text_at_pointer("Length of the gesture in beats (sync) or seconds (free)\nClick to switch")
            .clicked()
        {
            set(setter, &params.gesture_sync, !synced);
        }
        let on = params.gesture.value();
        if screen_button(ui, "PLAY GESTURE", on)
            .on_hover_text_at_pointer("Notes and the drone move through the sample along the recorded gesture")
            .clicked()
        {
            set(setter, &params.gesture, !on);
        }
    }
    let armed = shared.gesture_armed.load(Ordering::Relaxed);
    if screen_button(ui, "⏺ REC GESTURE", armed)
        .on_hover_text_at_pointer("Record how the playhead moves:\nclick here, then drag across the waveform and let go")
        .clicked()
    {
        shared.gesture_armed.store(!armed, Ordering::Relaxed);
    }
}

/// The one button style: on the black screen, mono caps, a thin outline; amber when on.
fn screen_button(ui: &mut egui::Ui, label: &str, on: bool) -> egui::Response {
    screen_button_shaped(ui, label, on, CornerRadius::same(4))
}

const BUTTON_FILL: Color32 = Color32::from_rgb(30, 34, 41);
const BUTTON_EDGE: Color32 = Color32::from_rgb(64, 72, 86);

fn screen_button_shaped(ui: &mut egui::Ui, label: &str, on: bool, corners: CornerRadius) -> egui::Response {
    let text = RichText::new(label).monospace().size(10.5).color(if on { SCREEN } else { SCREEN_TEXT });
    let response = ui.add(
        egui::Button::new(text)
            .fill(if on { AMBER } else { BUTTON_FILL })
            .stroke(Stroke::new(1.0, if on { AMBER } else { BUTTON_EDGE }))
            .corner_radius(corners)
            .min_size(Vec2::new(0.0, 22.0)),
    );
    if response.hovered() && !on {
        ui.painter().rect_stroke(response.rect, corners, Stroke::new(1.0, SCREEN_DIM), StrokeKind::Inside);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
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
    painter.rect_filled(rect, 0.0, SCREEN);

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
            if cfg!(target_os = "linux") { "Click Load sample… to open an audio file" } else { "Drop an audio file here  ·  or click Load sample…" },
            FontId::proportional(15.0),
            SCREEN_DIM,
        );
        painter.text(
            rect.center() + Vec2::new(0.0, 22.0),
            Align2::CENTER_CENTER,
            AUDIO_EXTENSIONS.join("  ").to_uppercase(),
            FontId::monospace(10.0),
            SCREEN_FAINT,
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
            Stroke::new(1.0, SCREEN_FAINT),
        );
        painter.line_segment(
            [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
            Stroke::new(1.0, SCREEN_GRID),
        );
        painter.text(
            Pos2::new(x + 3.0, rect.top() + 2.0),
            Align2::LEFT_TOP,
            format_time(t, step),
            FontId::monospace(9.5),
            SCREEN_FAINT,
        );
        t += step;
    }

    // Waveform body.
    painter.line_segment(
        [Pos2::new(wave.left(), mid), Pos2::new(wave.right(), mid)],
        Stroke::new(1.0, SCREEN_LINE),
    );
    let n = info.overview.len() as f32;
    let playhead = shared.playhead.load(Ordering::Relaxed);
    for (i, &(mn, mx)) in info.overview.iter().enumerate() {
        let pos = (i as f32 + 0.5) / n;
        let x = x_at(pos);
        // Brighter left of the playhead: shows what's been played in this pass.
        let color = if pos <= playhead { LIT } else { LIT_SOFT };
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
        let (color, h) = if active { (AMBER, 7.0) } else { (SCREEN_FAINT, 4.0) };
        painter.line_segment(
            [Pos2::new(x, wave.bottom() - h), Pos2::new(x, wave.bottom())],
            Stroke::new(1.5, color),
        );
    }
    drop(info);

    // Outside the loop region, and the region's handles.
    let (loop_a, loop_b) = (params.loop_start.value(), params.loop_end.value());
    let (xa, xb) = (x_at(loop_a.min(loop_b)), x_at(loop_a.max(loop_b)));
    let shade = Color32::from_rgba_unmultiplied(14, 16, 19, 170);
    for (from, to) in [(wave.left(), xa), (xb, wave.right())] {
        let outside = Rect::from_min_max(Pos2::new(from, wave.top()), Pos2::new(to, wave.bottom()));
        painter.rect_filled(outside, 0.0, shade);
    }
    let bar_y = wave.top() - 4.0;
    painter.line_segment([Pos2::new(xa, bar_y), Pos2::new(xb, bar_y)], Stroke::new(1.5, SCREEN_TEXT));
    for (x, dir) in [(xa, 1.0), (xb, -1.0)] {
        painter.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(x, wave.top() - 9.0),
                Pos2::new(x + 7.0 * dir, bar_y),
                Pos2::new(x, wave.top() + 1.0),
            ],
            SCREEN_TEXT,
            Stroke::NONE,
        ));
        if x > wave.left() + 0.5 && x < wave.right() - 0.5 {
            painter.line_segment(
                [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
                Stroke::new(1.5, SCREEN_TEXT),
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
        painter.add(PathShape::line(points, Stroke::new(1.5, LILAC)));
    }

    // Position marker (where retriggered notes start).
    let px = x_at(params.position.value());
    painter.line_segment(
        [Pos2::new(px, wave.top()), Pos2::new(px, wave.bottom())],
        Stroke::new(1.0, AMBER),
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(px - 5.0, rect.top() + ruler_h),
            Pos2::new(px + 5.0, rect.top() + ruler_h),
            Pos2::new(px, rect.top() + ruler_h + 7.0),
        ],
        AMBER,
        Stroke::NONE,
    ));

    // Note voices' playheads.
    for vp in &shared.voice_playheads {
        let pos = vp.load(Ordering::Relaxed);
        if pos >= 0.0 {
            let x = x_at(pos);
            painter.line_segment(
                [Pos2::new(x, wave.top()), Pos2::new(x, wave.bottom())],
                Stroke::new(1.5, LIT),
            );
            painter.circle_filled(Pos2::new(x, wave.top()), 2.5, LIT);
        }
    }

    // Master playhead.
    let frozen = params.freeze.value();
    let head_color = if frozen { MINT } else { SCREEN_TEXT };
    let hx = x_at(playhead);
    painter.line_segment(
        [Pos2::new(hx, wave.top()), Pos2::new(hx, wave.bottom())],
        Stroke::new(2.0, head_color),
    );
    if frozen {
        let badge = Rect::from_min_size(Pos2::new(rect.left() + 10.0, rect.top() + ruler_h + 10.0), Vec2::new(66.0, 18.0));
        painter.rect_filled(badge, 3.0, SCREEN);
        painter.rect_stroke(badge, 3.0, Stroke::new(LINE, MINT), StrokeKind::Inside);
        painter.text(badge.center(), Align2::CENTER_CENTER, "❄ FROZEN", FontId::proportional(11.0), MINT);
    }

    // Hover readout.
    if let Some(p) = response.hover_pos() {
        let t = ((p.x - wave.left()) / wave.width()).clamp(0.0, 1.0);
        painter.line_segment(
            [Pos2::new(p.x, wave.top()), Pos2::new(p.x, wave.bottom())],
            Stroke::new(1.0, SCREEN_FAINT),
        );
        painter.text(
            Pos2::new(p.x + 5.0, wave.bottom() - 12.0),
            Align2::LEFT_CENTER,
            format!("{:.2}s", t * duration),
            FontId::monospace(10.0),
            SCREEN_DIM,
        );
    }

    // The gesture's controls, top right; while armed, what to do next.
    let bar = Rect::from_min_max(
        Pos2::new(rect.left() + 8.0, rect.top() + ruler_h + 8.0),
        Pos2::new(rect.right() - 8.0, rect.top() + ruler_h + 30.0),
    );
    // A child that takes no room in the layout, so nothing after the waveform moves.
    let mut over = ui.new_child(
        egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    gesture_controls(&mut over, setter, params, shared);
    if shared.gesture_armed.load(Ordering::Relaxed) && st.recording.is_empty() {
        painter.text(
            wave.center(),
            Align2::CENTER_CENTER,
            "Drag across the waveform to record the gesture",
            FontId::proportional(14.0),
            SCREEN_TEXT,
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
            mark_edited(setter, params);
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
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = 0.0;
                    ui.horizontal(|ui| {
                        // Every title line the same height, so the knobs line up.
                        ui.set_min_height(16.0);
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.label(RichText::new(title).size(10.5).strong().color(DIM));
                        beside(ui);
                    });
                });
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    add(ui)
                });
            });
        });
}

const KNOB_SIZE: Vec2 = Vec2::new(56.0, 86.0);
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
    turn(ui, setter, param, &response, None);
    let shown = param.modulated_normalized_value();
    let value = param.normalized_value_to_string(shown, true);
    paint_knob(ui, rect, &response, shown, label, &value, color, bipolar);
    knob_hint(response, param);
}

/// A pitch knob (Root, or Pitch in Drone mode): Shift-drag, Shift-scroll and Shift-double-click
/// work on Fine instead, in cents.
fn pitch_knob<P: Param>(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    param: &P,
    fine: &FloatParam,
    label: &str,
    color: Color32,
    bipolar: bool,
) {
    let (rect, response) = ui.allocate_exact_size(KNOB_SIZE, Sense::click_and_drag());
    // Which one a drag moves is settled where it begins.
    let held = response.id.with("fine");
    if response.drag_started() {
        let shift = ui.input(|i| i.modifiers.shift);
        ui.data_mut(|d| d.insert_temp(held, shift));
    }
    let on_fine = if response.dragged() || response.drag_stopped() {
        ui.data(|d| d.get_temp::<bool>(held)).unwrap_or(false)
    } else {
        ui.input(|i| i.modifiers.shift)
    };
    if on_fine {
        // About a cent per point, Shift or not.
        turn(ui, setter, fine, &response, Some(0.005));
    } else {
        turn(ui, setter, param, &response, None);
    }
    let shown = param.modulated_normalized_value();
    let cents = fine.value();
    let value = if on_fine && (response.hovered() || response.dragged()) {
        format!("{cents:+.0} ct")
    } else if cents.abs() >= 0.5 {
        format!("{} {cents:+.0}", param.normalized_value_to_string(shown, true))
    } else {
        param.normalized_value_to_string(shown, true)
    };
    paint_knob(ui, rect, &response, shown, label, &value, color, bipolar);
    response.on_hover_text_at_pointer(format!(
        "{}\nDrag ↕ · Scroll · Double-click = reset\nWith Shift: Fine tune, ±100 cents",
        param.name()
    ));
}

#[allow(clippy::too_many_arguments)]
fn paint_knob(
    ui: &egui::Ui,
    rect: Rect,
    response: &egui::Response,
    shown: f32,
    label: &str,
    value: &str,
    color: Color32,
    bipolar: bool,
) {
    let painter = ui.painter();
    let center = Pos2::new(rect.center().x, rect.top() + 28.0);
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
    painter.add(PathShape::line(arc(0.0, 1.0, KNOB_R), Stroke::new(3.0, TRACK)));
    let from = if bipolar { 0.5 } else { 0.0 };
    if (shown - from).abs() > 0.002 {
        painter.add(PathShape::line(arc(from, shown, KNOB_R), Stroke::new(3.0, EDGE)));
    }
    // The cap, in the section's colour; the pointer is white on dark caps, ink on light ones.
    painter.circle(center, KNOB_R - 5.0, color, Stroke::new(if active { 2.5 } else { LINE }, EDGE));
    let light = color.r() as u32 + color.g() as u32 + color.b() as u32 > 600;
    let th = angle(shown);
    let dir = Vec2::new(th.cos(), th.sin());
    painter.line_segment(
        [center + dir * 4.0, center + dir * (KNOB_R - 7.0)],
        Stroke::new(2.4, if light { TEXT } else { Color32::WHITE }),
    );

    painter.text(
        Pos2::new(rect.center().x, rect.top() + 58.0),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.0),
        if active { TEXT } else { DIM },
    );
    // The value only while the knob is hovered or turned.
    if active {
        painter.text(
            Pos2::new(rect.center().x, rect.top() + 73.0),
            Align2::CENTER_CENTER,
            value,
            FontId::monospace(10.5),
            TEXT,
        );
    }
}

/// A parameter as a short line of text, turned like a knob.
fn mini<P: Param>(ui: &mut egui::Ui, setter: &ParamSetter, param: &P, label: &str, color: Color32) {
    mini_in(ui, setter, param, label, color, (DIM, TEXT));
}

/// `mini` with its own label and value colours (on the screen).
fn mini_in<P: Param>(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    param: &P,
    label: &str,
    color: Color32,
    (dim, text): (Color32, Color32),
) {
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
    turn(ui, setter, param, &response, None);
    let active = response.hovered() || response.dragged();
    let painter = ui.painter();
    painter.text(rect.left_center(), Align2::LEFT_CENTER, label, label_font, if active { text } else { dim });
    painter.text(
        rect.left_center() + Vec2::new(label_w, 0.0),
        Align2::LEFT_CENTER,
        value,
        value_font,
        if active { color } else { text },
    );
    knob_hint(response, param);
}

/// Drag up/down (Shift = fine), scroll, double-click = reset.
pub(crate) fn turn<P: Param>(ui: &egui::Ui, setter: &ParamSetter, param: &P, response: &egui::Response, speed: Option<f32>) {
    let id = response.id;
    let current = param.unmodulated_normalized_value();

    if response.drag_started() {
        setter.begin_set_parameter(param);
        ui.data_mut(|d| d.insert_temp(id, current));
    }
    if response.dragged() {
        let fine = ui.input(|i| i.modifiers.shift);
        let delta = response.drag_delta();
        let speed = speed.unwrap_or(if fine { 0.0008 } else { 0.005 });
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

/// Steps through the loop modes.
fn loop_mode_button(ui: &mut egui::Ui, setter: &ParamSetter, param: &EnumParam<LoopMode>) {
    let (label, next) = match param.value() {
        LoopMode::Loop => ("LOOP", LoopMode::PingPong),
        LoopMode::PingPong => ("PING-PONG", LoopMode::OneShot),
        LoopMode::OneShot => ("ONE-SHOT", LoopMode::Loop),
    };
    if screen_button(ui, label, false).on_hover_text_at_pointer("Loop Mode\nClick for the next one").clicked() {
        set(setter, param, next);
    }
}

/// Copies per note (1 = off): four small boxes on the Unison title line.
fn unison_count(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams) {
    let n = params.unison.value();
    let picked = tiny_choice(ui, &["1", "2", "3", "4"], (n - 1).clamp(0, 3) as usize, "Unison\nCopies each note plays (1 = off)");
    if let Some(i) = picked {
        set(setter, &params.unison, i as i32 + 1);
    }
}

fn voice_mode_choice(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams) {
    let mono = params.voice_mode.value() == crate::VoiceMode::Mono;
    let picked = tiny_choice(
        ui,
        &["POLY", "MONO"],
        mono as usize,
        "Poly: every note its own voice\nMono: one voice; playing legato moves it to the new note",
    );
    if let Some(i) = picked {
        set(setter, &params.voice_mode, if i == 1 { crate::VoiceMode::Mono } else { crate::VoiceMode::Poly });
    }
}

/// The screen button, small, for a section's title line: joined, one of them on.
fn tiny_choice(ui: &mut egui::Ui, labels: &[&str], selected: usize, hint: &str) -> Option<usize> {
    joined_choice(ui, labels, selected, hint, 16.0, 9.5, 10.0)
}

/// Joined screen buttons drawn as one piece (so a right-to-left layout can't flip them).
fn joined_choice(
    ui: &mut egui::Ui,
    labels: &[&str],
    selected: usize,
    hint: &str,
    h: f32,
    size: f32,
    pad: f32,
) -> Option<usize> {
    let font = FontId::monospace(size);
    let widths: Vec<f32> = labels
        .iter()
        .map(|l| ui.fonts(|f| f.layout_no_wrap(l.to_string(), font.clone(), TEXT).size().x) + 2.0 * pad)
        .map(|w| w.max(h))
        .collect();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(widths.iter().sum(), h), Sense::click());
    let radius = if h > 18.0 { 4 } else { 3 };
    let painter = ui.painter();
    let mut x = rect.left();
    let mut clicked = None;
    let pointer = response.interact_pointer_pos();
    let last = labels.len() - 1;
    for (i, (label, w)) in labels.iter().zip(&widths).enumerate() {
        let r = Rect::from_min_size(Pos2::new(x, rect.top()), Vec2::new(*w, h));
        let corners = CornerRadius {
            nw: if i == 0 { radius } else { 0 },
            sw: if i == 0 { radius } else { 0 },
            ne: if i == last { radius } else { 0 },
            se: if i == last { radius } else { 0 },
        };
        let on = i == selected;
        painter.rect_filled(r, corners, if on { AMBER } else { BUTTON_FILL });
        painter.rect_stroke(r, corners, Stroke::new(1.0, if on { AMBER } else { BUTTON_EDGE }), StrokeKind::Inside);
        painter.text(r.center(), Align2::CENTER_CENTER, *label, font.clone(), if on { SCREEN } else { SCREEN_TEXT });
        if response.clicked() && pointer.is_some_and(|p| r.contains(p)) {
            clicked = Some(i);
        }
        x += w;
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text_at_pointer(hint);
    clicked
}

/// Sample B and the Morph controls, under the waveform (pv-synth#25).
fn sample_b(ui: &mut egui::Ui, setter: &ParamSetter, params: &PvParams, shared: &Shared, load: &dyn Fn(Task)) {
    let loading = shared.loading.load(Ordering::Acquire);
    let (line, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, SCREEN_LINE);
    let frame = egui::Frame::new().inner_margin(egui::Margin::symmetric(4, 2));
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let frozen = params.freeze.value();
            if screen_button(ui, "❄ FREEZE", frozen).on_hover_text_at_pointer("Stop the playhead; the sound keeps going").clicked() {
                set(setter, &params.freeze, !frozen);
            }
            loop_mode_button(ui, setter, &params.loop_mode);
            // Sample A. Sample B: drop a file on the B strip, or click it (the only way on Linux, where
            // baseview has no file drop yet, pv-synth#36).
            if screen_button(ui, "LOAD SAMPLE…", false).clicked() && !loading {
                open_dialog(ui.ctx(), false);
            }
            if loading {
                ui.spinner();
            }
            let (sep, _) = ui.allocate_exact_size(Vec2::new(1.0, 18.0), Sense::hover());
            ui.painter().rect_filled(sep, 0.0, SCREEN_LINE);
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(RichText::new("B").size(13.0).strong().color(LILAC));
            let info = shared.info_b.lock().unwrap();
            let has_b = !info.overview.is_empty();
            // B's waveform, with where it's read (it follows A's playhead by relative position).
            let (rect, strip) = ui.allocate_exact_size(Vec2::new(200.0, 22.0), Sense::click());
            if strip.on_hover_text("Click to load sample B (Morph)").clicked() && !loading {
                open_dialog(ui.ctx(), true);
            }
            let painter = ui.painter_at(rect);
            if has_b {
                let n = info.overview.len() as f32;
                let mid = rect.center().y;
                let half = rect.height() * 0.48;
                let playhead = shared.playhead.load(Ordering::Relaxed);
                for (i, &(mn, mx)) in info.overview.iter().enumerate() {
                    let pos = (i as f32 + 0.5) / n;
                    let x = rect.left() + rect.width() * pos;
                    let color = if pos <= playhead { LILAC } else { LILAC_SOFT };
                    painter.line_segment(
                        [Pos2::new(x, mid - mx.clamp(-1.0, 1.0) * half), Pos2::new(x, mid - mn.clamp(-1.0, 1.0) * half + 0.6)],
                        Stroke::new(1.0, color),
                    );
                }
            } else {
                painter.text(
                    rect.left_center(),
                    Align2::LEFT_CENTER,
                    if cfg!(target_os = "linux") { "Click to load a second sample to morph" } else { "Drop or click: a second sample to morph" },
                    FontId::proportional(11.0),
                    SCREEN_FAINT,
                );
            }
            let status = info.status.clone();
            let error = info.error;
            drop(info);
            if !status.is_empty() {
                let name = status.split(" — ").next().unwrap_or(&status).to_string();
                ui.add(
                    egui::Label::new(RichText::new(name).size(11.0).color(if error { AMBER } else { SCREEN_DIM }))
                        .truncate(),
                )
                .on_hover_text(status);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                mini_in(ui, setter, &params.velocity_morph, "VEL", LILAC, (SCREEN_DIM, SCREEN_TEXT));
                let colour = params.morph_mode.value() == crate::MorphMode::Colour;
                let picked = joined_choice(
                    ui,
                    &["BLEND", "COLOUR"],
                    colour as usize,
                    "Blend: both samples' partials, under formants that glide\nColour: A's partials, coloured by B's formants",
                    22.0,
                    10.5,
                    8.0,
                );
                if let Some(i) = picked {
                    set(setter, &params.morph_mode, if i == 1 { crate::MorphMode::Colour } else { crate::MorphMode::Blend });
                }
                if shared.has_sample_b()
                    && !loading
                    && screen_button(ui, "REMOVE B", false).on_hover_text_at_pointer("Take sample B away").clicked()
                {
                    load(Task::ClearB);
                }
            });
        });
    });
    let rect = shown.response.rect;
    ui.ctx().data_mut(|d| d.insert_temp(b_strip_id(), rect));
    if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) && over_b_strip(ui.ctx()) {
        ui.painter().rect_stroke(rect, 4.0, Stroke::new(2.0, LILAC), StrokeKind::Inside);
    }
}

pub(crate) fn set<P: Param>(setter: &ParamSetter, param: &P, value: P::Plain) {
    setter.begin_set_parameter(param);
    setter.set_parameter(param, value);
    setter.end_set_parameter(param);
}

// ---------------------------------------------------------------------------------------------
// Keyboard: computer keys and on-screen piano
// ---------------------------------------------------------------------------------------------

/// White keys.
const KEY_WHITE: Color32 = Color32::from_rgb(244, 244, 240);

fn is_black(note: i32) -> bool {
    matches!(note.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

fn piano(ui: &mut egui::Ui, params: &PvParams, shared: &Shared, st: &mut EditorState) {
    const OCTAVES: i32 = 4;
    let size = Vec2::new(ui.available_width(), ui.available_height().max(96.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    // C2 to C6.
    let first = 36;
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

    let root = params.root_note.value();
    let lit = |note: i32| shared.is_note_held(note as u8) || st.mouse_note == Some(note as u8);

    for (i, &note) in whites.iter().enumerate() {
        let r = white_rect(i);
        let fill = if lit(note) { LIT } else { KEY_WHITE };
        let r = r.expand2(Vec2::new(0.75, 0.0));
        painter.rect_filled(r, 0.0, fill);
        painter.rect_stroke(r, 0.0, Stroke::new(1.0, EDGE), StrokeKind::Middle);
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
        let fill = if lit(note) { LIT_SOFT } else { EDGE };
        painter.rect_filled(r, CornerRadius { nw: 0, ne: 0, sw: 2, se: 2 }, fill);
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
#[allow(clippy::too_many_arguments)]
fn sound_picker(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    shared: &Shared,
    load: &dyn Fn(Task),
    st: &mut EditorState,
    loading: bool,
    width: f32,
) {
    let name = params.sound_name.read().unwrap().clone();
    let current = st.library.index_of(&name);
    let count = st.library.sounds.len();
    let frame = egui::Frame::new()
        .fill(SCREEN)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::same(2));
    frame.show(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let arrow = |ui: &mut egui::Ui, text: &str, tip: &str| {
            ui.add_enabled(
                !loading && count > 0,
                egui::Button::new(RichText::new(text).size(14.0).color(AMBER))
                    .frame(false)
                    .min_size(Vec2::new(24.0, 24.0)),
            )
            .on_hover_text_at_pointer(tip)
            .clicked()
        };
        let step = |by: isize| -> usize {
            match current {
                Some(i) => (i as isize + by).rem_euclid(count.max(1) as isize) as usize,
                None if by > 0 => 0,
                None => count.saturating_sub(1),
            }
        };
        if arrow(ui, "‹", "Previous sound") {
            pick_sound(step(-1), setter, params, shared, load, st);
        }
        let (category, shown) = match current.and_then(|i| st.library.sounds.get(i)) {
            Some(entry) => (entry.sound.category.clone(), name.clone()),
            None if name.is_empty() => (String::new(), "No sound — pick one".to_string()),
            None => (String::new(), name.clone()),
        };
        let (rect, response) = ui.allocate_exact_size(Vec2::new((width - 52.0).max(120.0), 26.0), Sense::click());
        let painter = ui.painter();
        if response.hovered() || st.browser.open {
            painter.rect_filled(rect, 2.0, SCREEN_LINE);
        }
        let mut x = rect.left() + 8.0;
        if !category.is_empty() {
            let tag = painter.layout_no_wrap(
                category.to_uppercase(),
                FontId::proportional(9.5),
                SCREEN_DIM,
            );
            painter.galley(Pos2::new(x, rect.center().y - tag.size().y / 2.0), tag.clone(), TEXT);
            x += tag.size().x + 8.0;
        }
        let max = rect.right() - 20.0 - x;
        let mut job = egui::text::LayoutJob::simple_singleline(
            shown,
            FontId::monospace(16.0),
            if current.is_some() { AMBER } else { SCREEN_DIM },
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(max);
        let text = ui.fonts(|f| f.layout_job(job));
        painter.galley(Pos2::new(x, rect.center().y - text.size().y / 2.0), text, TEXT);
        let cx = rect.right() - 11.0;
        let cy = rect.center().y;
        painter.add(PathShape::line(
            vec![Pos2::new(cx - 4.0, cy - 2.0), Pos2::new(cx, cy + 2.0), Pos2::new(cx + 4.0, cy - 2.0)],
            Stroke::new(1.5, AMBER),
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
            if screen_button(ui, &label, on).clicked() {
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
            let Some(entry) = st.library.sounds.get(i) else { continue };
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

    // No factory samples found (pv-synth#34/#35): say where we looked; a file still loads.
    if !st.library.factory_missing.is_empty() {
        ui.add_space(8.0);
        ui.label(
            RichText::new("The factory sounds weren't found. PV Synth looked in:").size(11.5).color(WARM),
        );
        for dir in &st.library.factory_missing {
            ui.label(RichText::new(dir.display().to_string()).monospace().size(10.0).color(DIM));
        }
        ui.label(RichText::new("Reinstall PV Synth (Linux and Windows: see INSTALL.txt) to get them back.").size(11.0).color(FAINT));
    }
    ui.add_space(8.0);
    if screen_button(ui, "LOAD A FILE…", false).on_hover_text("Load your own sample").clicked() {
        open_dialog(ui.ctx(), false);
        st.browser.open = false;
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
            let save = (!name.trim().is_empty() && screen_button(ui, "SAVE", false).clicked()) || enter;
            let cancel = ui.button("Cancel").clicked();
            if save && !name.trim().is_empty() {
                let result = library::check_name(name).and_then(|name| {
                    let sound = library::capture(&name, params).ok_or("Load a sample first")?;
                    library::save_user(&sound)?;
                    Ok(name)
                });
                match result {
                    Ok(name) => {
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
            let save = ui.add_enabled_ui(has_sample, |ui| screen_button(ui, "SAVE CURRENT SOUND…", false)).inner;
            if save.on_disabled_hover_text("Load a sample first").clicked() {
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
/// What came out of the dialog, picked up by the next frame: the file and whether it's for
/// sample B, or that the dialog failed.
static PICKED: std::sync::Mutex<Option<Picked>> = std::sync::Mutex::new(None);
type Picked = Result<(std::path::PathBuf, bool), DialogFailed>;
struct DialogFailed;

/// Runs the dialog. When the system doesn't give it a window or a file, `rfd` panics, and nothing
/// above this on the main queue can catch that: it takes the host down.
fn pick(dialog: impl FnOnce() -> Option<std::path::PathBuf>, for_b: bool) -> Option<Picked> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(dialog)) {
        Ok(path) => path.map(|p| Ok((p, for_b))),
        Err(_) => Some(Err(DialogFailed)),
    }
}

fn open_dialog(ctx: &egui::Context, for_b: bool) {
    use std::sync::atomic::Ordering::SeqCst;
    if DIALOG_OPEN.swap(true, SeqCst) {
        return;
    }
    let ctx = ctx.clone();
    let open = move || {
        let picked = pick(|| rfd::FileDialog::new().add_filter("Audio", &AUDIO_EXTENSIONS).pick_file(), for_b);
        if picked.is_some() {
            *PICKED.lock().unwrap_or_else(|e| e.into_inner()) = picked;
            ctx.request_repaint();
        }
        DIALOG_OPEN.store(false, SeqCst);
    };
    #[cfg(target_os = "macos")]
    dispatch2::DispatchQueue::main().exec_async(open);
    #[cfg(not(target_os = "macos"))]
    std::thread::spawn(open);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The dialog fails inside the system's code: the host stays up and the window says so.
    #[test]
    fn a_dialog_that_panics_is_caught() {
        assert!(matches!(pick(|| panic!("no window"), false), Some(Err(DialogFailed))));
        assert!(pick(|| None, false).is_none(), "cancelled");
        assert!(matches!(pick(|| Some("a.wav".into()), true), Some(Ok((p, true))) if p.ends_with("a.wav")));
    }
}
