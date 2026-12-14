# Local patches

Source: https://github.com/BillyDM/egui-baseview (the revision nih_plug_egui pins).

- **File drop**: OS drag-and-drop events (which baseview already supports on macOS and Windows) are forwarded into egui's hovered and dropped files.
- **Musical typing**: keys are matched by physical position, keys the editor doesn't use go back to the host, and a click in the editor takes keyboard focus (macOS and Windows only: baseview's X11 `has_focus`/`focus` are `unimplemented!()` and panicked the window on Linux, pv-synth#34).
- **Zoom** (same as GENDY's): egui's zoom factor (`Context::set_zoom_factor`) is honoured. The screen rect, pointer positions and pixel scroll deltas are divided by it, and rendering uses the native pixels per point times the zoom. PV Synth sets the zoom from the window width, so the whole editor scales when the window is resized. When the zoom changes while the pointer is still, egui's pointer position is moved to match.

Windows keyboard focus: the window takes focus only while a text field is being edited and hands it back to the host window afterwards (`src/windows_focus.rs`), so the DAW keeps the spacebar and the computer keyboard. Upstream's `windows_keyboard_workaround` grabbed focus after every click.
