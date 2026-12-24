# Local patch

Source: https://github.com/RustAudio/baseview at 9a0b42c09d712777b2edb4c5e0cb6baf21e988f0 (MIT or Apache-2.0). The examples, the workspace and the dev-dependencies are left out.

**File drops on Linux** (pv-synth#36). Upstream sends `DragEntered`, `DragMoved`, `DragLeft` and `DragDropped` on macOS and Windows only at this revision. Here the X11 window is an XDND drop target too, for `text/uri-list` (files):

- `src/xdnd.rs`: the messages, the file list and the state of a drag, without X. Its tests run on macOS too.
- `src/x11/drag_n_drop.rs`: the X side. Small hooks in `src/x11/event_loop.rs`, `window.rs` and `xcb_connection.rs`.

It follows the X11 drop support that upstream added later (RustAudio/baseview#187). Differences: every position is answered at once, as the protocol asks; a source that refuses, goes silent or is destroyed ends the drag; the action is what the window's handler chose (copy), never the move a file manager may ask for; one unreadable line doesn't throw away the other files.

Used by `vendor/egui-baseview` and `vendor/nih_plug_egui` through a path, not through `[patch]`: that would also replace the other baseview revision, which NIH-plug's standalone uses.

Limit: a program that drags files looks for the drop target itself. Qt programs (Dolphin) search the windows inside a window. GTK programs (Nautilus) and GNOME on Wayland only look at the outermost one, which belongs to the DAW, so there the drop reaches the plugin only if the DAW passes it on (`XdndProxy`, or by sending the messages on). The patch doesn't touch the DAW's windows. Not tested on a real Linux computer yet.

Tests:

    cargo test --manifest-path vendor/baseview/Cargo.toml --lib
