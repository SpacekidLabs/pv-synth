//! The audio thread's side of the engine must not allocate or free.
use pvsynth::{
    analysis::Analysis,
    engine::{Engine, EnvParams, HopParams, MAX_VOICES},
    gesture::PATH_POINTS,
    modulation::{Clock, Modulation, SOURCES, TARGETS},
    tuning::TuningSource,
    LoopMode,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static CALLS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: passes everything on to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = CALLS.try_with(|c| c.set(c.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let _ = CALLS.try_with(|c| c.set(c.get() + 1));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

struct Master;
impl TuningSource for Master {
    fn frequency(&mut self, note: u8, _: i8) -> f64 {
        8.0 * 2f64.powf(note as f64 / 12.1)
    }
    fn should_filter(&mut self, note: u8, _: i8) -> bool {
        note == 70
    }
    fn connected(&mut self) -> bool {
        true
    }
}

#[test]
fn playing_never_allocates() {
    let sr = 48_000.0;
    let mut seed = 1u32;
    let signal: Vec<f32> = (0..96_000)
        .map(|i| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (i as f32 * 0.03).sin() * 0.4 + (seed as f32 / u32::MAX as f32 - 0.5) * 0.1
        })
        .collect();
    let mut engine = Engine::new();
    engine.set_tuning(Box::new(Master));
    let env = EnvParams::from_ms(5.0, 50.0, sr);
    let mut positions = [0.0; MAX_VOICES];
    let path: [f32; PATH_POINTS] = std::array::from_fn(|i| (i as f32 * 0.05).sin() * 0.5 + 0.5);

    for n in [2048, 4096] {
        let analysis = Box::new(Analysis::compute(&[signal.clone(), signal.clone()], n, sr));
        // A shorter mono B to morph into.
        let b = Box::new(Analysis::compute(&[signal[..signal.len() / 3].to_vec()], n, sr));
        let old_b = engine.set_analysis_b(Some(b));
        let before = CALLS.get();
        let old = engine.set_analysis(analysis);
        engine.set_path(&path);
        for (round, loop_mode) in [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot].into_iter().enumerate() {
            for gesture in [false, true] {
                let p = HopParams {
                    speed: 1.3 - round as f32,
                    transient_preserve: 0.6,
                    noise_threshold: 0.02,
                    incoherence: 0.2,
                    fine: 12.0,
                    formant: 3.0,
                    loop_start: 0.2,
                    loop_end: 0.6,
                    loop_mode,
                    velocity_start: 0.5,
                    velocity_smear: -0.5,
                    velocity_bright: 0.5,
                    gesture,
                    gesture_rate: 1.0 / 20_000.0,
                    spread: 0.5,
                    unison: [1, 4, 3][round],
                    detune: 20.0,
                    width: 0.8,
                    morph: [0.0, 0.5, 1.0][round],
                    morph_colour: gesture,
                    velocity_morph: 0.3,
                    morph_shift: 5.0,
                    ..Default::default()
                };
                // The MOD page with every source on every target, but not in the first round.
                let mut mods = Modulation { wheel: 0.5, gesture_rate: 1.0 / 20_000.0, ..Default::default() };
                if round > 0 {
                    mods.amounts = [[0.1; TARGETS]; SOURCES];
                    mods.lfo[0].smooth = 0.5;
                }
                engine.set_modulation(&mods);
                let clock = Clock { sample_rate: sr, beats_per_sample: 1.0 / 24_000.0, beat: gesture.then_some(3.0) };
                engine.set_drone(round == 1, &p);
                for i in 0..20u8 {
                    engine.refresh_tuning();
                    engine.set_pitch_bend(0.1 * i as f32);
                    // More notes than voices, so some get stolen.
                    engine.note_on(60 + i, i % 17, None, 0.7, 1.1, (i % 3 > 0).then_some(0.3), &p);
                    if i % 5 == 4 {
                        engine.choke(60 + i, i % 17, None);
                        engine.seek(0.4);
                    }
                    for s in 0..1_000 {
                        if s % 32 == 0 {
                            engine.modulate(32, &clock, loop_mode);
                        }
                        engine.next_frame(&p, &env);
                    }
                    engine.voice_positions(&mut positions);
                }
                engine.set_master_phase(0.3);
                engine.all_notes_off();
            }
        }
        engine.reset();
        assert_eq!(CALLS.get(), before, "FFT {n}");
        drop(old);
        drop(old_b);
    }
}
