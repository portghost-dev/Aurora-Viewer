//! The surface of the tray's cards on a Wayland desktop: a layer-shell
//! surface (wlr-layer-shell), held at a corner of the screen over the
//! windows, which the compositor neither tiles nor gives the keyboard to
//! unasked. A window of the window library cannot be that: on Wayland a
//! program does not place its own windows.
//!
//! On a connection of its own, apart from the window library's: its events
//! are read here, by `pump`, and nothing of the viewer's windows passes
//! through it. The renderer draws on it through its raw handles (`Handle`),
//! as on a window outside.
//!
//! The keyboard comes to it only while a card's reply is being typed
//! (`Surface::keyboard`): the keys are read here too, through the layout
//! the compositor sends (libxkbcommon, as `keybinds/layout/linux.rs`), with
//! its dead keys. An input method does not reach a surface of this kind:
//! where one is set up (`input_method`), the reply is typed in the chat
//! window instead.
//!
//! Aurora's own: the Legacy Viewer has no tray.

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::pointer::cursor_shape::CursorShapeManager;
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::{
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry, delegate_seat, registry_handlers,
};
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use winit::raw_window_handle as rwh;

/// From the screen's top and right edges to the cards.
const MARGIN: (i32, i32) = (12, 12);

struct State {
    registry: RegistryState,
    output: OutputState,
    seat: SeatState,
    pointer: Option<wl_pointer::WlPointer>,
    /// The arrow is asked for over the cards (cursor-shape), where the
    /// compositor has it: else the pointer keeps the last window's cursor.
    shapes: Option<CursorShapeManager>,
    shape: Option<WpCursorShapeDeviceV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    /// The layout the compositor sent, to read the keys with.
    keys: Option<keys::Keys>,
    /// The surface has the keyboard.
    focused: bool,
    modifiers: egui::Modifiers,
    /// The key held down, and when it next repeats.
    repeat: Option<(u32, Instant)>,
    /// How many times a second a held key repeats, and after how long.
    rate: (u32, Duration),
    /// Ctrl+V was pressed: who holds the clipboard gives the text
    /// (`Surface::take_paste`).
    paste: bool,
    /// The cards' surface, to tell its events from another's.
    surface: Option<wl_surface::WlSurface>,
    /// What the pointer did over the surface since `Surface::take_events`,
    /// in pixels of the surface.
    events: Vec<egui::Event>,
    /// Where the pointer is over the surface.
    at: Option<egui::Pos2>,
    /// The size the compositor gave the surface.
    size: Option<(u32, u32)>,
    closed: bool,
}

/// BTN_LEFT, BTN_RIGHT and BTN_MIDDLE of linux/input-event-codes.h.
fn button(code: u32) -> Option<egui::PointerButton> {
    match code {
        0x110 => Some(egui::PointerButton::Primary),
        0x111 => Some(egui::PointerButton::Secondary),
        0x112 => Some(egui::PointerButton::Middle),
        _ => None,
    }
}

/// The cards' surface, at the top right of the screen.
pub struct Surface {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    layer: LayerSurface,
    /// The keyboard was asked for (`keyboard`).
    typing: bool,
    /// How far under the corner it stands (`under`).
    under: u32,
}

/// What the renderer draws on: the connection's display and the surface.
/// They live as long as the `Surface`, which is dropped after the renderer
/// let go of its picture of them (`Outside::close_foreign`).
pub struct Handle {
    display: NonNull<std::ffi::c_void>,
    surface: NonNull<std::ffi::c_void>,
}

// SAFETY: the two pointers name objects of libwayland, which are used from
// any thread; the renderer only reads them to make its surface.
unsafe impl Send for Handle {}
// SAFETY: as above, nothing is written through them here.
unsafe impl Sync for Handle {}

impl rwh::HasDisplayHandle for Handle {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let raw = rwh::RawDisplayHandle::Wayland(rwh::WaylandDisplayHandle::new(self.display));
        // SAFETY: the display outlives the handle (see `Handle`).
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(raw) })
    }
}

impl rwh::HasWindowHandle for Handle {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let raw = rwh::RawWindowHandle::Wayland(rwh::WaylandWindowHandle::new(self.surface));
        // SAFETY: the surface outlives the handle (see `Handle`).
        Ok(unsafe { rwh::WindowHandle::borrow_raw(raw) })
    }
}

