# Local patch

Source: crates.io `clap-wrapper` 0.3.1, unchanged except one line.

`external/clap-wrapper/src/detail/auv2/auv2_shared.mm`: `auv2shared_mm_request_resize` resized the AU's view and then returned `false`. nih_plug_egui took the `false` as a refusal and kept the editor at its old size and zoom, while the host (Live) had already resized its window to the view, so the editor was cut off or left a gap. It now returns `true`.

## Text of the current value (WEIRD FILTER, 2026-12-21)

`kAudioUnitProperty_ParameterStringFromValue` with a null `inValue` asks for the text of the parameter's current value. The wrapper read the null pointer and crashed the host (`AUParameter.string(fromValue: nil)` does this). It now reads the current value.

## Values after loading (2026-12-30)

`external/clap-wrapper/src/wrapasauv2.cpp`, `RestoreState`: after a project was loaded the plugin had the right values, but the host still read the ones from before (`AudioUnitGetParameter`). The wrapper keeps its own copy, and it was only refreshed when the plugin asked for a rescan. `readValuesBack()` now copies the values, and only the values, as soon as the state is loaded.

`build.rs` also watches `external/clap-wrapper/src`. It only watched itself, so a change in the C++ was not compiled when an older build was lying around.
