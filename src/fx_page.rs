//! PV Synth's FX tab (NAPKIN "PV SYNTH · FX tab" picks):
//! - Layout 1: 5 vertical effect strips above the on-screen piano (piano stays playable).
//! - Look c: Dark LCD strips (#0e1013) with glowing signature-effect accents & dark knobs.
//! - Starting state a: Empty dashed slots by default; click `+` to add any of the five free
//!   SpaceKidLabs signature effects (DIODE, PHASER, CHORUS, DELAY, REVERB), drag header to
//!   reorder, `×` to remove. No slot numbers.

use crate::editor::{mark_edited, set, turn};
use crate::fx::{self, DEFAULT_ORDER, SLOTS, SPECS};
use crate::PvParams;
use nih_plug::prelude::*;
use nih_plug_egui::egui::{
    self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2,
};
use std::f32::consts::PI;

const SCREEN: Color32 = Color32::from_rgb(14, 16, 19);
const SCREEN_BORDER: Color32 = Color32::from_rgb(43, 49, 61);
const SCREEN_DIV: Color32 = Color32::from_rgb(34, 40, 50);
const SCREEN_TEXT: Color32 = Color32::from_rgb(232, 232, 232);
const SCREEN_DIM: Color32 = Color32::from_rgb(138, 147, 163);
const SCREEN_FAINT: Color32 = Color32::from_rgb(91, 99, 112);
const KNOB_BODY: Color32 = Color32::from_rgb(24, 28, 34);
const KNOB_EDGE: Color32 = Color32::from_rgb(69, 78, 94);
const KNOB_TRACK: Color32 = Color32::from_rgb(42, 48, 60);
const VAL_PILL: Color32 = Color32::from_rgb(24, 28, 36);
const AMBER: Color32 = Color32::from_rgb(255, 178, 63);
const EDGE: Color32 = Color32::from_rgb(27, 27, 30);
const FAINT: Color32 = Color32::from_rgb(102, 102, 106);

/// Glowing LCD accent colour per effect (`SPECS` order: DIODE, CHORUS, DELAY, REVERB, PHASER).
fn accent(fx_idx: usize) -> Color32 {
    match fx_idx {
        0 => Color32::from_rgb(0xc4, 0xa6, 0xff), // DIODE
        1 => Color32::from_rgb(0x6f, 0xe0, 0xcc), // CHORUS
        2 => Color32::from_rgb(0x78, 0xb8, 0xff), // DELAY
        3 => Color32::from_rgb(0xf2, 0xca, 0x7e), // REVERB
        _ => Color32::from_rgb(0xd4, 0xea, 0x78), // PHASER
    }
}

fn dim_color(c: Color32, t: f32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 * t + b as f32 * (1.0 - t)).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(mix(c.r(), SCREEN.r()), mix(c.g(), SCREEN.g()), mix(c.b(), SCREEN.b()))
}

#[derive(Default)]
pub(crate) struct FxUiState {
    pub add_menu: Option<(usize, Pos2)>,
    pub mode_menu: Option<(usize, Rect)>,
    pub drag_slot: Option<usize>,
}

impl FxUiState {
    pub fn close_popups(&mut self) {
        self.add_menu = None;
        self.mode_menu = None;
    }
}

