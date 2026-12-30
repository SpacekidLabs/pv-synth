# Third-party components

- NIH-plug: ISC. Pinned to de421011f41a6d10fc8c7a6084e4f4dee0143683. `nih_plug` and `nih_plug_derive` are vendored in `vendor/nih_plug/` with one fix, and `nih_plug_egui` in `vendor/nih_plug_egui/` with small changes (see their `PVSYNTH-PATCH.md`). https://github.com/robbert-vdh/nih-plug
- vst3-sys (selected by NIH-plug): GPL-3.0-or-later. This is why the plugins are distributed under the GPL. https://github.com/robbert-vdh/vst3-sys
- egui: MIT or Apache-2.0. https://github.com/emilk/egui
- egui-baseview: MIT, copyright Billy Messenger. Vendored in `vendor/egui-baseview/` with its licence and small changes marked `PVSYNTH patch`. https://github.com/BillyDM/egui-baseview
- baseview: MIT or Apache-2.0. Vendored in `vendor/baseview/` with its licences, file drops on Linux and crash fixes added (see its `PVSYNTH-PATCH.md`). https://github.com/RustAudio/baseview
- Symphonia (audio decoding): MPL-2.0, used unmodified. The source of the exact versions is on crates.io, and the repository is https://github.com/pdeljanov/Symphonia. The published 0.5 crates leave out the licence file, so its text is in `licenses/MPL-2.0.txt`.
- RustFFT, RealFFT: MIT or Apache-2.0 (RustFFT), MIT (RealFFT). https://github.com/ejmahler/RustFFT, https://github.com/HEnquist/realfft
- The AU (macOS): the clap-wrapper crate 0.3.1 (MIT or Apache-2.0), which compiles free-audio clap-wrapper and the CLAP headers (MIT), Apple's AudioUnitSDK (Apache-2.0) and ghc::filesystem (MIT) into the library. Vendored in `vendor/clap-wrapper/` with one line changed (see its `PATCH.md`). https://github.com/blepfx/clap-wrapper-rs
- MTS-ESP client SDK: permissive ODDSound licence, vendored unmodified at commit f214739b8832e7f297cb9970d0c0efbf783f1462. https://github.com/ODDSound/MTS-ESP. Sources and licence are in `vendor/mts-esp/`; the optional shared libMTS runtime is installed separately.

The interface uses egui's bundled fonts:

- Ubuntu Light: Ubuntu Font Licence 1.0
- Noto Emoji: SIL Open Font License 1.1
- Hack: MIT, with parts under the Bitstream Vera licence
- emoji-icon-font: MIT

These are the main components. [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) lists every library compiled into the plugins, with the licence texts; `scripts/third-party-licenses.py` writes it. No proprietary graphics or font files are included.
- Space Mono 400 (latin subset), by Colophon Foundry: SIL Open Font License 1.1. `assets/fonts/space-mono-latin-400-normal.ttf`, built into the editor for the SpaceKidLabs logo; licence in `licenses/OFL-1.1-SpaceMono.txt`.
