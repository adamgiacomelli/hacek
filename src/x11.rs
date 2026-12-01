//! The X11 backend.
//!
//! X11 has no input method protocol that works without the toolkits' help, so hacek watches the
//! keyboard instead: XInput2 raw events tell it about every key press while the application gets
//! the keys as usual. While the menu is open, hacek grabs the keys the menu uses (numbers, arrows,
//! Enter, Space, Escape) synchronously, so that it can pass one on after all; other keys go to the
//! application and close the menu. The choice is typed with XTest: a backspace, then the letter,
//! which hacek puts on a spare keycode first. Letters with variants do not repeat while hacek
//! runs, so that holding one types it once; they repeat again on exit.

use crate::{popup, Options, Position};
use hacek::engine::{Action, Engine, Meaning, Press};
use hacek::keys;
use hacek::variants::Variants;
use std::collections::VecDeque;
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xkb::{self as xkbp, ConnectionExt as _};
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use xkbcommon::xkb;

type Error = Box<dyn std::error::Error>;

/// How long hacek waits for its own XTest keys to come back.
const ECHO_TIMEOUT: Duration = Duration::from_secs(1);

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _XKB_RULES_NAMES,
        RESOURCE_MANAGER,
        _NET_ACTIVE_WINDOW,
        _NET_WM_STATE,
        _NET_WM_STATE_FULLSCREEN,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_TOOLTIP,
        _HACEK_RUNNING,
    }
}

/// The menu on screen.
struct Window {
    id: xproto::Window,
    gc: xproto::Gcontext,
    depth: u8,
}

struct App {
    conn: RustConnection,
    atoms: Atoms,
    root: xproto::Window,
    options: Options,
    engine: Engine,
    variants: Variants,
    xkb: xkb::Context,
    rules: Vec<u8>,
    state: Option<xkb::State>,
    backspace: u8,
    /// The XTest keyboard, whose raw events may be our own.
    xtest: u16,
    /// Our own XTest key events that are still to come back as raw events.
    echoes: VecDeque<(u32, bool, Instant)>,
    /// Letter keys whose repeat hacek turned off.
    repeat_off: Vec<u8>,
    /// Keycodes with no symbols, to type any letter with; and what we put on them.
    spare: Vec<u8>,
    typed: VecDeque<(char, u8)>,
    window: Option<Window>,
    shown: Option<(Vec<char>, Option<usize>)>,
    /// Whether the server can give windows shapes.
    shape: bool,
    /// Keys the menu takes while open.
    menu_keys: Vec<u8>,
    scale: i32,
}

