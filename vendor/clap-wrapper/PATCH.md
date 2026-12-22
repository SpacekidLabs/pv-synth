# Local patch

Source: crates.io `clap-wrapper` 0.3.1, unchanged except one line (the same patch as KELP's, kelp#25).

`external/clap-wrapper/src/detail/auv2/auv2_shared.mm`: `auv2shared_mm_request_resize` resized the AU's view and then returned `false`. nih_plug_egui took the `false` as a refusal and kept the editor at its old size and zoom, while the host (Live) had already resized its window to the view, so the editor was cut off or left a gap. It now returns `true`.

## Text of the current value (WEIRD FILTER, 2026-12-21)

`kAudioUnitProperty_ParameterStringFromValue` with a null `inValue` asks for the text of the parameter's current value. The wrapper read the null pointer and crashed the host (`AUParameter.string(fromValue: nil)` does this). It now reads the current value.
