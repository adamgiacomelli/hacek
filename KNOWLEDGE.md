# hacek knowledge base

What a new session needs before touching this repo. The README is for users; this is for
whoever works on the code. Update it whenever you learn something the next session would
otherwise rediscover.

## What it is

A Linux take on the macOS press-and-hold accent menu: hold `c`, a numbered menu shows `č ć`,
press a number. It opens only on letters that have variants in the keyboard layouts in use (plus
`--layout`/`--extra`). Rust, MIT. Public at https://github.com/adamgiacomelli/hacek.
Built in Claude Code session `3b392482` (transcript under
`~/.claude/projects/-home-adamg-Workspace/`), November 2026; X11 support and packaging fixes
in December 2026.

The owner uses Arch, Sway 1.12, a 2880x1800 screen at scale 2, layout `us` only, and runs
`hacek --layout si --position caret` from their Sway config (in `~/Workspace/dotfiles`,
`home/.config/sway/config`). They speak Slovenian and English.

Commits use the GitHub noreply address `8747447+adamgiacomelli@users.noreply.github.com`.
Never put the owner's Gmail address anywhere public.

## Layout of the code

- `src/engine.rs`: the hold/menu state machine. Pure, unit-tested; knows no display system. It
  emits `Key` (forward), `Show`, `Hide`, `Replace { old, new }`.
- `src/keys.rs`: what a key press means from an `xkb::State` (shared by both backends), which
  keys have variants, which keys the menu uses.
- `src/variants.rs`: works out variants from XKB keymaps. AltGr letters count only when a layout
  has no accents on plain keys, or with `--altgr`.
- `src/popup.rs`: draws the menu with Cairo and Pango into an ARGB buffer.
- `src/main.rs`: options and backend choice (Wayland if `WAYLAND_DISPLAY`/`WAYLAND_SOCKET` is
  non-empty, else X11 if `DISPLAY`; `--backend` overrides).
- `src/wayland.rs`: the Wayland backend (input-method-v2, virtual-keyboard-v1, layer-shell).
- `src/x11.rs`: the X11 backend (XInput2, XKB, XTEST, RandR, SHAPE through pure-Rust `x11rb`,
  so it adds no system libraries).

## Wayland backend: decisions and why

