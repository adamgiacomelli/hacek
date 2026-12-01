# hacek

[![Tests](https://github.com/adamgiacomelli/hacek/actions/workflows/test.yml/badge.svg)](https://github.com/adamgiacomelli/hacek/actions/workflows/test.yml)

Hold a letter, get its accented variants: the macOS press-and-hold accent menu, for Wayland and X11.

<img src="docs/screenshot.png" width="180" alt="Menu under the letter c with č and ć, numbered 1 and 2">

Named after the *háček*, the little hook on č, š and ž.

- Hold `c`, press `2`, get `ć`. Capitals work the same.
- Opens only on letters that have variants in your keyboard layouts. Other keys repeat as usual.
- Left/Right and Enter or Space also pick; Escape closes; any other key closes and types.
- On Wayland, never opens in fields marked as passwords.
- No root, no `input` group. On Wayland it is an ordinary input method that gets keys only while
  a text field is focused; on X11 an ordinary X client. It stores nothing and has no network code.

## Install

From source (needs Rust, Pango, Cairo and libxkbcommon):

    cargo install --path .

Arch Linux: download the `.pkg.tar.zst` from
[Releases](https://github.com/adamgiacomelli/hacek/releases), then

    sudo pacman -U ./hacek-*.pkg.tar.zst

or build it with `cd packaging/arch && makepkg -si`.

Debian 12 and later, Ubuntu 22.04 and later: download the `.deb` from
[Releases](https://github.com/adamgiacomelli/hacek/releases), then

    sudo apt install ./hacek_*.deb

## Use

    hacek --layout si

In Sway's config (after `cargo install`, use the full path if Sway's PATH lacks `~/.cargo/bin`):

    exec hacek --layout si

On X11, start it with the session, for instance from `~/.xprofile` (`hacek --layout si &`) or
i3's config (`exec --no-startup-id hacek --layout si`).

Layouts in use are always included, so with `xkb_layout us,si` in Sway, or
`setxkbmap us,si` on X11, plain `hacek` is enough. `--layout` adds layouts you do not otherwise use, `--extra e=éè` adds single letters,
and `--list` shows what the options give you. See `hacek --help`.

Letters behind AltGr count only for layouts with no accents on plain keys (Polish, US-intl).
`--altgr` includes them always. Accents typed with dead keys (é on Spanish) are not detected;
use `--extra`.

## Where it works

hacek uses Wayland when `WAYLAND_DISPLAY` is set, otherwise X11; `--backend` chooses.

### Wayland

The compositor must offer input-method-v2, virtual-keyboard-v1 and layer-shell. Tested on
Sway 1.12; other wlroots-style compositors may work. GNOME and KDE do not offer these.

Tested in foot, Alacritty, GTK 4, Qt 6 and Chrome. Applications need Wayland text input, so
XWayland applications do not get the menu. Neither did a GTK popover in our tests.

It cannot run next to fcitx5 or ibus, as a seat has one input method.

In terminals, letters with variants do not repeat when held, also not in vim.

`--position` puts the menu at the `bottom` (default), `center` or `top` of the screen, or at the
`caret`: under the letter, or over it when there is no room. Fields that do not say where their
cursor is, like Chrome's address bar, get it at the bottom of the screen instead. `caret` is experimental. Bugs in
Sway's input popups ([#9343](https://github.com/swaywm/sway/issues/9343),
[#8541](https://github.com/swaywm/sway/issues/8541)) crash Sway 1.12, and your session with it, for
instance when a GTK or Qt window closes while the menu is open.

### X11

Needs the XInput 2.1, XKEYBOARD and XTEST extensions, which every Xorg since 2011 has. Tested
in xterm, GTK 3, Qt 6 and Tk on Xvfb.

X11 does not tell hacek about text fields, so it works wherever a key can be typed, which also
means it cannot tell password fields or where the caret is: the menu goes to the `bottom`, `center`
or `top` of the screen the focused window is on, and `caret` means `bottom`. It stays away from
fullscreen windows, where a held S is more likely walking backwards in a game.

While hacek runs, letters with variants do not repeat when held, in any application. They repeat
again when it exits; if it was killed with `kill -9`, the next hacek to start and stop puts that
right. To type the chosen letter, hacek gives it a spare keycode in the keyboard map.

The menu cannot open while another program holds the keyboard, such as an open menu or a screen
locker. Keys typed within a millisecond of choosing a letter may land before it.

## Develop

    cargo test                                               # state machine, variants, command line
    cargo test --test e2e -- --ignored                       # real Wayland applications
    cargo test --test e2e_x11 -- --ignored --test-threads 1  # real X11 applications

The second runs hacek in a private headless Sway with a fake keyboard, away from your session,
and needs Sway, foot and PySide6. The third does the same on a private Xvfb and needs Xvfb,
xterm, PySide6, Tk and PyGObject with GTK 3. Set `HACEK_LOG=1` to see hacek's messages.

MIT licensed.
