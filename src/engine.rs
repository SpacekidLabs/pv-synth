//! Real-time resynthesis: fractional playheads, phase accumulation, transient re-alignment,
//! phase randomisation, spectral pitch shifting and overlap-add — for a pool of MIDI voices.
//!
//! All buffers are sized for [`MAX_FFT_SIZE`] at construction, and every supported FFT size is
//! planned up front, so nothing reachable from [`Engine::next_frame`], [`Engine::note_on`] or
//! [`Engine::note_off`] allocates, locks or does I/O.

use crate::analysis::{Analysis, ENV_POINTS};
use crate::gesture::{self, PATH_POINTS};
use crate::modulation::{self, Clock, Modulation, Runner, SOURCES};
use crate::stft::{self, Fft, FFT_SIZES, MAX_FFT_SIZE};
use crate::tuning::{self, TuningSource};
use crate::LoopMode;
use realfft::num_complex::Complex32;
use realfft::RealFftPlanner;
use std::f32::consts::{PI, TAU};

pub const OUT_CHANNELS: usize = 2;
pub const MAX_VOICES: usize = 8;
/// Notes Mono remembers to fall back to.
const MONO_STACK: usize = 16;
/// Note number used for the always-on drone voice.
const DRONE_NOTE: u8 = 255;
/// Fade for voices that are cut off (stolen, choked) and for the drone's start.
const FADE_SECONDS: f32 = 0.005;
/// Steepest velocity brightness, in dB per octave around a pivot, and its limit in dB.
const TILT_DB_PER_OCTAVE: f32 = 6.0;
const TILT_PIVOT_HZ: f32 = 1_000.0;
const TILT_MAX_DB: f32 = 24.0;
/// Most the formant correction raises a bin, in dB, so a sample's noise floor stays down.
const FORMANT_MAX_BOOST_DB: f32 = 30.0;
/// Most copies a note plays with Unison (pv-synth#26).
pub const MAX_UNISON: usize = 4;
/// How far each further unison copy reads behind the one before it, in analysis frames (about
/// 3 ms at the default size), so the copies don't start in step.
const UNISON_OFFSET_FRAMES: f64 = 0.3;
/// The MOD page's gain and effect amounts slide this long, so a jump doesn't click.
const MOD_SLIDE_SECONDS: f32 = 0.002;
/// A POSITION that jumps this many frames in one hop starts the new place with its own phases,
/// as a scrub does.
const JUMP_FRAMES: f64 = 8.0;

/// Per-hop control values (read from plugin parameters once per block).
#[derive(Clone, Copy, Debug)]
pub struct HopParams {
    /// Playhead speed in analysis frames per synthesis hop (R_s = R_a, so 1.0 = original tempo).
    pub speed: f32,
    pub freeze: bool,
    /// 0 = never re-align; 1 = re-align on every detected onset.
    pub transient_preserve: f32,
    /// Bins quieter than this fraction of the frame's loudest bin get random phase.
    pub noise_threshold: f32,
    /// 0 = coherent phase vocoder, 1 = fully random phase (PaulStretch-style wash).
    pub incoherence: f32,
    /// Drone pitch in semitones from the sample's own.
    pub drone_pitch: f32,
    /// Cents, for notes and the drone.
    pub fine: f32,
    /// Semitones the spectral envelope moves by. At 0 it stays where the sample has it, however
    /// far the pitch is shifted.
    pub formant: f32,
    /// The part of the sample that plays, 0..1. Swapped ends are fine.
    pub loop_start: f32,
    pub loop_end: f32,
    pub loop_mode: LoopMode,
    /// What velocity does to a new note, each -1..1; see [`by_velocity`].
    pub velocity_start: f32,
    pub velocity_smear: f32,
    pub velocity_bright: f32,
    /// Follow the recorded path (if there is one) instead of running through the region.
    pub gesture: bool,
    /// Passes through the path per sample at Speed 1.
    pub gesture_rate: f64,
    /// How far notes stray from the path, 0..1.
    pub spread: f32,
    /// Copies each new note plays with, 1..=MAX_UNISON (taken when the note starts).
    pub unison: usize,
    /// Cents between the outermost copies and the note, 0..50.
    pub detune: f32,
    /// How far apart the copies are panned, 0..1 (equal power).
    pub width: f32,
    /// 0 = sample A, 1 = sample B (pv-synth#25). Does nothing without a B.
    pub morph: f32,
    /// Morph keeps A's motion and fine structure and only moves its colour (envelope) to B's,
    /// instead of blending both.
    pub morph_colour: bool,
    /// What velocity adds to Morph, -1..1; see [`by_velocity`].
    pub velocity_morph: f32,
    /// Semitones B moves by to sit at A's pitch.
    pub morph_shift: f32,
    /// Semitones on top of everything else, and how many loop lengths ahead of its playhead a
    /// voice reads. Only the MOD page sets these; see [`Modulation::applied`].
    pub pitch: f32,
    pub position_offset: f32,
}

/// The share of an effect a note gets: for a positive amount harder notes get more of it, for a
/// negative one softer notes do.
fn by_velocity(amount: f32, velocity: f32) -> f32 {
    let v = velocity.clamp(0.0, 1.0);
    if amount >= 0.0 { amount * v } else { -amount * (1.0 - v) }
}

impl Default for HopParams {
    fn default() -> Self {
        Self {
            speed: 1.0,
            freeze: false,
            transient_preserve: 0.0,
            noise_threshold: 0.0,
            incoherence: 0.0,
            drone_pitch: 0.0,
            fine: 0.0,
            formant: 0.0,
            loop_start: 0.0,
            loop_end: 1.0,
            loop_mode: LoopMode::Loop,
            velocity_start: 0.0,
            velocity_smear: 0.0,
            velocity_bright: 0.0,
            gesture: false,
            gesture_rate: 0.0,
            spread: 0.0,
            unison: 1,
            detune: 0.0,
            width: 0.0,
            morph: 0.0,
            morph_colour: false,
            velocity_morph: 0.0,
            morph_shift: 0.0,
            pitch: 0.0,
            position_offset: 0.0,
        }
    }
}

impl HopParams {
    /// The loop region in frames, at least one frame long.
    fn region(&self, len: f64) -> (f64, f64) {
        let at = |t: f32| t.clamp(0.0, 1.0) as f64 * len;
        let lo = at(self.loop_start.min(self.loop_end)).min(len - 1.0);
        let hi = at(self.loop_start.max(self.loop_end)).max(lo + 1.0);
        (lo, hi)
    }
}

/// What playheads move along.
struct Track<'a> {
    /// Frames in the sample.
    len: f64,
    /// Samples per hop.
    hop: f64,
    path: Option<&'a [f32; PATH_POINTS]>,
}

/// How one note strays from the recorded path: all zero for none.
#[derive(Clone, Copy, Default)]
struct Stray {
    /// 0..1: part of a pass.
    phase: f32,
    /// -1..1: half an octave slower or faster.
    speed: f32,
    /// 0..1: how much of the range is lost, and around which place.
    range: f32,
    centre: f32,
}

impl Stray {
    const SPEED_OCTAVES: f32 = 0.5;
    const RANGE: f32 = 0.6;

    /// Different for every note, the same in every render.
    fn of_note(age: u64) -> Self {
        let random = |n: u64| {
            // splitmix64 -> [0, 1)
            let mut x = age.wrapping_mul(4).wrapping_add(n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
        };
        Self {
            phase: random(0),
            speed: random(1) * 2.0 - 1.0,
            range: random(2),
            centre: random(3),
        }
    }
}

/// A playhead in frames.
#[derive(Clone, Copy, Default)]
struct Head {
    pos: f64,
    /// Ping-pong: on the way back.
    reversed: bool,
    /// One-shot: not moved since it was placed.
    fresh: bool,
    /// One-shot: reached the end.
    done: bool,
    /// Passes through the recorded path so far (wrapped at 1, or 2 for ping-pong).
    phase: f64,
    stray: Stray,
    /// How far `stray.speed` would have moved this head by now, at full Spread.
    drift: f64,
}

impl Head {
    fn at(pos: f64) -> Self {
        Self { pos, fresh: true, ..Self::default() }
    }

    /// Scrub.
    fn place(&mut self, pos: f64) {
        *self = Self {
            pos,
            fresh: true,
            reversed: false,
            done: false,
            ..*self
        };
    }

    /// Keep inside the region. A one-shot placed where it would end at once (Position 0 at
    /// negative speed) starts from the other end instead.
    fn settle(&mut self, p: &HopParams, track: &Track) {
        let (lo, hi) = p.region(track.len);
        let restart = self.fresh && p.loop_mode == LoopMode::OneShot && !p.freeze;
        if let Some(path) = track.path {
            if restart && p.speed > 0.0 && self.phase >= 1.0 {
                self.phase = 0.0;
                self.drift = 0.0;
            } else if restart && p.speed < 0.0 && self.phase <= 0.0 {
                self.phase = 1.0;
                self.drift = 0.0;
            }
            let on_path = match (p.loop_mode, self.strayed_phase(p)) {
                (LoopMode::Loop, x) => x.rem_euclid(1.0),
                (LoopMode::PingPong, x) => 1.0 - (x.rem_euclid(2.0) - 1.0).abs(),
                (LoopMode::OneShot, x) => x,
            };
            let x = gesture::at(path, on_path);
            let keep = 1.0 - (p.spread * self.stray.range * Stray::RANGE) as f64;
            let centre = self.stray.centre as f64;
            self.pos = lo + (hi - lo) * (centre + (x - centre) * keep).clamp(0.0, 1.0);
            return;
        }
        self.pos = self.pos.clamp(lo, hi);
        if restart {
            if p.speed > 0.0 && self.pos >= hi {
                self.pos = lo;
            } else if p.speed < 0.0 && self.pos <= lo {
                self.pos = hi;
            }
        }
    }

    fn strayed_phase(&self, p: &HopParams) -> f64 {
        let ahead = match p.loop_mode {
            // Skips at most half of the only pass, in the direction it's played.
            LoopMode::OneShot => self.stray.phase * 0.5 * p.speed.signum(),
            _ => self.stray.phase,
        };
        self.phase + p.spread as f64 * (ahead as f64 + self.drift)
    }

    /// Move on by one hop.
    fn advance(&mut self, p: &HopParams, track: &Track) {
        self.settle(p, track);
        let (lo, hi) = p.region(track.len);
        let pos = self.pos;
        let speed = p.speed as f64;
        if p.loop_mode != LoopMode::PingPong {
            self.reversed = false;
        }
        if p.loop_mode != LoopMode::OneShot {
            self.done = false;
        }
        if p.freeze || self.done {
            return;
        }
        if track.path.is_some() {
            let step = speed * p.gesture_rate * track.hop;
            self.phase += step;
            self.drift += step * (2f64.powf((self.stray.speed * Stray::SPEED_OCTAVES) as f64) - 1.0);
            match p.loop_mode {
                LoopMode::Loop => self.phase = self.phase.rem_euclid(1.0),
                LoopMode::PingPong => self.phase = self.phase.rem_euclid(2.0),
                LoopMode::OneShot => {
                    let x = self.strayed_phase(p);
                    self.done = (speed > 0.0 && x >= 1.0) || (speed < 0.0 && x <= 0.0);
                }
            }
            self.fresh = false;
            self.settle(p, track);
            return;
        }
        match p.loop_mode {
            LoopMode::Loop => self.pos = lo + (pos - lo + speed).rem_euclid(hi - lo),
            LoopMode::PingPong => {
                let span = hi - lo;
                let to = pos - lo + if self.reversed { -speed } else { speed };
                // Unfold the bounces: odd spans run backwards.
                let spans = (to / span).floor();
                let within = to - spans * span;
                let odd = spans.rem_euclid(2.0) == 1.0;
                self.pos = lo + if odd { span - within } else { within };
                self.reversed ^= odd;
            }
            LoopMode::OneShot => {
                let to = pos + speed;
                self.done = (speed > 0.0 && to >= hi) || (speed < 0.0 && to <= lo);
                self.pos = to.clamp(lo, hi);
            }
        }
        self.fresh = false;
    }
}

/// Linear attack / release, expressed as per-sample increments.
#[derive(Clone, Copy, Debug)]
pub struct EnvParams {
    pub attack_step: f32,
    pub release_step: f32,
}

impl EnvParams {
    pub fn from_ms(attack_ms: f32, release_ms: f32, sample_rate: f32) -> Self {
        Self {
            attack_step: 1.0 / (attack_ms.max(0.1) * 0.001 * sample_rate),
            release_step: 1.0 / (release_ms.max(0.1) * 0.001 * sample_rate),
        }
    }
    /// Gate fully open immediately and never fade (used by tests).
    pub const INSTANT: Self = Self {
        attack_step: 1.0,
        release_step: 1.0,
    };
}

struct SizeTables {
    fft: Fft,
    /// Periodic Hann window pre-multiplied by OLA compensation × 1/N.
    window_scaled: Vec<f32>,
    /// Empty-bin centre-frequency phase advance per hop: `TAU * t * hop / n`.
    bin_adv: Vec<f32>,
}

/// One sounding instance of the resynthesiser: its own playhead, phases and OLA buffers.
struct Voice {
    active: bool,
    releasing: bool,
    note: u8,
    channel: u8,
    voice_id: Option<i32>,
    /// Higher = newer; used for voice stealing.
    age: u64,
    velocity: f32,
    env: f32,
    /// Pitch ratio from the note (pitch bend is applied on top, live).
    ratio: f32,
    /// Further ratio from the MTS-ESP master, kept up to date while the voice sounds.
    tune: f32,
    /// The pitch (ratio × tune) the voice plays now; glides toward ratio × tune.
    pitch: f32,
    /// Incoherence added by velocity.
    smear: f32,
    /// Morph added by velocity.
    morph: f32,
    /// Gain per bin, if velocity tilts this note's spectrum.
    tilt: Vec<f32>,
    tilted: bool,
    /// Follow the engine's free-running master playhead instead of owning one.
    follow_master: bool,
    head: Head,
    /// The playhead has stopped: hops left to play what's still in the overlap-add.
    ending: Option<usize>,
    /// The MOD page's sources for this note, and what they do to its gain (gliding).
    sources: Runner,
    mod_gain: f32,
    mod_gain_to: f32,
    /// What POSITION moved the reading place by at the last hop, in frames, and that place.
    moved_by: f64,
    reads: f64,
    /// Its last Width, for fading its copies out when it's cut.
    width: f32,
    last_frame: usize,
    pending_vertical_reset: bool,

    /// Unison copies this note plays with (1 = just the note).
    copies: usize,
    /// Per unison copy, per channel.
    running_phase: [[Vec<f32>; OUT_CHANNELS]; MAX_UNISON],
    accum: [[Vec<f32>; OUT_CHANNELS]; MAX_UNISON],
    out: [Vec<f32>; OUT_CHANNELS],
    out_pos: usize,
}

impl Voice {
    fn new() -> Self {
        let bins = stft::num_bins(MAX_FFT_SIZE);
        Self {
            active: false,
            releasing: false,
            note: 0,
            channel: 0,
            voice_id: None,
            age: 0,
            velocity: 1.0,
            env: 0.0,
            ratio: 1.0,
            tune: 1.0,
            pitch: 1.0,
            smear: 0.0,
            morph: 0.0,
            tilt: vec![1.0; bins],
            tilted: false,
            follow_master: false,
            head: Head::default(),
            ending: None,
            sources: Runner::default(),
            mod_gain: 1.0,
            mod_gain_to: 1.0,
            moved_by: 0.0,
            reads: 0.0,
            width: 0.0,
            last_frame: 0,
            pending_vertical_reset: true,
            copies: 1,
            running_phase: std::array::from_fn(|_| std::array::from_fn(|_| vec![0.0; bins])),
            accum: std::array::from_fn(|_| std::array::from_fn(|_| vec![0.0; MAX_FFT_SIZE])),
            out: std::array::from_fn(|_| vec![0.0; stft::hop_size(MAX_FFT_SIZE)]),
            out_pos: usize::MAX,
        }
    }

