//! Keyboard to Android: printable text goes as text (the phone's keyboard layout does not
//! matter then); other keys, and anything with Ctrl or Alt, as Android key codes.

use xkbcommon::xkb::keysyms as k;

pub const META_SHIFT: u32 = 0x1 | 0x40;
pub const META_ALT: u32 = 0x2 | 0x10;
pub const META_CTRL: u32 = 0x1000 | 0x2000;
pub const META_META: u32 = 0x10000 | 0x20000;

/// Android key code for an xkb keysym (lower-case letters and digits included).
pub fn android_keycode(sym: u32) -> Option<u32> {
    Some(match sym {
        k::KEY_Return | k::KEY_KP_Enter => 66,
        k::KEY_BackSpace => 67,
        k::KEY_Delete | k::KEY_KP_Delete => 112,
        k::KEY_Tab | k::KEY_ISO_Left_Tab => 61,
        k::KEY_Escape => 111,
        k::KEY_Up | k::KEY_KP_Up => 19,
        k::KEY_Down | k::KEY_KP_Down => 20,
        k::KEY_Left | k::KEY_KP_Left => 21,
        k::KEY_Right | k::KEY_KP_Right => 22,
        k::KEY_Home | k::KEY_KP_Home => 122,
        k::KEY_End | k::KEY_KP_End => 123,
        k::KEY_Page_Up | k::KEY_KP_Page_Up => 92,
        k::KEY_Page_Down | k::KEY_KP_Page_Down => 93,
        k::KEY_Insert => 124,
        k::KEY_space => 62,
        k::KEY_F1..=k::KEY_F12 => 131 + (sym - k::KEY_F1),
        k::KEY_a..=k::KEY_z => 29 + (sym - k::KEY_a),
        k::KEY_A..=k::KEY_Z => 29 + (sym - k::KEY_A),
        k::KEY_0..=k::KEY_9 => 7 + (sym - k::KEY_0),
        k::KEY_minus => 69,
        k::KEY_equal => 70,
        k::KEY_bracketleft => 71,
        k::KEY_bracketright => 72,
        k::KEY_backslash => 73,
        k::KEY_semicolon => 74,
        k::KEY_apostrophe => 75,
        k::KEY_slash => 76,
        k::KEY_comma => 55,
        k::KEY_period => 56,
        k::KEY_grave => 68,
        k::KEY_XF86AudioRaiseVolume => 24,
        k::KEY_XF86AudioLowerVolume => 25,
        k::KEY_XF86AudioMute => 164,
        k::KEY_XF86AudioPlay | k::KEY_XF86AudioPause => 85,
        k::KEY_XF86AudioNext => 87,
        k::KEY_XF86AudioPrev => 88,
        _ => return None,
    })
}

pub const KEYCODE_HOME: u32 = 3;
pub const KEYCODE_APP_SWITCH: u32 = 187;
pub const KEYCODE_VOLUME_UP: u32 = 24;
pub const KEYCODE_VOLUME_DOWN: u32 = 25;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_digits_keys() {
        assert_eq!(android_keycode(k::KEY_a), Some(29));
        assert_eq!(android_keycode(k::KEY_Z), Some(54));
        assert_eq!(android_keycode(k::KEY_0), Some(7));
        assert_eq!(android_keycode(k::KEY_F1), Some(131));
        assert_eq!(android_keycode(k::KEY_Return), Some(66));
        assert_eq!(android_keycode(k::KEY_Shift_L), None);
    }
}
