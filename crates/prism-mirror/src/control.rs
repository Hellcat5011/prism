//! scrcpy control messages (client to phone) and device messages (phone to client), as
//! scrcpy 5.0.1's control_msg.c / device_msg.c. Big-endian throughout.

pub const ACTION_DOWN: u8 = 0;
pub const ACTION_UP: u8 = 1;
pub const ACTION_MOVE: u8 = 2;
/// The mouse's pointer id (the server injects it as a mouse, not a finger).
pub const POINTER_MOUSE: u64 = u64::MAX;
pub const BUTTON_PRIMARY: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
    /// The video frame size the position is in (the server maps it to the screen).
    pub w: u16,
    pub h: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Key { action: u8, keycode: u32, repeat: u32, meta: u32 },
    Text(String),
    Touch { action: u8, pointer: u64, pos: Position, pressure: f32, action_button: u32, buttons: u32 },
    Scroll { pos: Position, h: f32, v: f32, buttons: u32 },
    BackOrScreenOn { action: u8 },
    ExpandNotifications,
    SetClipboard { sequence: u64, paste: bool, text: String },
    SetDisplayPower { on: bool },
}

/// The server refuses longer text and clipboard messages.
const TEXT_MAX: usize = 300;
const CLIPBOARD_MAX: usize = (1 << 18) - 14;

fn put_string(out: &mut Vec<u8>, s: &str, max: usize) {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    out.extend_from_slice(&(end as u32).to_be_bytes());
    out.extend_from_slice(&s.as_bytes()[..end]);
}

fn put_pos(out: &mut Vec<u8>, p: &Position) {
    out.extend_from_slice(&p.x.to_be_bytes());
    out.extend_from_slice(&p.y.to_be_bytes());
    out.extend_from_slice(&p.w.to_be_bytes());
    out.extend_from_slice(&p.h.to_be_bytes());
}

/// [0, 1] as u16 fixed point.
fn u16fp(f: f32) -> u16 {
    let f = f.clamp(0.0, 1.0);
    if f >= 1.0 { 0xffff } else { (f * 65536.0) as u16 }
}

/// [-1, 1] as i16 fixed point.
fn i16fp(f: f32) -> i16 {
    let f = f.clamp(-1.0, 1.0);
    if f >= 1.0 { 0x7fff } else { (f * 32768.0) as i16 }
}

impl Control {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(32);
        match self {
            Control::Key { action, keycode, repeat, meta } => {
                b.push(0);
                b.push(*action);
                b.extend_from_slice(&keycode.to_be_bytes());
                b.extend_from_slice(&repeat.to_be_bytes());
                b.extend_from_slice(&meta.to_be_bytes());
            }
            Control::Text(t) => {
                b.push(1);
                put_string(&mut b, t, TEXT_MAX);
            }
            Control::Touch { action, pointer, pos, pressure, action_button, buttons } => {
                b.push(2);
                b.push(*action);
                b.extend_from_slice(&pointer.to_be_bytes());
                put_pos(&mut b, pos);
                b.extend_from_slice(&u16fp(*pressure).to_be_bytes());
                b.extend_from_slice(&action_button.to_be_bytes());
                b.extend_from_slice(&buttons.to_be_bytes());
            }
            Control::Scroll { pos, h, v, buttons } => {
                b.push(3);
                put_pos(&mut b, pos);
                b.extend_from_slice(&i16fp(h / 16.0).to_be_bytes());
                b.extend_from_slice(&i16fp(v / 16.0).to_be_bytes());
                b.extend_from_slice(&buttons.to_be_bytes());
            }
            Control::BackOrScreenOn { action } => {
                b.push(4);
                b.push(*action);
            }
            Control::ExpandNotifications => b.push(5),
            Control::SetClipboard { sequence, paste, text } => {
                b.push(9);
                b.extend_from_slice(&sequence.to_be_bytes());
                b.push(*paste as u8);
                put_string(&mut b, text, CLIPBOARD_MAX);
            }
            Control::SetDisplayPower { on } => {
                b.push(10);
                b.push(*on as u8);
            }
        }
        b
    }
}

#[derive(Debug, PartialEq)]
pub enum DeviceMsg {
    Clipboard(String),
    AckClipboard(u64),
    /// Something we do not use (UHID output); skipped by its length.
    Other,
}

/// Parse one message from the front of `buf`: (message, bytes used), None until complete.
pub fn parse_device_msg(buf: &[u8]) -> Result<Option<(DeviceMsg, usize)>, String> {
    let Some(&kind) = buf.first() else { return Ok(None) };
    let be32 = |i: usize| u32::from_be_bytes(buf[i..i + 4].try_into().unwrap()) as usize;
    match kind {
        0 => {
            if buf.len() < 5 {
                return Ok(None);
            }
            let len = be32(1);
            if buf.len() < 5 + len {
                return Ok(None);
            }
            Ok(Some((DeviceMsg::Clipboard(String::from_utf8_lossy(&buf[5..5 + len]).into_owned()), 5 + len)))
        }
        1 => {
            if buf.len() < 9 {
                return Ok(None);
            }
            Ok(Some((DeviceMsg::AckClipboard(u64::from_be_bytes(buf[1..9].try_into().unwrap())), 9)))
        }
        2 => {
            if buf.len() < 5 {
                return Ok(None);
            }
            let len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
            if buf.len() < 5 + len {
                return Ok(None);
            }
            Ok(Some((DeviceMsg::Other, 5 + len)))
        }
        k => Err(format!("unknown device message {k}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_scrcpy() {
        let pos = Position { x: 10, y: 20, w: 1080, h: 2340 };
        assert_eq!(Control::Key { action: 0, keycode: 3, repeat: 0, meta: 0 }.encode().len(), 14);
        assert_eq!(Control::Touch { action: 0, pointer: POINTER_MOUSE, pos, pressure: 1.0, action_button: 1, buttons: 1 }.encode().len(), 32);
        assert_eq!(Control::Scroll { pos, h: 0.0, v: 1.0, buttons: 0 }.encode().len(), 21);
        assert_eq!(Control::BackOrScreenOn { action: 0 }.encode(), vec![4, 0]);
        assert_eq!(Control::Text("hé".into()).encode(), vec![1, 0, 0, 0, 3, b'h', 0xc3, 0xa9]);
        let t = Control::Touch { action: 1, pointer: POINTER_MOUSE, pos, pressure: 1.0, action_button: 1, buttons: 0 }.encode();
        assert_eq!(&t[2..10], &[0xff; 8]);
        assert_eq!(&t[22..24], &[0xff, 0xff]);
    }

    #[test]
    fn device_messages() {
        let mut b = vec![0, 0, 0, 0, 2, b'h', b'i', 1];
        assert_eq!(parse_device_msg(&b).unwrap(), Some((DeviceMsg::Clipboard("hi".into()), 7)));
        b.drain(..7);
        assert_eq!(parse_device_msg(&b).unwrap(), None);
        assert!(parse_device_msg(&[9]).is_err());
    }
}