impl Surface {
    /// A surface `width` by `height` at the top right of the screen, once
    /// the compositor has given it its size. None where the desktop has no
    /// layer shell (GNOME), or is not Wayland.
    pub fn open(width: u32, height: u32) -> Option<Surface> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
        let handle = queue.handle();
        let compositor = CompositorState::bind(&globals, &handle).ok()?;
        let shell = match LayerShell::bind(&globals, &handle) {
            Ok(shell) => shell,
            Err(e) => {
                log::info!("tray cards: this desktop has no layer shell ({e})");
                return None;
            }
        };
        let surface = compositor.create_surface(&handle);
        let layer = shell.create_layer_surface(&handle, surface, Layer::Overlay, Some("aurora-viewer-cards"), None);
        layer.set_anchor(Anchor::TOP | Anchor::RIGHT);
        layer.set_margin(MARGIN.0, MARGIN.1, 0, 0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(width, height);
        // (the first commit, with no picture: the compositor answers with
        // the size to draw at)
        layer.commit();
        let mut state = State {
            registry: RegistryState::new(&globals),
            output: OutputState::new(&globals, &handle),
            seat: SeatState::new(&globals, &handle),
            pointer: None,
            shapes: CursorShapeManager::bind(&globals, &handle).ok(),
            shape: None,
            keyboard: None,
            keys: None,
            focused: false,
            modifiers: egui::Modifiers::NONE,
            repeat: None,
            rate: (25, Duration::from_millis(600)),
            paste: false,
            surface: Some(layer.wl_surface().clone()),
            events: Vec::new(),
            at: None,
            size: None,
            closed: false,
        };
        for _ in 0..8 {
            if state.size.is_some() || state.closed {
                break;
            }
            queue.roundtrip(&mut state).ok()?;
        }
        state.size?;
        Some(Surface {
            connection,
            queue,
            state,
            layer,
            typing: false,
            under: 0,
        })
    }

    /// Read what the compositor sent, without waiting.
    pub fn pump(&mut self) {
        let _ = self.queue.dispatch_pending(&mut self.state);
        let _ = self.connection.flush();
        if let Some(guard) = self.connection.prepare_read() {
            use std::os::fd::AsRawFd;
            let mut poll = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd, no wait.
            let ready = unsafe { libc::poll(&mut poll, 1, 0) } > 0;
            if ready {
                let _ = guard.read();
            }
        }
        let _ = self.queue.dispatch_pending(&mut self.state);
        self.state.repeat_held(Instant::now());
    }

    /// The keyboard goes to the cards (a reply is being typed), at once and
    /// without a click, or goes back to the window that had it.
    pub fn keyboard(&mut self, typing: bool) {
        if self.typing == typing {
            return;
        }
        self.typing = typing;
        self.layer.set_keyboard_interactivity(if typing {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        });
        self.layer.commit();
        if !typing {
            self.state.repeat = None;
        }
        log::debug!("tray cards: keyboard {}", if typing { "asked for" } else { "given back" });
    }

    /// `under` pixels lower than the corner: under another viewer's cards.
    pub fn under(&mut self, under: u32) {
        if self.under != under {
            self.under = under;
            self.layer.set_margin(MARGIN.0 + under as i32, MARGIN.1, 0, 0);
            self.layer.commit();
        }
    }

    /// The keyboard's layout was read: a reply can be typed here.
    pub fn can_type(&self) -> bool {
        self.state.keys.is_some()
    }

    /// Ctrl+V was pressed over the cards since the last call.
    pub fn take_paste(&mut self) -> bool {
        std::mem::take(&mut self.state.paste)
    }

    /// What the pointer did over the cards since the last call, in points
    /// of an interface `zoom` times larger than the surface's pixels.
    pub fn take_events(&mut self, zoom: f32) -> Vec<egui::Event> {
        let zoom = zoom.max(0.01);
        let mut events = std::mem::take(&mut self.state.events);
        for event in &mut events {
            match event {
                egui::Event::PointerMoved(at) => *at = (at.to_vec2() / zoom).to_pos2(),
                egui::Event::PointerButton { pos, .. } => *pos = (pos.to_vec2() / zoom).to_pos2(),
                _ => {}
            }
        }
        events
    }

    /// The pointer is over the cards.
    pub fn hovered(&self) -> bool {
        self.state.at.is_some()
    }

