# PV Synth

**A real-time phase vocoder instrument (VST3 / CLAP / AU) written in Rust.** Load a sample, scrub through it, freeze any moment into an endless drone, play it chromatically from MIDI, morph it into a second sample, and dial phase coherence from crisp to a smeared, PaulStretch-style wash.

![PV Synth playing three notes](docs/screenshot-notes.png)

Inspired by Cameron Thomas's ADC 2025 talk *"It's Just a Phase – Exploring Synthesis With the Phase Vocoder"*. Most phase vocoders are offline time-stretchers; this one is built as a playable instrument.

## Features

- **Scrub and stretch in real time.** Set the playhead with Position, or drag across the waveform. Speed runs from −4× to +4×, so you can play backwards or stand still.
- **Loop region.** Play just a part of the sample, as a loop, ping-pong or one-shot, forwards or backwards.
- **Gestures.** Record a scrub and let notes and the drone play it back, in sync with the host or free. Spread makes a chord's notes drift apart.
- **Freeze.** Holds the current spectral frame indefinitely. Each bin keeps rotating at its own measured frequency, so a frozen sound stays alive without beating or cancelling.
- **Transient preservation.** Onsets found in the sample re-align the phases across frequency, so attacks stay sharp instead of smearing.
- **Noise and smear controls.** Quiet bins can get random phase for natural-sounding air (Noise). Smear blends from a coherent phase vocoder to fully diffuse spectral wash.
- **Polyphonic playback.** Up to 8 voices, pitch-shifted relative to a root note with peak-locked shifting. Includes attack/release, pitch bend and retrigger-at-position.
- **Unison.** Up to 4 copies per note, detuned up to 50 cents and spread across the stereo field, at the same loudness as one.
- **Spectral morph.** Load a second sample (B) and morph into it in the spectrum: formants glide from one sound to the other while both sets of partials blend, with no level dip in the middle. Or keep A's partials and only take on B's colour. B is tuned to A automatically.
- **FX tab.** Five slots after the synth for SpaceKidLabs' five free effects (**DIODE**, **PHASER**, **CHORUS**, **DELAY**, **REVERB**), in any order. The on-screen piano stays playable below. With nothing in a slot PV Synth sounds as before.
- **MOD tab.** Two LFOs, an envelope, 16 steps, random, the recorded gesture, velocity and the mod wheel, on 13 targets in one matrix.
- **Sounds.** 40 factory sounds. 24 are one-note textures full of movement, made with other SpaceKidLabs synths (BIRD, GENDY, ALIAS, ZETA, COIL, FERRO, KELP, LOSSY); 16 more use the MOD tab for rhythms, basses, plucks and moving chords. And your own: a saved sound keeps its samples, so it never depends on the original files.
- **Formants stay put.** Shifted notes keep the sample's spectral envelope, so voices don't turn into chipmunks or giants. The Formant knob moves the envelope on its own.
- **MTS-ESP tuning.** Notes follow an MTS-ESP master, including notes already held. The drone follows it too. Without one everything plays in equal temperament.
- **Velocity** can move a note's start, smear it, change its brightness or morph it, in either direction.
- **Drag and drop** WAV, FLAC, AIFF, MP3 or OGG files straight onto the window.
- **Drone mode.** One always-on voice, tunable and bendable, with no MIDI notes needed (the Mode parameter, from your DAW).
- **Real-time-safe audio thread.** No allocations, locks or file I/O while processing. Samples are analysed on a background thread and handed over through lock-free queues.

| Frozen drone with smear | Signature FX tab |
|---|---|
| ![Drone mode, frozen, with noise and smear](docs/screenshot-freeze.png) | ![Signature FX tab](docs/screenshot-fx.png) |

## Install

