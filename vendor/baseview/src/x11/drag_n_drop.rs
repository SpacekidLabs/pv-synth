//! PVSYNTH patch: file drops on X11. This is the part that talks to the X server; what happens
//! when is decided in `crate::xdnd`.
//!
//! Everything runs on the window's own thread. Requests about the source's window ignore their X
//! errors, because the source can be gone at any moment.

use std::time::Instant;

use keyboard_types::Modifiers;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, EventMask,
    PropMode, SelectionNotifyEvent, Window as XWindow,
};
use x11rb::wrapper::ConnectionExt as _;

use super::{Window, WindowInner, XcbConnection};
use crate::xdnd::{self, DragEvent, DropSession, Enter, Port, Position, Property, Reply};
use crate::{DropData, DropEffect, Event, EventStatus, MouseEvent, PhyPoint, WindowHandler};

/// The longest file list that's read, in 4-byte units (4 MB).
const MAX_DATA_LEN: u32 = 1 << 20;
/// The most data types a source can offer.
const MAX_TYPES: u32 = 4096;

/// Tells other programs that this window takes drops.
pub(super) fn announce(
    connection: &XcbConnection, window_id: XWindow,
) -> Result<(), x11rb::errors::ConnectionError> {
    let atoms = &connection.atoms;
    connection.conn.change_property32(
        PropMode::REPLACE,
        window_id,
        atoms.XdndAware,
        AtomEnum::ATOM,
        &[xdnd::VERSION],
    )?;
    // A window that another one names as its XdndProxy has to name itself too. This changes
    // nothing by itself; it lets a host that wants to pass its drops on do so.
    connection.conn.change_property32(
        PropMode::REPLACE,
        window_id,
        atoms.XdndProxy,
        AtomEnum::WINDOW,
        &[window_id],
    )?;
    Ok(())
}

pub(super) struct DropTarget {
    session: DropSession,
    hostname: String,
}

impl DropTarget {
    pub fn new() -> Self {
        let mut buffer = [0; 256];
        let hostname = nix::unistd::gethostname(&mut buffer)
            .map_or_else(|_| String::new(), |name| name.to_string_lossy().into_owned());
        Self { session: DropSession::default(), hostname }
    }

    /// Returns whether it was an XDND message.
    pub fn client_message(
        &mut self, window: &WindowInner, handler: &mut dyn WindowHandler,
        event: &ClientMessageEvent,
    ) -> bool {
        if event.format != 32 {
            return false;
        }
        let atoms = &window.xcb_connection.atoms;
        let data = event.data.as_data32();
        let port = &mut X11Port { window, handler };
        // The window the source means. It's another one than ours if we got this as its proxy.
        let target = event.window;

        if event.type_ == atoms.XdndEnter {
            let enter = Enter::decode(data);
            let has_uri_list = enter.types.contains(&atoms.TextUriList)
                || (enter.more_types && type_list_has_uri_list(window, enter.source));
            self.session.enter(port, enter.source, target, enter.version, has_uri_list);
        } else if event.type_ == atoms.XdndPosition {
            let Position { source, root, time } = Position::decode(data);
            let position = to_window(window, root);
            self.session.position(port, source, target, position, time, Instant::now());
        } else if event.type_ == atoms.XdndLeave {
            self.session.leave(port, data[0]);
        } else if event.type_ == atoms.XdndDrop {
            self.session.drop(port, data[0], target, data[2], Instant::now());
        } else {
            return false;
        }
        true
    }

    pub fn selection_notify(
        &mut self, window: &WindowInner, handler: &mut dyn WindowHandler,
        event: &SelectionNotifyEvent,
    ) {
        if event.selection != window.xcb_connection.atoms.XdndSelection
            || event.requestor != window.window_id
            || !self.session.expects_reply(event.time)
        {
            return;
        }
        let reply = if event.property == x11rb::NONE {
            Reply::Refused
        } else {
            read_files(window, event.property, &self.hostname)
        };
        self.session.reply(&mut X11Port { window, handler }, reply, Instant::now());
    }

    pub fn window_destroyed(
        &mut self, window: &WindowInner, handler: &mut dyn WindowHandler, destroyed: XWindow,
    ) {
        self.session.source_gone(&mut X11Port { window, handler }, destroyed);
    }

    pub fn tick(&mut self, window: &WindowInner, handler: &mut dyn WindowHandler) {
        self.session.tick(&mut X11Port { window, handler }, Instant::now());
    }

    pub fn cancel(&mut self, window: &WindowInner, handler: &mut dyn WindowHandler) {
        self.session.cancel(&mut X11Port { window, handler });
    }
}

fn type_list_has_uri_list(window: &WindowInner, source: XWindow) -> bool {
    let XcbConnection { conn, atoms, .. } = &window.xcb_connection;
    conn.get_property(false, source, atoms.XdndTypeList, AtomEnum::ATOM, 0, MAX_TYPES)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|list| {
            list.value32().is_some_and(|mut types| types.any(|t| t == atoms.TextUriList))
        })
}

