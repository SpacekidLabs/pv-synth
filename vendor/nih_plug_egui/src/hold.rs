//! Local patch (Cubase, 2026-12-13): every parameter edit from the editor stays open for at
//! least [`HOLD`], like a short knob turn.
//!
//! While the host is processing audio, nih-plug does not write an edited value into the
//! plugin itself: it waits for the host to send the value back in the audio callback. Cubase
//! sent back knob drags (an edit open over many frames) but not edits that began and ended in
//! the same moment, so in Cubase every button, switch and preset did nothing (alias#11).
//! [`HoldingContext`] wraps the host's `GuiContext`: an edit ended sooner than [`HOLD`] after
//! it began is kept open, and once [`HOLD`] has passed its last value is sent once more and the
//! edit is closed. The plugin's own editor code needs no change.
use nih_plug::prelude::{GuiContext, ParamPtr, PluginApi, PluginState};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an edit stays open at least.
pub const HOLD: Duration = Duration::from_millis(50);

/// What the host should be told.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Forward {
    /// Pass the call on now.
    Now,
    /// Don't pass it on (the edit is kept open or was already open).
    Skip,
}

#[derive(Debug, Clone, Copy)]
struct Entry<K> {
    key: K,
    since: Instant,
    value: Option<f32>,
    /// The editor ended this edit; it is closed once `HOLD` has passed.
    ending: bool,
}

/// The bookkeeping, apart from the host so it can be tested.
#[derive(Debug, Default)]
pub(crate) struct Holder<K> {
    open: Vec<Entry<K>>,
}

impl<K: Copy + PartialEq> Holder<K> {
    pub(crate) fn new() -> Self {
        Self { open: Vec::new() }
    }

    fn find(&self, key: K) -> Option<usize> {
        self.open.iter().position(|e| e.key == key)
    }

    pub(crate) fn begin(&mut self, key: K, now: Instant) -> Forward {
        match self.find(key) {
            // Begun again while kept open: the same edit goes on.
            Some(i) => {
                self.open[i].ending = false;
                Forward::Skip
            }
            None => {
                self.open.push(Entry { key, since: now, value: None, ending: false });
                Forward::Now
            }
        }
    }

    pub(crate) fn set(&mut self, key: K, value: f32) {
        if let Some(i) = self.find(key) {
            self.open[i].value = Some(value);
        }
    }

    pub(crate) fn end(&mut self, key: K, now: Instant) -> Forward {
        match self.find(key) {
            Some(i) if now.duration_since(self.open[i].since) >= HOLD => {
                self.open.remove(i);
                Forward::Now
            }
            Some(i) => {
                self.open[i].ending = true;
                Forward::Skip
            }
            None => Forward::Now,
        }
    }

    /// The kept-open edits to close now: send the value (if any) again, then end.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<(K, Option<f32>)> {
        let mut out = Vec::new();
        self.open.retain(|e| {
            if e.ending && now.duration_since(e.since) >= HOLD {
                out.push((e.key, e.value));
                false
            } else {
                true
            }
        });
        out
    }

    /// Every kept-open edit (the editor is closing).
    pub(crate) fn all_ending(&mut self) -> Vec<(K, Option<f32>)> {
        let mut out = Vec::new();
        self.open.retain(|e| {
            if e.ending {
                out.push((e.key, e.value));
                false
            } else {
                true
            }
        });
        out
    }

    pub(crate) fn any_ending(&self) -> bool {
        self.open.iter().any(|e| e.ending)
    }
}

/// The host's `GuiContext` with every edit held open for at least [`HOLD`].
pub(crate) struct HoldingContext {
    inner: Arc<dyn GuiContext>,
    holder: Mutex<Holder<ParamPtr>>,
}

impl HoldingContext {
    pub(crate) fn new(inner: Arc<dyn GuiContext>) -> Self {
        Self { inner, holder: Mutex::new(Holder::new()) }
    }

    fn holder(&self) -> std::sync::MutexGuard<'_, Holder<ParamPtr>> {
        self.holder.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close(&self, list: Vec<(ParamPtr, Option<f32>)>) {
        for (param, value) in list {
            // SAFETY: the pointers came from this editor's own parameter calls.
            unsafe {
                if let Some(v) = value {
                    self.inner.raw_set_parameter_normalized(param, v);
                }
                self.inner.raw_end_set_parameter(param);
            }
        }
    }

