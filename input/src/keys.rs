//! Mac virtual key codes (`kVK_*`) to Windows keys.

use lidlink_core::wire::modifiers;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};

/// `Scan`: a set-1 scan code, `0xE0xx` for an extended key. `Vk`: a virtual key, for keys without a scan code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Scan(u16),
    Vk(u16),
}

pub const CTRL_L: Key = Key::Scan(0x1D);
pub const CTRL_R: Key = Key::Scan(0xE01D);
pub const WIN_L: Key = Key::Scan(0xE05B);
pub const WIN_R: Key = Key::Scan(0xE05C);
pub const ALT_L: Key = Key::Scan(0x38);
pub const ALT_R: Key = Key::Scan(0xE038);
pub const SHIFT_L: Key = Key::Scan(0x2A);
pub const SHIFT_R: Key = Key::Scan(0x36);

/// The Windows keys that stand for one Mac modifier bit (Command is Ctrl, Control is Win), left one first.
/// The order here is the order they are pressed in when synthesized.
pub const MODIFIER_FAMILIES: [(u32, [Key; 2]); 4] = [
    (modifiers::COMMAND, [CTRL_L, CTRL_R]),
    (modifiers::CONTROL, [WIN_L, WIN_R]),
    (modifiers::OPTION, [ALT_L, ALT_R]),
    (modifiers::SHIFT, [SHIFT_L, SHIFT_R]),
];

/// Right and left Command, Shift, Caps Lock, Option, Control (not Function, which has no PC key).
pub fn is_modifier_code(code: u16) -> bool {
    (0x36..=0x3E).contains(&code)
}

pub fn mac_key(code: u16) -> Option<Key> {
    use Key::{Scan, Vk};
    Some(match code {
        0x00 => Scan(0x1E),
        0x01 => Scan(0x1F),
        0x02 => Scan(0x20),
        0x03 => Scan(0x21),
        0x04 => Scan(0x23),
        0x05 => Scan(0x22),
        0x06 => Scan(0x2C),
        0x07 => Scan(0x2D),
        0x08 => Scan(0x2E),
        0x09 => Scan(0x2F),
        // The ISO key left of Z on a PC.
        0x0A => Scan(0x56),
        0x0B => Scan(0x30),
        0x0C => Scan(0x10),
        0x0D => Scan(0x11),
        0x0E => Scan(0x12),
        0x0F => Scan(0x13),
        0x10 => Scan(0x15),
        0x11 => Scan(0x14),
        0x12 => Scan(0x02),
        0x13 => Scan(0x03),
        0x14 => Scan(0x04),
        0x15 => Scan(0x05),
        0x16 => Scan(0x07),
        0x17 => Scan(0x06),
        0x18 => Scan(0x0D),
        0x19 => Scan(0x0A),
        0x1A => Scan(0x08),
        0x1B => Scan(0x0C),
        0x1C => Scan(0x09),
        0x1D => Scan(0x0B),
        0x1E => Scan(0x1B),
        0x1F => Scan(0x18),
        0x20 => Scan(0x16),
        0x21 => Scan(0x1A),
        0x22 => Scan(0x17),
        0x23 => Scan(0x19),
        0x24 => Scan(0x1C),
        0x25 => Scan(0x26),
        0x26 => Scan(0x24),
        0x27 => Scan(0x28),
        0x28 => Scan(0x25),
        0x29 => Scan(0x27),
        0x2A => Scan(0x2B),
        0x2B => Scan(0x33),
        0x2C => Scan(0x35),
        0x2D => Scan(0x31),
        0x2E => Scan(0x32),
        0x2F => Scan(0x34),
        0x30 => Scan(0x0F),
        0x31 => Scan(0x39),
        0x32 => Scan(0x29),
        0x33 => Scan(0x0E),
        0x35 => Scan(0x01),
        0x36 => CTRL_R,
        0x37 => CTRL_L,
        0x38 => SHIFT_L,
        0x39 => Scan(0x3A),
        0x3A => ALT_L,
        0x3B => WIN_L,
        0x3C => SHIFT_R,
        0x3D => ALT_R,
        0x3E => WIN_R,
        0x40 => Scan(0x68),
        0x41 => Scan(0x53),
        0x43 => Scan(0x37),
        0x45 => Scan(0x4E),
        0x48 => Vk(VK_VOLUME_UP.0),
        0x49 => Vk(VK_VOLUME_DOWN.0),
        0x4A => Vk(VK_VOLUME_MUTE.0),
        0x4B => Scan(0xE035),
        0x4C => Scan(0xE01C),
        0x4E => Scan(0x4A),
        0x4F => Scan(0x69),
        0x50 => Scan(0x6A),
        0x51 => Scan(0x59),
        0x52 => Scan(0x52),
        0x53 => Scan(0x4F),
        0x54 => Scan(0x50),
        0x55 => Scan(0x51),
        0x56 => Scan(0x4B),
        0x57 => Scan(0x4C),
        0x58 => Scan(0x4D),
        0x59 => Scan(0x47),
        0x5A => Scan(0x6B),
        0x5B => Scan(0x48),
        0x5C => Scan(0x49),
        // JIS Yen, Underscore, keypad comma.
        0x5D => Scan(0x7D),
        0x5E => Scan(0x73),
        0x5F => Scan(0x7E),
        0x60 => Scan(0x3F),
        0x61 => Scan(0x40),
        0x62 => Scan(0x41),
        0x63 => Scan(0x3D),
        0x64 => Scan(0x42),
        0x65 => Scan(0x43),
        // JIS Eisu is Muhenkan, Kana is Hiragana/Katakana.
        0x66 => Scan(0x7B),
        0x67 => Scan(0x57),
        0x68 => Scan(0x70),
        0x69 => Scan(0x64),
        0x6A => Scan(0x67),
        0x6B => Scan(0x65),
        0x6D => Scan(0x44),
        0x6E => Scan(0xE05D),
        0x6F => Scan(0x58),
        0x71 => Scan(0x66),
        0x72 => Scan(0xE052),
        0x73 => Scan(0xE047),
        0x74 => Scan(0xE049),
        0x75 => Scan(0xE053),
        0x76 => Scan(0x3E),
        0x77 => Scan(0xE04F),
        0x78 => Scan(0x3C),
        0x79 => Scan(0xE051),
        0x7A => Scan(0x3B),
        0x7B => Scan(0xE04B),
        0x7C => Scan(0xE04D),
        0x7D => Scan(0xE050),
        0x7E => Scan(0xE048),
        _ => return None,
    })
}

