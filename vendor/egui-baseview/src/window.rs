use std::time::Instant;

use baseview::{
    Event, EventStatus, PhySize, Window, WindowHandle, WindowHandler, WindowOpenOptions,
    WindowScalePolicy,
};
use copypasta::ClipboardProvider;
use egui::{pos2, vec2, Pos2, Rect, Rgba, ViewportCommand};
use keyboard_types::Modifiers;
use raw_window_handle::HasRawWindowHandle;

use crate::{renderer::Renderer, GraphicsConfig};

pub struct Queue<'a> {
    bg_color: &'a mut Rgba,
    close_requested: &'a mut bool,
    physical_size: &'a mut PhySize,
}

impl<'a> Queue<'a> {
    pub(crate) fn new(
        bg_color: &'a mut Rgba,
        close_requested: &'a mut bool,
        physical_size: &'a mut PhySize,
    ) -> Self {
        Self {
            bg_color,
            //renderer,
            //repaint_requested,
            close_requested,
            physical_size,
        }
    }

    /// Set the background color.
    pub fn bg_color(&mut self, bg_color: Rgba) {
        *self.bg_color = bg_color;
    }

    /// Set size of the window.
    pub fn resize(&mut self, physical_size: PhySize) {
        *self.physical_size = physical_size;
    }

    /// Close the window.
    pub fn close_window(&mut self) {
        *self.close_requested = true;
    }
}

struct OpenSettings {
    scale_policy: WindowScalePolicy,
    logical_width: f64,
    logical_height: f64,
    title: String,
}

impl OpenSettings {
    fn new(settings: &WindowOpenOptions) -> Self {
        // WindowScalePolicy does not implement copy/clone.
        let scale_policy = match &settings.scale {
            WindowScalePolicy::SystemScaleFactor => WindowScalePolicy::SystemScaleFactor,
            WindowScalePolicy::ScaleFactor(scale) => WindowScalePolicy::ScaleFactor(*scale),
        };

        Self {
            scale_policy,
            logical_width: settings.size.width,
            logical_height: settings.size.height,
            title: settings.title.clone(),
        }
    }
}

/// Handles an egui-baseview application
pub struct EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    user_state: Option<State>,
    user_update: U,

    egui_ctx: egui::Context,
    viewport_id: egui::ViewportId,
    start_time: Instant,
    egui_input: egui::RawInput,
    pointer_pos_in_points: Option<egui::Pos2>,
    /// The pointer in window coordinates and the zoom it was last converted with (zoom patch).
    pointer_pos_in_window: Option<egui::Pos2>,
    pointer_zoom: f32,
    /// A press sent for a click Live kept for itself (macOS patch); released once the button is up.
    first_click_down: bool,
    /// The AppKit click number of the last real press or release (Cubase patch).
    last_real_click: Option<isize>,
    /// A real left press reached the view and its release has not (Cubase patch).
    left_held: bool,
    current_cursor_icon: baseview::MouseCursor,

    renderer: Renderer,

    clipboard_ctx: Option<copypasta::ClipboardContext>,

    physical_size: PhySize,
    scale_policy: WindowScalePolicy,
    pixels_per_point: f32,
    points_per_pixel: f32,
    bg_color: Rgba,
    close_requested: bool,
    /// When the next pass is due (pace patch).
    pace: crate::pace::Pace,
    #[cfg(target_os = "windows")]
    was_typing: bool,
}

