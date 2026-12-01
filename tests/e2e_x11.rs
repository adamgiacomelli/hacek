//! End-to-end tests on X11: hacek and real applications on a private Xvfb, driven by a fake
//! keyboard (XTest). Needs Xvfb and xterm, and Python with Tk, PyGObject (GTK 3) and PySide6 for
//! the toolkit tests:
//!
//!     cargo test --test e2e_x11 -- --ignored

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{self, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

// X key codes: kernel codes plus 8.
const ESC: u8 = 9;
const N1: u8 = 10;
const N2: u8 = 11;
const N9: u8 = 18;
const ENTER: u8 = 36;
const S: u8 = 39;
const D: u8 = 40;
const SHIFT: u8 = 50;
const Z: u8 = 52;
const X: u8 = 53;
const C: u8 = 54;
const RIGHT: u8 = 114;

/// hacek's default delay is 400 ms.
const LONG: u64 = 700;

struct Keyboard {
    conn: RustConnection,
    root: xproto::Window,
}

impl Keyboard {
    fn set(&self, code: u8, down: bool) {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(kind, code, x11rb::CURRENT_TIME, self.root, 0, 0, 0)
            .unwrap();
        self.conn.sync().unwrap();
    }

    fn hold(&self, code: u8, ms: u64) {
        self.set(code, true);
        sleep(Duration::from_millis(ms));
        self.set(code, false);
    }

    fn tap(&self, code: u8) {
        self.hold(code, 20);
    }

    /// Whether `key` repeats when held.
    fn repeats(&self, key: u8) -> bool {
        let control = self.conn.get_keyboard_control().unwrap().reply().unwrap();
        control.auto_repeats[key as usize / 8] & (1 << (key % 8)) != 0
    }

    /// Save the screen as a PPM image.
    fn screenshot(&self, path: &std::path::Path) {
        let g = self.conn.get_geometry(self.root).unwrap().reply().unwrap();
        let image = self
            .conn
            .get_image(xproto::ImageFormat::Z_PIXMAP, self.root, 0, 0, g.width, g.height, !0)
            .unwrap()
            .reply()
            .unwrap();
        let mut ppm = format!("P6 {} {} 255\n", g.width, g.height).into_bytes();
        for px in image.data.chunks(4) {
            ppm.extend([px[2], px[1], px[0]]);
        }
        fs::write(path, ppm).unwrap();
    }

    /// Windows hacek shows, by their class.
    fn menus(&self) -> usize {
        let tree = self.conn.query_tree(self.root).unwrap().reply().unwrap();
        tree.children
            .iter()
            .filter(|w| {
                let class = self.conn.get_property(
                    false,
                    **w,
                    xproto::AtomEnum::WM_CLASS,
                    xproto::AtomEnum::STRING,
                    0,
                    64,
                );
                let mapped = self
                    .conn
                    .get_window_attributes(**w)
                    .unwrap()
                    .reply()
                    .unwrap()
                    .map_state;
                class
                    .unwrap()
                    .reply()
                    .unwrap()
                    .value
                    .starts_with(b"hacek\0")
                    && mapped == xproto::MapState::VIEWABLE
            })
            .count()
    }
}

struct Desktop {
    dir: PathBuf,
    display: String,
    xvfb: Child,
    hacek: Child,
    keyboard: Keyboard,
    apps: Vec<Child>,
    // Last, so that the next test starts only after this one is cleaned up.
    _turn: MutexGuard<'static, ()>,
}

impl Desktop {
    fn new() -> Self {
        Self::with(&[])
    }

    fn with(options: &[&str]) -> Self {
        // The tests depend on timing, so one at a time.
        static TURN: Mutex<()> = Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());

        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("hacek-x11-test-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();

        // A display number nobody uses
        let number = (100 + std::process::id() % 400) * 10 + n;
        let display = format!(":{number}");
        let xvfb = Command::new("Xvfb")
            .args([&display, "-screen", "0", "800x400x24", "-nolisten", "tcp"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("these tests need Xvfb");
        let socket = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
        wait_for("Xvfb", || socket.exists().then_some(()));
        let (conn, screen) = wait_for("Xvfb", || x11rb::connect(Some(&display)).ok());
        let root = conn.setup().roots[screen].root;
        let keyboard = Keyboard { conn, root };
        let mut d = Desktop {
            dir,
            display,
            xvfb,
            hacek: dummy(),
            keyboard,
            apps: vec![],
            _turn: turn,
        };
        let mut hacek = d.client(env!("CARGO_BIN_EXE_hacek"));
        if std::env::var_os("HACEK_LOG").is_some() {
            hacek.stderr(Stdio::inherit());
        }
        d.hacek = hacek.args(["-l", "si"]).args(options).spawn().unwrap();
        wait_for("hacek", || (!d.keyboard.repeats(C)).then_some(()));
        d
    }

    fn client(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("DISPLAY", &self.display)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("XMODIFIERS")
            .env("LANG", "C.UTF-8")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Open a terminal that writes what is typed to a file, a line at a time. There is no window
    /// manager, so the window under the pointer has the keyboard; the terminal fills the screen.
    fn terminal(&mut self, name: &str) {
        let app = self
            .client("xterm")
            .args([
                "-u8",
                "-geometry",
                "200x100+0+0",
                "-e",
                "sh",
                "-c",
                "stty erase ^H; exec cat > \"$1\"",
                "sh",
            ])
            .arg(self.dir.join(name))
            .spawn()
            .expect("these tests need xterm");
        self.apps.push(app);
        wait_for("xterm", || self.dir.join(name).exists().then_some(()));
        sleep(Duration::from_millis(500));
    }

    /// Press Enter and return everything typed into the terminal so far.
    fn typed(&mut self, name: &str) -> String {
        sleep(Duration::from_millis(100));
        self.keyboard.tap(ENTER);
        sleep(Duration::from_millis(300));
        fs::read_to_string(self.dir.join(name)).unwrap()
    }

    /// Run a Python program that saves the text of its one text field to `file` on every change.
    fn python(&mut self, program: &str, file: &str) -> PathBuf {
        let path = self.dir.join(file);
        let mut app = self
            .client("python3")
            .args(["-c", program])
            .arg(&path)
            .env("QT_QPA_PLATFORM", "xcb")
            .env_remove("QT_IM_MODULE")
            .env_remove("QT_IM_MODULES")
            .spawn()
            .expect("this test needs python3");
        sleep(Duration::from_secs(3));
        assert!(
            app.try_wait().unwrap().is_none(),
            "the application died; is its toolkit installed?"
        );
        self.apps.push(app);
        path
    }

    fn assert_alive(&mut self) {
        assert!(self.hacek.try_wait().unwrap().is_none(), "hacek died");
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        for child in self
            .apps
            .iter_mut()
            .chain([&mut self.hacek, &mut self.xvfb])
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn dummy() -> Child {
    Command::new("true").spawn().unwrap()
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(t) = ready() {
            return t;
        }
        assert!(Instant::now() < end, "{what} did not start");
        sleep(Duration::from_millis(20));
    }
}

fn sigterm(child: &Child) {
    let ok = Command::new("kill")
        .arg(child.id().to_string())
        .status()
        .unwrap();
    assert!(ok.success());
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn picks_by_number() {
    let mut d = Desktop::new();
    d.terminal("a");
    for (letter, number) in [(C, N1), (C, N2), (S, N1), (Z, N1), (D, N1)] {
        d.keyboard.hold(letter, LONG);
        d.keyboard.tap(number);
        sleep(Duration::from_millis(50));
    }
    assert_eq!(d.typed("a"), "čćšžđ\n");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn picks_capitals_and_with_arrows() {
    let mut d = Desktop::new();
    d.terminal("a");
    d.keyboard.set(SHIFT, true);
    d.keyboard.hold(S, LONG);
    d.keyboard.tap(N1);
    d.keyboard.set(SHIFT, false);
    sleep(Duration::from_millis(50));
    d.keyboard.hold(C, LONG);
    d.keyboard.tap(RIGHT);
    d.keyboard.tap(RIGHT);
    d.keyboard.tap(ENTER);
    assert_eq!(d.typed("a"), "Šć\n");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn other_keys_close_the_menu() {
    let mut d = Desktop::new();
    d.terminal("a");
    d.keyboard.hold(C, LONG);
    d.keyboard.tap(ESC);
    d.keyboard.tap(N1);
    d.keyboard.hold(C, LONG);
    d.keyboard.tap(N9);
    d.keyboard.hold(C, LONG);
    d.keyboard.tap(X);
    assert_eq!(d.typed("a"), "c1c9cx\n");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn taps_do_not_open_and_held_letters_type_once() {
    let mut d = Desktop::new();
    d.terminal("a");
    d.keyboard.tap(C);
    d.keyboard.tap(N1);
    d.keyboard.hold(C, 1500);
    d.keyboard.tap(ESC);
    assert!(d.keyboard.repeats(X));
    assert_eq!(d.typed("a"), "c1c\n");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn the_menu_shows_while_open() {
    let mut d = Desktop::new();
    d.terminal("a");
    d.keyboard.set(C, true);
    sleep(Duration::from_millis(LONG));
    assert_eq!(d.keyboard.menus(), 1);
    if let Some(path) = std::env::var_os("HACEK_SCREENSHOT") {
        d.keyboard.screenshot(path.as_ref());
    }
    d.keyboard.set(C, false);
    d.keyboard.tap(N1);
    sleep(Duration::from_millis(100));
    assert_eq!(d.keyboard.menus(), 0);
    assert_eq!(d.typed("a"), "č\n");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn typing_on_at_once_keeps_order() {
    let mut d = Desktop::new();
    d.terminal("a");
    for _ in 0..3 {
        d.keyboard.hold(D, LONG);
        // Quickly, but not within the moment hacek takes to answer: the X server holds keys
        // pressed meanwhile and lets them through before what hacek types.
        for code in [N1, X] {
            d.keyboard.set(code, true);
            sleep(Duration::from_millis(15));
            d.keyboard.set(code, false);
        }
        sleep(Duration::from_millis(100));
    }
    assert_eq!(d.typed("a"), "đxđxđx\n");
}

#[test]
#[ignore = "needs Xvfb and PySide6"]
fn works_in_qt() {
    const APP: &str = "
import sys
from PySide6.QtWidgets import QApplication, QLineEdit
app = QApplication([])
edit = QLineEdit()
def save(text):
    with open(sys.argv[1], 'w') as f:
        f.write(text)
edit.textChanged.connect(save)
edit.setGeometry(0, 0, 800, 400)
edit.show()
edit.activateWindow()
edit.setFocus()
app.exec()
";
    let mut d = Desktop::new();
    let file = d.python(APP, "qt");
    for _ in 0..3 {
        d.keyboard.hold(D, LONG);
        // Quickly, but not within the moment hacek takes to answer: the X server holds keys
        // pressed meanwhile and lets them through before what hacek types.
        for code in [N1, X] {
            d.keyboard.set(code, true);
            sleep(Duration::from_millis(15));
            d.keyboard.set(code, false);
        }
        sleep(Duration::from_millis(100));
    }
    d.keyboard.set(SHIFT, true);
    d.keyboard.hold(C, LONG);
    d.keyboard.tap(N2);
    d.keyboard.set(SHIFT, false);
    sleep(Duration::from_millis(300));
    assert_eq!(fs::read_to_string(&file).unwrap(), "đxđxđxĆ");
}

#[test]
#[ignore = "needs Xvfb and Tk"]
fn works_in_tk() {
    const APP: &str = "
import sys, tkinter
root = tkinter.Tk()
root.geometry('800x400+0+0')
text = tkinter.StringVar()
def save(*_):
    with open(sys.argv[1], 'w') as f:
        f.write(text.get())
text.trace_add('write', save)
entry = tkinter.Entry(root, textvariable=text)
entry.pack(fill='both', expand=True)
entry.focus_force()
root.mainloop()
";
    let mut d = Desktop::new();
    let file = d.python(APP, "tk");
    for (letter, number) in [(C, N1), (S, N1), (Z, N1)] {
        d.keyboard.hold(letter, LONG);
        d.keyboard.tap(number);
        sleep(Duration::from_millis(100));
        if letter == S {
            d.keyboard.tap(X);
            d.keyboard.tap(N1);
        }
    }
    sleep(Duration::from_millis(300));
    assert_eq!(fs::read_to_string(&file).unwrap(), "čšx1ž");
}

#[test]
#[ignore = "needs Xvfb and GTK 3"]
fn works_in_gtk() {
    const APP: &str = "
import sys, gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk
def save(entry):
    with open(sys.argv[1], 'w') as f:
        f.write(entry.get_text())
window = Gtk.Window()
window.set_default_size(800, 400)
window.move(0, 0)
entry = Gtk.Entry()
entry.connect('changed', save)
window.add(entry)
window.connect('destroy', Gtk.main_quit)
window.show_all()
entry.grab_focus()
Gtk.main()
";
    let mut d = Desktop::new();
    let file = d.python(APP, "gtk");
    for (letter, number) in [(C, N2), (D, N1)] {
        d.keyboard.hold(letter, LONG);
        d.keyboard.tap(number);
        sleep(Duration::from_millis(100));
    }
    d.keyboard.set(SHIFT, true);
    d.keyboard.hold(Z, LONG);
    d.keyboard.tap(N1);
    d.keyboard.set(SHIFT, false);
    sleep(Duration::from_millis(300));
    assert_eq!(fs::read_to_string(&file).unwrap(), "ćđŽ");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn keyboard_works_after_hacek_is_killed() {
    let mut d = Desktop::new();
    d.terminal("a");
    d.keyboard.hold(C, LONG);
    d.hacek.kill().unwrap();
    d.hacek.wait().unwrap();
    sleep(Duration::from_millis(200));
    d.keyboard.tap(N1);
    d.keyboard.tap(X);
    assert_eq!(d.typed("a"), "c1x\n");
    // Letters do not repeat until another hacek has come and gone.
    assert!(!d.keyboard.repeats(C));
    d.hacek = d.client(env!("CARGO_BIN_EXE_hacek")).args(["-l", "si"]).spawn().unwrap();
    sleep(Duration::from_secs(1));
    sigterm(&d.hacek);
    assert!(d.hacek.wait().unwrap().success());
    assert!(d.keyboard.repeats(C));
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn puts_the_keyboard_back_on_exit() {
    let mut d = Desktop::new();
    d.terminal("a");
    let before = d
        .keyboard
        .conn
        .get_keyboard_mapping(8, 248)
        .unwrap()
        .reply()
        .unwrap();
    d.keyboard.hold(C, LONG);
    d.keyboard.tap(N1);
    assert_eq!(d.typed("a"), "č\n");
    assert!(!d.keyboard.repeats(C));
    d.keyboard.hold(C, LONG);
    sigterm(&d.hacek);
    let status = d.hacek.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(d.keyboard.repeats(C) && d.keyboard.repeats(S));
    assert_eq!(d.keyboard.menus(), 0);
    let after = d
        .keyboard
        .conn
        .get_keyboard_mapping(8, 248)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(before.keysyms, after.keysyms);
    d.keyboard.tap(X);
    assert_eq!(d.typed("a"), "č\ncx\n");
}

#[test]
#[ignore = "needs Xvfb and xterm"]
fn every_position_works() {
    for position in ["top", "center", "caret"] {
        let mut d = Desktop::with(&["--position", position]);
        d.terminal("a");
        d.keyboard.hold(C, LONG);
        d.keyboard.tap(N1);
        assert_eq!(d.typed("a"), "č\n", "{position}");
        d.assert_alive();
    }
}

#[test]
#[ignore = "needs Xvfb"]
fn second_instance_refuses() {
    let d = Desktop::new();
    let out = d
        .client(env!("CARGO_BIN_EXE_hacek"))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));
}