pub(crate) fn draw(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    st: &mut FxUiState,
) {
    let total_w = ui.available_width();
    // Leave ~112 px at the bottom for the on-screen piano (same height as Synth page).
    let rack_h = (ui.available_height() - 120.0).clamp(320.0, 420.0);
    let (rack_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, rack_h), Sense::hover());

    let mut slots = fx::clean_slots(*params.fx_slots.read().unwrap());
    let mut slots_changed = false;

    let gap = 12.0;
    let strip_w = (total_w - gap * (SLOTS as f32 - 1.0)) / SLOTS as f32;
    let slot_rect = |i: usize| {
        Rect::from_min_size(
            Pos2::new(rack_rect.left() + i as f32 * (strip_w + gap), rack_rect.top()),
            Vec2::new(strip_w, rack_h),
        )
    };

    // Signal-flow chevrons between slots.
    let painter = ui.painter();
    for i in 0..SLOTS - 1 {
        let r = slot_rect(i);
        painter.text(
            Pos2::new(r.right() + gap * 0.5, r.center().y),
            Align2::CENTER_CENTER,
            "›",
            FontId::monospace(13.0),
            FAINT,
        );
    }

    // First empty slot gets the "ADD EFFECT" label; later ones say "EMPTY".
    let first_empty = slots.iter().position(|&v| v == 0);

    // Track pointer for drag-and-drop reordering.
    let pointer_pos = ui.input(|i| i.pointer.hover_pos());
    let mut drop_target: Option<usize> = None;
    if let (Some(src), Some(pos)) = (st.drag_slot, pointer_pos) {
        for i in 0..SLOTS {
            if i != src && slot_rect(i).contains(pos) {
                drop_target = Some(i);
                break;
            }
        }
    }

    for i in 0..SLOTS {
        let rect = slot_rect(i);
        match fx::slot_fx(slots[i]) {
            Some(fx_idx) => {
                let remove = draw_strip(ui, setter, params, st, i, fx_idx, rect);
                if remove {
                    slots[i] = 0;
                    slots_changed = true;
                    if st.mode_menu.is_some_and(|(s, _)| s == i) {
                        st.mode_menu = None;
                    }
                }
            }
            None => {
                let is_next = first_empty == Some(i);
                let menu_open_here = st.add_menu.is_some_and(|(s, _)| s == i);
                if draw_empty_slot(ui, rect, is_next, menu_open_here, i) {
                    st.mode_menu = None;
                    if menu_open_here {
                        st.add_menu = None;
                    } else {
                        let anchor = Pos2::new(
                            (rect.center().x - 84.0).clamp(rack_rect.left(), rack_rect.right() - 168.0),
                            (rect.center().y - 60.0).clamp(rack_rect.top(), rack_rect.bottom() - 178.0),
                        );
                        st.add_menu = Some((i, anchor));
                    }
                }
            }
        }

        if drop_target == Some(i) {
            ui.painter().rect_stroke(
                rect.expand(1.0),
                CornerRadius::same(6),
                Stroke::new(2.0, AMBER),
                StrokeKind::Outside,
            );
        }
    }

    // Finish drag-and-drop reorder when pointer is released.
    if let Some(src) = st.drag_slot {
        if !ui.input(|i| i.pointer.any_down()) {
            if let Some(dst) = drop_target {
                slots.swap(src, dst);
                slots_changed = true;
            }
            st.drag_slot = None;
        }
    }

    // Popups rendered in Foreground order.
    if let Some((slot_idx, anchor)) = st.add_menu {
        draw_add_menu(ui.ctx(), setter, params, st, slot_idx, anchor, &mut slots, &mut slots_changed);
    }
    if let Some((slot_idx, anchor)) = st.mode_menu {
        if let Some(fx_idx) = fx::slot_fx(slots[slot_idx]) {
            draw_mode_menu(ui.ctx(), setter, params, st, fx_idx, anchor);
        } else {
            st.mode_menu = None;
        }
    }

    if slots_changed {
        let clean = fx::clean_slots(slots);
        *params.fx_slots.write().unwrap() = clean;
        mark_edited(setter, params);
    }
}

fn draw_empty_slot(ui: &mut egui::Ui, rect: Rect, is_next: bool, highlighted: bool, slot_idx: usize) -> bool {
    let resp = ui
        .interact(rect, egui::Id::new(("fx_empty_slot", slot_idx)), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text_at_pointer("Click to add a signature effect");

    let hot = resp.hovered() || highlighted;
    let fill = if hot {
        Color32::from_rgba_unmultiplied(226, 226, 222, 235)
    } else {
        Color32::from_rgba_unmultiplied(226, 226, 222, 128)
    };
    let ink = if hot { EDGE } else { FAINT };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), fill);
    dashed_rounded_rect(painter, rect, 6.0, Stroke::new(1.5, if hot { EDGE } else { Color32::from_rgba_unmultiplied(27, 27, 30, 92) }));

    let c = rect.center() - Vec2::new(0.0, 10.0);
    painter.circle_stroke(c, 14.0, Stroke::new(1.5, ink));
    painter.text(c, Align2::CENTER_CENTER, "+", FontId::proportional(17.0), ink);
    painter.text(
        c + Vec2::new(0.0, 26.0),
        Align2::CENTER_CENTER,
        if is_next { "ADD EFFECT" } else { "EMPTY" },
        FontId::monospace(10.0),
        ink,
    );

    resp.clicked()
}