fn to_window(window: &WindowInner, (x, y): (i16, i16)) -> Option<PhyPoint> {
    let connection = &window.xcb_connection;
    let root = connection.screen().root;
    let reply =
        connection.conn.translate_coordinates(root, window.window_id, x, y).ok()?.reply().ok()?;
    // False: the pointer is on another screen (in the X11 sense: another root window).
    if !reply.same_screen {
        return None;
    }
    Some(PhyPoint::new(reply.dst_x.into(), reply.dst_y.into()))
}

fn read_files(window: &WindowInner, property: u32, hostname: &str) -> Reply {
    let XcbConnection { conn, atoms, .. } = &window.xcb_connection;
    let reply = conn
        .get_property(false, window.window_id, property, AtomEnum::ANY, 0, MAX_DATA_LEN)
        .ok()
        .and_then(|cookie| cookie.reply().ok());
    let reply = match reply {
        Some(reply) => reply,
        None => return Reply::Unusable,
    };
    let is_incr = reply.type_ == atoms.INCR;
    // Deleting an INCR property would tell the source to start sending the pieces.
    if !is_incr {
        if let Ok(cookie) = conn.delete_property(window.window_id, property) {
            cookie.ignore_error();
        }
    }
    Property { is_incr, format: reply.format, bytes_after: reply.bytes_after, value: &reply.value }
        .files(hostname)
}

struct X11Port<'a> {
    window: &'a WindowInner,
    handler: &'a mut dyn WindowHandler,
}

impl X11Port<'_> {
    fn send(&self, to: XWindow, type_: u32, data: [u32; 5]) {
        let conn = &self.window.xcb_connection.conn;
        let message = ClientMessageEvent::new(32, to, type_, data);
        if let Ok(cookie) = conn.send_event(false, to, EventMask::NO_EVENT, message) {
            cookie.ignore_error();
        }
        let _ = conn.flush();
    }

    fn action(&self, effect: DropEffect) -> u32 {
        let atoms = &self.window.xcb_connection.atoms;
        match effect {
            DropEffect::Copy | DropEffect::Scroll => atoms.XdndActionCopy,
            DropEffect::Move => atoms.XdndActionMove,
            DropEffect::Link => atoms.XdndActionLink,
        }
    }
}

impl Port for X11Port<'_> {
    fn watch(&mut self, source: u32, on: bool) {
        // Our own window has its own event mask.
        if source == self.window.window_id {
            return;
        }
        // Every X client has its own event mask on a window, so the source doesn't notice this.
        let mask = if on { EventMask::STRUCTURE_NOTIFY } else { EventMask::NO_EVENT };
        let conn = &self.window.xcb_connection.conn;
        let attributes = ChangeWindowAttributesAux::new().event_mask(mask);
        if let Ok(cookie) = conn.change_window_attributes(source, &attributes) {
            cookie.ignore_error();
        }
        let _ = conn.flush();
    }

    fn request_files(&mut self, time: u32) {
        let XcbConnection { conn, atoms, .. } = &self.window.xcb_connection;
        let cookie = conn.convert_selection(
            self.window.window_id,
            atoms.XdndSelection,
            atoms.TextUriList,
            atoms.XdndSelection,
            time,
        );
        if let Ok(cookie) = cookie {
            cookie.ignore_error();
        }
        let _ = conn.flush();
    }

    fn send_status(&mut self, source: u32, target: u32, accept: Option<DropEffect>) {
        let action = accept.map(|effect| self.action(effect));
        let type_ = self.window.xcb_connection.atoms.XdndStatus;
        self.send(source, type_, xdnd::status_data(target, action));
    }

    fn send_finished(&mut self, source: u32, target: u32, accept: Option<DropEffect>) {
        let action = accept.map(|effect| self.action(effect));
        let type_ = self.window.xcb_connection.atoms.XdndFinished;
        self.send(source, type_, xdnd::finished_data(target, action));
    }

    fn deliver(&mut self, event: DragEvent) -> Option<DropEffect> {
        let position = |p: PhyPoint| p.to_logical(&self.window.window_info);
        // XDND doesn't say which modifier keys are held.
        let modifiers = Modifiers::empty();
        let event = match event {
            DragEvent::Entered(p, files) => MouseEvent::DragEntered {
                position: position(p),
                modifiers,
                data: DropData::Files(files),
            },
            DragEvent::Moved(p, files) => MouseEvent::DragMoved {
                position: position(p),
                modifiers,
                data: DropData::Files(files),
            },
            DragEvent::Left => MouseEvent::DragLeft,
            DragEvent::Dropped(p, files) => MouseEvent::DragDropped {
                position: position(p),
                modifiers,
                data: DropData::Files(files),
            },
        };
        let window = &mut crate::Window::new(Window { inner: self.window });
        match self.handler.on_event(window, Event::Mouse(event)) {
            EventStatus::AcceptDrop(effect) => Some(effect),
            EventStatus::Captured | EventStatus::Ignored => None,
        }
    }
}