/// An NX media key type (`code - 0x400`); brightness has no PC key.
pub fn media_key(nx: u16) -> Option<Key> {
    Some(Key::Vk(match nx {
        0 => VK_VOLUME_UP.0,
        1 => VK_VOLUME_DOWN.0,
        7 => VK_VOLUME_MUTE.0,
        16 => VK_MEDIA_PLAY_PAUSE.0,
        17 | 19 => VK_MEDIA_NEXT_TRACK.0,
        18 | 20 => VK_MEDIA_PREV_TRACK.0,
        _ => return None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spot_checks() {
        let scan = |code| mac_key(code);
        assert_eq!(scan(0x00), Some(Key::Scan(0x1E)), "A");
        assert_eq!(scan(0x06), Some(Key::Scan(0x2C)), "Z");
        assert_eq!(scan(0x12), Some(Key::Scan(0x02)), "1");
        assert_eq!(scan(0x1D), Some(Key::Scan(0x0B)), "0");
        assert_eq!(scan(0x24), Some(Key::Scan(0x1C)), "Return");
        assert_eq!(scan(0x4C), Some(Key::Scan(0xE01C)), "keypad Enter");
        assert_eq!(scan(0x33), Some(Key::Scan(0x0E)), "Delete is Backspace");
        assert_eq!(scan(0x75), Some(Key::Scan(0xE053)), "ForwardDelete is Delete");
        assert_eq!(scan(0x72), Some(Key::Scan(0xE052)), "Help is Insert");
        assert_eq!(scan(0x7B), Some(Key::Scan(0xE04B)), "Left");
        assert_eq!(scan(0x7E), Some(Key::Scan(0xE048)), "Up");
        assert_eq!(scan(0x52), Some(Key::Scan(0x52)), "keypad 0");
        assert_eq!(scan(0x59), Some(Key::Scan(0x47)), "keypad 7");
        assert_eq!(scan(0x7A), Some(Key::Scan(0x3B)), "F1");
        assert_eq!(scan(0x6F), Some(Key::Scan(0x58)), "F12");
        assert_eq!(scan(0x37), Some(CTRL_L), "Command is Ctrl");
        assert_eq!(scan(0x36), Some(CTRL_R));
        assert_eq!(scan(0x3B), Some(WIN_L), "Control is Win");
        assert_eq!(scan(0x3A), Some(ALT_L), "Option is Alt");
        assert_eq!(scan(0x3C), Some(SHIFT_R));
        assert_eq!(scan(0x3F), None, "Function");
        assert_eq!(scan(0x47), None, "keypad Clear must not flip Num Lock");
        assert_eq!(scan(0x80), None);
        assert!(is_modifier_code(0x3E) && is_modifier_code(0x39) && !is_modifier_code(0x3F) && !is_modifier_code(0x35));
    }

    #[test]
    fn no_two_mac_keys_share_a_windows_key() {
        let mut seen = std::collections::HashMap::new();
        for code in 0..0x80u16 {
            if let Some(key) = mac_key(code) {
                if let Some(other) = seen.insert(key, code) {
                    panic!("{other:#x} and {code:#x} both map to {key:?}");
                }
            }
        }
    }
}