    fn clear_dsp(&mut self) {
        for c in 0..OUT_CHANNELS {
            for u in 0..MAX_UNISON {
                self.running_phase[u][c].fill(0.0);
                self.accum[u][c].fill(0.0);
            }
            self.out[c].fill(0.0);
        }
        self.out_pos = usize::MAX;
        self.pending_vertical_reset = true;
    }
}

impl Voice {
    /// Where copy `u` sits in the unison spread, -1..1 (0 for a single copy).
    fn spot(&self, u: usize) -> f32 {
        if self.copies <= 1 { 0.0 } else { 2.0 * u as f32 / (self.copies - 1) as f32 - 1.0 }
    }

    /// Copy `u`'s gain into output channel `c`: equal-power pan by `width`, times the level
    /// that keeps the copies' sum as loud as one note.
    fn copy_gain(&self, u: usize, c: usize, width: f32) -> f32 {
        let angle = std::f32::consts::FRAC_PI_4 * (1.0 + width.clamp(0.0, 1.0) * self.spot(u));
        let pan = std::f32::consts::SQRT_2 * if c == 0 { angle.cos() } else { angle.sin() };
        pan / (self.copies as f32).sqrt()
    }
}

/// Scratch shared by all voices (only one voice synthesises at a time).
struct Scratch {
    mag: Vec<f32>,
    adv: Vec<f32>,
    src_phase: Vec<f32>,
    map_mag: Vec<f32>,
    map_adv: Vec<f32>,
    map_best: Vec<f32>,
    map_src: Vec<u32>,
    /// Log envelope at the source bins, and where each target bin should end up.
    env_src: Vec<f32>,
    env_dst: Vec<f32>,
    /// This frame's log envelope (ENV_POINTS), and sample B's.
    env_cur: Vec<f32>,
    env_b: Vec<f32>,
    /// While blending: B is the stronger side at this source bin.
    from_b: Vec<bool>,
    rand_noise: Vec<f32>,
    rand_incoh: Vec<f32>,
    spectrum: Vec<Complex32>,
    frame: Vec<f32>,
    rng: u32,
}

impl Scratch {
    #[inline]
    fn rand_bipolar(&mut self) -> f32 {
        // xorshift32 -> [-1, 1)
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x >> 8) as f32 * (2.0 / (1u32 << 24) as f32) - 1.0
    }
}

