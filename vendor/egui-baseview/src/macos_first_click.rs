//! Local patch (ALIAS, 2026-12-11): the click that brings a plugin window to the front in
//! Ableton Live never reaches the view: baseview only sees `Focused`, with no press and no
//! release, so every button needed two clicks after working in Live. When focus arrives
//! from a left click in this window, the editor sends egui that press itself, and the
//! release once the button is up.
use objc::runtime::{Object, Sel};
use objc::{class, msg_send, sel, sel_impl, Message};
use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};

const LEFT_MOUSE_DOWN: u64 = 1;
const LEFT_MOUSE_UP: u64 = 2;

/// Whether the left mouse button is held right now.
pub(crate) fn left_down() -> bool {
    // SAFETY: a class method of NSEvent that only reads the current button state.
    let buttons: usize = unsafe { msg_send![class!(NSEvent), pressedMouseButtons] };
    buttons & 1 == 1
}

/// Whether the event AppKit is handling right now is a left click in `window`'s own window.
pub(crate) fn focused_by_click(window: &baseview::Window<'_>) -> bool {
    let RawWindowHandle::AppKit(handle) = window.raw_window_handle() else {
        return false;
    };
    let view = handle.ns_view as *mut Object;
    if view.is_null() {
        return false;
    }
    // SAFETY: the view is this plugin's own live NSView; currentEvent, window and type
    // only read, and every pointer is checked for null.
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let event: *mut Object = msg_send![app, currentEvent];
        if event.is_null() {
            return false;
        }
        let kind: u64 = match (*event).send_message(Sel::register("type"), ()) {
            Ok(kind) => kind,
            Err(_) => return false,
        };
        if kind != LEFT_MOUSE_DOWN && kind != LEFT_MOUSE_UP {
            return false;
        }
        let event_window: *mut Object = msg_send![event, window];
        let own_window: *mut Object = msg_send![view, window];
        !event_window.is_null() && event_window == own_window
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    x: f64,
    y: f64,
}

// SAFETY: matches CGPoint / NSPoint on 64-bit macOS (two doubles).
unsafe impl objc::Encode for Point {
    fn encode() -> objc::Encoding {
        unsafe { objc::Encoding::from_str("{CGPoint=dd}") }
    }
}

/// Where the mouse is now, in the view's own (flipped) coordinates, the same as baseview's
/// `CursorMoved`. Live keeps the drag events of the click it kept, so a drag that starts
/// with that click is followed this way instead.
pub(crate) fn pointer_in_view(window: &baseview::Window<'_>) -> Option<(f64, f64)> {
    let RawWindowHandle::AppKit(handle) = window.raw_window_handle() else {
        return None;
    };
    let view = handle.ns_view as *mut Object;
    if view.is_null() {
        return None;
    }
    // SAFETY: the view is this plugin's own live NSView; these calls only convert points.
    unsafe {
        let ns_window: *mut Object = msg_send![view, window];
        if ns_window.is_null() {
            return None;
        }
        let screen: Point = msg_send![class!(NSEvent), mouseLocation];
        let in_window: Point = msg_send![ns_window, convertPointFromScreen: screen];
        let nil: *mut Object = std::ptr::null_mut();
        let in_view: Point = msg_send![view, convertPoint: in_window fromView: nil];
        Some((in_view.x, in_view.y))
    }
}
