//! PVSYNTH patch: the target side of XDND (X drag-and-drop, version 3 to 5) for files, without
//! the X connection: message layouts, `text/uri-list` parsing and the state of one drag. The part
//! that talks to the X server is `x11/drag_n_drop.rs`. Kept apart so that it's tested on any OS.
//!
//! Protocol: <https://www.freedesktop.org/wiki/Specifications/XDND/>. The approach follows
//! upstream baseview's X11 drag-and-drop (RustAudio/baseview#187, MIT OR Apache-2.0).

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::{DropEffect, PhyPoint};

/// The version announced in `XdndAware`.
pub(crate) const VERSION: u32 = 5;
const OLDEST_VERSION: u32 = 3;

/// How long the source gets to hand over the file list.
const DATA_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------------------------
// Messages. `data` is the five 32-bit values of a ClientMessage; windows and atoms are plain ids.
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Enter {
    pub source: u32,
    pub version: u32,
    /// More than three types: the full list is in `XdndTypeList` on the source window.
    pub more_types: bool,
    pub types: [u32; 3],
}

impl Enter {
    pub fn decode(data: [u32; 5]) -> Self {
        Self {
            source: data[0],
            version: data[1] >> 24,
            more_types: data[1] & 1 != 0,
            types: [data[2], data[3], data[4]],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Position {
    pub source: u32,
    /// In root window coordinates.
    pub root: (i16, i16),
    pub time: u32,
}

impl Position {
    pub fn decode(data: [u32; 5]) -> Self {
        Self { source: data[0], root: ((data[2] >> 16) as i16, data[2] as i16), time: data[3] }
    }
}

/// `XdndStatus`: `action` is `None` to refuse the drop.
pub(crate) fn status_data(target: u32, action: Option<u32>) -> [u32; 5] {
    // Bit 1 with an empty rectangle: keep sending positions while the pointer moves.
    [target, 2 | action.is_some() as u32, 0, 0, action.unwrap_or(0)]
}

/// `XdndFinished`: `action` is `None` if the drop wasn't used.
pub(crate) fn finished_data(target: u32, action: Option<u32>) -> [u32; 5] {
    [target, action.is_some() as u32, action.unwrap_or(0), 0, 0]
}

// ---------------------------------------------------------------------------------------------
// The data: a `text/uri-list` property
// ---------------------------------------------------------------------------------------------

/// The source's answer to the request for the file list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    Files(Vec<PathBuf>),
    /// The source didn't convert the selection. It may still do so when the drop happens.
    Refused,
    /// There was an answer, but no local file in it.
    Unusable,
}

/// The property the source wrote, as `GetProperty` returned it.
pub(crate) struct Property<'a> {
    pub is_incr: bool,
    pub format: u8,
    pub bytes_after: u32,
    pub value: &'a [u8],
}

impl Property<'_> {
    pub fn files(&self, hostname: &str) -> Reply {
        // INCR (sent in pieces) is for data far larger than a file list, so it isn't supported.
        if self.is_incr || self.format != 8 || self.bytes_after != 0 {
            return Reply::Unusable;
        }
        let files = parse_uri_list(self.value, hostname);
        if files.is_empty() {
            Reply::Unusable
        } else {
            Reply::Files(files)
        }
    }
}

/// The local files in a `text/uri-list`. Lines that aren't one (comments, web addresses, files on
/// another computer) are skipped.
pub(crate) fn parse_uri_list(data: &[u8], hostname: &str) -> Vec<PathBuf> {
    data.split(|&b| b == b'\n' || b == b'\r' || b == 0)
        .filter(|line| !line.starts_with(b"#"))
        .filter_map(|line| parse_file_uri(line, hostname))
        .collect()
}

/// `file:///path`, `file://host/path` or `file:/path`.
fn parse_file_uri(uri: &[u8], hostname: &str) -> Option<PathBuf> {
    let uri = trim(uri);
    if uri.len() < 5 || !uri[..5].eq_ignore_ascii_case(b"file:") {
        return None;
    }
    let rest = &uri[5..];

    let path = if rest.starts_with(b"//") {
        let rest = &rest[2..];
        let slash = rest.iter().position(|&b| b == b'/')?;
        if !is_this_computer(&rest[..slash], hostname) {
            return None;
        }
        &rest[slash..]
    } else {
        rest
    };

    let path = percent_decode(path);
    if !path.starts_with(b"/") || path.contains(&0) {
        return None;
    }
    // Any bytes: file names on Linux don't have to be UTF-8.
    Some(PathBuf::from(OsString::from_vec(path)))
}

