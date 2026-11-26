//! Standalone build of PV Synth, for playing without a DAW:
//! `cargo run --release --features standalone --bin pvsynth_standalone`
use nih_plug::prelude::*;
use pvsynth::PvSynth;

fn main() {
    nih_export_standalone::<PvSynth>();
}