    /// Once per editor frame: close the kept-open edits whose time is up. Returns whether
    /// any are still waiting (the editor then repaints soon).
    pub(crate) fn flush(&self) -> bool {
        let due = self.holder().due(Instant::now());
        self.close(due);
        self.holder().any_ending()
    }
}

impl Drop for HoldingContext {
    fn drop(&mut self) {
        let all = self.holder().all_ending();
        self.close(all);
    }
}

impl GuiContext for HoldingContext {
    fn plugin_api(&self) -> PluginApi {
        self.inner.plugin_api()
    }

    fn request_resize(&self) -> bool {
        self.inner.request_resize()
    }

    unsafe fn raw_begin_set_parameter(&self, param: ParamPtr) {
        let forward = self.holder().begin(param, Instant::now());
        if forward == Forward::Now {
            self.inner.raw_begin_set_parameter(param);
        }
    }

    unsafe fn raw_set_parameter_normalized(&self, param: ParamPtr, normalized: f32) {
        self.holder().set(param, normalized);
        self.inner.raw_set_parameter_normalized(param, normalized);
    }

    unsafe fn raw_end_set_parameter(&self, param: ParamPtr) {
        let forward = self.holder().end(param, Instant::now());
        if forward == Forward::Now {
            self.inner.raw_end_set_parameter(param);
        }
    }

    fn get_state(&self) -> PluginState {
        self.inner.get_state()
    }

    fn set_state(&self, state: PluginState) {
        self.inner.set_state(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn a_click_edit_is_held_then_closed_with_its_value_sent_again() {
        // A button: begin, set, end in the same moment.
        let t0 = Instant::now();
        let mut h = Holder::new();
        assert_eq!(h.begin(1, t0), Forward::Now);
        h.set(1, 0.75);
        assert_eq!(h.end(1, t0), Forward::Skip, "the end is held back");
        assert!(h.due(at(t0, 10)).is_empty(), "still open before HOLD");
        assert_eq!(h.due(at(t0, 50)), vec![(1, Some(0.75))]);
        assert!(!h.any_ending());
    }

    #[test]
    fn a_knob_drag_longer_than_hold_passes_straight_through() {
        let t0 = Instant::now();
        let mut h = Holder::new();
        assert_eq!(h.begin(2, t0), Forward::Now);
        h.set(2, 0.1);
        h.set(2, 0.2);
        assert_eq!(h.end(2, at(t0, 300)), Forward::Now);
        assert!(h.due(at(t0, 400)).is_empty());
    }

    #[test]
    fn clicking_again_while_held_keeps_one_edit_with_the_last_value() {
        let t0 = Instant::now();
        let mut h = Holder::new();
        h.begin(3, t0);
        h.set(3, 0.0);
        h.end(3, t0);
        assert_eq!(h.begin(3, at(t0, 20)), Forward::Skip, "no second begin");
        h.set(3, 1.0);
        h.end(3, at(t0, 20));
        assert_eq!(h.due(at(t0, 60)), vec![(3, Some(1.0))]);
    }

    #[test]
    fn a_preset_holds_every_parameter_it_set() {
        let t0 = Instant::now();
        let mut h = Holder::new();
        for k in 0..20 {
            h.begin(k, t0);
            h.set(k, k as f32 / 20.0);
            h.end(k, t0);
        }
        assert_eq!(h.due(at(t0, 50)).len(), 20);
    }

    #[test]
    fn closing_the_editor_closes_what_is_held() {
        let t0 = Instant::now();
        let mut h = Holder::new();
        h.begin(4, t0);
        h.set(4, 0.5);
        h.end(4, t0);
        assert_eq!(h.all_ending(), vec![(4, Some(0.5))]);
    }

    #[test]
    fn an_end_without_a_begin_is_passed_on() {
        let mut h: Holder<u32> = Holder::new();
        assert_eq!(h.end(9, Instant::now()), Forward::Now);
    }
}
