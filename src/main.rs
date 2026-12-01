mod popup;
mod wayland;
mod x11;

use hacek::variants::{layout_keymap, Variants};
use std::time::Duration;

const HELP: &str = "\
hacek - hold a letter, get its accented variants

Usage: hacek [OPTIONS]

  -l, --layout LAYOUT   also take variants from an XKB layout, e.g. si or us(intl);
                        repeatable. Layouts in use always count.
  -x, --extra X=VARS    add variants by hand, e.g. e=éèê; repeatable
  -d, --delay MS        how long to hold (default 400)
      --altgr           include letters that layouts keep behind AltGr
  -p, --position WHERE  bottom (default), center or top of the screen, or caret: under the
                        letter, or over it when there is no room (bottom if the
                        application does not say where that is, and always on X11).
                        caret is EXPERIMENTAL: bugs in Sway 1.12 (swaywm/sway#9343) can
                        crash the session
      --backend WHICH   wayland or x11; by default Wayland when WAYLAND_DISPLAY is set,
                        else X11
      --list            print the variants from --layout and --extra, then exit
  -h, --help            show this help
  -V, --version         show the version";

#[derive(Clone, Copy, PartialEq)]
pub enum Position {
    Bottom,
    Center,
    Top,
    Caret,
}

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    Wayland,
    X11,
}

pub struct Options {
    pub configured: Variants,
    pub altgr: bool,
    pub delay: Duration,
    pub position: Position,
    list: bool,
    backend: Option<Backend>,
}

fn options() -> Result<Options, String> {
    let mut o = Options {
        configured: Variants::default(),
        altgr: false,
        delay: Duration::from_millis(400),
        position: Position::Bottom,
        list: false,
        backend: None,
    };
    let (mut layouts, mut extras) = (vec![], vec![]);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "-l" | "--layout" => layouts.push(value()?),
            "-x" | "--extra" => extras.push(value()?),
            "-d" | "--delay" => {
                let ms = value()?.parse().map_err(|_| "--delay wants milliseconds")?;
                o.delay = Duration::from_millis(ms);
            }
            "--altgr" => o.altgr = true,
            "-p" | "--position" => {
                o.position = match value()?.as_str() {
                    "bottom" => Position::Bottom,
                    "center" => Position::Center,
                    "top" => Position::Top,
                    "caret" => Position::Caret,
                    other => return Err(format!("no such position: {other}")),
                }
            }
            "--backend" => {
                o.backend = Some(match value()?.as_str() {
                    "wayland" => Backend::Wayland,
                    "x11" => Backend::X11,
                    other => return Err(format!("no such backend: {other}")),
                })
            }
            "--list" => o.list = true,
            "-h" | "--help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("hacek {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    for l in layouts {
        let keymap = layout_keymap(&l).ok_or(format!("no such keyboard layout: {l}"))?;
        o.configured.add_keymap(&keymap, o.altgr);
    }
    for x in extras {
        let (base, vars) = x.split_once('=').ok_or("--extra wants e.g. e=éè")?;
        let mut base = base.chars();
        let (Some(b), None) = (base.next(), base.next()) else {
            return Err("--extra wants a single letter before =".into());
        };
        for v in vars.chars() {
            o.configured.add(b, v);
        }
    }
    Ok(o)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let options = options()?;
    if options.list {
        for (base, variants) in options.configured.iter() {
            println!(
                "{base}  {}",
                variants
                    .iter()
                    .map(char::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        return Ok(());
    }
    let set = |v: &str| std::env::var_os(v).is_some_and(|v| !v.is_empty());
    let (wayland, x11) = (set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"), set("DISPLAY"));
    match options.backend {
        Some(Backend::Wayland) => wayland::run(options),
        Some(Backend::X11) => x11::run(options),
        None if wayland => wayland::run(options),
        None if x11 => x11::run(options),
        None => Err("no display: neither WAYLAND_DISPLAY nor DISPLAY is set".into()),
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("hacek: {e}");
        std::process::exit(1);
    }
}