impl<State, U> EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    fn new<B>(
        window: &mut baseview::Window<'_>,
        open_settings: OpenSettings,
        graphics_config: GraphicsConfig,
        mut build: B,
        update: U,
        mut state: State,
    ) -> EguiWindow<State, U>
    where
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        let renderer = Renderer::new(window, graphics_config).unwrap_or_else(|err| {
            // TODO: better error log and not panicking, but that's gonna require baseview changes
            log::error!("oops! the gpu backend couldn't initialize! \n {err}");
            panic!("gpu backend failed to initialize: \n {err}")
        });
        let egui_ctx = egui::Context::default();

        // Assume scale for now until there is an event with a new one.
        let pixels_per_point = match open_settings.scale_policy {
            WindowScalePolicy::ScaleFactor(scale) => scale,
            WindowScalePolicy::SystemScaleFactor => 1.0,
        } as f32;
        let points_per_pixel = pixels_per_point.recip();

        let screen_rect = Rect::from_min_size(
            Pos2::new(0f32, 0f32),
            vec2(
                open_settings.logical_width as f32,
                open_settings.logical_height as f32,
            ),
        );

        let viewport_info = egui::ViewportInfo {
            parent: None,
            title: Some(open_settings.title),
            native_pixels_per_point: Some(pixels_per_point),
            focused: Some(true),
            inner_rect: Some(screen_rect),
            ..Default::default()
        };
        let viewport_id = egui::ViewportId::default();

        let mut egui_input = egui::RawInput {
            max_texture_side: Some(renderer.max_texture_side()),
            screen_rect: Some(screen_rect),
            ..Default::default()
        };
        let _ = egui_input.viewports.insert(viewport_id, viewport_info);

        let mut physical_size = PhySize {
            width: (open_settings.logical_width * pixels_per_point as f64).round() as u32,
            height: (open_settings.logical_height * pixels_per_point as f64).round() as u32,
        };

        let mut bg_color = Rgba::BLACK;
        let mut close_requested = false;
        let mut queue = Queue::new(&mut bg_color, &mut close_requested, &mut physical_size);
        (build)(&egui_ctx, &mut queue, &mut state);

        let clipboard_ctx = match copypasta::ClipboardContext::new() {
            Ok(clipboard_ctx) => Some(clipboard_ctx),
            Err(e) => {
                log::error!("Failed to initialize clipboard: {}", e);
                None
            }
        };

        let start_time = Instant::now();

        Self {
            user_state: Some(state),
            user_update: update,

            egui_ctx,
            viewport_id,
            start_time,
            egui_input,
            pointer_pos_in_points: None,
            pointer_pos_in_window: None,
            pointer_zoom: 1.0,
            first_click_down: false,
            last_real_click: None,
            left_held: false,
            current_cursor_icon: baseview::MouseCursor::Default,

            renderer,

            clipboard_ctx,

            physical_size,
            pixels_per_point,
            points_per_pixel,
            scale_policy: open_settings.scale_policy,
            bg_color,
            close_requested,
            pace: crate::pace::Pace::new(start_time),
            #[cfg(target_os = "windows")]
            was_typing: false,
        }
    }

    /// Open a new child window.
    ///
    /// * `parent` - The parent window.
    /// * `settings` - The settings of the window.
    /// * `state` - The initial state of your application.
    /// * `build` - Called once before the first frame. Allows you to do setup code and to
    /// call `ctx.set_fonts()`. Optional.
    /// * `update` - Called before each frame. Here you should update the state of your
    /// application and build the UI.
    pub fn open_parented<P, B>(
        parent: &P,
        #[allow(unused_mut)] mut settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        state: State,
        build: B,
        update: U,
    ) -> WindowHandle
    where
        P: HasRawWindowHandle,
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        #[cfg(feature = "opengl")]
        if settings.gl_config.is_none() {
            settings.gl_config = Some(Default::default());
        }

        let open_settings = OpenSettings::new(&settings);

        Window::open_parented(
            parent,
            settings,
            move |window: &mut baseview::Window<'_>| -> EguiWindow<State, U> {
                EguiWindow::new(window, open_settings, graphics_config, build, update, state)
            },
        )
    }

    /// Open a new window that blocks the current thread until the window is destroyed.
    ///
    /// * `settings` - The settings of the window.
    /// * `state` - The initial state of your application.
    /// * `build` - Called once before the first frame. Allows you to do setup code and to
    /// call `ctx.set_fonts()`. Optional.
    /// * `update` - Called before each frame. Here you should update the state of your
    /// application and build the UI.
    pub fn open_blocking<B>(
        #[allow(unused_mut)] mut settings: WindowOpenOptions,
        graphics_config: GraphicsConfig,
        state: State,
        build: B,
        update: U,
    ) where
        B: FnMut(&egui::Context, &mut Queue, &mut State),
        B: 'static + Send,
    {
        #[cfg(feature = "opengl")]
        if settings.gl_config.is_none() {
            settings.gl_config = Some(Default::default());
        }

        let open_settings = OpenSettings::new(&settings);

        Window::open_blocking(
            settings,
            move |window: &mut baseview::Window<'_>| -> EguiWindow<State, U> {
                EguiWindow::new(window, open_settings, graphics_config, build, update, state)
            },
        )
    }

    /// Update the pressed key modifiers when a mouse event has sent a new set of modifiers.
    fn update_modifiers(&mut self, modifiers: &Modifiers) {
        self.egui_input.modifiers.alt = !(*modifiers & Modifiers::ALT).is_empty();
        self.egui_input.modifiers.shift = !(*modifiers & Modifiers::SHIFT).is_empty();
        self.egui_input.modifiers.command = !(*modifiers & Modifiers::CONTROL).is_empty();
    }
}

