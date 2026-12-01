//! What a key press means, given an XKB state. Shared by the Wayland and X11 backends.

use crate::engine::{Meaning, Press};
use crate::variants::Variants;
use xkbcommon::xkb;

/// Describe a press of `key`, which the engine knows as `code`. `secret` fields get no variants.
pub fn press(
    state: &xkb::State,
    variants: &Variants,
    code: u32,
    key: xkb::Keycode,
    secret: bool,
) -> Press {
    let mut p = Press {
        code,
        letter: None,
        digit: None,
        meaning: Meaning::Other,
        variants: vec![],
    };
    let sym = state.key_get_one_sym(key);
    use xkb::keysyms as k;
    p.meaning = match sym.raw() {
        k::KEY_Escape => Meaning::Escape,
        k::KEY_Left => Meaning::Left,
        k::KEY_Right => Meaning::Right,
        k::KEY_Return | k::KEY_KP_Enter | k::KEY_space => Meaning::Accept,
        _ if sym.is_modifier_key() => Meaning::Modifier,
        _ => Meaning::Other,
    };
    let shortcut = [xkb::MOD_NAME_CTRL, xkb::MOD_NAME_ALT, xkb::MOD_NAME_LOGO]
        .iter()
        .any(|m| state.mod_name_is_active(m, xkb::STATE_MODS_EFFECTIVE));
    if shortcut {
        return p;
    }
    let keymap = state.get_keymap();
    let group = state.key_get_layout(key);
    // French types digits with shift, and shift may still be held after a capital.
    p.digit = (0..2)
        .filter(|l| *l < keymap.num_levels_for_key(key, group))
        .flat_map(|l| keymap.key_get_syms_by_level(key, group, l))
        .find_map(|s| char::from_u32(xkb::keysym_to_utf32(*s))?.to_digit(10))
        .filter(|d| *d > 0)
        .map(|d| d as usize);
    p.letter = char::from_u32(xkb::keysym_to_utf32(sym)).filter(|c| c.is_alphabetic());
    if let (Some(c), false) = (p.letter, secret) {
        p.variants = variants.get(c);
    }
    p
}

/// Keys that type a letter with variants, without AltGr, in any layout group of `keymap`.
pub fn keys_with_variants(keymap: &xkb::Keymap, variants: &Variants) -> Vec<xkb::Keycode> {
    let mut out = vec![];
    for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
        let key = xkb::Keycode::new(code);
        let has = (0..keymap.num_layouts_for_key(key)).any(|g| {
            (0..keymap.num_levels_for_key(key, g).min(2))
                .flat_map(|l| keymap.key_get_syms_by_level(key, g, l))
                .filter_map(|s| char::from_u32(xkb::keysym_to_utf32(*s)))
                .any(|c| c.is_alphabetic() && !variants.get(c).is_empty())
        });
        if has {
            out.push(key);
        }
    }
    out
}

/// Keys that mean something to an open menu: numbers, arrows, Enter, Space and Escape.
pub fn menu_keys(keymap: &xkb::Keymap) -> Vec<xkb::Keycode> {
    use xkb::keysyms as k;
    let menu = |s: &xkb::Keysym| {
        matches!(
            s.raw(),
            k::KEY_Escape
                | k::KEY_Left
                | k::KEY_Right
                | k::KEY_Return
                | k::KEY_KP_Enter
                | k::KEY_space
        ) || char::from_u32(xkb::keysym_to_utf32(*s))
            .and_then(|c| c.to_digit(10))
            .is_some_and(|d| d > 0)
    };
    (keymap.min_keycode().raw()..=keymap.max_keycode().raw())
        .map(xkb::Keycode::new)
        .filter(|key| {
            (0..keymap.num_layouts_for_key(*key)).any(|g| {
                (0..keymap.num_levels_for_key(*key, g).min(2))
                    .flat_map(|l| keymap.key_get_syms_by_level(*key, g, l))
                    .any(menu)
            })
        })
        .collect()
}

/// The first key that types `sym` without modifiers.
pub fn key_for(keymap: &xkb::Keymap, sym: u32) -> Option<xkb::Keycode> {
    (keymap.min_keycode().raw()..=keymap.max_keycode().raw())
        .map(xkb::Keycode::new)
        .find(|k| {
            keymap
                .key_get_syms_by_level(*k, 0, 0)
                .iter()
                .any(|s| s.raw() == sym)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variants::layout_keymap;

    #[test]
    fn slovenian_keys() {
        let keymap = layout_keymap("si").unwrap();
        let mut v = Variants::default();
        v.add_keymap(&keymap, false);
        let keys: Vec<u32> = keys_with_variants(&keymap, &v)
            .iter()
            .map(|k| k.raw())
            .collect();
        // c, d, s and z (QWERTZ: where Y is on US keyboards), evdev codes plus 8
        assert_eq!(keys, [29, 39, 40, 54]);
        assert_eq!(
            key_for(&keymap, xkb::keysyms::KEY_BackSpace).map(|k| k.raw()),
            Some(22)
        );
        let menu: Vec<u32> = menu_keys(&keymap).iter().map(|k| k.raw()).collect();
        for key in [9, 10, 18, 36, 65, 104, 113, 114] {
            assert!(menu.contains(&key), "{key} in {menu:?}");
        }
        for key in [19, 22, 54] {
            assert!(!menu.contains(&key), "{key} in {menu:?}");
        }
    }

    #[test]
    fn press_reads_the_state() {
        let keymap = layout_keymap("si").unwrap();
        let mut v = Variants::default();
        v.add_keymap(&keymap, false);
        let mut state = xkb::State::new(&keymap);
        let p = press(&state, &v, 54, xkb::Keycode::new(54), false);
        assert_eq!((p.letter, p.variants), (Some('c'), vec!['č', 'ć']));
        assert!(press(&state, &v, 54, xkb::Keycode::new(54), true)
            .variants
            .is_empty());
        assert_eq!(
            press(&state, &v, 11, xkb::Keycode::new(11), false).digit,
            Some(2)
        );
        state.update_key(xkb::Keycode::new(37), xkb::KeyDirection::Down); // Control
        assert_eq!(
            press(&state, &v, 54, xkb::Keycode::new(54), false).letter,
            None
        );
    }
}
