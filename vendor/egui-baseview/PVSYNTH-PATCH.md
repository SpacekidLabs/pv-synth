# Local patches

Source: https://github.com/BillyDM/egui-baseview (the revision nih_plug_egui pins).

- **File drop**: OS drag-and-drop events (which baseview already supports on macOS and Windows) are forwarded into egui's hovered and dropped files.
- **Musical typing**: keys are matched by physical position, keys the editor doesn't use go back to the host, and a click in the editor takes keyboard focus (macOS and Windows only: baseview's X11 `has_focus`/`focus` are `unimplemented!()` and panicked the window on Linux, pv-synth#34).
- **Zoom** (same as GENDY's): egui's zoom factor (`Context::set_zoom_factor`) is honoured. The screen rect, pointer positions and pixel scroll deltas are divided by it, and rendering uses the native pixels per point times the zoom. PV Synth sets the zoom from the window width, so the whole editor scales when the window is resized. When the zoom changes while the pointer is still, egui's pointer position is moved to match.

Windows keyboard focus: the window takes focus only while a text field is being edited and hands it back to the host window afterwards (`src/windows_focus.rs`), so the DAW keeps the spacebar and the computer keyboard. Upstream's `windows_keyboard_workaround` grabbed focus after every click.

# Pace patch

The window is no longer worked out and drawn on every tick of its timer (66 times a second). `src/pace.rs` decides: at once after the mouse, a key, a drop or a resize; as fast as the editor asks while the picture changes; about ten times a second once nothing has moved for 0.4 s. A picture that didn't change goes to the GPU only twice a second. The vendored nih_plug_egui no longer asks for a redraw on every tick. Tests: `cargo test -p egui-baseview`.

# Letters patch

2026-12-29: `src/renderer/opengl/renderer.rs` sends the whole sheet of letters to the graphics card once more, a moment after letters were added to it. In 1 of about 130 openings of a window on a Mac the added letters never showed (the digits of a new preset's values were missing for as long as the window was open). The cause is not known; every upload that was read back was complete. Tested by throwing the uploads away on purpose: the letters are back within a second.