    /// The size the compositor gave it, in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.state.size.unwrap_or((1, 1))
    }

    /// The compositor closed it (its screen went): the cards have no
    /// surface until it is opened again.
    pub fn closed(&self) -> bool {
        self.state.closed
    }

    /// Ask for another size (the cards shown changed).
    pub fn resize(&mut self, width: u32, height: u32) {
        if self.state.size != Some((width, height)) {
            self.layer.set_size(width, height);
            self.layer.commit();
        }
    }

    /// The system's clipboard on this connection, where the keyboard is
    /// while a reply is typed. To be dropped before the surface: `Cards`
    /// holds it first.
    pub fn clipboard(&self) -> egui_winit::clipboard::Clipboard {
        let display = NonNull::new(self.connection.backend().display_ptr().cast())
            .map(|display| rwh::RawDisplayHandle::Wayland(rwh::WaylandDisplayHandle::new(display)));
        // SAFETY: the display lives as long as this surface's connection,
        // which outlives the clipboard (see above).
        unsafe { egui_winit::clipboard::Clipboard::new(display) }
    }

    pub fn handle(&self) -> Option<Arc<Handle>> {
        let display = NonNull::new(self.connection.backend().display_ptr().cast())?;
        let surface = NonNull::new(self.layer.wl_surface().id().as_ptr().cast())?;
        Some(Arc::new(Handle { display, surface }))
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.closed = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        let (width, height) = configure.new_size;
        if width > 0 && height > 0 {
            self.size = Some((width, height));
        }
    }
}

impl CompositorHandler for State {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}

    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}

    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(&mut self, _: &Connection, handle: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat.get_pointer(handle, &seat).ok();
            self.shape = self
                .shapes
                .as_ref()
                .zip(self.pointer.as_ref())
                .map(|(shapes, pointer)| shapes.get_shape_device(pointer, handle));
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(handle, ()));
        }
    }

    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            if let Some(shape) = self.shape.take() {
                shape.destroy();
            }
            pointer.release();
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
            self.focused = false;
            self.repeat = None;
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for State {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            if Some(&event.surface) != self.surface.as_ref() {
                continue;
            }
            let at = egui::pos2(event.position.0 as f32, event.position.1 as f32);
            if let PointerEventKind::Enter { serial } = event.kind
                && let Some(shape) = &self.shape
            {
                shape.set_shape(serial, Shape::Default);
            }
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.at.is_none() {
                        log::debug!("tray cards: pointer over them at {at:?}");
                    }
                    self.at = Some(at);
                    self.events.push(egui::Event::PointerMoved(at));
                }
                PointerEventKind::Leave { .. } => {
                    log::debug!("tray cards: pointer left");
                    self.at = None;
                    self.events.push(egui::Event::PointerGone);
                }
                PointerEventKind::Press { button: code, .. } | PointerEventKind::Release { button: code, .. } => {
                    if let Some(button) = button(code) {
                        log::debug!("tray cards: button {button:?} at {at:?}");
                        self.events.push(egui::Event::PointerButton {
                            pos: at,
                            button,
                            pressed: matches!(event.kind, PointerEventKind::Press { .. }),
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                }
                // (a card has nothing to scroll)
                PointerEventKind::Axis { .. } => {}
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(state: &mut Self, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                state.keys = keys::Keys::read(&fd, size as usize);
                if state.keys.is_none() {
                    log::warn!("tray cards: the keyboard's layout was not read, nothing is typed in them");
                }
            }
            wl_keyboard::Event::Enter { .. } => {
                log::debug!("tray cards: keyboard here");
                state.focused = true;
            }
            wl_keyboard::Event::Leave { .. } => {
                log::debug!("tray cards: keyboard gone");
                state.focused = false;
                state.repeat = None;
                state.modifiers = egui::Modifiers::NONE;
                if let Some(keys) = state.keys.as_mut() {
                    keys.forget();
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(keys) = state.keys.as_mut() {
                    state.modifiers = keys.modifiers(mods_depressed, mods_latched, mods_locked, group);
                }
            }
            wl_keyboard::Event::Key { key, state: pressed, .. } => {
                let pressed = matches!(pressed, WEnum::Value(wl_keyboard::KeyState::Pressed));
                if !pressed && state.repeat.is_some_and(|(held, _)| held == key) {
                    state.repeat = None;
                }
                state.key(key, pressed, false);
                if pressed && state.rate.0 > 0 && state.keys.as_ref().is_some_and(|keys| keys.repeats(key)) {
                    state.repeat = Some((key, Instant::now() + state.rate.1));
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.rate = (rate.max(0) as u32, Duration::from_millis(delay.max(0) as u64));
                if rate <= 0 {
                    state.repeat = None;
                }
            }
            _ => {}
        }
    }
}

impl State {
    /// The key `code` (of the kernel, as the compositor names it) went down
    /// or up: what the interface reads of it.
    fn key(&mut self, code: u32, pressed: bool, repeat: bool) {
        let Some(keys) = self.keys.as_mut() else {
            return;
        };
        let modifiers = self.modifiers;
        let sym = keys.sym(code);
        if let Some(key) = keys::named(sym) {
            self.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat,
                modifiers,
            });
        }
        if !pressed {
            return;
        }
        if modifiers.ctrl && !modifiers.alt {
            // (as the window library gives them for a window)
            match keys::named(sym) {
                Some(egui::Key::V) => self.paste = true,
                Some(egui::Key::C) => self.events.push(egui::Event::Copy),
                Some(egui::Key::X) => self.events.push(egui::Event::Cut),
                _ => {}
            }
            return;
        }
        if let Some(text) = keys.text(code, sym)
            && !text.is_empty()
            && !text.chars().any(char::is_control)
        {
            self.events.push(egui::Event::Text(text));
        }
    }

    /// The held key again, as many times as it was due since the last call.
    fn repeat_held(&mut self, now: Instant) {
        let Some((code, mut due)) = self.repeat else {
            return;
        };
        if self.rate.0 == 0 {
            self.repeat = None;
            return;
        }
        let step = Duration::from_millis(u64::from(1000 / self.rate.0.min(1000)).max(1));
        // (no more than a few at once: a pass that came late does not pour
        // a line of them)
        for _ in 0..4 {
            if now < due {
                break;
            }
            self.key(code, true, true);
            due += step;
        }
        if now >= due {
            due = now + step;
        }
        self.repeat = Some((code, due));
    }
}