You need a Mac (Apple Silicon or Intel) and a DAW that hosts VST3, CLAP or Audio Unit (AU) instruments, so Logic Pro and GarageBand work too. Windows test builds (VST3 + CLAP) are on the [windows-test](https://github.com/SpacekidLabs/pv-synth/releases/tag/windows-test) pre-release.

1. Download `PV-Synth-<version>-universal.pkg` from [Releases](https://github.com/SpacekidLabs/pv-synth/releases).
2. Open it and follow the installer. It is signed with SpaceKidLabs' Apple Developer ID and notarized by Apple.
3. Rescan plugins in your DAW. PV Synth shows up as an instrument, by *SpaceKidLabs*.

It installs the three plugins and the factory sounds' samples, and nothing else:

- `/Library/Audio/Plug-Ins/VST3/PV Synth.vst3`
- `/Library/Audio/Plug-Ins/CLAP/PV Synth.clap`
- `/Library/Audio/Plug-Ins/Components/PV Synth.component` (the AU)
- `/Library/Application Support/SpaceKidLabs/PV Synth/Sounds/`

**To uninstall**, delete those and rescan. If you also copied an earlier build into `~/Library/Audio/Plug-Ins/` by hand, remove it, or your DAW lists PV Synth twice.

### Tested with

| Host | Format | Result |
|---|---|---|
| Ableton Live (macOS) | VST3 | Works: loading samples, save and reopen, automation, NOTES and DRONE |
| `auval` (macOS) | AU | Passes Apple's Audio Unit validation |

The AU hasn't been tried in Logic Pro or GarageBand yet, and the CLAP not in a CLAP host. Reports from other DAWs are welcome.

## Playing it

1. **Load a sample.** Drop a file onto the window or click **Load sample…** (under the waveform). The audio itself is saved with your project, so it reopens even if the file moves or is deleted.
2. **Play notes.** MIDI notes start voices, transposed relative to **Root**. (The Mode parameter, set from your DAW, switches to **Drone**: one voice plays continuously, at the sample's own pitch until you turn **Pitch**.)
3. **Move through the sound.** Click or drag the waveform to set Position (the orange marker). Speed sets how fast the playhead travels, and **❄ Freeze** stops it while the sound keeps going.

Or start from a sound: the browser in the header lists the factory sounds by category, and **Save current sound…** keeps yours. **Init**, at the top, clears everything: no sample, every control at its default.

The window can be resized from its bottom-right corner. A new PV Synth opens at the size you last set; a saved project opens at its own.

### Morph

1. Drop a second file onto the **B** strip under the waveform. It's saved with the project like the first one.
2. Turn **MORPH** from 0 % (only A) to 100 % (only B). B is read at the same relative point as A, so samples of different lengths line up, and it's moved to A's pitch.
3. **BLEND** mixes both samples' partials under formants that glide from A's to B's. **COLOUR** keeps A's partials and movement and only takes on B's formants: A, sung through B.
4. **VEL** lets harder notes (or, below zero, softer ones) morph further.

**Remove** takes B away. Without a B, Morph does nothing.

### Gestures

1. Click **⏺ REC GESTURE** (top right of the waveform), drag across the waveform and let go. The movement and its timing become the gesture, and the loop region is set to the stretch it covers.
2. Play. Each note follows the gesture from its own start, and so does the drone. **PLAY GESTURE** switches it on and off, and the length beside it (SYNC beats or FREE seconds) sets how long one pass takes.
3. Next to it, **FREE** or **SYNC** sets the length in seconds or in beats. The drone, and notes without Retrigger, stay on the host's beats while it plays.

The gesture fills the loop region, so moving the region moves the gesture. Loop mode, Speed and Freeze work on it as well; Position doesn't, except while recording. It's saved with the project and drawn on the waveform, with time running downwards.

### FX tab

Click **FX** at the top right of the screen (next to **SYNTH**). Five slots after the synth, empty until you add something. The on-screen piano stays below, so you can play while you set them.

- Click an empty slot (**+ ADD EFFECT**) to add **DIODE** (diode fuzz from ODD DIODE), **PHASER** (sweeping notches), **CHORUS** (bucket-brigade chorus), **DELAY** (tape, BBD, dub, reverse and bounce) or **REVERB** (room, hall, spring, bloom and moving).
- Drag a strip by its name to change the order, click **ON / OFF** to bypass it, or **×** to take it out.
- Every effect knob, mode, mix and on/off can be automated, and the rack is saved with the project and with your own `.pvsound` sounds.

### MOD tab

Click **MOD** at the top right of the screen. Rows are what moves, columns are what is moved, and a cell says how far: 100 % is the knob's whole range, 12 semitones for PITCH and the whole loop for POSITION.

![MOD tab](docs/screenshot-mod.png)

- **Cells.** Click an empty one for +50 %. Drag up or down, or scroll, to change it. Double-click for 0. Every cell can be automated.
- **Sources.** Click a name to open it below. **LFO 1**, **LFO 2**, **STEPS**, **RANDOM** and **GESTURE** run in Hz (**FREE**) or beats (**SYNC**), and start with each note (**PER NOTE**) or run once for all of them (**ALL**). Draw **STEPS** with the mouse. **WHEEL** is the mod wheel (CC 1).
- **DRIVE** and **DELAY MIX** move the DIODE and DELAY in the FX tab. An effect has one setting for all notes, so it follows the newest note.
- A dimmed column has nothing to move, such as MORPH without a sample B.

### On-screen piano

PV Synth has no computer-keyboard mode of its own: every key goes to your DAW, so use the DAW's (for example Ableton's computer MIDI keyboard).

You can also click or glide across the on-screen piano. Clicking lower on a key plays louder.

### Controls

Every control is a host-automatable parameter. Knobs: drag up or down, hold **Shift** for fine control, scroll to nudge, double-click to reset. A knob shows its value while you hover or turn it.

| Section | Control | What it does |
|---|---|---|
| **Time** | Position | Where the playhead sits in the sample, and where retriggered notes start |
| | Speed | Playhead rate, −4× to +4×. 0 = stand still and scrub by hand |
| | Freeze | Hold the current frame while phases keep spinning |
| | Loop mode | What happens at the end of the loop region: loop, ping-pong or one-shot (play once and stop). A one-shot drone plays again when you scrub it or switch it on again |
| | Spread | How far the notes of a chord drift apart on a gesture, in phase, speed and range. At 0 they match |
| **Phase** | Transients | How strong an onset must be to re-align phases. 0 = off, 100 % = every detected onset |
| | Noise | Bins quieter than this fraction of the frame's loudest bin get random phase |
| | Smear | Blend from a coherent phase vocoder (0 %) to fully randomised phase (100 %) |
| **Voice** | Poly / Mono | Poly: every note its own voice. Mono: one voice; a note played while another is held moves it there without starting again, and letting go goes back to the note still held |
| | Attack / Release | Note fade-in and fade-out |
| | Glide | Time to slide from the last note to the new one (0 = jump), in Poly and Mono |
| | Root | The note that plays the sample at its original pitch |
| | Pitch | Drone mode, in place of Root: the drone's pitch in semitones from Root |
| | Formant | Moves the spectral envelope up or down, for notes, drone and freeze. At 0 it stays where the sample has it |
| | Fine | Fine tuning in cents (±100), for notes and the drone. Hold **Shift** while turning Root (or Pitch in Drone mode) to change it; the knob then shows the cents |
| | Gain | Output level. A safety limiter after it keeps the output under -0.3 dBFS, so it never clips |
| **Unison** | 1–4 | Copies each note plays. 1 = off. Taken when a note starts |
| | Detune | Cents between the outermost copies and the note, 0–50 |
| | Width | How far apart the copies are panned, 0–100 % |
| **B strip** | Morph | 0 % = sample A, 100 % = sample B |
| | Blend / Colour | Blend both samples' partials, or colour A with B's formants |
| | Vel | Velocity to Morph: harder notes morph further; below zero, softer ones do |
| **Screen** | Bend | Pitch-bend range in semitones, for notes and the drone |
| | Mode | NOTES or DRONE; a DAW parameter only, not in the window |
| | FFT | 2048 (tighter in time) or 4096 (smoother, better for drones). Changing it re-analyses the sample |
| **Velocity** | Start | Harder notes start later in the loop region; below zero, softer notes do. Needs Retrigger |
| | Smear | Harder notes are more smeared; below zero, softer notes are |
| | Bright | Harder notes are brighter and softer ones darker; below zero, the other way round |
| *(Retrigger)* | | On by default: each note starts its own playhead at Position. Off: notes follow the shared playhead. Automatable in your DAW; not shown in the GUI |

On the waveform:
- **Black line:** the shared playhead. It turns green when frozen.
- **Blue lines:** individual note playheads.
- **Orange marker:** Position.
- **Black triangles:** start and end of the loop region. Drag them.
- **Purple line:** the recorded gesture.
- **Orange ticks:** onsets that will re-align phase at the current Transients setting.

## How it works

**Analysis** runs on a background thread when a sample loads (`src/analysis.rs`):
1. **STFT:** Hann window, N = 2048 or 4096, hop N/4 (75 % overlap).
2. For every frame and bin it stores:
   - the magnitude
   - the **horizontal phase gradient**: how far the phase advances over one hop, unwrapped around the bin's centre frequency, which encodes each partial's true frequency
   - the **vertical phase gradient**: the phase difference from the previous bin, used to rebuild phase relationships at onsets
3. **Spectral envelope:** a smooth curve over the partials' peaks (true envelope, by cepstral smoothing), kept per frame.
4. **Onsets** come from log spectral flux with an adaptive threshold and peak picking.

**Synthesis** runs on the audio thread, per voice, every hop (`src/engine.rs`):
1. Advance the fractional playhead, then interpolate magnitudes and phase advances between the two nearest frames.
2. **Horizontal integration:** `phase[k] += Δθ_t[k]`. This also runs while frozen, which is what keeps a frozen frame sounding like a steady tone instead of a buzz.
3. **Vertical reset at onsets:** when the playhead crosses an onset, phases are rebuilt bin by bin from the vertical gradient, which removes transient smearing.
4. **Pitch shift:** peak-locked bin shifting (Laroche & Dolson). Every bin in a spectral peak's region moves by the same whole number of bins, keeping the peak's shape, and its phase advance is scaled to the new frequency.
5. **Formants:** each moved bin gives up the envelope at its old place and takes on the one at its new place. The frame's power stays the same.
6. **Noise / Smear:** randomise quiet bins and/or add random phase to every bin.
7. **Resynthesis:** inverse real FFT, synthesis window, overlap-add.

New notes pre-fill their first few frames so they start at full level within about a millisecond, instead of fading in over a whole window.

**Unison** copies share the note's analysis and run steps 1–7 each, with their own phases (random at the start), reading about 3 ms behind one another, detuned and panned equal-power, at 1/√copies.

**Morph** happens between steps 1 and 2. Sample B's frame is read at the same relative position and its partials are moved to A's pitch. Both spectra are split into envelope and fine structure:
- The envelope is interpolated in the log domain, so formants glide.
- **Blend** pulls each side's partials towards that envelope (by at most 12 dB) and mixes them by power, keeping the frame's power between A's and B's. Each bin takes its phase advance from the stronger side, and the bins around each peak are phase-locked to it (identity phase locking), so the blend resynthesises as one sound.
- **Colour** keeps A's partials and phases under the moving envelope.

## Project layout

```
src/
  lib.rs           plugin definition, parameters, MIDI and editor note handling, sample loading
  engine.rs        real-time voices: playhead, phase accumulation, pitch shift, overlap-add
  analysis.rs      offline STFT, phase gradients, onset detection
  gesture.rs       the recorded scrub
  modulation.rs    the MOD tab's sources, matrix and parameters
  mod_page.rs      the MOD tab
  library.rs       the sounds: factory list (Sounds/factory.json), user sounds, save and load
  pitch.rs         guesses a sample's root note
  tuning.rs        MTS-ESP client
  stft.rs          window, FFT wrapper, phase wrapping
  loader.rs        audio decoding (symphonia) and resampling
  embed.rs         lossless storage of the sample in the project
  editor.rs        egui editor: waveform, knobs, piano, drag and drop
  editor/screenshots.rs  offscreen renderer that produces the README screenshots
  main.rs          optional standalone app
vendor/egui-baseview/    egui-baseview with a small patch (see below)
tests/                   loads a WAV and plays it in both modes; checks that playing never allocates
vendor/mts-esp/          ODDSound's MTS-ESP client
xtask/                   nih-plug bundler
```

### The vendored egui-baseview

`vendor/egui-baseview` is egui-baseview (the GUI library nih-plug uses for egui) with three small changes, marked `PVSYNTH patch`:
- Forwards OS drag-and-drop to egui.
- Takes keyboard focus when the editor is clicked (for typing a sound's name).
- Passes every key back to the host unless a text field is being edited.

It's wired in with a `[patch]` entry in `Cargo.toml`.

## Build from source

You'll need [Rust](https://rustup.rs) (stable) and a C++ compiler (Xcode Command Line Tools on macOS).

```bash
git clone https://github.com/SpacekidLabs/pv-synth.git
cd pv-synth
cargo xtask bundle pvsynth --release
```

This produces `target/bundled/PV Synth.vst3` and `target/bundled/PV Synth.clap`. On macOS, `/usr/bin/python3 scripts/bundle-au.py` then wraps the CLAP as `target/bundled/PV Synth.component` (the AU). Copy them to your plugin folders and rescan:

```bash
cp -R "target/bundled/PV Synth.vst3" ~/Library/Audio/Plug-Ins/VST3/
cp -R "target/bundled/PV Synth.clap" ~/Library/Audio/Plug-Ins/CLAP/
cp -R "target/bundled/PV Synth.component" ~/Library/Audio/Plug-Ins/Components/
```

Factory sounds look for their samples in the installer's folder, then in this repository's `Sounds/`, so a build from source finds them.

To build the universal installer: `rustup target add aarch64-apple-darwin x86_64-apple-darwin` once, then `scripts/make-pkg.sh` (output in `target/pkg/`). Run `python3 scripts/third-party-licenses.py` after changing dependencies.

Windows and Linux builds from source are untested. The code is cross-platform, but nobody has tried them yet.

### Development

```bash
cargo test --release                                   # DSP and WAV playback tests
cargo build --features assert_process_allocs           # panics if the audio thread allocates (debug builds)
cargo run --release --features standalone --bin pvsynth_standalone   # try it without a DAW
cargo test --release render_readme_screenshots -- --ignored          # regenerate docs/*.png
```

The standalone build can preload a sample: set `PVSYNTH_SAMPLE=/path/to/file.wav` before running it.

The README screenshots are rendered offscreen from the real editor code with a small software rasterizer, so they need no window or GPU and always match the current GUI.

## Limitations

- Samples are capped at 180 s each (A and B). The spectral tables are about 3 × frames × bins × channels floats, so a long stereo file at FFT 4096 can use a few hundred MB.
- The sample is stored in the project: about 25 MB for 3 minutes of 16-bit stereo, less for MP3 and OGG, more for 24-bit and float files.
- Mono or stereo only. Files with more channels are folded down to stereo.
- Aftertouch and the mod wheel aren't mapped yet.
- No Linux build, and Windows is a test build so far.

## Credits

- Cameron Thomas, *It's Just a Phase – Exploring Synthesis With the Phase Vocoder* (ADC 2025)
- [nih-plug](https://github.com/robbert-vdh/nih-plug) · [egui](https://github.com/emilk/egui) · [egui-baseview](https://github.com/BillyDM/egui-baseview) · [realfft](https://github.com/HEnquist/realfft) · [symphonia](https://github.com/pdeljanov/Symphonia)
- [MTS-ESP](https://github.com/ODDSound/MTS-ESP) client by ODDSound (licence in `vendor/mts-esp/`)
- A. de Cheveigné & H. Kawahara, *YIN, a fundamental frequency estimator for speech and music* (2002)
- A. Röbel & X. Rodet, *Efficient spectral envelope estimation and its application to pitch shifting and envelope preservation* (2005)
- J. Laroche & M. Dolson, *Improved phase vocoder time-scale modification of audio* (1999)

## License

Copyright (C) 2026 PV Synth contributors. GPL-3.0-or-later (version 3 or, at your option, any later version), without any warranty. See [LICENSE](LICENSE). What PV Synth is built with is in [THIRD_PARTY.md](THIRD_PARTY.md), and the full licence texts are in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). Both texts are inside each plugin, in `Contents/Resources`, from 0.2.1 on.