- The menu is a layer-shell surface by default. `--position caret` uses an input-popup surface
  and is opt-in, because Sway 1.12 segfaults in `input_popup_set_focus` (swaywm/sway#9343,
  #8541). Closing a GTK/Qt window with the caret menu open crashed Sway in 3 of 6 probes.
- The caret popup starts blank and falls back to the bottom if no `text_input_rectangle`
  arrives by a `wl_display.sync`. Chrome's address bar never sends one, which put the menu off
  screen.
- Replacing the held letter, `replace()` in `wayland.rs`:
  - If the surrounding text is fresh and ends with the letter, use `delete_surrounding_text`
    and commit. "Fresh" means it changed after the last non-modifier key press. Chrome reports
    stale surrounding text, which produced `ćcč`.
  - URL fields (Chrome's address bar ignores `delete_surrounding_text` and selects
    autocompletion) get the new letter committed first, then Left, Backspace, Right.
  - Otherwise send Backspace, then commit 20 ms later (`BACKSPACE_GRACE`). Keys typed meanwhile
    are queued, because Qt handled keys later than commits and lost the accent.
- Quill editors (Gemini) disable and re-enable text input when emptied. A pending commit
  waits `REFOCUS_GRACE` (100 ms) for the field to come back.
- `WouldBlock` on read/flush is not fatal. It once made hacek quit
  (test `survives_upheaval`).
- Rejected: Left/Backspace/Right for ordinary web fields, because it would break Google Sheets.

## X11 backend: decisions and why

X11 has no input method protocol usable without toolkit cooperation (XIM needs per-app support).
So:

- **Watching**: XInput2 `RawKeyPress`/`RawKeyRelease` on the root window (needs XI ≥ 2.1). The
  application gets every key normally. hacek only learns of them.
- **Hold**: letters with variants get per-key autorepeat off (`ChangeKeyboardControl` with `key`),
  so holding one types it once. On exit, and on SIGINT/SIGTERM/SIGHUP through a signal-hook
  pipe, every key hacek touched gets repeat back on, whatever its state was before. A run after a
  `kill -9` therefore cleans up.
- **Menu open**: hacek does *not* grab the whole keyboard. It `GrabKey`s only the menu keys
  (digits, arrows, Enter, KP_Enter, Space, Escape) on the root window, with the modifier combos of
  Shift/Lock/Mod2, in **sync** keyboard mode. Each grabbed press then either:
  - is consumed: `AllowEvents(AsyncKeyboard)` plus `UngrabKeyboard` ends the activated grab so
    XTest typing reaches the app; or
  - goes to the app after all (digit beyond the list, Enter with nothing selected):
    `AllowEvents(ReplayKeyboard)`.

  Other keys are not grabbed, reach the app directly, and close the menu when the raw event
  arrives. `GrabKey` BadAccess errors (keys the WM grabbed) are ignored on purpose.
- Why not an active `GrabKeyboard` plus re-injecting the closing key: two reasons.
  - While a client holds an active core grab, the server stops sending *that client* XI2 raw
    events. It gets core events through the grab instead.
  - Re-injecting a key with XTest while it is still physically down: the master device sees an
    already-down key and treats it as a repeat. The app never typed it. This happens with real
    keyboards too, not just in tests.
- While the menu is open, raw events for menu keys are ignored, because the same press also
  arrives as a core event through the passive grab.
- **Typing the choice**: XTest Backspace, then the letter on a spare keycode, one with no
  keysyms. It is mapped with `ChangeKeyboardMapping` to `[sym, sym]`, so a held Shift does
  not matter. Mappings are cached per character, reused oldest-first when spares run out, and
  cleared on exit. Same trick as xdotool.
- hacek's own XTest events come back as raw events from the XTEST slave device. They are
  matched against an echo queue (any position, 1 s expiry, as the server drops some) and
  ignored.
- **Keymap**: compiled with xkbcommon from the `_XKB_RULES_NAMES` root property (what setxkbmap
  and Xorg set), reloaded on PropertyNotify. Modifier and group state comes from XKB
  `StateNotify`. Not using `xkbcommon-x11`, to avoid libxcb/libxkbcommon-x11 dependencies.
- **Window**: override-redirect, a 32-bit ARGB visual if there is one, clipped with SHAPE from
  the image alpha so the corners are round even without a compositor. `_NET_WM_WINDOW_TYPE` is
  TOOLTIP. Placed on the RandR monitor holding the focused window, else the pointer. Scale
  comes from `Xft.dpi`. There is no caret position on X11, so `caret` means bottom.
- It skips fullscreen windows (`_NET_ACTIVE_WINDOW` + `_NET_WM_STATE_FULLSCREEN`): games, WASD.
- A probe `GrabKeyboard` before opening: if another client holds the keyboard (rofi, a locker),
  no menu.
- One instance per display: owning the `_HACEK_RUNNING` selection (checked before claiming).
- Known limit: keys pressed while the keyboard is frozen on the digit (under ~1 ms, i.e. only
  by machines) are released before hacek's XTest typing and land first. The X11 tests therefore
  pause 15 ms between keys. A human cannot hit this.
- Untested: a real Xorg session, Firefox, Chrome on X11. Also running a second
  `hacek --backend x11` against XWayland next to the Wayland one, to cover XWayland apps.

## Packaging

- **.deb**: built by `cargo deb` **in a `debian:bookworm` container**. It used to be built on
  Ubuntu 24.04, which recorded `libglib2.0-0t64`, a name only Debian 13 and Ubuntu 24.04+ have,
  so Debian 12 and Ubuntu 22.04 could not install it. Built on bookworm it records
  `libglib2.0-0`, which the t64 packages `Provides`. `$auto` leaves out `libgcc-s1`, so it is
  listed by hand, with `xkb-data` (layouts for new_from_names). Fonts come in through
  libpango → fontconfig-config. The release workflow installs the .deb on Debian 12/13 and
  Ubuntu 22.04/24.04 and starts it on Xvfb before publishing.
- **Arch**: `packaging/arch/PKGBUILD`. The release workflow copies it, sets `pkgver` from the tag,
  runs `updpkgsums`, and builds it. `ttf-font` is a dependency because Pango needs some font.
  `pacman -U <URL>` does not work for unsigned packages: download first.
- AUR: registration was closed (flood of bot accounts) when last tried. Publish when it reopens.
- Release: bump `version` in Cargo.toml, `cargo update -p hacek`, commit, tag `vX.Y.Z`, push the
  tag. CI checks that the tag matches the version.

## Testing

- `cargo test`: engine, variants, keys and CLI. The CLI tests unset `DISPLAY` and
  `WAYLAND_*`. Otherwise `hacek` connects to the live session and never exits; that happened
  once, against the owner's XWayland.
- `cargo test --test e2e -- --ignored`: Wayland, private headless Sway, safe to run on the
  owner's machine.
- `cargo test --test e2e_x11 -- --ignored --test-threads 1`: X11 on a private Xvfb. There is no
  Xvfb on the owner's machine, so use Docker. Image recipe (Arch):

      FROM archlinux:latest
      RUN pacman -Syu --noconfirm --needed xorg-server-xvfb xterm python tk pyside6 \
          python-gobject gtk3 ttf-dejavu pango cairo libxkbcommon xkeyboard-config && fc-cache -f

  Build the test binary on the host (`cargo test --test e2e_x11 --no-run`). Then run it in the
  container with the repo mounted at the same path. Without `fc-cache`, Pango's first draw
  rebuilds the font cache and stalls hacek for seconds. `HACEK_LOG=1` shows hacek's stderr.
  `HACEK_SCREENSHOT=file.ppm` saves the screen while the menu is open
  (`the_menu_shows_while_open`).
- The xterm test terminal runs `stty erase ^H`, because xterm sends BS while the tty expects DEL.
- The XTest fake keyboard in the tests shares the XTEST slave with hacek's own typing.
- A test page that recorded input events and posted them to a local server was refused by the
  auto-mode classifier. Do not retry that. Use local pages with screenshots only.

## Open issues

- Quill: select-all, then hold a letter. The editor refocuses and cancels the hold, so the
  digit gets typed (`c2x`).
- In one Wayland URL-bar regression run, a script printed `kill: (pid) - No such process`. It
  was never identified.
- PKGBUILD's `pkgdesc`/`depends` already describe the X11-capable version, while `pkgver` is
  still 0.1.1 until the next release.