fn draw_strip(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    params: &PvParams,
    st: &mut FxUiState,
    slot_idx: usize,
    fx_idx: usize,
    rect: Rect,
) -> bool {
    let spec = &SPECS[fx_idx];
    let f = &params.fx[fx_idx];
    let on = f.on.value();
    let acc = accent(fx_idx);
    let active_acc = if on { acc } else { dim_color(acc, 0.35) };
    let text_col = if on { SCREEN_TEXT } else { dim_color(SCREEN_TEXT, 0.45) };
    let dim_col = if on { SCREEN_DIM } else { dim_color(SCREEN_DIM, 0.45) };

    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::same(6), SCREEN);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.5, if st.drag_slot == Some(slot_idx) { AMBER } else { SCREEN_BORDER }),
        StrokeKind::Inside,
    );

    let pad = 10.0;
    let inner_l = rect.left() + pad;
    let inner_r = rect.right() - pad;
    let inner_w = inner_r - inner_l;

    // --- Header (drag grip + swatch + effect name + remove ×) ---
    let hdr_rect = Rect::from_min_size(Pos2::new(rect.left(), rect.top()), Vec2::new(rect.width(), 28.0));
    let remove_rect = Rect::from_min_size(Pos2::new(inner_r - 18.0, rect.top() + 5.0), Vec2::new(18.0, 18.0));
    let drag_rect = Rect::from_min_max(hdr_rect.min, Pos2::new(remove_rect.left() - 2.0, hdr_rect.bottom()));

    let drag_resp = ui
        .interact(drag_rect, egui::Id::new(("fx_drag", slot_idx)), Sense::drag())
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text_at_pointer("Drag to reorder effect in chain");
    if drag_resp.drag_started() {
        st.close_popups();
        st.drag_slot = Some(slot_idx);
    }

    // 6-dot drag grip
    let gx = inner_l + 1.0;
    let gy = rect.top() + 14.0;
    for (dx, dy) in [(0.0, -3.5), (0.0, 0.0), (0.0, 3.5), (3.5, -3.5), (3.5, 0.0), (3.5, 3.5)] {
        painter.circle_filled(Pos2::new(gx + dx, gy + dy), 1.0, SCREEN_FAINT);
    }
    // Swatch square
    painter.rect_filled(
        Rect::from_min_size(Pos2::new(gx + 9.0, gy - 3.5), Vec2::splat(7.0)),
        CornerRadius::same(2),
        active_acc,
    );
    // Name (no slot numbers!)
    painter.text(
        Pos2::new(gx + 21.0, gy),
        Align2::LEFT_CENTER,
        spec.name,
        FontId::monospace(11.5),
        text_col,
    );

    // Remove × button
    let rm_resp = ui
        .interact(remove_rect, egui::Id::new(("fx_rm", slot_idx)), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text_at_pointer("Remove effect from slot");
    painter.text(
        remove_rect.center(),
        Align2::CENTER_CENTER,
        "×",
        FontId::monospace(13.0),
        if rm_resp.hovered() { AMBER } else { SCREEN_DIM },
    );

    // --- Mode selector ---
    let mode_rect = Rect::from_min_size(Pos2::new(inner_l, rect.top() + 30.0), Vec2::new(inner_w, 22.0));
    let mode_resp = ui
        .interact(mode_rect, egui::Id::new(("fx_mode", slot_idx)), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let mode_idx = (f.mode.value().max(0) as usize).min(spec.modes.len() - 1);
    let mode_label = spec.modes[mode_idx];
    let mode_hint = spec.mode_hints.get(mode_idx).copied().unwrap_or("");
    let mode_open = st.mode_menu.is_some_and(|(s, _)| s == slot_idx);
    painter.rect_filled(mode_rect, CornerRadius::same(4), SCREEN);
    painter.rect_stroke(
        mode_rect,
        CornerRadius::same(4),
        Stroke::new(1.0, if mode_resp.hovered() || mode_open { active_acc } else { SCREEN_BORDER }),
        StrokeKind::Inside,
    );
    painter.text(
        Pos2::new(mode_rect.left() + 8.0, mode_rect.center().y),
        Align2::LEFT_CENTER,
        mode_label,
        FontId::monospace(10.0),
        if on { AMBER } else { dim_col },
    );
    painter.text(
        Pos2::new(mode_rect.right() - 8.0, mode_rect.center().y),
        Align2::RIGHT_CENTER,
        "▾",
        FontId::monospace(9.5),
        dim_col,
    );
    if !mode_hint.is_empty() {
        mode_resp.clone().on_hover_text_at_pointer(mode_hint);
    }
    if mode_resp.clicked() {
        st.add_menu = None;
        if mode_open {
            st.mode_menu = None;
        } else {
            st.mode_menu = Some((slot_idx, mode_rect));
        }
    }

    // --- Big main knob (k1) ---
    let big_cy = rect.top() + 94.0;
    let big_rect = Rect::from_center_size(Pos2::new(rect.center().x, big_cy), Vec2::splat(50.0));
    draw_dark_knob(
        ui,
        setter,
        &f.k1,
        big_rect,
        active_acc,
        spec.knobs[0].hint,
        ("fx_k1", fx_idx),
    );
    painter.text(
        Pos2::new(rect.center().x, big_rect.bottom() + 9.0),
        Align2::CENTER_CENTER,
        spec.knobs[0].name,
        FontId::proportional(9.5),
        dim_col,
    );
    let val1 = fx::text(spec.knobs[0].fmt, f.k1.value());
    let pill_rect = Rect::from_center_size(Pos2::new(rect.center().x, big_rect.bottom() + 24.0), Vec2::new(62.0, 16.0));
    painter.rect_filled(pill_rect, CornerRadius::same(3), VAL_PILL);
    painter.text(pill_rect.center(), Align2::CENTER_CENTER, val1, FontId::monospace(10.0), text_col);

    // --- Hairline divider ---
    let div_y = pill_rect.bottom() + 10.0;
    painter.line_segment(
        [Pos2::new(inner_l + 4.0, div_y), Pos2::new(inner_r - 4.0, div_y)],
        Stroke::new(1.0, SCREEN_DIV),
    );

    // --- 2x2 grid of small knobs (k2, k3, k4, MIX) ---
    let on_btn_h = 24.0;
    let on_btn_y = rect.bottom() - pad - on_btn_h;
    let grid_top = div_y + 10.0;
    let grid_h = (on_btn_y - 10.0 - grid_top).max(110.0);
    let row_h = grid_h * 0.5;
    let col_w = inner_w * 0.5;

    for idx in 0..4 {
        let col = idx % 2;
        let row = idx / 2;
        let cx = inner_l + (col as f32 + 0.5) * col_w;
        let top = grid_top + row as f32 * row_h;
        let k_rect = Rect::from_center_size(Pos2::new(cx, top + 19.0), Vec2::splat(34.0));

        let (label, val_str, hint) = if idx < 3 {
            let sp = &spec.knobs[idx + 1];
            let p = f.knob(idx + 1);
            draw_dark_knob(ui, setter, p, k_rect, active_acc, sp.hint, ("fx_ks", fx_idx * 4 + idx));
            (sp.name, fx::text(sp.fmt, p.value()), sp.hint)
        } else {
            draw_dark_knob(ui, setter, &f.mix, k_rect, active_acc, "Dry / wet blend", ("fx_mix", fx_idx));
            ("MIX", format!("{:.0}%", f.mix.value()), "Dry / wet blend")
        };
        let _ = hint;
        painter.text(
            Pos2::new(cx, k_rect.bottom() + 7.0),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(8.5),
            dim_col,
        );
        painter.text(
            Pos2::new(cx, k_rect.bottom() + 18.0),
            Align2::CENTER_CENTER,
            val_str,
            FontId::monospace(9.0),
            text_col,
        );
    }

    // --- ON / OFF bypass button ---
    let on_rect = Rect::from_min_size(Pos2::new(inner_l, on_btn_y), Vec2::new(inner_w, on_btn_h));
    let on_resp = ui
        .interact(on_rect, egui::Id::new(("fx_on", slot_idx)), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text_at_pointer(if on { "Bypass effect" } else { "Enable effect" });
    if on_resp.clicked() {
        set(setter, &f.on, !on);
    }
    let btn_fill = if on {
        Color32::from_rgba_unmultiplied(255, 255, 255, if on_resp.hovered() { 26 } else { 14 })
    } else {
        Color32::from_rgb(22, 26, 33)
    };
    let btn_stroke = if on { acc } else if on_resp.hovered() { SCREEN_DIM } else { SCREEN_BORDER };
    painter.rect_filled(on_rect, CornerRadius::same(4), btn_fill);
    painter.rect_stroke(on_rect, CornerRadius::same(4), Stroke::new(1.0, btn_stroke), StrokeKind::Inside);
    painter.text(
        on_rect.center(),
        Align2::CENTER_CENTER,
        if on { "● ON" } else { "○ OFF" },
        FontId::monospace(10.0),
        if on { acc } else { SCREEN_FAINT },
    );

    rm_resp.clicked()
}

fn draw_dark_knob(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    param: &FloatParam,
    rect: Rect,
    accent_col: Color32,
    hint: &str,
    id_salt: impl std::hash::Hash,
) {
    dark_knob(ui, setter, param, rect, accent_col, id_salt).on_hover_text_at_pointer(format!(
        "{}\n{hint}\nDrag ↕ · Shift = fine · Scroll · Double-click = reset",
        param.name()
    ));
}

/// The knob alone. Also the MOD page's.
pub(crate) fn dark_knob<P: Param>(
    ui: &mut egui::Ui,
    setter: &ParamSetter,
    param: &P,
    rect: Rect,
    accent_col: Color32,
    id_salt: impl std::hash::Hash,
) -> egui::Response {
    let resp = ui
        .interact(rect, egui::Id::new(id_salt), Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::ResizeVertical);
    turn(ui, setter, param, &resp, None);

    let v = param.unmodulated_normalized_value().clamp(0.0, 1.0);
    let c = rect.center();
    let size = rect.width().min(rect.height());
    let r_track = size * 0.44;
    let r_cap = size * 0.34;
    let a0 = 135.0_f32.to_radians();
    let a1 = 405.0_f32.to_radians();
    let av = a0 + (a1 - a0) * v;

    let painter = ui.painter();
    draw_arc(painter, c, r_track, a0, a1, Stroke::new(2.2, KNOB_TRACK));
    if v > 0.005 {
        draw_arc(painter, c, r_track, a0, av, Stroke::new(2.2, accent_col));
    }
    painter.circle_filled(c, r_cap, KNOB_BODY);
    painter.circle_stroke(
        c,
        r_cap,
        Stroke::new(1.4, if resp.hovered() || resp.dragged() { accent_col } else { KNOB_EDGE }),
    );
    let p0 = c + Vec2::new(av.cos(), av.sin()) * (r_cap * 0.25);
    let p1 = c + Vec2::new(av.cos(), av.sin()) * (r_cap * 0.86);
    painter.line_segment([p0, p1], Stroke::new(2.0, accent_col));
    resp
}

fn draw_arc(painter: &egui::Painter, center: Pos2, radius: f32, start: f32, end: f32, stroke: Stroke) {
    let steps = (((end - start).abs() / (PI * 2.0)) * 40.0).ceil().max(4.0) as usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = start + (end - start) * (i as f32 / steps as f32);
            center + Vec2::new(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(Shape::line(pts, stroke));
}

fn dashed_rounded_rect(painter: &egui::Painter, r: Rect, radius: f32, stroke: Stroke) {
    let mut pts = Vec::with_capacity(36);
    let corners = [
        (Pos2::new(r.right() - radius, r.top() + radius), -0.5_f32),
        (Pos2::new(r.right() - radius, r.bottom() - radius), 0.0),
        (Pos2::new(r.left() + radius, r.bottom() - radius), 0.5),
        (Pos2::new(r.left() + radius, r.top() + radius), 1.0),
    ];
    for (center, a0) in corners {
        for i in 0..=4 {
            let a = (a0 + i as f32 / 8.0) * PI;
            pts.push(center + Vec2::new(a.cos(), a.sin()) * radius);
        }
    }
    pts.push(pts[0]);
    painter.extend(Shape::dashed_line(&pts, stroke, 5.0, 4.0));
}

#[allow(clippy::too_many_arguments)]
fn draw_add_menu(
    ctx: &egui::Context,
    setter: &ParamSetter,
    params: &PvParams,
    st: &mut FxUiState,
    slot_idx: usize,
    anchor: Pos2,
    slots: &mut [u8; SLOTS],
    slots_changed: &mut bool,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let area = egui::Area::new(egui::Id::new("fx_add_menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(anchor)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(SCREEN)
                .stroke(Stroke::new(1.5, Color32::from_rgb(58, 66, 80)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.set_width(156.0);
                    ui.label(
                        egui::RichText::new("ADD SIGNATURE FX")
                            .monospace()
                            .size(9.0)
                            .color(SCREEN_FAINT),
                    );
                    ui.add_space(4.0);
                    for fx_idx in DEFAULT_ORDER {
                        let used = slots.contains(&((fx_idx + 1) as u8));
                        let (row_rect, resp) = ui.allocate_exact_size(
                            Vec2::new(156.0, 26.0),
                            if used { Sense::hover() } else { Sense::click() },
                        );
                        if !used && resp.hovered() {
                            ui.painter().rect_filled(
                                row_rect,
                                CornerRadius::same(4),
                                Color32::from_rgb(35, 41, 52),
                            );
                        }
                        let sw_col = if used { dim_color(accent(fx_idx), 0.35) } else { accent(fx_idx) };
                        ui.painter().rect_filled(
                            Rect::from_min_size(Pos2::new(row_rect.left() + 8.0, row_rect.center().y - 4.5), Vec2::splat(9.0)),
                            CornerRadius::same(2),
                            sw_col,
                        );
                        ui.painter().text(
                            Pos2::new(row_rect.left() + 24.0, row_rect.center().y),
                            Align2::LEFT_CENTER,
                            SPECS[fx_idx].name,
                            FontId::monospace(11.0),
                            if used {
                                SCREEN_FAINT
                            } else if resp.hovered() {
                                AMBER
                            } else {
                                SCREEN_TEXT
                            },
                        );
                        if used {
                            ui.painter().text(
                                Pos2::new(row_rect.right() - 8.0, row_rect.center().y),
                                Align2::RIGHT_CENTER,
                                "in chain",
                                FontId::monospace(9.0),
                                SCREEN_FAINT,
                            );
                        } else {
                            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                            if resp.clicked() {
                                slots[slot_idx] = (fx_idx + 1) as u8;
                                *slots_changed = true;
                                set(setter, &params.fx[fx_idx].on, true);
                                close = true;
                            }
                        }
                    }
                });
        });

    if ctx.input(|i| i.pointer.any_pressed()) {
        if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
            if !area.response.rect.contains(pos) {
                close = true;
            }
        }
    }
    if close {
        st.add_menu = None;
    }
}

fn draw_mode_menu(
    ctx: &egui::Context,
    setter: &ParamSetter,
    params: &PvParams,
    st: &mut FxUiState,
    fx_idx: usize,
    anchor: Rect,
) {
    let spec = &SPECS[fx_idx];
    let current = (params.fx[fx_idx].mode.value().max(0) as usize).min(spec.modes.len() - 1);
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));

    let area = egui::Area::new(egui::Id::new("fx_mode_menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(Pos2::new(anchor.left(), anchor.bottom() + 3.0))
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(SCREEN)
                .stroke(Stroke::new(1.5, Color32::from_rgb(58, 66, 80)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::same(5))
                .show(ui, |ui| {
                    ui.set_width((anchor.width() - 10.0).max(120.0));
                    for (m_idx, &label) in spec.modes.iter().enumerate() {
                        let (row_rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 24.0),
                            Sense::click(),
                        );
                        let active = m_idx == current;
                        if resp.hovered() || active {
                            ui.painter().rect_filled(
                                row_rect,
                                CornerRadius::same(4),
                                Color32::from_rgb(35, 41, 52),
                            );
                        }
                        ui.painter().text(
                            Pos2::new(row_rect.left() + 8.0, row_rect.center().y),
                            Align2::LEFT_CENTER,
                            label,
                            FontId::monospace(10.5),
                            if active || resp.hovered() { AMBER } else { SCREEN_TEXT },
                        );
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let hint = spec.mode_hints.get(m_idx).copied().unwrap_or("");
                        if !hint.is_empty() {
                            resp.clone().on_hover_text_at_pointer(hint);
                        }
                        if resp.clicked() {
                            set(setter, &params.fx[fx_idx].mode, m_idx as i32);
                            close = true;
                        }
                    }
                });
        });

    if ctx.input(|i| i.pointer.any_pressed()) {
        if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
            if !area.response.rect.contains(pos) && !anchor.contains(pos) {
                close = true;
            }
        }
    }
    if close {
        st.mode_menu = None;
    }
}