impl App {
    fn new(conn: RustConnection, screen: usize, options: Options) -> Result<Self, Error> {
        let setup = conn.setup();
        let root = setup.roots[screen].root;
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let missing = |ext| format!("the X server lacks the {ext} extension");
        for ext in [
            xinput::X11_EXTENSION_NAME,
            xkbp::X11_EXTENSION_NAME,
            "XTEST",
        ] {
            conn.extension_information(ext)?
                .ok_or_else(|| missing(ext))?;
        }
        let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
        if (version.major_version, version.minor_version) < (2, 1) {
            return Err("the X server's XInput is older than 2.1".into());
        }
        conn.xkb_use_extension(1, 0)?.reply()?;
        let atoms = Atoms::new(&conn)?.reply()?;

        // One hacek per display, by owning a selection.
        let owner = conn.generate_id()?;
        conn.create_window(
            0,
            owner,
            root,
            -1,
            -1,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_ONLY,
            0,
            &Default::default(),
        )?;
        let running = "another hacek is already running on this display";
        if conn
            .get_selection_owner(atoms._HACEK_RUNNING)?
            .reply()?
            .owner
            != x11rb::NONE
        {
            return Err(running.into());
        }
        conn.set_selection_owner(owner, atoms._HACEK_RUNNING, x11rb::CURRENT_TIME)?;
        if conn
            .get_selection_owner(atoms._HACEK_RUNNING)?
            .reply()?
            .owner
            != owner
        {
            return Err(running.into());
        }

        let xtest = conn
            .xinput_xi_query_device(0u16)?
            .reply()?
            .infos
            .iter()
            .find(|d| {
                d.type_ == xinput::DeviceType::SLAVE_KEYBOARD
                    && d.name.windows(5).any(|w| w == b"XTEST")
            })
            .map_or(u16::MAX, |d| d.deviceid);

        let mapping = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = mapping.keysyms_per_keycode.max(1) as usize;
        // From the top, where keyboards have the fewest keys
        let spare = (min..=max)
            .rev()
            .filter(|k| {
                mapping.keysyms[(k - min) as usize * per..][..per]
                    .iter()
                    .all(|s| *s == 0)
            })
            .collect();

        // Keys, whoever has the keyboard; modifier and layout changes; and keyboard layout changes.
        conn.xinput_xi_select_events(
            root,
            &[xinput::EventMask {
                deviceid: 1, // all master devices
                mask: vec![
                    xinput::XIEventMask::RAW_KEY_PRESS | xinput::XIEventMask::RAW_KEY_RELEASE,
                ],
            }],
        )?;
        let notify = xkbp::EventType::STATE_NOTIFY;
        let none = xkbp::MapPart::from(0u16);
        conn.xkb_select_events(
            xkbp::ID::USE_CORE_KBD.into(),
            0u16.into(),
            notify,
            none,
            none,
            &Default::default(),
        )?;
        conn.change_window_attributes(
            root,
            &xproto::ChangeWindowAttributesAux::new()
                .event_mask(xproto::EventMask::PROPERTY_CHANGE),
        )?;

        let conn_has_shape = conn.extension_information(shape::X11_EXTENSION_NAME)?.is_some();
        let mut app = App {
            conn,
            atoms,
            root,
            engine: Engine::new(options.delay),
            options,
            variants: Variants::default(),
            xkb: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            rules: vec![1], // not a real value, so that the first load happens
            state: None,
            backspace: 22,
            xtest,
            echoes: VecDeque::new(),
            repeat_off: vec![],
            spare,
            typed: VecDeque::new(),
            window: None,
            shown: None,
            shape: conn_has_shape,
            menu_keys: vec![],
            scale: 1,
        };
        app.load_keymap()?;
        app.scale = app.scale()?;
        Ok(app)
    }

    /// Compile the keymap the server uses, from the names setxkbmap and the X server leave on
    /// the root window, and work out the variants from it.
    fn load_keymap(&mut self) -> Result<(), Error> {
        let names = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms._XKB_RULES_NAMES,
                xproto::AtomEnum::STRING,
                0,
                1024,
            )?
            .reply()?
            .value;
        if names == self.rules {
            return Ok(());
        }
        let mut parts = names
            .split(|b| *b == 0)
            .map(|p| String::from_utf8_lossy(p).into_owned());
        let mut next = || parts.next().unwrap_or_default();
        let (rules, model, layout, variant, opts) = (next(), next(), next(), next(), next());
        let keymap = xkb::Keymap::new_from_names(
            &self.xkb,
            &rules,
            &model,
            &layout,
            &variant,
            (!opts.is_empty()).then_some(opts),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| format!("cannot compile the keyboard layout {layout:?}"))?;
        self.rules = names;

        self.variants = self.options.configured.clone();
        self.variants.add_keymap(&keymap, self.options.altgr);
        if self.variants.is_empty() {
            eprintln!("hacek: no layout has accented letters, try e.g. --layout si");
        }
        self.menu_keys = keys::menu_keys(&keymap)
            .iter()
            .map(|k| k.raw() as u8)
            .collect();
        if let Some(k) = keys::key_for(&keymap, xkb::keysyms::KEY_BackSpace) {
            self.backspace = k.raw() as u8;
        }
        let mut state = xkb::State::new(&keymap);
        let s = self
            .conn
            .xkb_get_state(xkbp::ID::USE_CORE_KBD.into())?
            .reply()?;
        state.update_mask(
            u16::from(s.base_mods) as u32,
            u16::from(s.latched_mods) as u32,
            u16::from(s.locked_mods) as u32,
            s.base_group as u32,
            s.latched_group as u32,
            u8::from(s.locked_group) as u32,
        );
        self.state = Some(state);