/// This desktop lets the cards stand on a surface of their own: it is
/// Wayland with a layer shell (not GNOME's, not X11).
pub fn available() -> bool {
    let Ok(connection) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<State>(&connection) else {
        return false;
    };
    globals
        .contents()
        .with_list(|list| list.iter().any(|global| global.interface == "zwlr_layer_shell_v1"))
}

/// An input method is set up for this session (fcitx, ibus): it composes
/// in windows, not on the cards' surface.
pub fn input_method() -> bool {
    input_method_in(|name| std::env::var(name).ok())
}

fn input_method_in(read: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| read(name).filter(|value| !value.is_empty());
    let plain = ["none", "xim", "simple", "gtk-im-context-simple", "compose", "local"];
    let module = ["GTK_IM_MODULE", "QT_IM_MODULE", "SDL_IM_MODULE", "INPUT_METHOD"]
        .iter()
        .filter_map(|name| set(name))
        .any(|value| !plain.contains(&value.to_lowercase().as_str()));
    let x = set("XMODIFIERS")
        .and_then(|value| value.split("@im=").nth(1).map(str::to_lowercase))
        .is_some_and(|value| !value.is_empty() && !plain.contains(&value.as_str()));
    module || x
}

/// The keys read through the compositor's layout, with libxkbcommon.
mod keys {
    use std::ffi::{CString, c_char};
    use std::os::fd::OwnedFd;
    use xkbcommon_dl::{self as xkb, XkbCommon, XkbCommonCompose};

    pub struct Keys {
        lib: &'static XkbCommon,
        context: *mut xkb::xkb_context,
        keymap: *mut xkb::xkb_keymap,
        state: *mut xkb::xkb_state,
        compose: Option<Compose>,
    }

    /// The dead keys and the Compose key of the user's language.
    struct Compose {
        lib: &'static XkbCommonCompose,
        table: *mut xkb::xkb_compose_table,
        state: *mut xkb::xkb_compose_state,
    }