pub struct Engine {
    analysis: Option<Box<Analysis>>,
    /// Sample B, to morph into (same FFT size and rate as A, or it's left out).
    analysis_b: Option<Box<Analysis>>,
    tables: Vec<SizeTables>,
    size_idx: usize,
    scratch: Scratch,
    voices: Vec<Voice>,
    next_age: u64,
    /// Free-running transport playhead (fractional frame). Drives the drone and non-retriggered
    /// voices; always advances by `speed` per hop unless frozen.
    master: Head,
    /// The recorded scrub, once there is one.
    path: Box<[f32; PATH_POINTS]>,
    has_path: bool,
    master_counter: usize,
    drone_on: bool,
    /// Where notes get their tuning; equal temperament without a connected master.
    tuning: Option<Box<dyn TuningSource>>,
    /// The note the drone sounds at (Root and Pitch), for the master to tune; fractional.
    drone_key: f32,
    /// Pitch-bend ratio applied to every voice.
    bend_ratio: f32,
    /// Mono: one note voice; a new note while one is held moves that voice (legato).
    mono: bool,
    /// Glide time in seconds (0 = jump).
    glide: f32,
    /// The pitch of the note played last, where the next one glides from.
    last_pitch: Option<f32>,
    /// Held notes in Mono, oldest first: (note, channel, voice id, ratio, tune).
    held: [(u8, u8, Option<i32>, f32, f32); MONO_STACK],
    held_len: usize,
    /// Fading remains of voices that were cut off, as a ring read at `tail_pos`.
    tails: [Vec<f32>; OUT_CHANNELS],
    tail_pos: usize,
    /// Samples left until `tails` is silent.
    tail_left: usize,
    /// The MOD page, the set of sources that notes share, and the newest note's sources (it moves
    /// the effects, and is the one the editor shows).
    modulation: Modulation,
    modulating: bool,
    shared: Runner,
    newest: Runner,
    /// What the effects are moved by, gliding.
    fx_by: [f32; 2],
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// Allocates everything. Call off the audio thread.
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::new();
        let tables = FFT_SIZES
            .iter()
            .map(|&n| {
                let window = stft::hann(n);
                let hop = stft::hop_size(n);
                let out_gain = stft::ola_compensation(&window, hop) / n as f32;
                let window_scaled = window.into_iter().map(|w| w * out_gain).collect();
                let bins = stft::num_bins(n);
                let step = TAU * hop as f32 / n as f32;
                let bin_adv = (0..bins).map(|t| t as f32 * step).collect();
                SizeTables {
                    fft: Fft::new(&mut planner, n),
                    window_scaled,
                    bin_adv,
                }
            })
            .collect();
        let bins = stft::num_bins(MAX_FFT_SIZE);
        Self {
            analysis: None,
            analysis_b: None,
            tables,
            size_idx: 0,
            scratch: Scratch {
                mag: vec![0.0; bins],
                adv: vec![0.0; bins],
                src_phase: vec![0.0; bins],
                map_mag: vec![0.0; bins],
                map_adv: vec![0.0; bins],
                map_best: vec![0.0; bins],
                map_src: vec![0; bins],
                env_src: vec![0.0; bins],
                env_dst: vec![0.0; bins],
                env_cur: vec![0.0; ENV_POINTS],
                env_b: vec![0.0; ENV_POINTS],
                from_b: vec![false; bins],
                rand_noise: vec![0.0; bins],
                rand_incoh: vec![0.0; bins],
                spectrum: vec![Complex32::default(); bins],
                frame: vec![0.0; MAX_FFT_SIZE],
                rng: 0x9E37_79B9,
            },
            voices: (0..MAX_VOICES).map(|_| Voice::new()).collect(),
            next_age: 1,
            master: Head::at(0.0),
            path: Box::new([0.0; PATH_POINTS]),
            has_path: false,
            master_counter: 0,
            drone_on: false,
            tuning: None,
            drone_key: 60.0,
            bend_ratio: 1.0,
            mono: false,
            glide: 0.0,
            last_pitch: None,
            held: [(0, 0, None, 1.0, 1.0); MONO_STACK],
            held_len: 0,
            tails: std::array::from_fn(|_| vec![0.0; MAX_FFT_SIZE]),
            tail_pos: 0,
            tail_left: 0,
            modulation: Modulation::default(),
            modulating: false,
            shared: Runner::default(),
            newest: Runner::default(),
            fx_by: [0.0; 2],
        }
    }

    /// Swap in a new analysis. Returns the previous one so the caller can ship it off the audio
    /// thread for deallocation. Does not allocate.
    /// Take the sample away (Init): every voice stops. Returns the old one to free elsewhere.
    pub fn clear_analysis(&mut self) -> Option<Box<Analysis>> {
        for v in &mut self.voices {
            v.active = false;
        }
        self.tail_left = 0;
        self.held_len = 0;
        self.analysis.take()
    }

    pub fn set_analysis(&mut self, analysis: Box<Analysis>) -> Option<Box<Analysis>> {
        self.size_idx = FFT_SIZES
            .iter()
            .position(|&n| n == analysis.fft_size)
            .unwrap_or(0);
        let old = self.analysis.replace(analysis);
        self.reset();
        old
    }

    /// Set or clear sample B. Returns the old one, to be freed off the audio thread.
    pub fn set_analysis_b(&mut self, analysis: Option<Box<Analysis>>) -> Option<Box<Analysis>> {
        std::mem::replace(&mut self.analysis_b, analysis)
    }

    pub fn has_sample(&self) -> bool {
        self.analysis.is_some()
    }

    fn hop(&self) -> usize {
        stft::hop_size(FFT_SIZES[self.size_idx])
    }

    fn loop_len(&self) -> f64 {
        self.analysis
            .as_ref()
            .map_or(1.0, |a| (a.num_frames.saturating_sub(1)).max(1) as f64)
    }

    /// Clear all synthesis state. Note voices are stopped; the drone (if on) keeps going.
    pub fn reset(&mut self) {
        let max = self.loop_len();
        self.master.pos = self.master.pos.clamp(0.0, max);
        self.master_counter = 0;
        for tail in &mut self.tails {
            tail.fill(0.0);
        }
        self.tail_left = 0;
        for v in &mut self.voices {
            v.clear_dsp();
            v.head.pos = v.head.pos.clamp(0.0, max);
            v.last_frame = v.head.pos as usize;
            if v.note != DRONE_NOTE {
                v.active = false;
            }
        }
    }

    /// Master playhead as a fraction 0..1 of the sample. With POSITION moved by the MOD page:
    /// where the newest voice on it reads.
    pub fn position(&self) -> f32 {
        let moved = self
            .voices
            .iter()
            .filter(|v| v.active && v.follow_master && v.moved_by != 0.0)
            .max_by_key(|v| v.age);
        (moved.map_or(self.master.pos, |v| v.reads) / self.loop_len()) as f32
    }

    /// The MOD page's settings, once per block, before its notes.
    pub fn set_modulation(&mut self, m: &Modulation) {
        self.modulation = *m;
        self.modulating = m.active();
    }

    /// The mod wheel moved within the block.
    pub fn set_wheel(&mut self, value: f32) {
        self.modulation.wheel = value;
    }

    /// Move the MOD page's sources on by `samples`. Call before the samples are made.
    pub fn modulate(&mut self, samples: usize, clock: &Clock, mode: LoopMode) {
        let m = &self.modulation;
        let path = self.has_path.then_some(&*self.path);
        self.shared.follow_song(m, clock);
        self.shared.advance(m, samples, clock, true);
        let all = self.shared;
        for v in self.voices.iter_mut().filter(|v| v.active) {
            v.sources.advance(m, samples, clock, !v.releasing);
            let velocity = if v.note == DRONE_NOTE { 0.0 } else { v.velocity };
            v.sources.read(m, &all, velocity, path, mode);
            v.mod_gain_to = m.gain(&v.sources.now);
        }
        // Once the last note is over, what it left the effects at stays for their tails.
        if let Some(v) = self.voices.iter().filter(|v| v.active).max_by_key(|v| v.age) {
            self.newest = v.sources;
        }
        let slide = 1.0 - (-(samples as f32) / (MOD_SLIDE_SECONDS * clock.sample_rate)).exp();
        for (now, t) in self.fx_by.iter_mut().zip([modulation::target::DRIVE, modulation::target::DELAY]) {
            let to = m.sum(&self.newest.now, t);
            *now += (to - *now) * slide;
            if (to - *now).abs() < 1e-5 {
                *now = to;
            }
        }
    }

    /// What the MOD page moves DIODE's drive and DELAY's mix by.
    pub fn fx_by(&self) -> [f32; 2] {
        self.fx_by
    }

    /// The newest note's sources and the shared ones, for the editor.
    pub fn sources(&self) -> (&Runner, &Runner) {
        (&self.newest, &self.shared)
    }

    /// The settings as one set of sources moves them.
    fn moved(&self, now: &[f32; SOURCES], p: &HopParams) -> HopParams {
        if self.modulating { self.modulation.applied(now, p) } else { *p }
    }

    /// Fill `out` with each voice's playhead (0..1), or a negative value for idle voices.
    pub fn voice_positions(&self, out: &mut [f32; MAX_VOICES]) {
        let len = self.loop_len();
        for (o, v) in out.iter_mut().zip(&self.voices) {
            *o = if v.active && v.note != DRONE_NOTE && !v.follow_master {
                (if v.moved_by == 0.0 { v.head.pos } else { v.reads } / len) as f32
            } else {
                -1.0
            };
        }
    }

    /// Jump the master playhead and every retriggered voice (scrubbing). Large jumps re-align
    /// phases vertically so the new position starts crisp.
    pub fn seek(&mut self, normalized: f32) {
        let target = normalized.clamp(0.0, 1.0) as f64 * self.loop_len();
        self.master.place(target);
        for v in &mut self.voices {
            if (target - v.head.pos).abs() > 2.0 {
                v.pending_vertical_reset = true;
            }
            v.head.place(target);
            v.last_frame = target as usize;
        }
    }

    /// The path notes follow while `gesture` is on. Doesn't allocate.
    pub fn set_path(&mut self, points: &[f32; PATH_POINTS]) {
        self.path.copy_from_slice(points);
        self.has_path = true;
    }

    /// Put the master playhead at a place on the path, in passes since the start.
    pub fn set_master_phase(&mut self, phase: f64) {
        self.master.phase = phase;
        self.master.fresh = true;
        self.master.done = false;
    }

    /// Call off the audio thread.
    pub fn set_tuning(&mut self, source: Box<dyn TuningSource>) {
        self.tuning = Some(source);
    }

    pub fn has_tuning(&self) -> bool {
        self.tuning.is_some()
    }

    /// Call once per block, before its notes: sounding notes, release tails included, follow the
    /// master. Returns whether there is one.
    pub fn refresh_tuning(&mut self) -> bool {
        let connected = self.tuning.as_mut().is_some_and(|t| t.connected());
        let drone = self.drone_tuning();
        for v in self.voices.iter_mut().filter(|v| v.active) {
            if v.note == DRONE_NOTE {
                v.tune = drone;
                continue;
            }
            v.tune = match &mut self.tuning {
                Some(t) if connected => {
                    tuning::retuning(t.frequency(v.note, mts_channel(v.channel)), v.note)
                }
                _ => 1.0,
            };
        }
        connected
    }

    /// The note the drone plays the sample at. Call before `set_drone` and `refresh_tuning`.
    pub fn set_drone_key(&mut self, key: f32) {
        self.drone_key = key;
    }

    /// The drone in the master's tuning: as the note it's on, and between two notes, between
    /// theirs, so that turning Pitch never jumps.
    fn drone_tuning(&mut self) -> f32 {
        let below = self.drone_key.clamp(0.0, 126.0).floor();
        let part = (self.drone_key - below).clamp(0.0, 1.0);
        let Some(master) = self.tuning.as_mut() else { return 1.0 };
        if !master.connected() {
            return 1.0;
        }
        let mut of = |note: u8| tuning::retuning(master.frequency(note, tuning::NO_CHANNEL), note);
        let (a, b) = (of(below as u8), of(below as u8 + 1));
        a * (b / a).powf(part)
    }

    /// Poly or Mono, and the glide time in seconds.
    pub fn set_voice_mode(&mut self, mono: bool, glide_secs: f32) {
        if mono != self.mono {
            self.held_len = 0;
        }
        self.mono = mono;
        self.glide = glide_secs.max(0.0);
    }

    pub fn set_pitch_bend(&mut self, semitones: f32) {
        self.bend_ratio = 2f32.powf(semitones / 12.0);
    }

    /// Turn the always-on drone voice (follows the master playhead) on or off.
    pub fn set_drone(&mut self, on: bool, p: &HopParams) {
        let idx = self
            .voices
            .iter()
            .position(|v| v.active && v.note == DRONE_NOTE);
        let switched_on = on && !self.drone_on;
        self.drone_on = on;
        match (on, idx) {
            // A one-shot drone stays silent after its end until it's scrubbed or switched on again.
            (true, None) if self.master.done && p.loop_mode == LoopMode::OneShot && !switched_on => {}
            (true, None) => {
                let tune = self.drone_tuning();
                self.start_voice(DRONE_NOTE, 0, None, 1.0, 1.0, tune, None, p);
            }
            (false, Some(i)) => self.voices[i].releasing = true,
            // Re-open a drone that was fading out.
            (true, Some(i)) => self.voices[i].releasing = false,
            (false, None) => {}
        }
    }

    /// Start a voice. `start` = Some(position 0..1) gives the voice its own playhead starting
    /// there (retrigger); None makes it follow the free-running master playhead.
    /// Notes the MTS-ESP master doesn't map are ignored.
    #[allow(clippy::too_many_arguments)]
    pub fn note_on(
        &mut self,
        note: u8,
        channel: u8,
        voice_id: Option<i32>,
        velocity: f32,
        ratio: f32,
        start: Option<f32>,
        p: &HopParams,
    ) {
        if self.analysis.is_none() || note > 127 {
            return;
        }
        let mut tune = 1.0;
        if let Some(t) = &mut self.tuning {
            let mts = mts_channel(channel);
            if t.connected() {
                if t.should_filter(note, mts) {
                    return;
                }
                tune = tuning::retuning(t.frequency(note, mts), note);
            }
        }
        if self.mono {
            // Remember it (moved to the top if it was held already).
            self.forget(note, channel);
            if self.held_len == MONO_STACK {
                self.held.copy_within(1.., 0);
                self.held_len -= 1;
            }
            self.held[self.held_len] = (note, channel, voice_id, ratio, tune);
            self.held_len += 1;
            // Legato: a held note's voice moves to the new note.
            if let Some(i) = self.mono_voice() {
                self.retune(i, note, channel, voice_id, ratio, tune);
                return;
            }
            for v in &mut self.voices {
                if v.active && v.note != DRONE_NOTE {
                    v.releasing = true;
                }
            }
        }
        self.start_voice(note, channel, voice_id, velocity, ratio, tune, start, p);
    }

    /// The sounding, held note voice in Mono.
    fn mono_voice(&self) -> Option<usize> {
        self.voices.iter().position(|v| v.active && !v.releasing && v.note != DRONE_NOTE)
    }

    fn forget(&mut self, note: u8, channel: u8) {
        let mut kept = 0;
        for i in 0..self.held_len {
            let h = self.held[i];
            if !(h.0 == note && h.1 == channel) {
                self.held[kept] = h;
                kept += 1;
            }
        }
        self.held_len = kept;
    }

    /// Move a voice to another note without starting it again; it glides there.
    fn retune(&mut self, vi: usize, note: u8, channel: u8, voice_id: Option<i32>, ratio: f32, tune: f32) {
        let v = &mut self.voices[vi];
        v.note = note;
        v.channel = channel;
        v.voice_id = voice_id;
        v.ratio = ratio;
        v.tune = tune;
        if self.glide <= 0.0 {
            v.pitch = ratio * tune;
        }
        self.last_pitch = Some(ratio * tune);
    }

    pub fn note_off(&mut self, note: u8, channel: u8, voice_id: Option<i32>) {
        if self.mono {
            self.forget(note, channel);
            if let Some(i) = self.mono_voice() {
                if matches(&self.voices[i], note, channel, voice_id) {
                    if self.held_len > 0 {
                        // Back to the last note still held.
                        let (n, c, id, ratio, tune) = self.held[self.held_len - 1];
                        self.retune(i, n, c, id, ratio, tune);
                    } else {
                        self.voices[i].releasing = true;
                    }
                }
            }
            return;
        }
        for v in &mut self.voices {
            if v.active && !v.releasing && v.note != DRONE_NOTE && matches(v, note, channel, voice_id) {
                v.releasing = true;
            }
        }
    }

    pub fn choke(&mut self, note: u8, channel: u8, voice_id: Option<i32>) {
        self.forget(note, channel);
        for i in 0..MAX_VOICES {
            let v = &self.voices[i];
            if v.active && v.note != DRONE_NOTE && matches(v, note, channel, voice_id) {
                self.cut(i);
            }
        }
    }

    /// Stop a voice at once, leaving a short fade of what it would have played next.
    fn cut(&mut self, vi: usize) {
        let hop = self.hop();
        let Some(a) = self.analysis.as_deref() else {
            return;
        };
        let v = &mut self.voices[vi];
        if v.active && v.out_pos <= hop {
            // Without another hop the overlap-add still holds most of a window: plenty for the fade.
            let len = self.tails[0].len();
            let fade = ((FADE_SECONDS * a.sample_rate) as usize).clamp(1, len);
            let gain = v.env * v.velocity * v.mod_gain;
            for (c, tail) in self.tails.iter_mut().enumerate() {
                let src = c.min(a.num_channels - 1);
                if v.copies == 1 {
                    let rest = v.out[src][v.out_pos..hop].iter().chain(&v.accum[0][src]);
                    for (j, &x) in rest.take(fade).enumerate() {
                        tail[(self.tail_pos + j) % len] += x * gain * (1.0 - j as f32 / fade as f32);
                    }
                    continue;
                }
                // Copies are mixed into `out`, not yet in their overlap-adds.
                let mixed = (0..MAX_FFT_SIZE).map(|j| {
                    (0..v.copies).map(|u| v.accum[u][src][j] * v.copy_gain(u, c, v.width)).sum::<f32>()
                });
                let rest = v.out[c][v.out_pos..hop].iter().copied().chain(mixed);
                for (j, x) in rest.take(fade).enumerate() {
                    tail[(self.tail_pos + j) % len] += x * gain * (1.0 - j as f32 / fade as f32);
                }
            }
            self.tail_left = self.tail_left.max(fade);
        }
        v.active = false;
    }

    /// Release every note voice started on `channel`.
    pub fn release_channel(&mut self, channel: u8) {
        let mut kept = 0;
        for i in 0..self.held_len {
            if self.held[i].1 != channel {
                self.held[kept] = self.held[i];
                kept += 1;
            }
        }
        self.held_len = kept;
        for v in &mut self.voices {
            if v.active && v.note != DRONE_NOTE && v.channel == channel {
                v.releasing = true;
            }
        }
    }

    pub fn all_notes_off(&mut self) {
        self.held_len = 0;
        for v in &mut self.voices {
            if v.note != DRONE_NOTE {
                v.releasing = true;
            }
        }
    }

    /// Bitmask of notes currently held (bit n = MIDI note n), for the on-screen keyboard.
    pub fn held_notes(&self) -> u128 {
        self.voices
            .iter()
            .filter(|v| v.active && !v.releasing && v.note < 128)
            .fold(0u128, |mask, v| mask | (1u128 << v.note))
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active).count()
    }

    #[allow(clippy::too_many_arguments)]
    fn start_voice(
        &mut self,
        note: u8,
        channel: u8,
        voice_id: Option<i32>,
        velocity: f32,
        ratio: f32,
        tune: f32,
        start: Option<f32>,
        p: &HopParams,
    ) {
        // Free voice, else steal the quietest releasing one, else the oldest (never the drone).
        let idx = self
            .voices
            .iter()
            .position(|v| !v.active)
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.releasing && v.note != DRONE_NOTE)
                    .min_by(|a, b| a.1.env.total_cmp(&b.1.env))
                    .map(|(i, _)| i)
            })
            .or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.note != DRONE_NOTE)
                    .min_by_key(|(_, v)| v.age)
                    .map(|(i, _)| i)
            });
        let Some(idx) = idx else { return };
        self.cut(idx);

        let loop_len = self.loop_len();
        let age = self.next_age;
        self.next_age += 1;
        if start.is_none() && self.master.done {
            // Play a finished one-shot again.
            self.master = Head::at(if p.speed < 0.0 { 0.0 } else { loop_len });
        }
        let track = Track {
            len: loop_len,
            hop: self.hop() as f64,
            path: (p.gesture && self.has_path).then_some(&*self.path),
        };
        self.master.settle(p, &track);
        let master = self.master;
        let Some((bins, bin_hz, hop_secs)) =
            self.analysis.as_ref().map(|a| (a.num_bins, a.sample_rate / a.fft_size as f32, a.hop as f32 / a.sample_rate))
        else {
            return;
        };
        let v = &mut self.voices[idx];
        v.clear_dsp();
        v.active = true;
        v.releasing = false;
        v.note = note;
        v.channel = channel;
        v.voice_id = voice_id;
        v.age = age;
        v.velocity = velocity;
        v.env = 0.0;
        v.ratio = ratio;
        v.tune = tune;
        let from = if note == DRONE_NOTE || self.glide <= 0.0 { None } else { self.last_pitch };
        v.pitch = from.unwrap_or(ratio * tune);
        let start_pitch = v.pitch;
        if note != DRONE_NOTE {
            self.last_pitch = Some(ratio * tune);
        }
        // The drone has no velocity.
        let vel = |amount: f32| if note == DRONE_NOTE { 0.0 } else { by_velocity(amount, velocity) };
        v.smear = vel(p.velocity_smear);
        v.morph = if note == DRONE_NOTE { 0.0 } else { by_velocity(p.velocity_morph, velocity) };
        // Brightness pivots around the middle velocity, so it needs no offset.
        let tilt = if note == DRONE_NOTE { 0.0 } else { p.velocity_bright * (2.0 * velocity - 1.0) };
        v.tilted = tilt != 0.0;
        if v.tilted {
            for (k, gain) in v.tilt[..bins].iter_mut().enumerate() {
                let octaves = (k.max(1) as f32 * bin_hz / TILT_PIVOT_HZ).log2();
                let db = (tilt * TILT_DB_PER_OCTAVE * octaves).clamp(-TILT_MAX_DB, TILT_MAX_DB);
                *gain = 10f32.powf(db / 20.0);
            }
        }
        v.follow_master = start.is_none();
        v.head = match start {
            Some(s) => {
                let mut head = Head::at(s.clamp(0.0, 1.0) as f64 * loop_len);
                let later = vel(p.velocity_start);
                head.stray = Stray::of_note(age);
                head.phase = later as f64;
                if later > 0.0 {
                    let (lo, hi) = p.region(loop_len);
                    let pos = head.pos.clamp(lo, hi);
                    head.pos = pos + later as f64 * (hi - pos);
                }
                head.settle(p, &track);
                head
            }
            None => master,
        };
        v.ending = None;
        v.moved_by = 0.0;
        v.reads = v.head.pos;
        v.width = p.width;
        // The MOD page's sources start with the note.
        let path = self.has_path.then_some(&*self.path);
        v.sources = Runner::new(age, 0.5 * hop_secs);
        let source_velocity = if note == DRONE_NOTE { 0.0 } else { velocity };
        v.sources.read(&self.modulation, &self.shared, source_velocity, path, p.loop_mode);
        v.mod_gain = self.modulation.gain(&v.sources.now);
        v.mod_gain_to = v.mod_gain;
        v.last_frame = v.head.pos as usize;
        v.copies = p.unison.clamp(1, MAX_UNISON);
        // Each further copy starts from its own random phases.
        for u in 1..v.copies {
            for k in 0..bins {
                let phase = self.scratch.rand_bipolar() * PI;
                for c in 0..OUT_CHANNELS {
                    v.running_phase[u][c][k] = phase;
                }
            }
        }

        // Prime the overlap-add so the note speaks at full level right away instead of after a
        // whole window: synthesise OVERLAP-1 hops in place and throw their output away.
        let mut held = self.moved(&self.voices[idx].sources.now, p);
        held.freeze = true;
        for _ in 0..stft::OVERLAP - 1 {
            self.synthesize_voice(idx, &held);
        }
        let v = &mut self.voices[idx];
        v.out_pos = usize::MAX;
        // Priming must not use up the glide.
        v.pitch = start_pitch;
    }

    /// Produce one output sample per channel (sum of all voices).
    #[inline]
    pub fn next_frame(&mut self, p: &HopParams, env: &EnvParams) -> [f32; OUT_CHANNELS] {
        let mut out = [0.0f32; OUT_CHANNELS];
        let Some(sample_rate) = self.analysis.as_ref().map(|a| a.sample_rate) else {
            return out;
        };
        let hop = self.hop();

        // Master transport.
        self.master_counter += 1;
        if self.master_counter >= hop {
            self.master_counter = 0;
            let len = self.loop_len();
            let track = Track {
                len,
                hop: hop as f64,
                path: (p.gesture && self.has_path).then_some(&*self.path),
            };
            // The newest voice on it says how fast it goes.
            let leader = self
                .voices
                .iter()
                .filter(|v| self.modulating && v.active && v.follow_master)
                .max_by_key(|v| v.age);
            match leader {
                Some(v) => {
                    let moved = self.modulation.applied(&v.sources.now, p);
                    self.master.advance(&moved, &track);
                }
                None => self.master.advance(p, &track),
            }
        }

        if self.tail_left > 0 {
            for (out, tail) in out.iter_mut().zip(&mut self.tails) {
                *out += std::mem::take(&mut tail[self.tail_pos]);
            }
            self.tail_pos = (self.tail_pos + 1) % self.tails[0].len();
            self.tail_left -= 1;
        }

        let drone_step = 1.0 / (FADE_SECONDS * sample_rate);
        let mod_slide = 1.0 / (MOD_SLIDE_SECONDS * sample_rate);
        for i in 0..MAX_VOICES {
            if !self.voices[i].active {
                continue;
            }
            if self.voices[i].out_pos >= hop {
                if self.voices[i].ending == Some(0) {
                    self.voices[i].active = false;
                    continue;
                }
                let moved = self.moved(&self.voices[i].sources.now, p);
                self.synthesize_voice(i, &moved);
                self.voices[i].out_pos = 0;
            }
            let v = &mut self.voices[i];
            if v.releasing {
                v.env -= env.release_step;
                if v.env <= 0.0 {
                    v.env = 0.0;
                    v.active = false;
                }
            } else if v.env < 1.0 {
                let step = if v.note == DRONE_NOTE { drone_step } else { env.attack_step };
                v.env = (v.env + step).min(1.0);
            }
            if v.mod_gain != v.mod_gain_to {
                v.mod_gain += (v.mod_gain_to - v.mod_gain) * mod_slide;
                if (v.mod_gain_to - v.mod_gain).abs() < 1e-5 {
                    v.mod_gain = v.mod_gain_to;
                }
            }
            let g = v.env * v.velocity * v.mod_gain;
            let s = v.out_pos;
            v.out_pos += 1;
            out[0] += v.out[0][s] * g;
            out[1] += v.out[1][s] * g;
        }
        out
    }

    fn synthesize_voice(&mut self, vi: usize, p: &HopParams) {
        let Some(a) = self.analysis.as_deref() else {
            return;
        };
        let n = a.fft_size;
        let hop = a.hop;
        let bins = a.num_bins;
        let loop_len = (a.num_frames.saturating_sub(1)).max(1) as f64;
        let (lo, hi) = p.region(loop_len);
        let track = Track {
            len: loop_len,
            hop: hop as f64,
            path: (p.gesture && self.has_path).then_some(&*self.path),
        };
        let hop_secs = hop as f32 / a.sample_rate;
        let glide = self.glide;
        let v = &mut self.voices[vi];
        let s = &mut self.scratch;
        let tables = &mut self.tables[self.size_idx];
        let own = if v.note == DRONE_NOTE {
            2f32.powf(p.drone_pitch / 12.0) * v.tune
        } else {
            let target = v.ratio * v.tune;
            if glide <= 0.0 {
                v.pitch = target;
            } else {
                // Glide in octaves: most of the way there in the glide time.
                let k = 1.0 - (-3.0 * hop_secs / glide).exp();
                v.pitch *= (target / v.pitch).powf(k);
                if (v.pitch / target - 1.0).abs() < 1e-4 {
                    v.pitch = target;
                }
            }
            v.pitch
        };
        let mut ratio = own * self.bend_ratio * 2f32.powf(p.fine / 1200.0);
        if p.pitch != 0.0 {
            ratio *= 2f32.powf(p.pitch / 12.0);
        }
        v.width = p.width;

        // --- 1. Playhead ---------------------------------------------------------------
        if v.ending.is_none() && v.head.done {
            v.ending = Some(stft::OVERLAP - 1);
        }
        if let Some(left) = &mut v.ending {
            // Nothing new: play out the frames that still overlap.
            *left = left.saturating_sub(1);
            if v.copies > 1 {
                for out in &mut v.out {
                    out[..hop].fill(0.0);
                }
                for u in 0..v.copies {
                    for c in 0..a.num_channels.min(OUT_CHANNELS) {
                        mix_copy(v, u, c, a.num_channels, p.width, hop, n);
                    }
                }
                return;
            }
            for c in 0..OUT_CHANNELS {
                let acc = &mut v.accum[0][c.min(a.num_channels - 1)][..n];
                v.out[c][..hop].copy_from_slice(&acc[..hop]);
                if c + 1 >= a.num_channels.min(OUT_CHANNELS) && c + 1 < OUT_CHANNELS {
                    continue; // Mono: the next channel reads the same buffer.
                }
                acc.copy_within(hop.., 0);
                acc[n - hop..].fill(0.0);
            }
            return;
        }
        if v.follow_master {
            self.master.settle(p, &track);
            v.head = self.master;
        } else {
            v.head.advance(p, &track);
        }
        // Where it reads: the playhead, moved by the MOD page's POSITION.
        let at = modulation::moved_position(v.head.pos, p.position_offset, lo, hi, p.loop_mode);
        let moved_by = p.position_offset as f64 * (hi - lo);
        if (moved_by - v.moved_by).abs() > JUMP_FRAMES {
            v.pending_vertical_reset = true;
        }
        let steered = moved_by != 0.0 || v.moved_by != 0.0;
        v.moved_by = moved_by;
        v.reads = at;
        let i0 = (at.floor() as usize).min(a.num_frames - 1);

        // --- 2. Did we cross an onset? -------------------------------------------------
        let mut reset_frame = v.pending_vertical_reset.then_some(i0);
        if reset_frame.is_none() && p.transient_preserve > 0.0 && i0 != v.last_frame {
            let threshold = 1.0 - p.transient_preserve;
            let nf = a.num_frames;
            let forward = match p.loop_mode {
                LoopMode::Loop if track.path.is_none() && !steered => p.speed >= 0.0,
                _ => i0 > v.last_frame,
            };
            let wrapped = if forward { i0 < v.last_frame } else { i0 > v.last_frame };
            if wrapped && hi - lo < loop_len {
                // Back at the region's other end: only the frames since there were crossed.
                v.last_frame = if forward {
                    (lo.ceil() as usize + nf - 1) % nf
                } else {
                    (hi.floor() as usize + 1) % nf
                };
            }
            let steps = if forward {
                (i0 + nf - v.last_frame) % nf
            } else {
                (v.last_frame + nf - i0) % nf
            };
            // Bounded so wrapping round the loop end doesn't scan the whole file.
            let mut best = 0.0f32;
            for step in 1..=steps.min(8) {
                let m = if forward {
                    (v.last_frame + step) % nf
                } else {
                    (v.last_frame + nf - step) % nf
                };
                let strength = a.onset[m];
                if strength > 0.0 && strength >= threshold && strength > best {
                    best = strength;
                    reset_frame = Some(m);
                }
            }
        }
        v.last_frame = i0;
        v.pending_vertical_reset = false;

        // One set of random numbers per hop, shared by both channels so the stereo image
        // stays put while the phases wander.
        let need_noise = p.noise_threshold > 0.0;
        let incoherence = (p.incoherence + v.smear).min(1.0);
        let need_incoh = incoherence > 0.0;
        if need_noise {
            for k in 0..bins {
                s.rand_noise[k] = s.rand_bipolar();
            }
        }
        if need_incoh {
            for k in 0..bins {
                s.rand_incoh[k] = s.rand_bipolar();
            }
        }

        let copies = v.copies;
        let morph = (p.morph + v.morph).clamp(0.0, 1.0);
        let b = self
            .analysis_b
            .as_deref()
            .filter(|b| morph > 0.0 && b.fft_size == n && b.num_frames > 1 && b.sample_rate == a.sample_rate);
        let shift = 2f32.powf(p.morph_shift.clamp(-36.0, 36.0) / 12.0);
        if copies > 1 {
            for out in &mut v.out {
                out[..hop].fill(0.0);
            }
        }
        let channels_to_render = a.num_channels.min(OUT_CHANNELS);
        for u in 0..copies {
            let spot = v.spot(u);
            let ratio = if copies == 1 { ratio } else { ratio * 2f32.powf(p.detune * spot / 1200.0) };
            let pos = (at - u as f64 * UNISON_OFFSET_FRAMES).max(0.0);
            let i0 = (pos.floor() as usize).min(a.num_frames - 1);
            let i1 = (i0 + 1).min(a.num_frames - 1);
            let frac = (pos - i0 as f64) as f32;
            let identity = (ratio - 1.0).abs() < 1e-5;
            let formant_ratio = 2f32.powf(p.formant / 12.0);
            let shape = !identity || p.formant != 0.0;
            let max_boost = FORMANT_MAX_BOOST_DB * std::f32::consts::LN_10 / 20.0;
            for c in 0..channels_to_render {
                // --- 3. Interpolated magnitude and phase advance at the fractional playhead ---
                let (m0, m1) = (a.mag(c, i0), a.mag(c, i1));
                let (d0, d1) = (a.dphi_t(c, i0), a.dphi_t(c, i1));
                for k in 0..bins {
                    s.mag[k] = m0[k] + (m1[k] - m0[k]) * frac;
                    s.adv[k] = d0[k] + (d1[k] - d0[k]) * frac;
                }
                let peak = a.frame_peak(c, i0) + (a.frame_peak(c, i1) - a.frame_peak(c, i0)) * frac;
                let noise_floor = p.noise_threshold * peak;
                let phase = &mut v.running_phase[u][c];

                // Vertical coherence: rebuild source-domain phases bin-to-bin from the onset frame,
                // anchored to this voice's current bin-0 phase.
                if let Some(m) = reset_frame {
                    let df = a.dphi_f(c, m);
                    s.src_phase[0] = stft::princarg(phase[0] + s.adv[0]);
                    for k in 1..bins {
                        s.src_phase[k] = stft::princarg(s.src_phase[k - 1] + df[k]);
                    }
                }

                // Envelope to take off each source bin and to put on each target bin.
                if shape || b.is_some() {
                    let (e0, e1) = (a.envelope(c, i0), a.envelope(c, i1));
                    for (g, env) in s.env_cur.iter_mut().enumerate() {
                        *env = e0[g] + (e1[g] - e0[g]) * frac;
                    }
                }
                let mut frame_b = 0;
                if let Some(b) = b {
                    // B by its relative position, so samples of any length line up.
                    let pos_b = pos / (a.num_frames - 1).max(1) as f64 * (b.num_frames - 1) as f64;
                    frame_b = morph_frame(s, bins, b, c.min(b.num_channels - 1), pos_b, morph, p.morph_colour, shift);
                }
                if shape {
                    let env = &s.env_cur;
                    let scale = (ENV_POINTS - 1) as f32 / (bins - 1) as f32;
                    let max_x = (ENV_POINTS - 1) as f32;
                    for k in 0..bins {
                        let x = (k as f32 * scale).min(max_x);
                        let g = (x as usize).min(ENV_POINTS - 2);
                        let f = x - g as f32;
                        s.env_src[k] = env[g] + (env[g + 1] - env[g]) * f;
                    }
                    if p.formant == 0.0 {
                        s.env_dst[..bins].copy_from_slice(&s.env_src[..bins]);
                    } else {
                        let dst_scale = scale / formant_ratio;
                        for k in 0..bins {
                            let x = (k as f32 * dst_scale).min(max_x);
                            let g = (x as usize).min(ENV_POINTS - 2);
                            let f = x - g as f32;
                            s.env_dst[k] = env[g] + (env[g + 1] - env[g]) * f;
                        }
                    }
                }
                // Power before and after, to keep the level.
                let (mut power_in, mut power_out) = (0.0f32, 0.0f32);

                // --- 4. Pitch: move bin k to bin round(k·r), scaling its phase advance by r ---
                if identity {
                    s.map_mag[..bins].copy_from_slice(&s.mag[..bins]);
                    s.map_adv[..bins].copy_from_slice(&s.adv[..bins]);
                    for (k, src) in s.map_src[..bins].iter_mut().enumerate() {
                        *src = k as u32;
                    }
                    if shape {
                        for k in 0..bins {
                            power_in += s.mag[k] * s.mag[k];
                            s.map_mag[k] *= stft::fast_exp((s.env_dst[k] - s.env_src[k]).min(max_boost));
                            power_out += s.map_mag[k] * s.map_mag[k];
                        }
                    }
                } else {
                    // Peak-locked shifting (Laroche & Dolson): every bin in a peak's region of
                    // influence moves by the *same integer* offset, so the window's main-lobe shape
                    // and the bins' relative phases survive; their advance is raised to the peak's
                    // new frequency.
                    s.map_mag[..bins].fill(0.0);
                    s.map_best[..bins].fill(-1.0);
                    s.map_adv[..bins].copy_from_slice(&tables.bin_adv[..bins]);
                    s.map_src[..bins].fill(u32::MAX);
                    let mut k = 0;
                    let mut peak = (0..bins)
                        .find(|&j| is_peak(&s.mag[..bins], j))
                        .unwrap_or(bins - 1);
                    while k < bins {
                        // Next peak after `peak`, and the boundary halfway between them.
                        let next = (peak + 1..bins)
                            .find(|&j| is_peak(&s.mag[..bins], j))
                            .unwrap_or(bins);
                        let end = if next == bins { bins } else { (peak + next).div_ceil(2) };
                        let shift = (peak as f32 * ratio).round() as isize - peak as isize;
                        let extra = (ratio - 1.0) * s.adv[peak];
                        let j_lo = k.max((-shift).max(0) as usize);
                        let j_hi = end.min((bins as isize - shift).max(0) as usize);
                        for j in j_lo..j_hi {
                            let t = (j as isize + shift) as usize;
                            let mag = s.mag[j] * stft::fast_exp((s.env_dst[t] - s.env_src[j]).min(max_boost));
                            power_in += s.mag[j] * s.mag[j];
                            power_out += mag * mag;
                            s.map_mag[t] += mag;
                            if mag > s.map_best[t] {
                                s.map_best[t] = mag;
                                s.map_adv[t] = s.adv[j] + extra;
                                s.map_src[t] = j as u32;
                            }
                        }
                        k = end;
                        peak = next.min(bins - 1);
                    }
                }

                if shape && power_out > 0.0 {
                    let level = (power_in / power_out).sqrt();
                    for mag in &mut s.map_mag[..bins] {
                        *mag *= level;
                    }
                }

                // --- 5. Phase: vertical reset or horizontal integration (spins even when frozen) ---
                if let (Some(b), false) = (b, p.morph_colour) {
                    for t in 0..bins {
                        let src = s.map_src[t];
                        phase[t] = if reset_frame.is_some() && src != u32::MAX {
                            s.src_phase[src as usize]
                        } else {
                            stft::princarg(phase[t] + s.map_adv[t])
                        };
                    }
                    let df_a = a.dphi_f(c, i0);
                    let df_b = b.dphi_f(c.min(b.num_channels - 1), frame_b);
                    lock_phases(&mut phase[..bins], &s.map_mag[..bins], &s.map_src[..bins], &s.from_b, df_a, df_b, shift);
                    for t in 0..bins {
                        if s.map_mag[t] < noise_floor {
                            phase[t] = s.rand_noise[t] * PI;
                        }
                        if need_incoh {
                            phase[t] = stft::princarg(phase[t] + incoherence * s.rand_incoh[t] * PI);
                        }
                        let gain = if v.tilted { v.tilt[t] } else { 1.0 };
                        s.spectrum[t] = stft::from_polar(s.map_mag[t] * gain, phase[t]);
                    }
                } else if reset_frame.is_none() && !need_noise && !need_incoh && !v.tilted {
                    // Common fast path: branchless horizontal phase integration + polar conversion
                    // so LLVM can auto-vectorize across bins with SIMD.
                    for t in 0..bins {
                        let ph = stft::princarg(phase[t] + s.map_adv[t]);
                        phase[t] = ph;
                        s.spectrum[t] = stft::from_polar(s.map_mag[t], ph);
                    }
                } else {
                for t in 0..bins {
                    let src = s.map_src[t];
                    phase[t] = if reset_frame.is_some() && src != u32::MAX {
                        s.src_phase[src as usize]
                    } else {
                        stft::princarg(phase[t] + s.map_adv[t])
                    };
                    // --- 6. Noise bins and global incoherence ---
                    if need_noise && s.map_mag[t] < noise_floor {
                        phase[t] = s.rand_noise[t] * PI;
                    }
                    if need_incoh {
                        phase[t] = stft::princarg(phase[t] + incoherence * s.rand_incoh[t] * PI);
                    }
                    let gain = if v.tilted { v.tilt[t] } else { 1.0 };
                    s.spectrum[t] = stft::from_polar(s.map_mag[t] * gain, phase[t]);
                }
                }

                // --- 7. IFFT, synthesis window, overlap-add ---
                let frame = &mut s.frame[..n];
                tables.fft.inverse(&mut s.spectrum[..bins], frame);
                let acc = &mut v.accum[u][c][..n];
                for ((acc, &x), &w) in acc.iter_mut().zip(frame.iter()).zip(&tables.window_scaled) {
                    *acc += x * w;
                }
                if copies > 1 {
                    mix_copy(v, u, c, a.num_channels, p.width, hop, n);
                    continue;
                }
                v.out[c][..hop].copy_from_slice(&acc[..hop]);
                acc.copy_within(hop.., 0);
                acc[n - hop..].fill(0.0);
            }
        }
        // Mono source: duplicate rather than render twice.
        if copies == 1 {
            for c in channels_to_render..OUT_CHANNELS {
                let (src, dst) = v.out.split_at_mut(c);
                dst[0][..hop].copy_from_slice(&src[0][..hop]);
            }
        }
    }
}

