//! Local patch (SpaceKidLabs, 2026-12-23): how soon the window is worked out and drawn again.
//!
//! Upstream worked out the whole interface on every tick of the window's timer, 66 times a
//! second, also when nothing on it moved. Here a tick does nothing until a pass is due:
//! - the mouse, the keys, a drop or a resize wake the window at once;
//! - while each picture differs from the last one, passes come as fast as the editor asks;
//! - once nothing has moved for a while, about ten times a second, which is how a window at
//!   rest sees that automation or a sound has started something.
//!
//! A picture that is the same as the last one is not sent to the GPU again, except twice a
//! second, because a host can lose what was in the window.
use egui::epaint::ClippedShape;
use std::time::{Duration, Instant};

/// Between two passes of a window at rest.
const REST: Duration = Duration::from_millis(100);
/// How long a window stays awake after something moved or the user did something.
const AWAKE: Duration = Duration::from_millis(400);
/// A picture that doesn't change is still drawn this often.
const REFRESH: Duration = Duration::from_millis(500);
/// A new window draws every pass for this long: many hosts open it before it can be seen.
const OPENING: Duration = Duration::from_secs(1);

/// The window's size in pixels, its scale and its background.
pub(crate) type Look = ([u32; 2], f32, [f32; 4]);

pub(crate) struct Pace {
    opened: Instant,
    next: Instant,
    moved: Instant,
    drawn: Option<(Vec<ClippedShape>, Look, Instant)>,
}

impl Pace {
    pub(crate) fn new(now: Instant) -> Self {
        Self { opened: now, next: now, moved: now, drawn: None }
    }

    /// Something came in: the next tick runs a pass.
    pub(crate) fn wake(&mut self, now: Instant) {
        self.next = now;
        self.moved = now;
    }

    pub(crate) fn due(&self, now: Instant) -> bool {
        now >= self.next
    }

    /// After a pass: plans the next one, and says whether this one has to be drawn.
    /// `asked` is how soon egui wants the next pass.
    pub(crate) fn passed(&mut self, now: Instant, shapes: &[ClippedShape], new_textures: bool, look: Look, asked: Duration) -> bool {
        let opening = now.duration_since(self.opened) < OPENING;
        let same = !new_textures && self.drawn.as_ref().is_some_and(|(s, l, _)| *l == look && s[..] == *shapes);
        if !same {
            self.moved = now;
        }
        let awake = opening || now.duration_since(self.moved) < AWAKE;
        self.next = now + if awake { asked.min(REST) } else { REST };
        match &mut self.drawn {
            Some((_, _, at)) if same => {
                let draw = opening || now.duration_since(*at) >= REFRESH;
                if draw {
                    *at = now;
                }
                draw
            }
            drawn => {
                *drawn = Some((shapes.to_vec(), look, now));
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, Color32, Rect, Shape};

    const LOOK: Look = ([100, 100], 2., [0.; 4]);
    const TICK: Duration = Duration::from_millis(15);

    fn picture(x: f32) -> Vec<ClippedShape> {
        let r = Rect::from_min_max(pos2(x, 0.), pos2(x + 10., 10.));
        vec![ClippedShape { clip_rect: r, shape: Shape::rect_filled(r, 0., Color32::RED) }]
    }

    /// Runs the window's timer for `secs`; `x` gives where the picture's box is at a time.
    fn run(p: &mut Pace, from: Instant, secs: f32, asked: Duration, x: impl Fn(f32) -> f32) -> (u32, u32, Instant) {
        let (mut now, mut passes, mut draws) = (from, 0, 0);
        while now.duration_since(from).as_secs_f32() < secs {
            if p.due(now) {
                passes += 1;
                draws += p.passed(now, &picture(x(now.duration_since(from).as_secs_f32())), false, LOOK, asked) as u32;
            }
            now += TICK;
        }
        (passes, draws, now)
    }

    fn opened() -> (Pace, Instant) {
        let start = Instant::now();
        let mut p = Pace::new(start);
        let (_, draws, now) = run(&mut p, start, 1., Duration::ZERO, |_| 0.);
        assert!(draws > 60, "a new window draws every pass, got {draws}");
        let (.., now) = run(&mut p, now, 1., Duration::ZERO, |_| 0.);
        (p, now)
    }

    #[test]
    fn at_rest_it_looks_ten_times_a_second_and_hardly_draws() {
        let (mut p, now) = opened();
        // Also when the editor asks for a picture on every tick.
        let (passes, draws, _) = run(&mut p, now, 10., Duration::ZERO, |_| 0.);
        assert!((90..=100).contains(&passes), "{passes} passes");
        assert!((15..=20).contains(&draws), "{draws} draws");
    }

    #[test]
    fn while_something_moves_it_goes_as_fast_as_the_editor_asks() {
        let (mut p, now) = opened();
        let (_, draws, now) = run(&mut p, now, 2., Duration::ZERO, |t| t * 100.);
        assert!(draws > 120, "{draws} draws");
        let (_, draws, _) = run(&mut p, now, 2., Duration::from_millis(17), |t| 500. + t * 100.);
        assert!((60..=70).contains(&draws), "{draws} draws");
    }

    #[test]
    fn it_wakes_by_itself_when_something_starts_to_move() {
        let (mut p, now) = opened();
        let mut t = now;
        while !p.due(t) {
            t += TICK;
        }
        assert!(t.duration_since(now) <= REST);
        assert!(p.passed(t, &picture(50.), false, LOOK, Duration::ZERO));
        assert!(p.due(t + TICK), "the next tick follows at once");
    }

    #[test]
    fn the_user_wakes_it_at_once() {
        let (mut p, now) = opened();
        p.wake(now);
        assert!(p.due(now));
        p.passed(now, &picture(0.), false, LOOK, Duration::ZERO);
        assert!(p.due(now + TICK), "and it stays awake for what comes of it");
    }

    #[test]
    fn a_new_size_or_texture_is_always_drawn() {
        let (mut p, now) = opened();
        p.passed(now, &picture(0.), false, LOOK, REST);
        assert!(!p.passed(now + TICK, &picture(0.), false, LOOK, REST));
        assert!(p.passed(now + TICK, &picture(0.), true, LOOK, REST));
        assert!(p.passed(now + TICK, &picture(0.), false, ([200, 200], 2., [0.; 4]), REST));
    }
}