        // Held letters type once. On exit they repeat again, whatever they did before, so that
        // a hacek that was killed and could not clean up is made good by the next one.
        self.restore_repeat()?;
        for key in keys::keys_with_variants(&keymap, &self.variants) {
            let k = key.raw() as u8;
            self.set_repeat(k, false)?;
            self.repeat_off.push(k);
        }
        Ok(())
    }

    fn set_repeat(&self, key: u8, on: bool) -> Result<(), Error> {
        let mode = if on {
            xproto::AutoRepeatMode::ON
        } else {
            xproto::AutoRepeatMode::OFF
        };
        self.conn.change_keyboard_control(
            &xproto::ChangeKeyboardControlAux::new()
                .key(key as u32)
                .auto_repeat_mode(mode),
        )?;
        Ok(())
    }

    fn restore_repeat(&mut self) -> Result<(), Error> {
        for k in std::mem::take(&mut self.repeat_off) {
            self.set_repeat(k, true)?;
        }
        Ok(())
    }

    /// Put things back as they were: key repeat, spare keycodes, the keyboard.
    fn restore(&mut self) -> Result<(), Error> {
        self.hide()?;
        self.restore_repeat()?;
        for (_, code) in std::mem::take(&mut self.typed) {
            self.conn.change_keyboard_mapping(1, code, 2, &[0, 0])?;
        }
        self.conn.sync()?;
        Ok(())
    }

    /// The menu's scale, from Xft.dpi as desktops set it.
    fn scale(&self) -> Result<i32, Error> {
        let resources = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms.RESOURCE_MANAGER,
                xproto::AtomEnum::STRING,
                0,
                1 << 16,
            )?
            .reply()?
            .value;
        let dpi = String::from_utf8_lossy(&resources)
            .lines()
            .find_map(|l| l.strip_prefix("Xft.dpi:")?.trim().parse::<f64>().ok())
            .unwrap_or(96.0);
        Ok(((dpi / 96.0).round() as i32).max(1))
    }

    fn event(&mut self, event: Event) -> Result<(), Error> {
        match event {
            // Raw events tell of every key; ordinary ones of keys that hacek grabbed.
            Event::XinputRawKeyPress(e) => self.raw_key(e.sourceid, e.detail, true)?,
            Event::XinputRawKeyRelease(e) => self.raw_key(e.sourceid, e.detail, false)?,
            Event::KeyPress(e) => self.grabbed_key(e.detail, true)?,
            Event::KeyRelease(e) => self.grabbed_key(e.detail, false)?,
            Event::XkbStateNotify(s) => {
                if let Some(state) = &mut self.state {
                    state.update_mask(
                        u16::from(s.base_mods) as u32,
                        u16::from(s.latched_mods) as u32,
                        u16::from(s.locked_mods) as u32,
                        s.base_group as u32,
                        s.latched_group as u32,
                        u8::from(s.locked_group) as u32,
                    );
                }
            }
            Event::PropertyNotify(p) if p.window == self.root => {
                if p.atom == self.atoms._XKB_RULES_NAMES {
                    self.load_keymap()?;
                } else if p.atom == self.atoms.RESOURCE_MANAGER {
                    self.scale = self.scale()?;
                }
            }
            Event::Expose(e) if e.count == 0 => self.redraw()?,
            // Keys other clients grabbed, such as Shift+Escape, stay theirs.
            Event::Error(e) if e.major_opcode == xproto::GRAB_KEY_REQUEST => {}
            Event::Error(e) => eprintln!(
                "hacek: X error {:?} from request {}",
                e.error_kind, e.major_opcode
            ),
            _ => {}
        }
        Ok(())
    }

    fn raw_key(&mut self, source: u16, code: u32, down: bool) -> Result<(), Error> {
        if source == self.xtest {
            // The server drops some, such as presses of keys that are down already.
            let now = Instant::now();
            self.echoes.retain(|e| now.duration_since(e.2) < ECHO_TIMEOUT);
            if let Some(i) = self.echoes.iter().position(|e| (e.0, e.1) == (code, down)) {
                self.echoes.remove(i);
                return Ok(());
            }
        }
        if self.window.is_some() && self.menu_keys.contains(&(code as u8)) {
            return Ok(()); // comes again as a grabbed key
        }
        let actions = self.key(code, down);
        self.run(actions)
    }

    /// A key of the menu, which the application has not seen, and the keyboard waits for hacek
    /// to say whether it should.
    fn grabbed_key(&mut self, code: u8, down: bool) -> Result<(), Error> {
        let actions = self.key(code as u32, down);
        if down {
            let mode = if actions.contains(&Action::Key(code as u32, true)) {
                xproto::Allow::REPLAY_KEYBOARD
            } else {
                xproto::Allow::ASYNC_KEYBOARD
            };
            self.conn.allow_events(mode, x11rb::CURRENT_TIME)?;
            // Until the key is released, the grab holds the keyboard, also against XTest.
            self.conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
        }
        self.run(actions)
    }

    fn key(&mut self, code: u32, down: bool) -> Vec<Action> {
        if down {
            let press = self.press(code);
            self.engine.press(press, Instant::now())
        } else {
            self.engine.release(code)
        }
    }

    fn press(&self, code: u32) -> Press {
        match &self.state {
            Some(state) => keys::press(state, &self.variants, code, xkb::Keycode::new(code), false),
            None => Press {
                code,
                letter: None,
                digit: None,
                meaning: Meaning::Other,
                variants: vec![],
            },
        }
    }

    fn tick(&mut self) -> Result<(), Error> {
        let actions = self.engine.tick(Instant::now());
        self.run(actions)
    }

    fn run(&mut self, actions: Vec<Action>) -> Result<(), Error> {
        for action in actions {
            match action {
                // The application gets keys by itself, grabbed ones by replay.
                Action::Key(..) => {}
                Action::Show(variants, selected) => {
                    self.shown = Some((variants, selected));
                    if self.window.is_none() && !self.show()? {
                        let actions = self.engine.reset();
                        self.shown = None;
                        return self.run(actions);
                    }
                    self.redraw()?;
                }
                Action::Hide => self.hide()?,
                Action::Replace { new, .. } => {
                    self.tap(self.backspace)?;
                    self.type_char(new)?;
                }
            }
        }
        Ok(())
    }

    fn fake(&mut self, code: u8, down: bool) -> Result<(), Error> {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(kind, code, x11rb::CURRENT_TIME, self.root, 0, 0, 0)?;
        self.echoes.push_back((code as u32, down, Instant::now()));
        Ok(())
    }

    fn tap(&mut self, code: u8) -> Result<(), Error> {
        self.fake(code, true)?;
        self.fake(code, false)
    }

    /// Type `c` from a spare keycode, which keeps it for next time.
    fn type_char(&mut self, c: char) -> Result<(), Error> {
        let code = match self.typed.iter().find(|t| t.0 == c) {
            Some(&(_, code)) => code,
            None => {
                let code = match self.spare.pop() {
                    Some(code) => code,
                    // All in use: take the one used longest ago.
                    None => match self.typed.pop_front() {
                        Some((_, code)) => code,
                        None => {
                            eprintln!("hacek: the keyboard has no free keycode to type {c} with");
                            return Ok(());
                        }
                    },
                };
                let sym = xkb::utf32_to_keysym(c as u32).raw();
                // The same on both levels, so that Shift held from a capital does not matter.
                self.conn.change_keyboard_mapping(1, code, 2, &[sym, sym])?;
                self.typed.push_back((c, code));
                code
            }
        };
        self.tap(code)
    }

    /// Open the menu and take the keyboard. False if this is no time for a menu.
    fn show(&mut self) -> Result<bool, Error> {
        if self.fullscreen()? {
            return Ok(false); // most likely a game, where a held S means walking backwards
        }
        let probe = self
            .conn
            .grab_keyboard(
                false,
                self.root,
                x11rb::CURRENT_TIME,
                xproto::GrabMode::ASYNC,
                xproto::GrabMode::ASYNC,
            )?
            .reply()?;
        if probe.status != xproto::GrabStatus::SUCCESS {
            return Ok(false); // a menu or screen locker has the keyboard
        }
        self.conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
        // Take only the keys the menu uses, with the modifiers that do not make them shortcuts.
        // Other keys go to the application, and close the menu as hacek sees them go by.
        // The keyboard waits on each grabbed key, which hacek may then pass on after all.
        use xproto::ModMask as M;
        for key in &self.menu_keys {
            for i in 0..8u16 {
                let mods = [M::SHIFT, M::LOCK, M::M2]
                    .iter()
                    .enumerate()
                    .filter(|(b, _)| i & (1 << b) != 0)
                    .fold(M::from(0u16), |a, (_, m)| a | *m);
                self.conn.grab_key(
                    false,
                    self.root,
                    mods,
                    *key,
                    xproto::GrabMode::ASYNC,
                    xproto::GrabMode::SYNC,
                )?;
            }
        }
        let n = self.shown.as_ref().map_or(0, |s| s.0.len());
        let (w, h) = popup::size(n);
        let (w, h) = (w * self.scale, h * self.scale);
        let (x, y) = self.place(w, h)?;

        let screen = &self.conn.setup().roots[0];
        let argb = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == xproto::VisualClass::TRUE_COLOR)
            .map(|v| v.visual_id);
        let (depth, visual, colormap) = match argb {
            Some(visual) => {
                let colormap = self.conn.generate_id()?;
                self.conn.create_colormap(
                    xproto::ColormapAlloc::NONE,
                    colormap,
                    self.root,
                    visual,
                )?;
                (32, visual, colormap)
            }
            None => (
                screen.root_depth,
                screen.root_visual,
                screen.default_colormap,
            ),
        };
        let id = self.conn.generate_id()?;
        self.conn.create_window(
            depth,
            id,
            self.root,
            x as i16,
            y as i16,
            w as u16,
            h as u16,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            visual,
            &xproto::CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .colormap(colormap)
                .override_redirect(1)
                .event_mask(xproto::EventMask::EXPOSURE),
        )?;
        if argb.is_some() {
            self.conn.free_colormap(colormap)?;
        }
        let (a, t) = (
            self.atoms._NET_WM_WINDOW_TYPE,
            self.atoms._NET_WM_WINDOW_TYPE_TOOLTIP,
        );
        self.conn.change_property32(
            xproto::PropMode::REPLACE,
            id,
            a,
            xproto::AtomEnum::ATOM,
            &[t],
        )?;
        self.conn.change_property8(
            xproto::PropMode::REPLACE,
            id,
            xproto::AtomEnum::WM_CLASS,
            xproto::AtomEnum::STRING,
            b"hacek\0hacek\0",
        )?;
        let gc = self.conn.generate_id()?;
        self.conn.create_gc(gc, id, &Default::default())?;
        self.conn.map_window(id)?;
        self.window = Some(Window { id, gc, depth });
        Ok(true)
    }

    fn hide(&mut self) -> Result<(), Error> {
        self.shown = None;
        if let Some(w) = self.window.take() {
            self.conn.free_gc(w.gc)?;
            self.conn.destroy_window(w.id)?;
            for key in &self.menu_keys {
                self.conn
                    .ungrab_key(*key, self.root, xproto::ModMask::ANY)?;
            }
        }
        Ok(())
    }

    fn redraw(&self) -> Result<(), Error> {
        let (Some((variants, selected)), Some(w)) = (&self.shown, &self.window) else {
            return Ok(());
        };
        let image = popup::draw(variants, *selected, self.scale)?;
        // Round corners also without a compositor: cut away what is mostly transparent.
        let mut rects = vec![];
        for y in 0..image.height {
            let row = &image.data[(y * image.stride) as usize..][..(image.width * 4) as usize];
            let solid = |x: &i32| row[*x as usize * 4 + 3] >= 128;
            if let (Some(a), Some(b)) = ((0..image.width).find(solid), (0..image.width).rfind(solid)) {
                rects.push(xproto::Rectangle { x: a as i16, y: y as i16, width: (b - a + 1) as u16, height: 1 });
            }
        }
        if self.shape {
            self.conn.shape_rectangles(
                shape::SO::SET, shape::SK::BOUNDING, xproto::ClipOrdering::Y_SORTED, w.id, 0, 0, &rects,
            )?;
        }
        // Within the core protocol's request size
        let rows = (200_000 / image.stride).max(1);
        for top in (0..image.height).step_by(rows as usize) {
            let n = rows.min(image.height - top);
            let data = &image.data[(top * image.stride) as usize..][..(n * image.stride) as usize];
            self.conn.put_image(
                xproto::ImageFormat::Z_PIXMAP,
                w.id,
                w.gc,
                image.width as u16,
                n as u16,
                0,
                top as i16,
                0,
                w.depth,
                data,
            )?;
        }
        Ok(())
    }

    /// Where the menu goes: on the screen with the focused window, or else the pointer.
    fn place(&self, w: i32, h: i32) -> Result<(i32, i32), Error> {
        let focus = self.conn.get_input_focus()?.reply()?.focus;
        let (cx, cy) = match self.center_of(focus) {
            Some(c) => c,
            None => {
                let p = self.conn.query_pointer(self.root)?.reply()?;
                (p.root_x as i32, p.root_y as i32)
            }
        };
        let screen = &self.conn.setup().roots[0];
        let full = (
            0,
            0,
            screen.width_in_pixels as i32,
            screen.height_in_pixels as i32,
        );
        let monitors = match self.conn.randr_get_monitors(self.root, true) {
            Ok(cookie) => cookie.reply().map(|r| r.monitors).unwrap_or_default(),
            Err(_) => vec![],
        };
        let (mx, my, mw, mh) = monitors
            .iter()
            .map(|m| (m.x as i32, m.y as i32, m.width as i32, m.height as i32))
            .find(|(x, y, w, h)| (*x..x + w).contains(&cx) && (*y..y + h).contains(&cy))
            .unwrap_or(full);
        let margin = 100 * self.scale;
        let y = match self.options.position {
            Position::Bottom | Position::Caret => my + mh - h - margin,
            Position::Top => my + margin,
            Position::Center => my + (mh - h) / 2,
        };
        Ok((mx + (mw - w) / 2, y))
    }

    fn center_of(&self, window: xproto::Window) -> Option<(i32, i32)> {
        if window <= 1 {
            return None; // None or PointerRoot
        }
        let g = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let t = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        Some((
            t.dst_x as i32 + g.width as i32 / 2,
            t.dst_y as i32 + g.height as i32 / 2,
        ))
    }

    fn fullscreen(&self) -> Result<bool, Error> {
        let active = self
            .conn
            .get_property(
                false,
                self.root,
                self.atoms._NET_ACTIVE_WINDOW,
                xproto::AtomEnum::WINDOW,
                0,
                1,
            )?
            .reply()?;
        let Some(window) = active
            .value32()
            .and_then(|mut v| v.next())
            .filter(|w| *w != 0)
        else {
            return Ok(false);
        };
        let Ok(cookie) = self.conn.get_property(
            false,
            window,
            self.atoms._NET_WM_STATE,
            xproto::AtomEnum::ATOM,
            0,
            64,
        ) else {
            return Ok(false);
        };
        let Ok(state) = cookie.reply() else {
            return Ok(false);
        };
        Ok(state
            .value32()
            .is_some_and(|mut v| v.any(|a| a == self.atoms._NET_WM_STATE_FULLSCREEN)))
    }
}

