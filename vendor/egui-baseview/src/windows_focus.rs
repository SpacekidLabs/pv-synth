//! Local patch: hand keyboard focus back to the host window once text editing ends.
use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};
use winapi::shared::windef::HWND;
use winapi::um::winuser::{GetParent, SetFocus};

pub(crate) fn give_back(window: &baseview::Window<'_>) {
    if let RawWindowHandle::Win32(handle) = window.raw_window_handle() {
        // SAFETY: the handle is this plugin's own live window; GetParent and SetFocus
        // only read it, and a null parent is checked.
        unsafe {
            let parent = GetParent(handle.hwnd as HWND);
            if !parent.is_null() {
                SetFocus(parent);
            }
        }
    }
}