impl<State, U> EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    /// Local patch (Cubase, 2026-12-13): a press is placed where the mouse is, read from
    /// AppKit, instead of where the last mouse-move event left it. Cubase does not send the
    /// view mouse moves, so egui had no pointer position and dropped every press.
    #[cfg(target_os = "macos")]
    fn pointer_from_appkit(&mut self, window: &Window) {
        let Some((x, y)) = crate::macos_first_click::pointer_in_view(window) else {
            return;
        };
        let zoom = self.egui_ctx.zoom_factor();
        let in_window = pos2(x as f32, y as f32);
        let pos = pos2(in_window.x / zoom, in_window.y / zoom);
        if self.pointer_pos_in_points != Some(pos) {
            self.pointer_pos_in_window = Some(in_window);
            self.pointer_zoom = zoom;
            self.pointer_pos_in_points = Some(pos);
            self.egui_input.events.push(egui::Event::PointerMoved(pos));
        }
    }
}

impl<State, U> WindowHandler for EguiWindow<State, U>
where
    State: 'static + Send,
    U: FnMut(&egui::Context, &mut Queue, &mut State),
    U: 'static + Send,
{
    fn on_frame(&mut self, window: &mut Window) {
        let Some(state) = &mut self.user_state else {
            return;
        };

        self.egui_input.time = Some(self.start_time.elapsed().as_secs_f64());
        #[cfg(target_os = "macos")]
        if self.first_click_down {
            // Live keeps the drag of the click it kept: follow the pointer here instead.
            if let Some((x, y)) = crate::macos_first_click::pointer_in_view(window) {
                let zoom = self.egui_ctx.zoom_factor();
                let in_window = pos2(x as f32, y as f32);
                let pos = pos2(in_window.x / zoom, in_window.y / zoom);
                if self.pointer_pos_in_points != Some(pos) {
                    self.pointer_pos_in_window = Some(in_window);
                    self.pointer_zoom = zoom;
                    self.pointer_pos_in_points = Some(pos);
                    self.egui_input.events.push(egui::Event::PointerMoved(pos));
                }
            }
        }
        // Cubase keeps the mouse-up of a click in the plugin window: knobs (drags) worked,
        // but buttons fire on release and never did. When the left button is up but no
        // release arrived, send egui the release here.
        #[cfg(target_os = "macos")]
        if self.left_held && !crate::macos_first_click::left_down() {
            self.left_held = false;
            if let Some((x, y)) = crate::macos_first_click::pointer_in_view(window) {
                let zoom = self.egui_ctx.zoom_factor();
                let in_window = pos2(x as f32, y as f32);
                self.pointer_pos_in_window = Some(in_window);
                self.pointer_zoom = zoom;
                self.pointer_pos_in_points = Some(pos2(in_window.x / zoom, in_window.y / zoom));
            }
            if let Some(pos) = self.pointer_pos_in_points {
                self.egui_input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: self.egui_input.modifiers,
                });
            }
        }
        #[cfg(target_os = "macos")]
        if self.first_click_down && !crate::macos_first_click::left_down() {
            self.first_click_down = false;
            if let Some(pos) = self.pointer_pos_in_points {
                self.egui_input.events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: self.egui_input.modifiers,
                });
            }
        }
        // egui's zoom factor (PVSYNTH zoom patch, as in GENDY): this pass is laid out and
        // drawn at this zoom.
        let zoom = self.egui_ctx.zoom_factor();
        // When the zoom changed since the pointer last moved, egui's pointer position is in
        // the old points: move it to where the pointer really is.
        if zoom != self.pointer_zoom {
            self.pointer_zoom = zoom;
            if let Some(in_window) = self.pointer_pos_in_window {
                let pos = pos2(in_window.x / zoom, in_window.y / zoom);
                self.pointer_pos_in_points = Some(pos);
                self.egui_input.events.push(egui::Event::PointerMoved(pos));
            }
        }
        // Pace patch: nothing came in and no pass is due, so this tick costs nothing.
        let now = Instant::now();
        if !self.egui_input.events.is_empty() {
            self.pace.wake(now);
        } else if !self.pace.due(now) {
            return;
        }
        self.egui_input.screen_rect = Some(calculate_screen_rect(
            self.physical_size,
            self.points_per_pixel / zoom,
        ));

        self.egui_ctx.begin_pass(self.egui_input.take());

        //let mut repaint_requested = false;
        let mut queue = Queue::new(
            &mut self.bg_color,
            &mut self.close_requested,
            &mut self.physical_size,
        );

        (self.user_update)(&self.egui_ctx, &mut queue, state);

        if self.close_requested {
            window.close();
        }

        // Prevent data from being allocated every frame by storing this
        // in a member field.
        let mut full_output = self.egui_ctx.end_pass();

        let Some(viewport_output) = full_output.viewport_output.get(&self.viewport_id) else {
            // The main window was closed by egui.
            window.close();
            return;
        };

        for command in viewport_output.commands.iter() {
            match command {
                ViewportCommand::Close => {
                    window.close();
                }
                ViewportCommand::InnerSize(size) => window.resize(baseview::Size {
                    width: size.x.max(1.0) as f64,
                    height: size.y.max(1.0) as f64,
                }),
                _ => {}
            }
        }

        // Pace patch: draws what is new, and plans the next pass.
        let look = (
            [self.physical_size.width, self.physical_size.height],
            self.pixels_per_point * zoom,
            self.bg_color.to_array(),
        );
        let asked = viewport_output.repaint_delay;
        let new_textures = !full_output.textures_delta.is_empty();
        if self.pace.passed(Instant::now(), &full_output.shapes, new_textures, look, asked) {
            self.renderer.render(
                #[cfg(feature = "opengl")]
                window,
                self.bg_color,
                self.physical_size,
                self.pixels_per_point * zoom,
                &mut self.egui_ctx,
                &mut full_output,
            );
        }

        for command in full_output.platform_output.commands {
            match command {
                egui::OutputCommand::CopyText(text) => {
                    if let Some(clipboard_ctx) = &mut self.clipboard_ctx {
                        if let Err(err) = clipboard_ctx.set_contents(text) {
                            log::error!("Copy/Cut error: {}", err);
                        }
                    }
                }
                egui::OutputCommand::CopyImage(_) => {
                    log::warn!("Copying images is not supported in egui_baseview.");
                }
                egui::OutputCommand::OpenUrl(open_url) => {
                    if let Err(err) = open::that_detached(&open_url.url) {
                        log::error!("Open error: {}", err);
                    }
                }
            }
        }

        let cursor_icon =
            crate::translate::translate_cursor_icon(full_output.platform_output.cursor_icon);
        if self.current_cursor_icon != cursor_icon {
            self.current_cursor_icon = cursor_icon;

            // TODO: Set mouse cursor for MacOS once baseview supports it.
            #[cfg(not(target_os = "macos"))]
            window.set_mouse_cursor(cursor_icon);
        }

        // Local patch (Windows): the window takes keyboard focus only while a text field is
        // being edited, then hands it back to the host's window. On Windows baseview passes
        // no keys on to the host while it has focus, so holding focus any longer would take
        // the spacebar and the computer keyboard away from the DAW. (Upstream's
        // `windows_keyboard_workaround` also grabbed focus after every click on a control.)
        #[cfg(target_os = "windows")]
        {
            let typing = full_output.platform_output.ime.is_some();
            if typing && !window.has_focus() {
                window.focus();
            } else if !typing && self.was_typing && window.has_focus() {
                crate::windows_focus::give_back(window);
            }
            self.was_typing = typing;
        }
    }

    fn on_event(&mut self, window: &mut Window, event: Event) -> EventStatus {
        // Pace patch: whatever comes in is shown at the next tick.
        self.pace.wake(Instant::now());
        match &event {
            baseview::Event::Mouse(event) => match event {
                baseview::MouseEvent::CursorMoved {
                    position,
                    modifiers,
                } => {
                    self.update_modifiers(modifiers);

                    let zoom = self.egui_ctx.zoom_factor();
                    let in_window = pos2(position.x as f32, position.y as f32);
                    let pos = pos2(in_window.x / zoom, in_window.y / zoom);
                    self.pointer_pos_in_window = Some(in_window);
                    self.pointer_zoom = zoom;
                    self.pointer_pos_in_points = Some(pos);
                    self.egui_input.events.push(egui::Event::PointerMoved(pos));
                }
                baseview::MouseEvent::ButtonPressed { button, modifiers } => {
                    self.update_modifiers(modifiers);
                    #[cfg(target_os = "macos")]
                    self.pointer_from_appkit(window);
                    // A real press: the patched first click (if any) is over.
                    self.first_click_down = false;
                    if *button == baseview::MouseButton::Left {
                        self.left_held = true;
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(n) = crate::macos_first_click::current_click(window) {
                        self.last_real_click = Some(n);
                    }
                    // PVSYNTH patch: clicking anywhere in the editor takes keyboard focus, so
                    // keys go to the plugin while its controls are being used. Not on Linux:
                    // baseview's X11 `has_focus()`/`focus()` are `unimplemented!()`, so the first
                    // click panicked the window's thread and left it black (pv-synth#34).
                    #[cfg(any(target_os = "macos", target_os = "windows"))]
                    if !window.has_focus() {
                        window.focus();
                    }

                    if let Some(pos) = self.pointer_pos_in_points {
                        if let Some(button) = crate::translate::translate_mouse_button(*button) {
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button,
                                pressed: true,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                }
                baseview::MouseEvent::ButtonReleased { button, modifiers } => {
                    self.update_modifiers(modifiers);
                    #[cfg(target_os = "macos")]
                    self.pointer_from_appkit(window);
                    // A real release: no made-up release may follow it.
                    self.first_click_down = false;
                    if *button == baseview::MouseButton::Left {
                        self.left_held = false;
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(n) = crate::macos_first_click::current_click(window) {
                        self.last_real_click = Some(n);
                    }

                    if let Some(pos) = self.pointer_pos_in_points {
                        if let Some(button) = crate::translate::translate_mouse_button(*button) {
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button,
                                pressed: false,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                }
                baseview::MouseEvent::WheelScrolled {
                    delta: scroll_delta,
                    modifiers,
                } => {
                    self.update_modifiers(modifiers);

                    #[allow(unused_mut)]
                    let (unit, mut delta) = match scroll_delta {
                        baseview::ScrollDelta::Lines { x, y } => {
                            (egui::MouseWheelUnit::Line, egui::vec2(*x, *y))
                        }

                        baseview::ScrollDelta::Pixels { x, y } => (
                            egui::MouseWheelUnit::Point,
                            egui::vec2(*x, *y) * self.points_per_pixel
                                / self.egui_ctx.zoom_factor(),
                        ),
                    };

                    if cfg!(target_os = "macos") {
                        // This is still buggy in winit despite
                        // https://github.com/rust-windowing/winit/issues/1695 being closed
                        //
                        // TODO: See if this is an issue in baseview as well.
                        delta.x *= -1.0;
                    }

                    self.egui_input.events.push(egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers: self.egui_input.modifiers,
                    });
                }
                baseview::MouseEvent::CursorLeft => {
                    self.pointer_pos_in_points = None;
                    self.pointer_pos_in_window = None;
                    self.egui_input.events.push(egui::Event::PointerGone);
                }
                // PVSYNTH patch: forward OS file drag-and-drop to egui's hovered/dropped files.
                baseview::MouseEvent::DragEntered { position, data, .. }
                | baseview::MouseEvent::DragMoved { position, data, .. } => {
                    let zoom = self.egui_ctx.zoom_factor();
                    let pos = pos2(position.x as f32 / zoom, position.y as f32 / zoom);
                    self.pointer_pos_in_points = Some(pos);
                    self.egui_input.events.push(egui::Event::PointerMoved(pos));
                    self.egui_input.hovered_files = match data {
                        baseview::DropData::Files(files) => files
                            .iter()
                            .map(|path| egui::HoveredFile {
                                path: Some(path.clone()),
                                ..Default::default()
                            })
                            .collect(),
                        baseview::DropData::None => Vec::new(),
                    };
                    return EventStatus::AcceptDrop(baseview::DropEffect::Copy);
                }
                baseview::MouseEvent::DragLeft => {
                    self.egui_input.hovered_files.clear();
                }
                baseview::MouseEvent::DragDropped { data, .. } => {
                    self.egui_input.hovered_files.clear();
                    if let baseview::DropData::Files(files) = data {
                        self.egui_input
                            .dropped_files
                            .extend(files.iter().map(|path| egui::DroppedFile {
                                path: Some(path.clone()),
                                ..Default::default()
                            }));
                    }
                    return EventStatus::AcceptDrop(baseview::DropEffect::Copy);
                }
                _ => {}
            },
            baseview::Event::Keyboard(event) => {
                use keyboard_types::Code;

                let pressed = event.state == keyboard_types::KeyState::Down;

                match event.code {
                    Code::ShiftLeft | Code::ShiftRight => self.egui_input.modifiers.shift = pressed,
                    Code::ControlLeft | Code::ControlRight => {
                        self.egui_input.modifiers.ctrl = pressed;

                        #[cfg(not(target_os = "macos"))]
                        {
                            self.egui_input.modifiers.command = pressed;
                        }
                    }
                    Code::AltLeft | Code::AltRight => self.egui_input.modifiers.alt = pressed,
                    Code::MetaLeft | Code::MetaRight => {
                        #[cfg(target_os = "macos")]
                        {
                            self.egui_input.modifiers.mac_cmd = pressed;
                            self.egui_input.modifiers.command = pressed;
                        }
                        // prevent `rustfmt` from breaking this
                    }
                    _ => (),
                }

                // PVSYNTH patch: every key goes back to the host (its transport, shortcuts and
                // computer MIDI keyboard), unless a text field is being edited.
                let is_modifier = matches!(
                    event.code,
                    Code::ShiftLeft | Code::ShiftRight | Code::ControlLeft | Code::ControlRight
                        | Code::AltLeft | Code::AltRight | Code::MetaLeft | Code::MetaRight
                );
                if !is_modifier && !self.egui_ctx.wants_keyboard_input() {
                    return EventStatus::Ignored;
                }

                if let Some(key) = crate::translate::translate_virtual_key(&event.key)
                    .or_else(|| crate::translate::translate_code(event.code))
                {
                    self.egui_input.events.push(egui::Event::Key {
                        key,
                        physical_key: crate::translate::translate_code(event.code),
                        pressed,
                        repeat: event.repeat,
                        modifiers: self.egui_input.modifiers,
                    });
                }

                if pressed {
                    // VirtualKeyCode::Paste etc in winit are broken/untrustworthy,
                    // so we detect these things manually:
                    //
                    // TODO: See if this is an issue in baseview as well.
                    if is_cut_command(self.egui_input.modifiers, event.code) {
                        self.egui_input.events.push(egui::Event::Cut);
                    } else if is_copy_command(self.egui_input.modifiers, event.code) {
                        self.egui_input.events.push(egui::Event::Copy);
                    } else if is_paste_command(self.egui_input.modifiers, event.code) {
                        if let Some(clipboard_ctx) = &mut self.clipboard_ctx {
                            match clipboard_ctx.get_contents() {
                                Ok(contents) => {
                                    self.egui_input.events.push(egui::Event::Text(contents))
                                }
                                Err(err) => {
                                    log::error!("Paste error: {}", err);
                                }
                            }
                        }
                    } else if let keyboard_types::Key::Character(written) = &event.key {
                        if !self.egui_input.modifiers.ctrl && !self.egui_input.modifiers.command {
                            self.egui_input
                                .events
                                .push(egui::Event::Text(written.clone()));
                        }
                    }
                }
            }
            baseview::Event::Window(event) => match event {
                baseview::WindowEvent::Resized(window_info) => {
                    self.pixels_per_point = match self.scale_policy {
                        WindowScalePolicy::ScaleFactor(scale) => scale,
                        WindowScalePolicy::SystemScaleFactor => window_info.scale(),
                    } as f32;
                    self.points_per_pixel = self.pixels_per_point.recip();

                    self.physical_size = window_info.physical_size();

                    let screen_rect = calculate_screen_rect(
                        self.physical_size,
                        self.points_per_pixel / self.egui_ctx.zoom_factor(),
                    );

                    self.egui_input.screen_rect = Some(screen_rect);

                    let viewport_info = self
                        .egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap();
                    viewport_info.native_pixels_per_point = Some(self.pixels_per_point);
                    viewport_info.inner_rect = Some(screen_rect);

                    // Schedule to repaint on the next frame.
                    self.pace.wake(Instant::now());
                }
                baseview::WindowEvent::Focused => {
                    self.egui_input
                        .events
                        .push(egui::Event::WindowFocused(true));
                    #[cfg(target_os = "macos")]
                    let click = crate::macos_first_click::current_click(window);
                    #[cfg(target_os = "macos")]
                    if let Some(click) = click.filter(|_| {
                        crate::macos_first_click::should_fake_press(
                            click,
                            self.first_click_down,
                            self.last_real_click,
                        )
                    }) {
                        if let Some(pos) = self.pointer_pos_in_points {
                            self.last_real_click = Some(click);
                            self.first_click_down = true;
                            self.egui_input.events.push(egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed: true,
                                modifiers: self.egui_input.modifiers,
                            });
                        }
                    }
                    self.egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap()
                        .focused = Some(true);
                }
                baseview::WindowEvent::Unfocused => {
                    self.egui_input
                        .events
                        .push(egui::Event::WindowFocused(false));
                    self.egui_input
                        .viewports
                        .get_mut(&self.viewport_id)
                        .unwrap()
                        .focused = Some(false);
                }
                baseview::WindowEvent::WillClose => {}
            },
        }

        EventStatus::Captured
    }
}

fn is_cut_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyX)
        || (cfg!(target_os = "windows")
            && modifiers.shift
            && keycode == keyboard_types::Code::Delete)
}

fn is_copy_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyC)
        || (cfg!(target_os = "windows")
            && modifiers.ctrl
            && keycode == keyboard_types::Code::Insert)
}

fn is_paste_command(modifiers: egui::Modifiers, keycode: keyboard_types::Code) -> bool {
    (modifiers.command && keycode == keyboard_types::Code::KeyV)
        || (cfg!(target_os = "windows")
            && modifiers.shift
            && keycode == keyboard_types::Code::Insert)
}

/// Calculate screen rectangle in logical size.
fn calculate_screen_rect(physical_size: PhySize, points_per_pixel: f32) -> Rect {
    let logical_size = (
        physical_size.width as f32 * points_per_pixel,
        physical_size.height as f32 * points_per_pixel,
    );
    Rect::from_min_size(Pos2::new(0f32, 0f32), vec2(logical_size.0, logical_size.1))
}