pub fn run(options: Options) -> Result<(), Error> {
    let (conn, screen) = x11rb::connect(None).map_err(|e| format!("cannot connect to X11: {e}"))?;
    let mut app = App::new(conn, screen, options)?;

    let (mut quit, quit_writer) = UnixStream::pair()?;
    quit.set_nonblocking(true)?;
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::low_level::pipe::register(signal, quit_writer.try_clone()?)?;
    }

    let result = (|| -> Result<(), Error> {
        loop {
            app.tick()?;
            if let Some(event) = app.conn.poll_for_event()? {
                app.event(event)?;
                continue;
            }
            app.conn.flush()?;
            let timeout = app.engine.deadline().map(|at| {
                let left = at.saturating_duration_since(Instant::now());
                rustix::event::Timespec {
                    tv_sec: left.as_secs() as _,
                    tv_nsec: left.subsec_nanos() as _,
                }
            });
            let x = app.conn.stream().as_fd();
            let mut fds = [
                rustix::event::PollFd::new(&x, rustix::event::PollFlags::IN),
                rustix::event::PollFd::new(&quit, rustix::event::PollFlags::IN),
            ];
            match rustix::event::poll(&mut fds, timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
            if quit.read(&mut [0; 8]).is_ok_and(|n| n > 0) {
                return Ok(());
            }
        }
    })();
    // Also after an error, if the server is still there.
    let restored = app.restore();
    result.and(restored)
}