/// The log envelope `env` (ENV_POINTS over the spectrum) at fractional `bin`.
#[inline]
fn env_at(env: &[f32], bin: f32, bins: usize) -> f32 {
    let x = (bin * (ENV_POINTS - 1) as f32 / (bins - 1) as f32).min((ENV_POINTS - 1) as f32);
    let g = (x as usize).min(ENV_POINTS - 2);
    let f = x - g as f32;
    let lo = env[g];
    let hi = env[g + 1];
    lo + (hi - lo) * f
}

/// Most Blend moves either sample's partials towards the shared formants, in dB.
const MORPH_SHAPE_DB: f32 = 12.0;

/// Morph this frame of A (`s.mag`, `s.adv`, `s.env_cur`) towards sample B's frame at `pos_b`.
///
/// Each spectrum is a log envelope (the formants) over its partials. The envelope moves in the
/// log domain, so formants glide rather than crossfade.
/// - Blend: each sample's partials are pulled towards that gliding envelope (by at most
///   [`MORPH_SHAPE_DB`], so where only one of them has anything it simply fades), then mixed by
///   power, and the frame keeps the power between A's and B's: no dip in the middle. Each bin's
///   phase advance comes from the stronger side, so it resynthesises as one sound.
/// - Colour: A's partials and phases, under the gliding envelope: A, coloured by B's formants.
///
/// B is moved by `shift` (its partials, not its formants) to sit at A's pitch.
#[allow(clippy::too_many_arguments)]
/// Returns the B frame it read, for phase locking.
fn morph_frame(s: &mut Scratch, bins: usize, b: &Analysis, cb: usize, pos_b: f64, m: f32, colour: bool, shift: f32) -> usize {
    let j0 = (pos_b.floor() as usize).min(b.num_frames - 1);
    let j1 = (j0 + 1).min(b.num_frames - 1);
    let fb = (pos_b - j0 as f64) as f32;
    let (e0, e1) = (b.envelope(cb, j0), b.envelope(cb, j1));
    for (g, env) in s.env_b.iter_mut().enumerate() {
        *env = e0[g] + (e1[g] - e0[g]) * fb;
    }
    let (m0, m1) = (b.mag(cb, j0), b.mag(cb, j1));
    let (d0, d1) = (b.dphi_t(cb, j0), b.dphi_t(cb, j1));
    let limit = MORPH_SHAPE_DB * std::f32::consts::LN_10 / 20.0;
    let (mut power_a, mut power_b, mut power_out) = (0.0f32, 0.0f32, 0.0f32);
    for k in 0..bins {
        let env_a = env_at(&s.env_cur, k as f32, bins);
        let env_b = env_at(&s.env_b, k as f32, bins);
        let env = env_a + (env_b - env_a) * m;
        if colour {
            s.mag[k] *= stft::fast_exp(env - env_a);
            continue;
        }
        // B's partials at k came from k / shift; its formants stay put.
        let src = k as f32 / shift;
        let (mag_b, adv_b) = if src < (bins - 1) as f32 {
            let j = src as usize;
            let t = src - j as f32;
            let at = |x: usize| (m0[x] + (m1[x] - m0[x]) * fb, d0[x] + (d1[x] - d0[x]) * fb);
            let (ma, da) = at(j);
            let (mb, db) = at(j + 1);
            (ma + (mb - ma) * t, (da + (db - da) * t) * shift)
        } else {
            (0.0, 0.0)
        };
        let mag_a = s.mag[k];
        power_a += mag_a * mag_a;
        power_b += mag_b * mag_b;
        let shaped_a = mag_a * stft::fast_exp((env - env_a).clamp(-limit, limit));
        let shaped_b = mag_b * stft::fast_exp((env - env_at(&s.env_b, src, bins)).clamp(-limit, limit));
        let wa = (1.0 - m) * shaped_a * shaped_a;
        let wb = m * shaped_b * shaped_b;
        s.mag[k] = (wa + wb).sqrt();
        power_out += wa + wb;
        s.from_b[k] = wb > wa;
        if wb > wa {
            s.adv[k] = adv_b;
        }
    }
    if !colour && power_out > 0.0 {
        let level = (((1.0 - m) * power_a + m * power_b) / power_out).sqrt();
        for mag in &mut s.mag[..bins] {
            *mag *= level;
        }
    }
    for (a, &b) in s.env_cur.iter_mut().zip(&s.env_b) {
        *a += (b - *a) * m;
    }
    j0
}