fn trim(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

fn is_this_computer(host: &[u8], hostname: &str) -> bool {
    // With and without the domain: "studio" and "studio.local" are the same computer.
    fn short(name: &[u8]) -> &[u8] {
        name.split(|&b| b == b'.').next().unwrap_or(name)
    }
    let hostname = hostname.as_bytes();
    host.is_empty()
        || host.eq_ignore_ascii_case(b"localhost")
        || host.eq_ignore_ascii_case(hostname)
        || ((!host.contains(&b'.') || !hostname.contains(&b'.'))
            && short(host).eq_ignore_ascii_case(short(hostname)))
}

/// A `%` that isn't followed by two hex digits stays as it is: some programs don't escape it.
fn percent_decode(s: &[u8]) -> Vec<u8> {
    let hex = |b: Option<&u8>| b.and_then(|&b| (b as char).to_digit(16)).map(|d| d as u8);
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match (s[i], hex(s.get(i + 1)), hex(s.get(i + 2))) {
            (b'%', Some(high), Some(low)) => {
                out.push(high << 4 | low);
                i += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The state of a drag
// ---------------------------------------------------------------------------------------------

/// What the window's handler is told.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DragEvent {
    Entered(PhyPoint, Vec<PathBuf>),
    Moved(PhyPoint, Vec<PathBuf>),
    Left,
    Dropped(PhyPoint, Vec<PathBuf>),
}

/// The outside world: the X server and the window's handler.
pub(crate) trait Port {
    /// Start or stop noticing that the source window is destroyed.
    fn watch(&mut self, source: u32, on: bool);
    /// Ask the source for the file list (`ConvertSelection`).
    fn request_files(&mut self, time: u32);
    /// `target` is the window the source believes it's talking to.
    fn send_status(&mut self, source: u32, target: u32, accept: Option<DropEffect>);
    fn send_finished(&mut self, source: u32, target: u32, accept: Option<DropEffect>);
    /// Returns what the handler would do with the files, or `None` if it doesn't want them.
    fn deliver(&mut self, event: DragEvent) -> Option<DropEffect>;
}

#[derive(Debug)]
enum Data {
    NotAsked,
    Asked { time: u32, since: Instant },
    Refused,
    Unusable,
    Files(Vec<PathBuf>),
}

#[derive(Debug)]
struct Session {
    source: u32,
    target: u32,
    /// The source offers a file list, in a protocol version we know.
    offers_files: bool,
    data: Data,
    position: PhyPoint,
    /// The handler got `Entered`, so it must also get `Left` or `Dropped`.
    entered: bool,
    /// The user let go, with this time stamp, before the files were here.
    dropped: Option<u32>,
    /// The files were asked for with the time of the drop, so there's no second try.
    last_try: bool,
}

impl Session {
    fn request(&mut self, port: &mut dyn Port, time: u32, now: Instant) {
        self.data = Data::Asked { time, since: now };
        port.request_files(time);
    }

    /// Tells the handler that files are over the window. Returns its answer.
    fn hover(&mut self, port: &mut dyn Port) -> Option<DropEffect> {
        let files = match &self.data {
            Data::Files(files) => files.clone(),
            _ => return None,
        };
        let event = if self.entered {
            DragEvent::Moved(self.position, files)
        } else {
            DragEvent::Entered(self.position, files)
        };
        self.entered = true;
        port.deliver(event)
    }
}

/// The drag over one window, if there is one.
#[derive(Debug, Default)]
pub(crate) struct DropSession(Option<Session>);

impl DropSession {
    pub fn enter(
        &mut self, port: &mut dyn Port, source: u32, target: u32, version: u32, has_uri_list: bool,
    ) {
        // The previous source never said goodbye.
        self.cancel(port);
        if source == 0 {
            return;
        }
        let offers_files = has_uri_list && (OLDEST_VERSION..=VERSION).contains(&version);
        if offers_files {
            port.watch(source, true);
        }
        self.0 = Some(Session {
            source,
            target,
            offers_files,
            data: Data::NotAsked,
            position: PhyPoint::new(0, 0),
            entered: false,
            dropped: None,
            last_try: false,
        });
    }

    /// `position` is in this window's pixels, or `None` if it couldn't be found out.
    pub fn position(
        &mut self, port: &mut dyn Port, source: u32, target: u32, position: Option<PhyPoint>,
        time: u32, now: Instant,
    ) {
        let session = match self.from(source) {
            Some(session) => session,
            None => return port.send_status(source, target, None),
        };
        if session.dropped.is_some() {
            return;
        }
        session.target = target;
        session.position = position.unwrap_or(session.position);

        if session.offers_files && matches!(session.data, Data::NotAsked) {
            session.request(port, time, now);
        }
        let accept = match session.data {
            _ if !session.offers_files => None,
            Data::Unusable => None,
            Data::Files(_) => session.hover(port),
            // The source waits for an answer to every position, so say yes until we know better.
            Data::NotAsked | Data::Asked { .. } | Data::Refused => Some(DropEffect::Copy),
        };
        port.send_status(source, target, accept);
    }

    pub fn leave(&mut self, port: &mut dyn Port, source: u32) {
        if self.from(source).is_some() {
            self.end(port);
        }
    }

    /// A watched window was destroyed.
    pub fn source_gone(&mut self, port: &mut dyn Port, window: u32) {
        self.leave(port, window);
    }

    pub fn drop(&mut self, port: &mut dyn Port, source: u32, target: u32, time: u32, now: Instant) {
        let session = match self.from(source) {
            Some(session) => session,
            None => return port.send_finished(source, target, None),
        };
        if session.dropped.is_some() {
            return;
        }
        session.target = target;
        session.dropped = Some(time);
        match &mut session.data {
            _ if !session.offers_files => self.finish(port),
            Data::Files(_) | Data::Unusable => self.finish(port),
            Data::Asked { since, .. } => *since = now,
            Data::NotAsked | Data::Refused => {
                session.last_try = true;
                session.request(port, time, now);
            }
        }
    }

    /// Whether a `SelectionNotify` with this time stamp answers the open request.
    pub fn expects_reply(&self, reply_time: u32) -> bool {
        match &self.0 {
            Some(Session { data: Data::Asked { time, .. }, .. }) => {
                // 0 is CurrentTime: no time to compare with.
                *time == reply_time || *time == 0 || reply_time == 0
            }
            _ => false,
        }
    }

    pub fn reply(&mut self, port: &mut dyn Port, reply: Reply, now: Instant) {
        let session = match &mut self.0 {
            Some(session) if matches!(session.data, Data::Asked { .. }) => session,
            _ => return,
        };
        session.data = match reply {
            Reply::Files(files) => Data::Files(files),
            Reply::Refused => Data::Refused,
            Reply::Unusable => Data::Unusable,
        };

        match (session.dropped, &session.data) {
            // Some sources only hand over the data once the user lets go.
            (Some(time), Data::Refused) if !session.last_try => {
                session.last_try = true;
                session.request(port, time, now);
            }
            (Some(_), _) => self.finish(port),
            (None, Data::Refused) => {}
            // The last status said "copy". Correct it if that's wrong, the pointer may not move.
            (None, _) => {
                let accept = session.hover(port);
                if accept != Some(DropEffect::Copy) {
                    port.send_status(session.source, session.target, accept);
                }
            }
        }
    }

    /// Call this regularly: gives up on a source that doesn't answer.
    pub fn tick(&mut self, port: &mut dyn Port, now: Instant) {
        if let Some(Session { data: Data::Asked { since, .. }, .. }) = &self.0 {
            if now.saturating_duration_since(*since) >= DATA_TIMEOUT {
                self.reply(port, Reply::Refused, now);
            }
        }
    }

    /// Ends the drag from our side, for example because the window closes.
    pub fn cancel(&mut self, port: &mut dyn Port) {
        if let Some(session) = &self.0 {
            if session.dropped.is_some() {
                port.send_finished(session.source, session.target, None);
            }
        }
        self.end(port);
    }

    fn from(&mut self, source: u32) -> Option<&mut Session> {
        self.0.as_mut().filter(|session| session.source == source)
    }

    /// The user let go and it's clear what the data is: use it or refuse it.
    fn finish(&mut self, port: &mut dyn Port) {
        let mut accept = None;
        if let Some(session) = &mut self.0 {
            if matches!(session.data, Data::Files(_)) {
                if !session.entered {
                    session.hover(port);
                }
                if let Data::Files(files) = std::mem::replace(&mut session.data, Data::Unusable) {
                    session.entered = false;
                    accept = port.deliver(DragEvent::Dropped(session.position, files));
                }
            }
            port.send_finished(session.source, session.target, accept);
        }
        self.end(port);
    }

    fn end(&mut self, port: &mut dyn Port) {
        if let Some(session) = self.0.take() {
            if session.offers_files {
                port.watch(session.source, false);
            }
            if session.entered {
                port.deliver(DragEvent::Left);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: u32 = 0x0420_0001;
    const WIN: u32 = 0x0660_0002;
    const COPY: Option<DropEffect> = Some(DropEffect::Copy);

    #[derive(Debug, PartialEq)]
    enum Did {
        Watch(u32, bool),
        Request(u32),
        Status(u32, u32, Option<DropEffect>),
        Finished(u32, u32, Option<DropEffect>),
        Told(DragEvent),
    }
    use Did::*;

    struct Fake {
        log: Vec<Did>,
        answer: Option<DropEffect>,
    }

    impl Fake {
        fn new() -> Self {
            Self { log: Vec::new(), answer: COPY }
        }
        fn take(&mut self) -> Vec<Did> {
            std::mem::take(&mut self.log)
        }
    }

    impl Port for Fake {
        fn watch(&mut self, source: u32, on: bool) {
            self.log.push(Watch(source, on));
        }
        fn request_files(&mut self, time: u32) {
            self.log.push(Request(time));
        }
        fn send_status(&mut self, source: u32, target: u32, accept: Option<DropEffect>) {
            self.log.push(Status(source, target, accept));
        }
        fn send_finished(&mut self, source: u32, target: u32, accept: Option<DropEffect>) {
            self.log.push(Finished(source, target, accept));
        }
        fn deliver(&mut self, event: DragEvent) -> Option<DropEffect> {
            self.log.push(Told(event));
            self.answer
        }
    }

    fn at(x: i32, y: i32) -> PhyPoint {
        PhyPoint::new(x, y)
    }
    fn files() -> Vec<PathBuf> {
        vec![PathBuf::from("/home/me/kick.wav")]
    }
    fn uris(list: &str) -> Vec<PathBuf> {
        parse_uri_list(list.as_bytes(), "studio")
    }
    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    /// A drag that has entered and moved once, so the files were asked for.
    fn hovering(now: Instant) -> (DropSession, Fake) {
        let (mut drag, mut port) = (DropSession::default(), Fake::new());
        drag.enter(&mut port, SRC, WIN, 5, true);
        drag.position(&mut port, SRC, WIN, Some(at(10, 20)), 100, now);
        assert_eq!(port.take(), [Watch(SRC, true), Request(100), Status(SRC, WIN, COPY)]);
        (drag, port)
    }

    // -- messages --

    #[test]
    fn decodes_enter() {
        let enter = Enter::decode([SRC, 5 << 24 | 1, 11, 12, 13]);
        assert_eq!(enter, Enter { source: SRC, version: 5, more_types: true, types: [11, 12, 13] });
        assert!(!Enter::decode([SRC, 4 << 24, 0, 0, 0]).more_types);
    }

    #[test]
    fn decodes_position() {
        let position = Position::decode([SRC, 0, 1920 << 16 | 1080, 77, 9]);
        assert_eq!(position, Position { source: SRC, root: (1920, 1080), time: 77 });
        // A monitor left of or above the main one.
        assert_eq!(Position::decode([SRC, 0, 0xffff_fffe, 0, 0]).root, (-1, -2));
    }

    #[test]
    fn encodes_answers() {
        assert_eq!(status_data(WIN, Some(42)), [WIN, 3, 0, 0, 42]);
        assert_eq!(status_data(WIN, None), [WIN, 2, 0, 0, 0]);
        assert_eq!(finished_data(WIN, Some(42)), [WIN, 1, 42, 0, 0]);
        assert_eq!(finished_data(WIN, None), [WIN, 0, 0, 0, 0]);
    }

    // -- text/uri-list --

    #[test]
    fn reads_crlf_lines_and_comments() {
        assert_eq!(
            uris("# dragged from Files\r\nfile:///a/kick.wav\r\n\r\nfile:///b/snare.flac\r\n"),
            paths(&["/a/kick.wav", "/b/snare.flac"])
        );
        assert_eq!(uris("file:///a.wav\nfile:///b.wav"), paths(&["/a.wav", "/b.wav"]));
        assert_eq!(uris("file:///a.wav\r\n\0"), paths(&["/a.wav"]));
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(uris("file:///My%20Samples/caf%C3%A9.wav"), paths(&["/My Samples/café.wav"]));
        assert_eq!(uris("file:///100%.wav"), paths(&["/100%.wav"]));
        assert_eq!(uris("file:///a%2"), paths(&["/a%2"]));
        assert_eq!(uris("file:///a%zz%25"), paths(&["/a%zz%"]));
        // An escaped line break is part of the name, not a new line.
        assert_eq!(uris("file:///a%0D%0Ab.wav"), paths(&["/a\r\nb.wav"]));
        // A name that isn't UTF-8 (Latin-1 é).
        let latin1 = parse_uri_list(b"file:///caf%E9.wav", "");
        assert_eq!(latin1, [PathBuf::from(OsString::from_vec(b"/caf\xe9.wav".to_vec()))]);
    }

    #[test]
    fn accepts_only_this_computer() {
        let here = paths(&["/a.wav"]);
        for uri in [
            "file:/a.wav",
            "FILE:///a.wav",
            "file://localhost/a.wav",
            "file://studio/a.wav",
            "file://STUDIO.local/a.wav",
        ] {
            assert_eq!(uris(uri), here, "{uri}");
        }
        assert_eq!(uris("file://nas/a.wav"), paths(&[]));
        assert_eq!(parse_uri_list(b"file://studio.home/a.wav", "studio.work"), paths(&[]));
        assert_eq!(parse_uri_list(b"file://nas/a.wav", ""), paths(&[]));
    }

    #[test]
    fn skips_what_is_not_a_local_file() {
        let list =
            "https://example.com/a.wav\r\nsftp://nas/b.wav\r\nfile:\r\nfile://\r\nfile://x\r\n\
                    file:relative.wav\r\nfile:///nul%00.wav\r\nfile:///good.wav\r\n";
        assert_eq!(uris(list), paths(&["/good.wav"]));
        assert_eq!(uris(""), paths(&[]));
        assert_eq!(parse_uri_list(&[0xff, 0xfe, b'%', b'\n', b'%'], "x"), paths(&[]));
    }

    #[test]
    fn checks_the_property() {
        let good = Property { is_incr: false, format: 8, bytes_after: 0, value: b"file:///a" };
        assert_eq!(good.files(""), Reply::Files(paths(&["/a"])));
        assert_eq!(Property { is_incr: true, ..good }.files(""), Reply::Unusable);
        assert_eq!(Property { format: 32, ..good }.files(""), Reply::Unusable);
        assert_eq!(Property { format: 0, value: b"", ..good }.files(""), Reply::Unusable);
        assert_eq!(Property { bytes_after: 1, ..good }.files(""), Reply::Unusable);
        assert_eq!(Property { value: b"http://a/b", ..good }.files(""), Reply::Unusable);
    }

    // -- a drag --

    #[test]
    fn a_normal_drop() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);

        assert!(drag.expects_reply(100));
        drag.reply(&mut port, Reply::Files(files()), now);
        assert_eq!(port.take(), [Told(DragEvent::Entered(at(10, 20), files()))]);

        drag.position(&mut port, SRC, WIN, Some(at(11, 21)), 110, now);
        assert_eq!(
            port.take(),
            [Told(DragEvent::Moved(at(11, 21), files())), Status(SRC, WIN, COPY)]
        );

        drag.drop(&mut port, SRC, WIN, 120, now);
        assert_eq!(
            port.take(),
            [
                Told(DragEvent::Dropped(at(11, 21), files())),
                Finished(SRC, WIN, COPY),
                Watch(SRC, false)
            ]
        );
        assert!(drag.0.is_none());
    }

    #[test]
    fn positions_before_the_data_are_answered_and_ask_only_once() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        for i in 0..3 {
            drag.position(&mut port, SRC, WIN, Some(at(i, i)), 101 + i as u32, now);
            assert_eq!(port.take(), [Status(SRC, WIN, COPY)]);
        }
        // The position couldn't be translated: the last one stays.
        drag.position(&mut port, SRC, WIN, None, 105, now);
        port.take();
        drag.reply(&mut port, Reply::Files(files()), now);
        assert_eq!(port.take(), [Told(DragEvent::Entered(at(2, 2), files()))]);
    }

    #[test]
    fn a_drop_before_the_data_waits_for_it() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        drag.drop(&mut port, SRC, WIN, 120, now);
        drag.drop(&mut port, SRC, WIN, 121, now);
        drag.position(&mut port, SRC, WIN, Some(at(0, 0)), 122, now);
        assert_eq!(port.take(), []);

        drag.reply(&mut port, Reply::Files(files()), now);
        assert_eq!(
            port.take(),
            [
                Told(DragEvent::Entered(at(10, 20), files())),
                Told(DragEvent::Dropped(at(10, 20), files())),
                Finished(SRC, WIN, COPY),
                Watch(SRC, false)
            ]
        );
    }

    #[test]
    fn a_drop_without_a_position_asks_with_the_drops_time() {
        let (mut drag, mut port) = (DropSession::default(), Fake::new());
        drag.enter(&mut port, SRC, WIN, 5, true);
        drag.drop(&mut port, SRC, WIN, 120, Instant::now());
        assert_eq!(port.take(), [Watch(SRC, true), Request(120)]);
        assert!(drag.expects_reply(120));
    }

    #[test]
    fn leaving_tells_the_handler_only_if_it_knew() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        drag.leave(&mut port, SRC);
        assert_eq!(port.take(), [Watch(SRC, false)]);
        // The data of the drag that left is late.
        assert!(!drag.expects_reply(100));
        drag.reply(&mut port, Reply::Files(files()), now);
        assert_eq!(port.take(), []);

        let (mut drag, mut port) = hovering(now);
        drag.reply(&mut port, Reply::Files(files()), now);
        port.take();
        drag.leave(&mut port, SRC + 1);
        assert_eq!(port.take(), []);
        drag.leave(&mut port, SRC);
        assert_eq!(port.take(), [Watch(SRC, false), Told(DragEvent::Left)]);
    }

    #[test]
    fn a_source_that_disappears_ends_the_drag() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        drag.reply(&mut port, Reply::Files(files()), now);
        port.take();
        drag.source_gone(&mut port, SRC + 1);
        assert_eq!(port.take(), []);
        drag.source_gone(&mut port, SRC);
        assert_eq!(port.take(), [Watch(SRC, false), Told(DragEvent::Left)]);
    }

    #[test]
    fn a_silent_source_gets_a_second_chance_at_the_drop_then_a_no() {
        let start = Instant::now();
        let (mut drag, mut port) = hovering(start);
        drag.tick(&mut port, start + DATA_TIMEOUT / 2);
        assert!(drag.expects_reply(100));
        let late = start + DATA_TIMEOUT;
        drag.tick(&mut port, late);
        assert!(!drag.expects_reply(100));
        assert_eq!(port.take(), []);

        drag.position(&mut port, SRC, WIN, Some(at(1, 1)), 130, late);
        assert_eq!(port.take(), [Status(SRC, WIN, COPY)]);
        drag.drop(&mut port, SRC, WIN, 140, late);
        assert_eq!(port.take(), [Request(140)]);
        assert!(!drag.expects_reply(100));
        drag.tick(&mut port, late + DATA_TIMEOUT);
        assert_eq!(port.take(), [Finished(SRC, WIN, None), Watch(SRC, false)]);
    }

    #[test]
    fn a_refusal_after_the_drop_is_tried_once_more() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        drag.drop(&mut port, SRC, WIN, 120, now);
        drag.reply(&mut port, Reply::Refused, now);
        assert_eq!(port.take(), [Request(120)]);
        drag.reply(&mut port, Reply::Refused, now);
        assert_eq!(port.take(), [Finished(SRC, WIN, None), Watch(SRC, false)]);
    }

    #[test]
    fn unusable_data_is_refused() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        drag.reply(&mut port, Reply::Unusable, now);
        assert_eq!(port.take(), [Status(SRC, WIN, None)]);
        drag.position(&mut port, SRC, WIN, Some(at(1, 1)), 130, now);
        assert_eq!(port.take(), [Status(SRC, WIN, None)]);
        drag.drop(&mut port, SRC, WIN, 140, now);
        assert_eq!(port.take(), [Finished(SRC, WIN, None), Watch(SRC, false)]);

        let (mut drag, mut port) = hovering(now);
        drag.drop(&mut port, SRC, WIN, 120, now);
        drag.reply(&mut port, Reply::Unusable, now);
        assert_eq!(port.take(), [Finished(SRC, WIN, None), Watch(SRC, false)]);
    }

    #[test]
    fn a_drag_without_files_or_of_an_unknown_version_is_refused() {
        for (version, has_uri_list) in [(5, false), (2, true), (6, true)] {
            let (mut drag, mut port) = (DropSession::default(), Fake::new());
            let now = Instant::now();
            drag.enter(&mut port, SRC, WIN, version, has_uri_list);
            drag.position(&mut port, SRC, WIN, Some(at(1, 1)), 100, now);
            drag.drop(&mut port, SRC, WIN, 110, now);
            assert_eq!(port.take(), [Status(SRC, WIN, None), Finished(SRC, WIN, None)]);
        }
    }

    #[test]
    fn strangers_get_a_no_and_dont_disturb_the_drag() {
        let now = Instant::now();
        let (mut drag, mut port) = (DropSession::default(), Fake::new());
        drag.position(&mut port, SRC, WIN, None, 1, now);
        drag.drop(&mut port, SRC, WIN, 1, now);
        drag.leave(&mut port, SRC);
        drag.enter(&mut port, 0, WIN, 5, true);
        assert_eq!(port.take(), [Status(SRC, WIN, None), Finished(SRC, WIN, None)]);

        let (mut drag, mut port) = hovering(now);
        drag.position(&mut port, SRC + 1, WIN, None, 1, now);
        drag.drop(&mut port, SRC + 1, WIN, 1, now);
        assert_eq!(port.take(), [Status(SRC + 1, WIN, None), Finished(SRC + 1, WIN, None)]);
        assert!(drag.expects_reply(100));
    }

    #[test]
    fn a_new_drag_replaces_one_that_never_ended() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        drag.reply(&mut port, Reply::Files(files()), now);
        port.take();
        drag.enter(&mut port, SRC + 1, WIN, 5, true);
        assert_eq!(port.take(), [Watch(SRC, false), Told(DragEvent::Left), Watch(SRC + 1, true)]);

        let (mut drag, mut port) = hovering(now);
        drag.drop(&mut port, SRC, WIN, 120, now);
        drag.cancel(&mut port);
        assert_eq!(port.take(), [Finished(SRC, WIN, None), Watch(SRC, false)]);
    }

    #[test]
    fn the_handlers_answer_reaches_the_source() {
        let now = Instant::now();
        let (mut drag, mut port) = hovering(now);
        port.answer = None;
        drag.reply(&mut port, Reply::Files(files()), now);
        assert_eq!(
            port.take(),
            [Told(DragEvent::Entered(at(10, 20), files())), Status(SRC, WIN, None)]
        );
        port.answer = Some(DropEffect::Link);
        drag.position(&mut port, SRC, WIN, None, 110, now);
        assert_eq!(port.take()[1], Status(SRC, WIN, Some(DropEffect::Link)));
    }

    #[test]
    fn answers_name_the_window_the_source_addressed() {
        // Through an XdndProxy, the messages arrive here but are about the host's window.
        const HOST: u32 = 0x0770_0003;
        let now = Instant::now();
        let (mut drag, mut port) = (DropSession::default(), Fake::new());
        drag.enter(&mut port, SRC, HOST, 5, true);
        drag.position(&mut port, SRC, HOST, Some(at(1, 1)), 100, now);
        drag.drop(&mut port, SRC, HOST, 110, now);
        drag.reply(&mut port, Reply::Files(files()), now);
        let log = port.take();
        assert!(log.contains(&Status(SRC, HOST, COPY)));
        assert!(log.contains(&Finished(SRC, HOST, COPY)));
    }
}
