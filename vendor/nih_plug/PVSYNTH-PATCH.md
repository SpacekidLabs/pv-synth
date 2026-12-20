# Local patch

Source: https://github.com/robbert-vdh/nih-plug (`nih_plug`, `nih_plug_derive`) at de421011f41a6d10fc8c7a6084e4f4dee0143683. The workspace and release profile are cut from `Cargo.toml`.

The `AsyncExecutor` given to `Plugin::editor()` holds the wrapper weakly (`src/wrapper/vst3/inner.rs`, `src/wrapper/clap/wrapper.rs`). Upstream held it strongly. The wrapper owns the editor, so an editor that keeps the executor, as PV Synth's does to load samples, kept its own instance alive: it was never freed, and on Windows its window and background thread outlived the unloaded DLL, which crashed pluginval at "Open plugin (cold)" (website#269). Nothing else is changed.