/// Identity phase locking (Laroche & Dolson) for a blended frame: the bins around each peak
/// take the peak's phase plus the analysis phase steps of the sample that peak came from.
/// Without it, bins that switch between A's and B's phases start out of step and cancel.
#[allow(clippy::too_many_arguments)]
fn lock_phases(phase: &mut [f32], mag: &[f32], src: &[u32], from_b: &[bool], df_a: &[f32], df_b: &[f32], shift: f32) {
    let bins = mag.len();
    let step = |side_b: bool, k: usize| -> f32 {
        if side_b {
            df_b[((k as f32 / shift).round() as usize).min(bins - 1)]
        } else {
            df_a[k]
        }
    };
    let mut k = 0;
    while k < bins {
        let peak = (k..bins).find(|&j| is_peak(mag, j)).unwrap_or(bins - 1);
        let next = (peak + 1..bins).find(|&j| is_peak(mag, j)).unwrap_or(bins);
        let end = if next == bins { bins } else { (peak + next).div_ceil(2) };
        let sp = src[peak];
        if sp != u32::MAX && mag[peak] > 0.0 {
            let side = from_b[sp as usize];
            let (mut up, mut prev) = (phase[peak], sp as usize);
            for t in peak + 1..end {
                if src[t] as usize != prev + 1 {
                    break;
                }
                prev += 1;
                up += step(side, prev);
                phase[t] = stft::princarg(up);
            }
            let (mut down, mut prev) = (phase[peak], sp as usize);
            for t in (k..peak).rev() {
                if src[t] == u32::MAX || src[t] as usize + 1 != prev {
                    break;
                }
                down -= step(side, prev);
                prev -= 1;
                phase[t] = stft::princarg(down);
            }
        }
        k = end;
    }
}

/// Add a hop of unison copy `u`'s channel `c` to the voice's output, panned, and move its
/// overlap-add on. A mono source's one channel goes to both sides.
fn mix_copy(v: &mut Voice, u: usize, c: usize, source_channels: usize, width: f32, hop: usize, n: usize) {
    let targets = if source_channels == 1 { 0..OUT_CHANNELS } else { c..c + 1 };
    for t in targets {
        let g = v.copy_gain(u, t, width);
        for (out, &x) in v.out[t][..hop].iter_mut().zip(&v.accum[u][c][..hop]) {
            *out += x * g;
        }
    }
    let acc = &mut v.accum[u][c][..n];
    acc.copy_within(hop.., 0);
    acc[n - hop..].fill(0.0);
}

#[inline]
fn is_peak(mag: &[f32], k: usize) -> bool {
    let left = k == 0 || mag[k] > mag[k - 1];
    let right = k + 1 >= mag.len() || mag[k] >= mag[k + 1];
    left && right
}

/// The editor's notes come on a channel of their own, which MTS-ESP doesn't know.
fn mts_channel(channel: u8) -> i8 {
    if channel < 16 { channel as i8 } else { tuning::NO_CHANNEL }
}