    impl Keys {
        /// The layout in the `size` bytes of `fd`, as wl_keyboard.keymap
        /// hands it.
        pub fn read(fd: &OwnedFd, size: usize) -> Option<Keys> {
            let lib = xkb::xkbcommon_option()?;
            // SAFETY: a private, read-only map of the compositor's file,
            // which the protocol says is `size` bytes; held for the call.
            let map = unsafe { memmap2::MmapOptions::new().len(size).map_copy_read_only(fd) }.ok()?;
            let text = map.split(|byte| *byte == 0).next()?;
            // SAFETY: the calls of libxkbcommon as documented; each object
            // is checked, and released once, here or in Drop.
            unsafe {
                let context = (lib.xkb_context_new)(xkb::xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
                if context.is_null() {
                    return None;
                }
                let keymap = (lib.xkb_keymap_new_from_buffer)(
                    context,
                    text.as_ptr().cast::<c_char>(),
                    text.len(),
                    xkb::xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1,
                    xkb::xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
                );
                if keymap.is_null() {
                    (lib.xkb_context_unref)(context);
                    return None;
                }
                let state = (lib.xkb_state_new)(keymap);
                if state.is_null() {
                    (lib.xkb_keymap_unref)(keymap);
                    (lib.xkb_context_unref)(context);
                    return None;
                }
                let compose = Compose::new(context);
                Some(Keys {
                    lib,
                    context,
                    keymap,
                    state,
                    compose,
                })
            }
        }

        /// The modifiers held, after the compositor's word on them.
        pub fn modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) -> egui::Modifiers {
            let active = |name: &[u8]| {
                // SAFETY: a live state, a name ending in a zero byte.
                unsafe {
                    (self.lib.xkb_state_mod_name_is_active)(
                        self.state,
                        name.as_ptr().cast::<c_char>(),
                        xkb::xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
                    ) > 0
                }
            };
            // SAFETY: a live state.
            unsafe { (self.lib.xkb_state_update_mask)(self.state, depressed, latched, locked, 0, 0, group) };
            let ctrl = active(xkb::XKB_MOD_NAME_CTRL);
            egui::Modifiers {
                alt: active(xkb::XKB_MOD_NAME_ALT),
                ctrl,
                shift: active(xkb::XKB_MOD_NAME_SHIFT),
                mac_cmd: false,
                command: ctrl,
            }
        }

        /// The symbol the key `code` gives with the modifiers held.
        pub fn sym(&self, code: u32) -> u32 {
            // SAFETY: a live state; the layout's codes are the kernel's
            // plus 8.
            unsafe { (self.lib.xkb_state_key_get_one_sym)(self.state, code.wrapping_add(8)) }
        }

        pub fn repeats(&self, code: u32) -> bool {
            // SAFETY: a live keymap.
            unsafe { (self.lib.xkb_keymap_key_repeats)(self.keymap, code.wrapping_add(8)) > 0 }
        }

        /// What pressing the key `code` types: nothing while a dead key
        /// waits for its letter, the two together after it.
        pub fn text(&mut self, code: u32, sym: u32) -> Option<String> {
            if let Some(compose) = self.compose.as_mut() {
                match compose.feed(sym) {
                    Composed::Waiting => return None,
                    Composed::Text(text) => return Some(text),
                    Composed::Nothing => {}
                }
            }
            let mut buffer = [0u8; 64];
            // SAFETY: a live state, a buffer of the size told.
            let length = unsafe {
                (self.lib.xkb_state_key_get_utf8)(self.state, code.wrapping_add(8), buffer.as_mut_ptr().cast::<c_char>(), buffer.len())
            };
            let length = usize::try_from(length).ok()?.min(buffer.len() - 1);
            String::from_utf8(buffer[..length].to_vec()).ok()
        }

        /// A dead key left waiting is forgotten (the keyboard went away).
        pub fn forget(&mut self) {
            if let Some(compose) = self.compose.as_mut() {
                // SAFETY: a live compose state.
                unsafe { (compose.lib.xkb_compose_state_reset)(compose.state) };
            }
        }
    }

    impl Drop for Keys {
        fn drop(&mut self) {
            self.compose = None;
            // SAFETY: the references taken in `read`, released once.
            unsafe {
                (self.lib.xkb_state_unref)(self.state);
                (self.lib.xkb_keymap_unref)(self.keymap);
                (self.lib.xkb_context_unref)(self.context);
            }
        }
    }

    enum Composed {
        Nothing,
        Waiting,
        Text(String),
    }

    impl Compose {
        /// # Safety
        /// `context` is a live context of libxkbcommon.
        unsafe fn new(context: *mut xkb::xkb_context) -> Option<Compose> {
            let lib = xkb::xkbcommon_compose_option()?;
            let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
                .unwrap_or_else(|| "C".to_owned());
            let locale = CString::new(locale).ok()?;
            // SAFETY: a live context, a C string; each object is checked.
            unsafe {
                let table = (lib.xkb_compose_table_new_from_locale)(
                    context,
                    locale.as_ptr(),
                    xkb::xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS,
                );
                if table.is_null() {
                    return None;
                }
                let state = (lib.xkb_compose_state_new)(table, xkb::xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS);
                if state.is_null() {
                    (lib.xkb_compose_table_unref)(table);
                    return None;
                }
                Some(Compose { lib, table, state })
            }
        }

