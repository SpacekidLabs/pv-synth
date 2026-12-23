# Local patch

Source: https://github.com/robbert-vdh/nih-plug (`nih_plug`, `nih_plug_derive`) at de421011f41a6d10fc8c7a6084e4f4dee0143683. The workspace and release profile are cut from `Cargo.toml`.

The `AsyncExecutor` given to `Plugin::editor()` holds the wrapper weakly (`src/wrapper/vst3/inner.rs`, `src/wrapper/clap/wrapper.rs`). Upstream held it strongly. The wrapper owns the editor, so an editor that keeps the executor, as PV Synth's does to load samples, kept its own instance alive: it was never freed, and on Windows its window and background thread outlived the unloaded DLL, which crashed pluginval at "Open plugin (cold)" (website#269).

All instances of a plugin share one worker thread for `execute_background` (`src/event_loop/background_thread.rs`). Upstream's worker ended itself at a task whose instance was gone. If that was the last instance, telling the worker to stop then panicked, which aborted the host; if others were open, their samples no longer loaded. The worker now skips such a task and carries on, and stopping it can no longer panic (#42). The tests at the end of that file cover it. They need their own copy, because this folder isn't in PV Synth's workspace:

    cp -R vendor/nih_plug /tmp/nih_plug && printf '\n[workspace]\n' >> /tmp/nih_plug/Cargo.toml
    cargo test --manifest-path /tmp/nih_plug/Cargo.toml --lib background_thread

Nothing else is changed.