fn matches(v: &Voice, note: u8, channel: u8, voice_id: Option<i32>) -> bool {
    match (voice_id, v.voice_id) {
        (Some(a), Some(b)) => a == b,
        _ => v.note == note && v.channel == channel,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(speed: f32, freeze: bool) -> HopParams {
        HopParams {
            speed,
            freeze,
            transient_preserve: 0.0,
            noise_threshold: 0.0,
            incoherence: 0.0,
            ..Default::default()
        }
    }

    fn sine(freq: f32, sr: f32, len: usize) -> Vec<f32> {
        (0..len).map(|i| 0.5 * (TAU * freq * i as f32 / sr).sin()).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Estimate frequency by counting zero crossings.
    fn zc_freq(x: &[f32], sr: f32) -> f32 {
        let crossings = x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f32 * sr / x.len() as f32
    }

    fn engine_with(sig: Vec<f32>, n: usize, sr: f32) -> Engine {
        let mut e = Engine::new();
        e.set_analysis(Box::new(Analysis::compute(&[sig], n, sr)));
        e
    }

    /// A stretch of sound with the MOD page's sources running, as the plugin plays it.
    fn play(e: &mut Engine, m: &Modulation, p: &HopParams, env: &EnvParams, samples: usize) -> Vec<f32> {
        let clock = Clock { sample_rate: 48_000.0, beats_per_sample: 2.0 / 48_000.0, beat: None };
        let mut out = Vec::with_capacity(samples);
        e.set_modulation(m);
        while out.len() < samples {
            e.modulate(32, &clock, p.loop_mode);
            out.extend((0..32).map(|_| e.next_frame(p, env)[0]));
        }
        out
    }

    fn routed(routes: &[(usize, usize, f32)]) -> Modulation {
        let mut m = crate::modulation::ModParams::default().value();
        for &(s, t, amount) in routes {
            m.amounts[s][t] = amount;
        }
        m
    }

    use crate::modulation::{source, target, Pace, Shape};

    /// Noise and tones, two channels, so every branch has something to do.
    fn busy(sr: f32) -> Analysis {
        let mut seed = 1u32;
        let sig: Vec<f32> = (0..72_000)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let t = i as f32 / sr;
                0.3 * (TAU * 220.0 * t).sin() + 0.1 * (seed as f32 / u32::MAX as f32 - 0.5) + if i % 9_000 < 40 { 0.4 } else { 0.0 }
            })
            .collect();
        Analysis::compute(&[sig.clone(), sig.iter().map(|x| x * 0.7).collect()], 2048, sr)
    }

    #[test]
    fn with_nothing_routed_the_sound_is_the_same_to_the_bit() {
        let sr = 48_000.0;
        let env = EnvParams::from_ms(5.0, 80.0, sr);
        for start in [Some(0.2), None] {
            let p = HopParams {
                speed: 0.7,
                transient_preserve: 0.6,
                incoherence: 0.2,
                unison: 3,
                detune: 12.0,
                width: 0.6,
                ..Default::default()
            };
            let run = |modulated: bool| {
                let mut e = Engine::new();
                e.set_analysis(Box::new(busy(sr)));
                let mut out = Vec::new();
                for n in 0..12u8 {
                    e.note_on(60 + n, 0, None, 0.8, 2f32.powf(n as f32 / 12.0), start, &p);
                    if modulated {
                        out.extend(play(&mut e, &routed(&[]), &p, &env, 6_400));
                    } else {
                        out.extend((0..6_400).map(|_| e.next_frame(&p, &env)[0]));
                    }
                    if n % 3 == 0 {
                        e.choke(60 + n, 0, None);
                    } else {
                        e.note_off(60 + n, 0, None);
                    }
                }
                out
            };
            let (plain, with) = (run(false), run(true));
            assert!(plain.iter().any(|x| x.abs() > 0.1));
            assert!(plain.iter().zip(&with).all(|(a, b)| a.to_bits() == b.to_bits()));
        }
    }

    #[test]
    fn velocity_and_wheel_move_the_pitch_of_their_note() {
        let sr = 48_000.0;
        let p = params(1.0, false);
        for (s, velocity, wheel, expected) in
            [(source::VELOCITY, 1.0, 0.0, 6.0), (source::VELOCITY, 0.5, 1.0, 3.0), (source::WHEEL, 0.5, 1.0, 6.0)]
        {
            let mut e = engine_with(sine(440.0, sr, 96_000), 4096, sr);
            let mut m = routed(&[(s, target::PITCH, 0.5)]);
            m.wheel = wheel;
            e.set_modulation(&m);
            e.note_on(60, 0, None, velocity, 1.0, Some(0.0), &p);
            let out = play(&mut e, &m, &p, &EnvParams::INSTANT, 60_000);
            let hz = zc_freq(&out[8_000..56_000], sr);
            assert!((hz - 440.0 * 2f32.powf(expected / 12.0)).abs() < 4.0, "{s} {velocity}: {hz}");
        }
    }

    #[test]
    fn every_note_has_its_own_lfo_unless_it_is_set_to_all() {
        let sr = 48_000.0;
        let p = params(1.0, false);
        for per_note in [true, false] {
            let mut e = engine_with(sine(440.0, sr, 96_000), 2048, sr);
            let mut m = routed(&[(source::LFO1, target::FORMANT, 0.2)]);
            m.lfo[0].pace = Pace::Hz(1.0);
            m.lfo[0].per_note = per_note;
            e.set_modulation(&m);
            e.note_on(60, 0, None, 1.0, 1.0, Some(0.0), &p);
            play(&mut e, &m, &p, &EnvParams::INSTANT, 12_000);
            e.note_on(64, 0, None, 1.0, 1.0, Some(0.0), &p);
            play(&mut e, &m, &p, &EnvParams::INSTANT, 4_800);
            let now: Vec<f32> = e.voices.iter().filter(|v| v.active).map(|v| v.sources.now[source::LFO1]).collect();
            assert_eq!(now.len(), 2);
            assert_eq!((now[0] - now[1]).abs() > 0.15, per_note, "{now:?}");
        }
    }

    #[test]
    fn gain_goes_down_to_silence_and_never_clicks() {
        let sr = 48_000.0;
        let p = params(0.0, true);
        let mut m = routed(&[(source::WHEEL, target::GAIN, -1.0)]);
        m.wheel = 1.0;
        let mut e = engine_with(sine(100.0, sr, 96_000), 2048, sr);
        e.set_modulation(&m);
        e.note_on(60, 0, None, 1.0, 1.0, Some(0.3), &p);
        let out = play(&mut e, &m, &p, &EnvParams::INSTANT, 24_000);
        assert!(out.iter().all(|x| *x == 0.0));

        // A square LFO between full and silent: 100 Hz moves by 0.0065 a sample at 0.5; a step
        // would be 0.5.
        let mut m = routed(&[(source::LFO1, target::GAIN, -1.0)]);
        m.lfo[0].shape = Shape::Square;
        m.lfo[0].pace = Pace::Hz(7.0);
        let mut e = engine_with(sine(100.0, sr, 96_000), 2048, sr);
        e.set_modulation(&m);
        e.note_on(60, 0, None, 1.0, 1.0, Some(0.3), &p);
        let out = play(&mut e, &m, &p, &EnvParams::INSTANT, 48_000);
        let most = out.windows(2).fold(0.0f32, |a, w| a.max((w[1] - w[0]).abs()));
        let level = out.iter().fold(0.0f32, |a, x| a.max(x.abs()));
        assert!(level > 0.4 && most < 0.04 * level, "{most} of {level}");
    }

    #[test]
    fn position_moves_what_is_read_and_stays_in_the_loop() {
        let sr = 48_000.0;
        // Low in the first half of the sample, high in the second.
        let mut sig = sine(300.0, sr, 96_000);
        sig[48_000..].copy_from_slice(&sine(1500.0, sr, 48_000));
        let p = params(0.0, true);
        for (amount, hz) in [(0.0, 300.0), (0.5, 1500.0), (-0.5, 1500.0)] {
            let mut e = engine_with(sig.clone(), 2048, sr);
            let mut m = routed(&[(source::WHEEL, target::POSITION, amount)]);
            m.wheel = 1.0;
            e.set_modulation(&m);
            e.note_on(60, 0, None, 1.0, 1.0, Some(0.25), &p);
            let out = play(&mut e, &m, &p, &EnvParams::INSTANT, 48_000);
            let got = zc_freq(&out[8_000..], sr);
            assert!((got - hz).abs() < 0.02 * hz, "{amount}: {got}");
            let mut at = [0.0; MAX_VOICES];
            e.voice_positions(&mut at);
            let want = if amount == 0.0 { 0.25 } else { 0.75 };
            assert!((at[0] - want).abs() < 0.01, "{at:?}");
        }
        // The same for notes on the shared playhead, which the editor shows as the one line.
        let mut e = engine_with(sig, 2048, sr);
        e.seek(0.25);
        let mut m = routed(&[(source::WHEEL, target::POSITION, 0.5)]);
        m.wheel = 1.0;
        e.set_modulation(&m);
        e.note_on(60, 0, None, 1.0, 1.0, None, &p);
        play(&mut e, &m, &p, &EnvParams::INSTANT, 9_600);
        assert!((e.position() - 0.75).abs() < 0.01, "{}", e.position());
    }

    #[test]
    fn speed_moves_own_and_shared_playheads() {
        let sr = 48_000.0;
        let p = params(0.0, false);
        for start in [Some(0.1), None] {
            let mut e = engine_with(sine(300.0, sr, 96_000), 2048, sr);
            e.seek(0.1);
            // 1/8 of the knob's way is 1x.
            let mut m = routed(&[(source::WHEEL, target::SPEED, 0.125)]);
            m.wheel = 1.0;
            e.set_modulation(&m);
            e.note_on(60, 0, None, 1.0, 1.0, start, &p);
            play(&mut e, &m, &p, &EnvParams::INSTANT, 48_000);
            let v = e.voices.iter().find(|v| v.active).unwrap();
            let at = v.head.pos / e.loop_len();
            assert!((at - 0.6).abs() < 0.03, "{start:?}: {at}");
        }
    }

    #[test]
    fn everything_at_once_stays_finite() {
        let sr = 48_000.0;
        let env = EnvParams::from_ms(3.0, 60.0, sr);
        for mode in [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot] {
            for sign in [-1.0, 1.0] {
                let mut m = routed(&[]);
                m.amounts = [[sign; modulation::TARGETS]; SOURCES];
                m.lfo[0].pace = Pace::Hz(20.0);
                m.wheel = 1.0;
                let p = HopParams {
                    loop_mode: mode,
                    loop_start: 0.3,
                    loop_end: 0.3,
                    transient_preserve: 0.5,
                    unison: 4,
                    ..Default::default()
                };
                let mut e = Engine::new();
                e.set_analysis(Box::new(busy(sr)));
                e.set_analysis_b(Some(Box::new(busy(sr))));
                e.set_path(&std::array::from_fn(|i| i as f32 / 255.0));
                e.set_modulation(&m);
                for n in 0..6u8 {
                    e.note_on(50 + n * 5, 0, None, 1.0, 2f32.powf(n as f32 / 3.0), (n % 2 == 0).then_some(0.9), &p);
                    let out = play(&mut e, &m, &p, &env, 4_800);
                    assert!(out.iter().all(|x| x.is_finite() && x.abs() < 60.0));
                    e.note_off(50 + n * 5, 0, None);
                }
            }
        }
    }

    #[test]
    fn effects_follow_the_newest_note_and_stay_for_the_tail() {
        let sr = 48_000.0;
        let p = params(1.0, false);
        let env = EnvParams::from_ms(1.0, 5.0, sr);
        let mut e = engine_with(sine(440.0, sr, 96_000), 2048, sr);
        let m = routed(&[(source::VELOCITY, target::DELAY, 0.5), (source::VELOCITY, target::DRIVE, -0.5)]);
        play(&mut e, &m, &p, &env, 3_200);
        assert_eq!(e.fx_by(), [0.0; 2]);
        for (note, velocity) in [(60, 1.0), (64, 0.4)] {
            e.note_on(note, 0, None, velocity, 1.0, Some(0.0), &p);
            play(&mut e, &m, &p, &env, 3_200);
            let [drive, delay] = e.fx_by();
            assert!((delay - 0.5 * velocity).abs() < 1e-3 && (drive + 0.5 * velocity).abs() < 1e-3, "{drive} {delay}");
        }
        e.all_notes_off();
        play(&mut e, &m, &p, &env, 9_600);
        assert_eq!(e.active_voices(), 0);
        assert!((e.fx_by()[1] - 0.2).abs() < 1e-3);
    }

    #[test]
    fn unity_speed_reproduces_sine_level_and_pitch() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 96_000), 2048, sr);
        let p = params(1.0, false);
        e.set_drone(true, &p);
        let out: Vec<f32> = (0..60_000)
            .map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0])
            .collect();
        let steady = &out[8_000..56_000];
        assert!((rms(steady) - 0.5 / 2f32.sqrt()).abs() < 0.02, "rms {}", rms(steady));
        assert!((zc_freq(steady, sr) - 440.0).abs() < 3.0);
    }

    #[test]
    fn freeze_holds_pitch_and_level() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(1234.0, sr, 48_000), 4096, sr);
        e.seek(0.5);
        let p = params(1.0, true);
        e.set_drone(true, &p);
        let out: Vec<f32> = (0..200_000)
            .map(|_| e.next_frame(&p, &EnvParams::INSTANT)[1])
            .collect();
        let steady = &out[10_000..];
        for chunk in steady.chunks(19_000) {
            assert!((rms(chunk) - 0.5 / 2f32.sqrt()).abs() < 0.03, "rms {}", rms(chunk));
        }
        assert!((zc_freq(steady, sr) - 1234.0).abs() < 3.0);
        assert!((e.position() - 0.5).abs() < 1e-3);
    }

    #[test]
    fn full_incoherence_keeps_energy() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(300.0, sr, 48_000), 2048, sr);
        let mut p = params(0.0, true);
        p.incoherence = 1.0;
        e.set_drone(true, &p);
        let out: Vec<f32> = (0..96_000)
            .map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0])
            .collect();
        let level = rms(&out[8_000..]);
        assert!(level > 0.1 && level < 0.6, "rms {level}");
        assert!(out.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn drone_follows_its_pitch_and_the_bend() {
        let sr = 48_000.0;
        for (pitch, bend, expected) in [(0.0, 0.0, 0.0f32), (7.0, 0.0, 7.0), (-5.5, 0.0, -5.5), (3.0, -2.0, 1.0)] {
            let mut e = engine_with(sine(440.0, sr, 96_000), 4096, sr);
            let mut p = params(1.0, false);
            p.drone_pitch = pitch;
            e.set_pitch_bend(bend);
            e.set_drone(true, &p);
            let out: Vec<f32> = (0..60_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0]).collect();
            let hz = zc_freq(&out[8_000..56_000], sr);
            assert!((hz - 440.0 * 2f32.powf(expected / 12.0)).abs() < 4.0, "{pitch} + {bend}: {hz}");
        }
    }

    /// Playheads of a lone note voice (retriggered at `start`) and of the master, once per hop.
    /// Stops when the voice does.
    fn heads(e: &mut Engine, p: &HopParams, start: Option<f32>, hops: usize) -> Vec<f32> {
        match start {
            Some(s) => e.note_on(60, 0, None, 1.0, 1.0, Some(s), p),
            None => e.set_drone(true, p),
        }
        let mut out = vec![];
        for _ in 0..hops {
            for _ in 0..e.hop() {
                e.next_frame(p, &EnvParams::INSTANT);
            }
            if e.active_voices() == 0 {
                break;
            }
            let mut pos = [0.0; MAX_VOICES];
            e.voice_positions(&mut pos);
            out.push(if start.is_some() { pos[0] } else { e.position() });
        }
        out
    }

    /// How many times the playhead jumps rather than moves.
    fn jumps(heads: &[f32]) -> usize {
        heads.windows(2).filter(|w| (w[1] - w[0]).abs() > 0.15).count()
    }

    fn turns(heads: &[f32]) -> usize {
        heads.windows(3).filter(|w| (w[1] - w[0]) * (w[2] - w[1]) < 0.0).count()
    }

    #[test]
    fn region_and_loop_modes_at_both_speeds_for_notes_and_drone() {
        let sr = 48_000.0;
        // 48 000 samples at hop 512: 90 frames, so the region below is 36 long.
        let (lo, hi) = (0.3, 0.7);
        for start in [Some(0.0), Some(0.5), Some(1.0), None] {
            for speed in [0.8, -0.8, 2.5, -2.5] {
                let mut p = params(speed, false);
                // Swapped ends are the same region.
                (p.loop_start, p.loop_end) = if speed == 0.8 { (hi, lo) } else { (lo, hi) };
                for mode in [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot] {
                    p.loop_mode = mode;
                    let mut e = engine_with(sine(440.0, sr, 48_000), 2048, sr);
                    let got = heads(&mut e, &p, start, 400);
                    let what = format!("{mode:?} at {speed} from {start:?}: {got:?}");
                    assert!(got[1..].iter().all(|x| (lo - 1e-5..=hi + 1e-5).contains(x)), "{what}");
                    let seen = |x: f32| got.iter().any(|g| (g - x).abs() < 0.03);
                    match mode {
                        LoopMode::Loop => {
                            assert_eq!(got.len(), 400);
                            assert!(jumps(&got) >= 7 && seen(lo) && seen(hi), "{what}");
                        }
                        LoopMode::PingPong => {
                            assert_eq!(got.len(), 400);
                            assert!(jumps(&got) == 0 && turns(&got) >= 7 && seen(lo) && seen(hi), "{what}");
                        }
                        LoopMode::OneShot => {
                            assert!(got.len() < 60 && jumps(&got[1..]) == 0 && turns(&got[1..]) == 0, "{what}");
                            assert!((got[got.len() - 1] - if speed > 0.0 { hi } else { lo }).abs() < 1e-3, "{what}");
                            if start != Some(0.5) {
                                let whole = 36.0 / speed.abs();
                                assert!((got.len() as f32 - whole).abs() < 7.0, "{what}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn one_shot_ends_without_a_click_and_can_play_again() {
        let sr = 48_000.0;
        for sig in [vec![sine(110.0, sr, 48_000)], vec![sine(110.0, sr, 48_000); 2]] {
            for mode in [Some(0.2), None] {
                let mut e = Engine::new();
                e.set_analysis(Box::new(Analysis::compute(&sig, 2048, sr)));
                let mut p = params(1.0, false);
                (p.loop_start, p.loop_end, p.loop_mode) = (0.2, 0.6, LoopMode::OneShot);
                let env = EnvParams::from_ms(10.0, 400.0, sr);
                let render = |e: &mut Engine, n: usize, p: &HopParams| -> [Vec<f32>; 2] {
                    let out: Vec<[f32; 2]> = (0..n)
                        .map(|i| {
                            if mode.is_none() && i % 64 == 0 {
                                e.set_drone(true, p);
                            }
                            e.next_frame(p, &env)
                        })
                        .collect();
                    std::array::from_fn(|c| out.iter().map(|f| f[c]).collect())
                };
                if let Some(start) = mode {
                    e.note_on(60, 0, None, 1.0, 1.0, Some(start), &p);
                }
                let out = render(&mut e, 40_000, &p);
                assert_eq!(e.active_voices(), 0);
                for c in out {
                    assert!(rms(&c[4_000..12_000]) > 0.3);
                    assert!(max_jump(&c) < sine_jump(110.0, sr, 1) * 1.5, "jump {}", max_jump(&c));
                    assert_eq!(rms(&c[30_000..]), 0.0);
                }
                // Again: the note is played again, the drone is scrubbed.
                match mode {
                    Some(start) => e.note_on(60, 0, None, 1.0, 1.0, Some(start), &p),
                    None => e.seek(0.0),
                }
                assert!(rms(&render(&mut e, 12_000, &p)[0][4_000..]) > 0.3);
                // Freeze holds it.
                p.freeze = true;
                render(&mut e, 60_000, &p);
                assert_eq!(e.active_voices(), 1);
                // Going back to a loop revives a finished drone.
                p.freeze = false;
                render(&mut e, 60_000, &p);
                assert_eq!(e.active_voices(), 0);
                p.loop_mode = LoopMode::Loop;
                render(&mut e, 4_000, &p);
                assert_eq!(e.active_voices(), usize::from(mode.is_none()));
            }
        }
    }

    #[test]
    fn notes_without_retrigger_restart_a_finished_one_shot() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 48_000), 2048, sr);
        let mut p = params(1.0, false);
        p.loop_mode = LoopMode::OneShot;
        for _ in 0..60_000 {
            e.next_frame(&p, &EnvParams::INSTANT);
        }
        assert_eq!(e.position(), 1.0);
        e.note_on(60, 0, None, 1.0, 1.0, None, &p);
        let out: Vec<f32> = (0..20_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0]).collect();
        assert!(rms(&out) > 0.3);
        assert!(e.position() < 0.5);
    }

    /// A master that can be switched on, retuned and that leaves note 61 unmapped.
    #[derive(Clone, Default)]
    struct TestMaster(std::sync::Arc<std::sync::Mutex<Option<f64>>>);

    impl TuningSource for TestMaster {
        fn frequency(&mut self, note: u8, channel: i8) -> f64 {
            let cents = self.0.lock().unwrap().unwrap_or(0.0) + if channel == 3 { 50.0 } else { 0.0 };
            440.0 * 2f64.powf((note as f64 - 69.0 + cents / 100.0) / 12.0)
        }
        fn should_filter(&mut self, note: u8, _: i8) -> bool {
            self.connected() && note == 61
        }
        fn connected(&mut self) -> bool {
            self.0.lock().unwrap().is_some()
        }
    }

    #[test]
    fn notes_follow_the_tuning_master() {
        let sr = 48_000.0;
        // A sample at C4 with Root C4, so notes should sound at exactly the master's frequency.
        let c4 = 440.0 * 2f32.powf(-9.0 / 12.0);
        let mut e = engine_with(sine(c4, sr, 48_000), 4096, sr);
        let master = TestMaster::default();
        e.set_tuning(Box::new(master.clone()));
        let p = params(1.0, true);
        let play = |e: &mut Engine, note: u8, channel: u8| {
            e.note_on(note, channel, None, 1.0, 2f32.powf((note as f32 - 60.0) / 12.0), Some(0.5), &p)
        };
        let hz = |e: &mut Engine| {
            let out: Vec<f32> = (0..52_000)
                .map(|i| {
                    if i % 512 == 0 {
                        e.refresh_tuning();
                    }
                    e.next_frame(&p, &EnvParams::INSTANT)[0]
                })
                .collect();
            zc_freq(&out[4_000..], sr)
        };
        let equal = |note: f32| 440.0 * 2f32.powf((note - 69.0) / 12.0);
        let near = |got: f32, note: f32| assert!((got - equal(note)).abs() < 1.6, "{got}, wanted {}", equal(note));

        assert!(!e.refresh_tuning());
        play(&mut e, 64, 0);
        near(hz(&mut e), 64.0);
        // The held note follows the master as it connects, retunes and leaves.
        for cents in [Some(-40.0), Some(35.0), None] {
            *master.0.lock().unwrap() = cents;
            near(hz(&mut e), 64.0 + cents.unwrap_or(0.0) as f32 / 100.0);
        }
        e.all_notes_off();
        hz(&mut e);

        // Unmapped notes are ignored, and channels can differ.
        *master.0.lock().unwrap() = Some(0.0);
        assert!(e.refresh_tuning());
        play(&mut e, 61, 0);
        assert_eq!(e.active_voices(), 0);
        play(&mut e, 64, 3);
        near(hz(&mut e), 64.5);
        e.all_notes_off();
        hz(&mut e);
        // The editor's keyboard too, with no channel.
        play(&mut e, 64, 16);
        near(hz(&mut e), 64.0);
    }

    /// Its tuning goes 10 cents further with every note above 60.
    struct Stretched;
    impl TuningSource for Stretched {
        fn frequency(&mut self, note: u8, _: i8) -> f64 {
            440.0 * 2f64.powf((note as f64 - 69.0 + (note as f64 - 60.0) * 0.1) / 12.0)
        }
        fn should_filter(&mut self, _: u8, _: i8) -> bool {
            false
        }
        fn connected(&mut self) -> bool {
            true
        }
    }

    #[test]
    fn the_drone_follows_the_tuning_master_like_the_note_it_is_on() {
        let sr = 48_000.0;
        // (semitones from Root, where the master puts that)
        for (pitch, expected) in [(0.0, 0.0f32), (5.0, 5.5), (7.0, 7.7), (6.5, 7.15), (-10.0, -11.0)] {
            let mut e = engine_with(sine(440.0, sr, 96_000), 4096, sr);
            e.set_tuning(Box::new(Stretched));
            let mut p = params(1.0, false);
            p.drone_pitch = pitch;
            e.set_drone_key(60.0 + pitch);
            e.set_drone(true, &p);
            e.refresh_tuning();
            let out: Vec<f32> = (0..60_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0]).collect();
            let hz = zc_freq(&out[8_000..56_000], sr);
            assert!((hz - 440.0 * 2f32.powf(expected / 12.0)).abs() < 2.0, "{pitch}: {hz}");
        }
    }

    #[test]
    fn fine_tune_moves_notes_and_drone() {
        let sr = 48_000.0;
        for fine in [-100.0, 50.0] {
            for drone in [true, false] {
                let mut e = engine_with(sine(440.0, sr, 96_000), 4096, sr);
                let mut p = params(1.0, true);
                p.fine = fine;
                if drone {
                    e.set_drone(true, &p);
                } else {
                    e.note_on(60, 0, None, 1.0, 1.0, Some(0.2), &p);
                }
                let out: Vec<f32> = (0..52_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0]).collect();
                let hz = zc_freq(&out[4_000..], sr);
                assert!((hz - 440.0 * 2f32.powf(fine / 1200.0)).abs() < 1.6, "{fine}: {hz}");
            }
        }
    }

    /// Playheads once per hop of a chord's notes, on a gesture one second long, after one hop.
    fn gesture_heads(e: &mut Engine, p: &HopParams, notes: usize, hops: usize) -> Vec<Vec<f32>> {
        e.reset();
        for i in 0..notes {
            e.note_on(60 + i as u8, 0, None, 1.0, 1.0, Some(0.0), p);
        }
        (0..hops)
            .map(|_| {
                for _ in 0..e.hop() {
                    e.next_frame(p, &EnvParams::INSTANT);
                }
                let mut pos = [0.0; MAX_VOICES];
                e.voice_positions(&mut pos);
                pos[..notes].to_vec()
            })
            .collect()
    }

    /// Up in the first half, back to the middle in the second.
    fn test_path() -> [f32; PATH_POINTS] {
        std::array::from_fn(|i| {
            let t = i as f32 / (PATH_POINTS - 1) as f32;
            if t < 0.5 { 2.0 * t } else { 1.5 - t }
        })
    }

    fn gesture_engine(sr: f32) -> (Engine, HopParams) {
        let mut e = engine_with(sine(220.0, sr, 96_000), 2048, sr);
        e.set_path(&test_path());
        let mut p = params(1.0, false);
        p.gesture = true;
        p.gesture_rate = 1.0 / sr as f64;
        (p.loop_start, p.loop_end) = (0.2, 0.8);
        (e, p)
    }

    #[test]
    fn notes_and_drone_follow_the_recorded_path() {
        let sr = 48_000.0;
        let (mut e, mut p) = gesture_engine(sr);
        let path = test_path();
        for speed in [1.0f64, 0.5, -1.0] {
            p.speed = speed as f32;
            for mode in [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot] {
                p.loop_mode = mode;
                let got = gesture_heads(&mut e, &p, 1, 220);
                // The drone's playhead, from the path's start.
                e.reset();
                e.set_master_phase(0.0);
                let drone = heads(&mut e, &p, None, 220);
                e = gesture_engine(sr).0;
                for (what, got) in [("note", got.iter().map(|h| h[0]).collect()), ("drone", drone)] {
                    let got: Vec<f32> = got;
                    for (i, &x) in got.iter().enumerate() {
                        let t = speed * (i + 1) as f64 * 512.0 / sr as f64;
                        let phase = match mode {
                            LoopMode::Loop => t.rem_euclid(1.0),
                            LoopMode::PingPong => 1.0 - (t.rem_euclid(2.0) - 1.0).abs(),
                            LoopMode::OneShot if speed < 0.0 => (1.0 + t).max(0.0),
                            LoopMode::OneShot => t.min(1.0),
                        };
                        if what == "note" && x < 0.0 {
                            // The one-shot has played out.
                            assert!(mode == LoopMode::OneShot && t.abs() > 1.0, "{mode:?} {speed} {i}");
                            continue;
                        }
                        let expected = 0.2 + 0.6 * gesture::at(&path, phase) as f32;
                        // Two hops of slack: the region is 0.6 long and passes in half a second.
                        let slack = 0.6 * 2.0 * 2.0 * 512.0 / sr + 1e-3;
                        let seam = !(0.03..=0.97).contains(&phase);
                        assert!(seam || (x - expected).abs() < slack, "{what} {mode:?} {speed} hop {i}: {x}, wanted {expected}");
                    }
                    let held = got.iter().filter(|x| **x >= 0.0).count() as f32 * 512.0 / sr;
                    if mode == LoopMode::OneShot {
                        let pass = 1.0 / speed.abs() as f32;
                        assert!(held >= pass - 0.02 && (what == "drone" || held < pass + 0.1), "{what} {speed}: {held} s");
                    } else {
                        assert!(got.len() == 220 && held > 2.3);
                    }
                }
            }
        }
    }

    #[test]
    fn freeze_holds_the_gesture() {
        let (mut e, mut p) = gesture_engine(48_000.0);
        let before = gesture_heads(&mut e, &p, 2, 20);
        p.freeze = true;
        let mut pos = [0.0; MAX_VOICES];
        for _ in 0..20_000 {
            e.next_frame(&p, &EnvParams::INSTANT);
        }
        e.voice_positions(&mut pos);
        assert_eq!(pos[..2], before[19]);
        p.freeze = false;
        for _ in 0..2_048 {
            e.next_frame(&p, &EnvParams::INSTANT);
        }
        e.voice_positions(&mut pos);
        assert!(pos[0] > before[19][0] && (pos[0] - before[19][0]) < 0.1);
    }

    #[test]
    fn spread_makes_a_chords_notes_move_differently() {
        let (mut e, mut p) = gesture_engine(48_000.0);
        for mode in [LoopMode::Loop, LoopMode::PingPong, LoopMode::OneShot] {
            p.loop_mode = mode;
            p.spread = 0.0;
            let together = gesture_heads(&mut e, &p, 3, 80);
            assert!(together.iter().all(|h| h[0] == h[1] && h[1] == h[2]), "{mode:?}");
            p.spread = 0.8;
            let apart = gesture_heads(&mut e, &p, 3, 80);
            let differ = apart[..40].iter().filter(|h| (h[0] - h[1]).abs() > 0.01 && (h[1] - h[2]).abs() > 0.01).count();
            assert!(differ > 25, "{mode:?}: {differ}");
            assert!(apart.iter().flatten().all(|x| *x < 0.0 || (0.2 - 1e-4..=0.8 + 1e-4).contains(x)));
            // Speeds differ too: the distance between two notes doesn't stay the same.
            if mode == LoopMode::Loop {
                p.spread = 0.0;
                let back = {
                    for _ in 0..512 {
                        e.next_frame(&p, &EnvParams::INSTANT);
                    }
                    let mut pos = [0.0; MAX_VOICES];
                    e.voice_positions(&mut pos);
                    pos
                };
                assert!(back[0] == back[1] && back[1] == back[2], "back at 0 they match: {back:?}");
            }
        }
        // Half as much spread strays less.
        p.loop_mode = LoopMode::Loop;
        let distance = |e: &mut Engine, p: &HopParams| -> f32 {
            gesture_heads(e, p, 2, 20).iter().map(|h| (h[0] - h[1]).abs()).sum()
        };
        (e.next_age, p.spread) = (1, 0.1);
        let little = distance(&mut e, &p);
        (e.next_age, p.spread) = (1, 0.2);
        assert!(little > 0.0 && distance(&mut e, &p) > little);
    }

    #[test]
    fn without_a_path_the_gesture_switch_does_nothing() {
        let mut e = engine_with(sine(220.0, 48_000.0, 96_000), 2048, 48_000.0);
        let mut p = params(1.0, false);
        let plain = gesture_heads(&mut e, &p, 2, 50);
        (p.gesture, p.spread) = (true, 1.0);
        assert_eq!(gesture_heads(&mut e, &p, 2, 50), plain);
    }

    /// A note at `velocity`, scaled back to full level.
    fn note_at(e: &mut Engine, velocity: f32, p: &HopParams) -> Vec<f32> {
        e.reset();
        e.note_on(60, 0, None, velocity, 1.0, Some(0.5), p);
        (0..40_000).map(|_| e.next_frame(p, &EnvParams::INSTANT)[0] / velocity).collect()
    }

    #[test]
    fn velocity_moves_the_start_position_both_ways() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 96_000), 2048, sr);
        let mut p = params(1.0, true);
        (p.loop_start, p.loop_end) = (0.2, 0.8);
        let mut start = |amount: f32, velocity: f32| {
            p.velocity_start = amount;
            e.reset();
            e.note_on(60, 0, None, velocity, 1.0, Some(0.4), &p);
            let mut pos = [0.0; MAX_VOICES];
            e.voice_positions(&mut pos);
            pos[0]
        };
        for (amount, velocity, expected) in [
            (0.0, 0.1, 0.4),
            (0.0, 1.0, 0.4),
            (1.0, 0.25, 0.5),
            (1.0, 1.0, 0.8),
            (0.5, 0.5, 0.5),
            (-1.0, 1.0, 0.4),
            (-1.0, 0.25, 0.7),
            (-0.5, 0.5, 0.5),
        ] {
            let got = start(amount, velocity);
            assert!((got - expected).abs() < 1e-4, "{amount} at {velocity}: {got}");
        }
    }

    #[test]
    fn velocity_smears_both_ways() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 96_000), 2048, sr);
        let mut p = params(1.0, true);
        // Distance from a steady sine: the spread of the level over time.
        let mut wobble = |amount: f32, velocity: f32| {
            p.velocity_smear = amount;
            let out = note_at(&mut e, velocity, &p);
            let levels: Vec<f32> = out[4_096..].chunks(1_024).map(rms).collect();
            let mean = levels.iter().sum::<f32>() / levels.len() as f32;
            (levels.iter().map(|l| (l - mean).powi(2)).sum::<f32>() / levels.len() as f32).sqrt() / mean
        };
        assert!(wobble(0.0, 1.0) < 0.02 && wobble(0.0, 0.1) < 0.02);
        assert!(wobble(1.0, 1.0) > 0.15 && wobble(1.0, 0.01) < 0.05);
        assert!(wobble(-1.0, 0.05) > 0.15 && wobble(-1.0, 1.0) < 0.02);
    }

    #[test]
    fn velocity_tilts_the_spectrum_both_ways() {
        let sr = 48_000.0;
        // 500 Hz and 4 kHz: three octaves apart.
        let sig = sine(500.0, sr, 96_000).iter().zip(sine(4_000.0, sr, 96_000)).map(|(a, b)| a + b).collect();
        let mut e = engine_with(sig, 4096, sr);
        let mut p = params(1.0, true);
        let mut tilt_db = |amount: f32, velocity: f32| {
            p.velocity_bright = amount;
            let out = note_at(&mut e, velocity, &p);
            let level = |hz: f32| {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, x) in out[8_000..32_000].iter().enumerate() {
                    let th = TAU * hz * i as f32 / sr;
                    re += x * th.cos();
                    im += x * th.sin();
                }
                (re * re + im * im).sqrt()
            };
            20.0 * (level(4_000.0) / level(500.0)).log10()
        };
        for (amount, velocity, expected) in [
            (0.0, 1.0, 0.0),
            (1.0, 1.0, 18.0),
            (1.0, 0.5, 0.0),
            (1.0, 0.25, -9.0),
            (-1.0, 1.0, -18.0),
            (-0.5, 0.25, 4.5),
        ] {
            let got = tilt_db(amount, velocity);
            assert!((got - expected).abs() < 1.0, "{amount} at {velocity}: {got} dB");
        }
    }

    #[test]
    fn notes_keep_their_velocity_settings() {
        let sr = 48_000.0;
        let sig = sine(500.0, sr, 96_000).iter().zip(sine(4_000.0, sr, 96_000)).map(|(a, b)| a + b).collect();
        let mut e = engine_with(sig, 2048, sr);
        let mut p = params(1.0, true);
        (p.velocity_bright, p.velocity_smear) = (1.0, 0.5);
        let alone = note_at(&mut e, 0.9, &p);
        // The same, but with the amounts turned around while it sounds.
        let analysis = e.analysis.take().unwrap();
        let mut e = Engine::new();
        e.set_analysis(analysis);
        e.note_on(60, 0, None, 0.9, 1.0, Some(0.5), &p);
        (p.velocity_bright, p.velocity_smear, p.velocity_start) = (-1.0, 0.0, 1.0);
        let turned: Vec<f32> =
            (0..40_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0] / 0.9).collect();
        assert!(alone == turned);
    }

    /// Gain of a vowel's vocal tract ("a", three formants) at `hz`.
    fn vowel_gain(hz: f32) -> f32 {
        [(730.0, 90.0, 1.0), (1_090.0, 110.0, 0.6), (2_440.0, 170.0, 0.25)]
            .into_iter()
            .map(|(f, bw, a): (f32, f32, f32)| a / (1.0 + ((hz - f) / bw).powi(2)).sqrt())
            .sum::<f32>()
            + 0.01
    }

    fn vowel(f0: f32, sr: f32, len: usize) -> Vec<f32> {
        let partials: Vec<(f32, f32)> = (1..)
            .map(|h| h as f32 * f0)
            .take_while(|hz| *hz < 8_000.0)
            .map(|hz| (hz, 0.2 * vowel_gain(hz)))
            .collect();
        (0..len)
            .map(|i| {
                let t = i as f64 / sr as f64;
                partials
                    .iter()
                    .map(|&(hz, a)| a * (TAU * ((hz as f64 * t) % 1.0) as f32 + hz * hz * 1e-5).sin())
                    .sum()
            })
            .collect()
    }

    /// Mean distance in dB between the partials of `out` and the vowel's gain curve moved by
    /// `formant` semitones, after matching levels.
    fn vowel_error(out: &[f32], f0: f32, sr: f32, formant: f32) -> f32 {
        let n = 8_192;
        let mut planner = RealFftPlanner::new();
        let mut fft = Fft::new(&mut planner, n);
        let window = stft::hann(n);
        let mut mean = vec![0.0f32; stft::num_bins(n)];
        for chunk in out.chunks_exact(n) {
            let mut x: Vec<f32> = chunk.iter().zip(&window).map(|(a, w)| a * w).collect();
            let mut spec = vec![Complex32::default(); stft::num_bins(n)];
            fft.forward(&mut x, &mut spec);
            for (m, c) in mean.iter_mut().zip(spec) {
                *m += c.norm();
            }
        }
        let moved = 2f32.powf(formant / 12.0);
        let diff: Vec<f32> = (1..)
            .map(|h| h as f32 * f0)
            .take_while(|hz| *hz < 3_500.0)
            .map(|hz| {
                let k = (hz * n as f32 / sr).round() as usize;
                let got = mean[k - 2..=k + 2].iter().cloned().fold(0.0, f32::max);
                20.0 * (got / vowel_gain(hz / moved)).log10()
            })
            .collect();
        let level = diff.iter().sum::<f32>() / diff.len() as f32;
        diff.iter().map(|d| (d - level).abs()).sum::<f32>() / diff.len() as f32
    }

    #[test]
    fn a_voice_keeps_its_formants_over_two_octaves() {
        let sr = 48_000.0;
        let f0 = 160.0;
        for n in [2048, 4096] {
            let mut e = engine_with(vowel(f0, sr, 96_000), n, sr);
            let mut render = |p: &HopParams, semitones: f32| -> Vec<f32> {
                let ratio = 2f32.powf(semitones / 12.0);
                e.reset();
                e.note_on(60, 0, None, 1.0, ratio, Some(0.1), p);
                let out: Vec<f32> = (0..50_000).map(|_| e.next_frame(p, &EnvParams::INSTANT)[0]).collect();
                out[9_000..].to_vec()
            };
            for freeze in [false, true] {
                let p = params(1.0, freeze);
                let level = rms(&render(&p, 0.0));
                for semitones in [-12.0, -7.0, -3.0, 4.0, 7.0, 12.0] {
                    let what = format!("{n}, {semitones} st, freeze {freeze}");
                    let f = f0 * 2f32.powf(semitones / 12.0);
                    let out = render(&p, semitones);
                    let kept = vowel_error(&out, f, sr, 0.0);
                    // What shifting alone would do.
                    let moved = vowel_error(&out, f, sr, semitones);
                    assert!(kept < 2.0 && kept < 0.75 * moved, "{what}: kept {kept} dB, moved {moved} dB");
                    assert!((0.8..1.2).contains(&(rms(&out) / level)), "{what}: level {}", rms(&out) / level);
                }
            }
        }
    }

    #[test]
    fn formant_moves_the_envelope_for_notes_drone_and_freeze() {
        let sr = 48_000.0;
        let f0 = 160.0;
        let mut e = engine_with(vowel(f0, sr, 96_000), 2048, sr);
        for drone in [true, false] {
            for freeze in [true, false] {
                for formant in [-7.0, -4.0, 4.0, 7.0] {
                    let mut p = params(1.0, freeze);
                    p.formant = formant;
                    e.reset();
                    e.seek(0.1);
                    e.set_drone(drone, &p);
                    let mut f = f0;
                    if !drone {
                        f *= 2f32.powf(5.0 / 12.0);
                        e.note_on(65, 0, None, 1.0, f / f0, Some(0.1), &p);
                    }
                    let out: Vec<f32> = (0..50_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0]).collect();
                    let moved = vowel_error(&out[9_000..], f, sr, formant);
                    let still = vowel_error(&out[9_000..], f, sr, 0.0);
                    let what = format!("drone {drone}, freeze {freeze}, {formant} st: {moved} dB, {still} dB");
                    assert!(moved < 2.0 && moved < 0.75 * still, "{what}");
                    e.set_drone(false, &p);
                    for _ in 0..10 {
                        e.next_frame(&p, &EnvParams::INSTANT);
                    }
                }
            }
        }
    }

    #[test]
    fn mono_moves_one_voice_and_falls_back() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 96_000), 4096, sr);
        let p = params(1.0, true);
        let env = EnvParams::from_ms(5.0, 50.0, sr);
        e.set_voice_mode(true, 0.0);
        let fifth = 2f32.powf(7.0 / 12.0);
        e.note_on(60, 0, None, 1.0, 1.0, Some(0.2), &p);
        for _ in 0..4_800 {
            e.next_frame(&p, &env);
        }
        e.note_on(67, 0, None, 1.0, fifth, Some(0.2), &p);
        assert_eq!(e.active_voices(), 1, "legato keeps one voice");
        let up: Vec<f32> = (0..24_000).map(|_| e.next_frame(&p, &env)[0]).collect();
        assert!((zc_freq(&up[4_800..], sr) - 440.0 * fifth).abs() < 4.0, "{}", zc_freq(&up[4_800..], sr));
        // Letting go of the top note goes back to the one still held.
        e.note_off(67, 0, None);
        let back: Vec<f32> = (0..24_000).map(|_| e.next_frame(&p, &env)[0]).collect();
        assert!((zc_freq(&back[4_800..], sr) - 440.0).abs() < 4.0, "{}", zc_freq(&back[4_800..], sr));
        e.note_off(60, 0, None);
        for _ in 0..9_600 {
            e.next_frame(&p, &env);
        }
        assert_eq!(e.active_voices(), 0);
    }

    #[test]
    fn glide_slides_to_the_new_note() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 96_000), 4096, sr);
        let p = params(1.0, true);
        let env = EnvParams::from_ms(5.0, 50.0, sr);
        e.set_voice_mode(false, 0.5);
        e.note_on(60, 0, None, 1.0, 1.0, Some(0.2), &p);
        for _ in 0..4_800 {
            e.next_frame(&p, &env);
        }
        e.note_off(60, 0, None);
        let octave = 2.0;
        e.note_on(72, 0, None, 1.0, octave, Some(0.2), &p);
        // Early on it is still on its way up...
        let early: Vec<f32> = (0..4_800).map(|_| e.next_frame(&p, &env)[0]).collect();
        let f = zc_freq(&early, sr);
        assert!(f > 450.0 && f < 800.0, "early {f}");
        // ...and after the glide it is there. The glide time gets it 95 % of the way, so wait
        // two more: any earlier and it is still a few Hz flat (website#269).
        for _ in 0..48_000 {
            e.next_frame(&p, &env);
        }
        let late: Vec<f32> = (0..9_600).map(|_| e.next_frame(&p, &env)[0]).collect();
        assert!((zc_freq(&late, sr) - 880.0).abs() < 6.0, "late {}", zc_freq(&late, sr));
    }

    #[test]
    fn note_transposes_and_releases() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 48_000), 4096, sr);
        let p = params(1.0, true);
        let env = EnvParams::from_ms(5.0, 50.0, sr);
        // A fifth up.
        let ratio = 2f32.powf(7.0 / 12.0);
        e.note_on(67, 0, None, 1.0, ratio, Some(0.5), &p);
        // Primed overlap-add: near full level within a couple of ms.
        let first: Vec<f32> = (0..2_048).map(|_| e.next_frame(&p, &env)[0]).collect();
        assert!(rms(&first[512..]) > 0.25, "slow attack: {}", rms(&first[512..]));
        let held: Vec<f32> = (0..48_000).map(|_| e.next_frame(&p, &env)[0]).collect();
        assert!((zc_freq(&held, sr) - 440.0 * ratio).abs() < 4.0, "{}", zc_freq(&held, sr));
        assert!(rms(&held) > 0.25);

        e.note_off(67, 0, None);
        let tail: Vec<f32> = (0..4_800).map(|_| e.next_frame(&p, &env)[0]).collect();
        assert_eq!(e.active_voices(), 0);
        assert!(rms(&tail[2_400..]) == 0.0);
    }

    #[test]
    fn note_from_sample_start_keeps_full_level() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(440.0, sr, 96_000), 2048, sr);
        let p = params(1.0, false);
        e.note_on(60, 0, None, 1.0, 1.0, Some(0.0), &p);
        let out: Vec<f32> = (0..40_000)
            .map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0])
            .collect();
        assert!((rms(&out[4_000..]) - 0.5 / 2f32.sqrt()).abs() < 0.02, "rms {}", rms(&out[4_000..]));
    }

    #[test]
    fn chord_uses_separate_voices_and_steals_when_full() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(220.0, sr, 24_000), 2048, sr);
        let p = params(1.0, false);
        for i in 0..(MAX_VOICES as u8 + 2) {
            e.note_on(60 + i, 0, None, 0.5, 1.0, Some(0.0), &p);
        }
        assert_eq!(e.active_voices(), MAX_VOICES);
        let out: Vec<f32> = (0..4_096)
            .map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0])
            .collect();
        assert!(out.iter().all(|v| v.is_finite()));
    }

    /// Loudest jump between neighbouring samples.
    fn max_jump(out: &[f32]) -> f32 {
        out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
    }

    /// Steepest slope of `voices` copies of the 0.5-amplitude test sine at `freq`.
    fn sine_jump(freq: f32, sr: f32, voices: usize) -> f32 {
        0.5 * TAU * freq / sr * voices as f32
    }

    #[test]
    fn stealing_a_voice_does_not_click() {
        let sr = 48_000.0;
        let mut e = engine_with(sine(110.0, sr, 96_000), 2048, sr);
        let p = params(1.0, false);
        let env = EnvParams::from_ms(10.0, 400.0, sr);
        // Staggered, so the stolen voice isn't at a zero crossing of the mix.
        for i in 0..MAX_VOICES as u8 {
            e.note_on(60 + i, 0, None, 1.0, 1.0, Some(0.1), &p);
            for _ in 0..1_013 {
                e.next_frame(&p, &env);
            }
        }
        let mut out: Vec<f32> = (0..9_000).map(|_| e.next_frame(&p, &env)[0]).collect();
        // Several steals in quick succession, some while earlier tails are still fading.
        for i in 0..12u8 {
            e.note_on(80 + i, 0, None, 1.0, 1.0, Some(0.1), &p);
            out.extend((0..97).map(|_| e.next_frame(&p, &env)[0]));
        }
        out.extend((0..4_000).map(|_| e.next_frame(&p, &env)[0]));
        let limit = sine_jump(110.0, sr, MAX_VOICES + 2);
        assert!(max_jump(&out) < limit, "jump {} (limit {limit})", max_jump(&out));
    }

    #[test]
    fn choke_does_not_click() {
        let sr = 48_000.0;
        let env = EnvParams::from_ms(10.0, 400.0, sr);
        for (sig, unison) in [
            (vec![sine(110.0, sr, 96_000)], 1),
            (vec![sine(110.0, sr, 96_000); 2], 1),
            (vec![sine(110.0, sr, 96_000)], 3),
            (vec![sine(110.0, sr, 96_000); 2], 4),
        ] {
            let p = HopParams { unison, detune: 10.0, width: 1.0, ..params(1.0, false) };
            for at in [5_000, 5_100, 5_200, 5_631] {
                let mut e = Engine::new();
                e.set_analysis(Box::new(Analysis::compute(&sig, 2048, sr)));
                e.note_on(60, 0, None, 1.0, 1.0, Some(0.1), &p);
                let mut out: Vec<[f32; 2]> = (0..at).map(|_| e.next_frame(&p, &env)).collect();
                e.choke(60, 0, None);
                assert_eq!(e.active_voices(), 0);
                out.extend((0..2_000).map(|_| e.next_frame(&p, &env)));
                for c in 0..OUT_CHANNELS {
                    let out: Vec<f32> = out.iter().map(|f| f[c]).collect();
                    // Copies panned to one side can play louder than one note there.
                    let playing = max_jump(&out[at - 1_000..at]);
                    let limit = sine_jump(110.0, sr, 1).max(playing) * 1.5;
                    let cut = max_jump(&out[at - 1..]);
                    assert!(cut < limit, "{unison} copies: jump {cut} (limit {limit})");
                    // Choke is still quick.
                    assert_eq!(rms(&out[at + 480..]), 0.0);
                }
            }
        }
    }

    #[test]
    fn drone_start_does_not_click() {
        let sr = 48_000.0;
        for pos in [0.1, 0.3003, 0.3006, 0.3009] {
            let mut e = engine_with(sine(110.0, sr, 96_000), 2048, sr);
            e.seek(pos);
            let p = params(1.0, true);
            let mut out = vec![0.0; 10];
            e.set_drone(true, &p);
            out.extend((0..4_000).map(|_| e.next_frame(&p, &EnvParams::from_ms(1.0, 400.0, sr))[0]));
            let limit = sine_jump(110.0, sr, 1) * 1.5;
            assert!(max_jump(&out) < limit, "jump {} at {pos} (limit {limit})", max_jump(&out));
        }
    }

    /// Correlation of two signals, -1..1.
    fn correlation(a: &[f32], b: &[f32]) -> f32 {
        let ab: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
        ab / (a.iter().map(|x| x * x).sum::<f32>() * b.iter().map(|x| x * x).sum::<f32>()).sqrt()
    }

    /// A drone of `sig` with `unison` copies, both channels after it settles.
    fn unison_drone(sig: &[f32], sr: f32, unison: usize, detune: f32, width: f32) -> [Vec<f32>; 2] {
        let mut e = engine_with(sig.to_vec(), 2048, sr);
        let p = HopParams { unison, detune, width, ..params(1.0, false) };
        e.set_drone(true, &p);
        let out: Vec<[f32; 2]> = (0..60_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)).collect();
        [0, 1].map(|c| out[8_000..56_000].iter().map(|f| f[c]).collect())
    }

    #[test]
    fn unison_copies_detune_and_pan_apart() {
        let sr = 48_000.0;
        // Two copies at full width: one on each side, 50 cents either way.
        let [l, r] = unison_drone(&sine(440.0, sr, 96_000), sr, 2, 50.0, 1.0);
        let down = 440.0 * 2f32.powf(-50.0 / 1200.0);
        let up = 440.0 * 2f32.powf(50.0 / 1200.0);
        assert!((zc_freq(&l, sr) - down).abs() < 3.0, "left {}", zc_freq(&l, sr));
        assert!((zc_freq(&r, sr) - up).abs() < 3.0, "right {}", zc_freq(&r, sr));
    }

    #[test]
    fn unison_keeps_the_level_and_width_only_widens() {
        let sr = 48_000.0;
        // A rich tone, so detuned copies don't simply beat.
        let sig: Vec<f32> = (0..96_000)
            .map(|i| (1..12).map(|h| 0.12 / h as f32 * (TAU * 110.0 * h as f32 * i as f32 / sr).sin()).sum())
            .collect();
        let [one, _] = unison_drone(&sig, sr, 1, 0.0, 0.0);
        for copies in 2..=MAX_UNISON {
            let [l, r] = unison_drone(&sig, sr, copies, 15.0, 0.0);
            assert_eq!(l, r, "no width, no stereo");
            let db = 20.0 * (rms(&l) / rms(&one)).log10();
            assert!(db.abs() < 2.5, "{copies} copies: {db:+.1} dB");
            let [l, r] = unison_drone(&sig, sr, copies, 15.0, 1.0);
            let both = 20.0 * ((rms(&l).powi(2) + rms(&r).powi(2)) / 2.0).sqrt().log10()
                - 20.0 * rms(&one).log10();
            assert!(both.abs() < 2.5, "{copies} copies wide: {both:+.1} dB");
            assert!(correlation(&l, &r) < 0.8, "{copies} copies: correlation {}", correlation(&l, &r));
        }
    }

    /// Power of `x` at `hz` (Goertzel).
    fn power_at(x: &[f32], hz: f32, sr: f32) -> f32 {
        let w = TAU * hz / sr;
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &v in x {
            let s0 = v as f64 + 2.0 * (w as f64).cos() * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        ((s1 * s1 + s2 * s2 - 2.0 * (w as f64).cos() * s1 * s2) / (x.len() as f64).powi(2)) as f32
    }

    /// A drone of A morphed towards B, left channel after it settles.
    fn morph_drone(a: Vec<f32>, b: Option<Vec<f32>>, sr: f32, p: HopParams) -> Vec<f32> {
        let mut e = engine_with(a, 2048, sr);
        if let Some(b) = b {
            e.set_analysis_b(Some(Box::new(Analysis::compute(&[b], 2048, sr))));
        }
        e.set_drone(true, &p);
        let out: Vec<f32> = (0..60_000).map(|_| e.next_frame(&p, &EnvParams::INSTANT)[0]).collect();
        out[8_000..56_000].to_vec()
    }

    #[test]
    fn morph_zero_or_no_b_is_just_a() {
        let sr = 48_000.0;
        let p = params(1.0, false);
        let alone = morph_drone(sine(440.0, sr, 96_000), None, sr, p);
        let with_b = morph_drone(sine(440.0, sr, 96_000), Some(sine(660.0, sr, 50_000)), sr, p);
        assert_eq!(alone, with_b);
        let no_b = morph_drone(sine(440.0, sr, 96_000), None, sr, HopParams { morph: 0.7, ..p });
        assert_eq!(alone, no_b);
    }

    #[test]
    fn blend_moves_from_a_to_b_without_a_dip() {
        let sr = 48_000.0;
        let a = morph_drone(sine(440.0, sr, 96_000), None, sr, params(1.0, false));
        let level = rms(&a);
        for (morph, share_b) in [(0.25, (0.05, 0.5)), (0.5, (0.3, 0.85)), (0.75, (0.5, 0.99)), (1.0, (0.95, 1.0))] {
            let p = HopParams { morph, ..params(1.0, false) };
            // B is shorter: it's read by relative position.
            let out = morph_drone(sine(440.0, sr, 96_000), Some(sine(660.0, sr, 50_000)), sr, p);
            let (pa, pb) = (power_at(&out, 440.0, sr), power_at(&out, 660.0, sr));
            let share = pb / (pa + pb);
            assert!(share > share_b.0 && share <= share_b.1, "morph {morph}: B has {share:.2} of the power");
            let db = 20.0 * (rms(&out) / level).log10();
            assert!(db.abs() < 1.0, "morph {morph}: {db:+.1} dB");
        }
    }

    #[test]
    fn b_moves_to_a_pitch() {
        let sr = 48_000.0;
        // B a fifth below; shifted up 7 semitones it lands on A's 440.
        let b = sine(440.0 * 2f32.powf(-7.0 / 12.0), sr, 96_000);
        let p = HopParams { morph: 1.0, morph_shift: 7.0, ..params(1.0, false) };
        let out = morph_drone(sine(440.0, sr, 96_000), Some(b), sr, p);
        assert!((zc_freq(&out, sr) - 440.0).abs() < 3.0, "{}", zc_freq(&out, sr));
    }

    #[test]
    fn colour_keeps_a_partials_under_b_formants() {
        let sr = 48_000.0;
        // A: bright, every harmonic at the same level. B: dull, the same pitch rolled off.
        let tone = |roll: f32| -> Vec<f32> {
            (0..96_000)
                .map(|i| {
                    (1..30)
                        .map(|h| 0.05 / (h as f32).powf(roll) * (TAU * 110.0 * h as f32 * i as f32 / sr).sin())
                        .sum()
                })
                .collect()
        };
        let bright = |x: &[f32]| power_at(x, 2_200.0, sr) / power_at(x, 220.0, sr);
        let a = morph_drone(tone(0.0), None, sr, params(1.0, false));
        let p = HopParams { morph: 1.0, morph_colour: true, ..params(1.0, false) };
        // B an octave higher: its partials must not come through in Colour.
        let b: Vec<f32> = (0..96_000)
            .map(|i| (1..15).map(|h| 0.05 / (h as f32).powf(2.5) * (TAU * 220.0 * h as f32 * i as f32 / sr).sin()).sum())
            .collect();
        let out = morph_drone(tone(0.0), Some(b), sr, p);
        assert!(bright(&out) < bright(&a) * 0.05, "{} vs {}", bright(&out), bright(&a));
        // A's 110 Hz is still there (B has nothing at 110).
        assert!(power_at(&out, 110.0, sr) > 0.1 * power_at(&out, 220.0, sr));
    }
}