        fn feed(&mut self, sym: u32) -> Composed {
            // SAFETY: a live compose state, a buffer of the size told.
            unsafe {
                if (self.lib.xkb_compose_state_feed)(self.state, sym) == xkb::xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED {
                    return Composed::Nothing;
                }
                match (self.lib.xkb_compose_state_get_status)(self.state) {
                    xkb::xkb_compose_status::XKB_COMPOSE_COMPOSING => Composed::Waiting,
                    xkb::xkb_compose_status::XKB_COMPOSE_COMPOSED => {
                        let mut buffer = [0u8; 64];
                        let length = (self.lib.xkb_compose_state_get_utf8)(self.state, buffer.as_mut_ptr().cast::<c_char>(), buffer.len());
                        (self.lib.xkb_compose_state_reset)(self.state);
                        let length = usize::try_from(length).unwrap_or(0).min(buffer.len() - 1);
                        Composed::Text(String::from_utf8(buffer[..length].to_vec()).unwrap_or_default())
                    }
                    xkb::xkb_compose_status::XKB_COMPOSE_CANCELLED => {
                        (self.lib.xkb_compose_state_reset)(self.state);
                        Composed::Waiting
                    }
                    xkb::xkb_compose_status::XKB_COMPOSE_NOTHING => Composed::Nothing,
                }
            }
        }
    }

    impl Drop for Compose {
        fn drop(&mut self) {
            // SAFETY: the references taken in `new`, released once.
            unsafe {
                (self.lib.xkb_compose_state_unref)(self.state);
                (self.lib.xkb_compose_table_unref)(self.table);
            }
        }
    }

    /// The key of the interface for a symbol of the layout: the keys that
    /// edit a line, and the letters and digits (for Ctrl+A and its like).
    pub fn named(sym: u32) -> Option<egui::Key> {
        use egui::Key;
        Some(match sym {
            0xff0d | 0xff8d => Key::Enter,
            0xff1b => Key::Escape,
            0xff08 => Key::Backspace,
            0xff09 => Key::Tab,
            0xffff => Key::Delete,
            0xff50 => Key::Home,
            0xff51 => Key::ArrowLeft,
            0xff52 => Key::ArrowUp,
            0xff53 => Key::ArrowRight,
            0xff54 => Key::ArrowDown,
            0xff57 => Key::End,
            0x30..=0x39 | 0x41..=0x5a | 0x61..=0x7a => {
                let letter = char::from_u32(sym)?.to_ascii_uppercase();
                Key::from_name(letter.encode_utf8(&mut [0; 4]))?
            }
            _ => return None,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_keys_that_edit_a_line_have_their_names() {
            assert_eq!(named(0xff0d), Some(egui::Key::Enter));
            assert_eq!(named(0xff8d), Some(egui::Key::Enter));
            assert_eq!(named(0xff1b), Some(egui::Key::Escape));
            assert_eq!(named(0xff08), Some(egui::Key::Backspace));
            assert_eq!(named(0x61), Some(egui::Key::A));
            assert_eq!(named(0x56), Some(egui::Key::V));
            assert_eq!(named(0x37), Some(egui::Key::Num7));
            assert_eq!(named(0xe9), None);
        }
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }

    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(State);
delegate_output!(State);
delegate_layer!(State);
delegate_seat!(State);
delegate_pointer!(State);
delegate_registry!(State);

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> bool {
        input_method_in(|name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()))
    }

    #[test]
    fn an_input_method_is_told_from_the_plain_keyboard() {
        assert!(!with(&[]));
        assert!(!with(&[("GTK_IM_MODULE", ""), ("XMODIFIERS", "")]));
        assert!(!with(&[("GTK_IM_MODULE", "simple"), ("XMODIFIERS", "@im=none")]));
        assert!(with(&[("GTK_IM_MODULE", "fcitx")]));
        assert!(with(&[("QT_IM_MODULE", "ibus")]));
        assert!(with(&[("XMODIFIERS", "@im=fcitx")]));
    }

    #[test]
    fn the_buttons_of_the_mouse_are_the_kernels() {
        assert_eq!(button(0x110), Some(egui::PointerButton::Primary));
        assert_eq!(button(0x111), Some(egui::PointerButton::Secondary));
        assert_eq!(button(0x113), None);
    }
}
