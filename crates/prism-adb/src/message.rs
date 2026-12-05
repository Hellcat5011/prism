//! ADB messages: a 24-byte little-endian header (command, arg0, arg1, payload length,
//! payload checksum, command ^ 0xffffffff) followed by the payload.

use std::io::{self, Read, Write};

pub const A_CNXN: u32 = 0x4e58_4e43;
pub const A_AUTH: u32 = 0x4854_5541;
pub const A_OPEN: u32 = 0x4e45_504f;
pub const A_OKAY: u32 = 0x5941_4b4f;
pub const A_CLSE: u32 = 0x4553_4c43;
pub const A_WRTE: u32 = 0x4554_5257;
pub const A_STLS: u32 = 0x534c_5453;

/// Protocol version with checksums optional (we send 0 and never check them).
pub const VERSION: u32 = 0x0100_0001;
pub const STLS_VERSION: u32 = 0x0100_0000;
/// Largest payload we accept; the device's own limit comes in its CNXN.
pub const MAX_PAYLOAD: u32 = 1024 * 1024;

pub const AUTH_TOKEN: u32 = 1;
pub const AUTH_SIGNATURE: u32 = 2;
pub const AUTH_RSAPUBLICKEY: u32 = 3;

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub cmd: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub data: Vec<u8>,
}

impl Message {
    pub fn new(cmd: u32, arg0: u32, arg1: u32, data: Vec<u8>) -> Message {
        Message { cmd, arg0, arg1, data }
    }

    pub fn header(&self) -> [u8; 24] {
        let sum: u32 = self.data.iter().map(|&b| b as u32).fold(0u32, u32::wrapping_add);
        let mut h = [0u8; 24];
        for (i, v) in [self.cmd, self.arg0, self.arg1, self.data.len() as u32, sum, self.cmd ^ 0xffff_ffff].into_iter().enumerate() {
            h[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        h
    }

    pub fn write_to(&self, w: &mut dyn Write) -> io::Result<()> {
        // Header and payload as two writes: USB sends each write as its own transfer, as
        // adbd expects.
        w.write_all(&self.header())?;
        if !self.data.is_empty() {
            w.write_all(&self.data)?;
        }
        w.flush()
    }

    /// Parse a header: (command, arg0, arg1, payload length).
    pub fn parse_header(h: &[u8; 24]) -> io::Result<(u32, u32, u32, u32)> {
        let word = |i: usize| u32::from_le_bytes(h[i * 4..i * 4 + 4].try_into().unwrap());
        let (cmd, magic, len) = (word(0), word(5), word(3));
        if cmd ^ 0xffff_ffff != magic {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "adb: bad message header"));
        }
        if len > MAX_PAYLOAD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "adb: payload too large"));
        }
        Ok((cmd, word(1), word(2), len))
    }

    pub fn read_from(r: &mut dyn Read) -> io::Result<Message> {
        let mut h = [0u8; 24];
        r.read_exact(&mut h)?;
        let (cmd, arg0, arg1, len) = Message::parse_header(&h)?;
        let mut data = vec![0u8; len as usize];
        r.read_exact(&mut data)?;
        Ok(Message { cmd, arg0, arg1, data })
    }
}

pub fn name(cmd: u32) -> String {
    String::from_utf8_lossy(&cmd.to_le_bytes()).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let m = Message::new(A_OPEN, 7, 0, b"shell:ls\0".to_vec());
        let mut buf = Vec::new();
        m.write_to(&mut buf).unwrap();
        assert_eq!(&buf[0..4], b"OPEN");
        assert_eq!(Message::read_from(&mut &buf[..]).unwrap(), m);
        assert_eq!(name(A_CNXN), "CNXN");
        assert_eq!(name(A_STLS), "STLS");
    }

    #[test]
    fn bad_magic() {
        let mut h = Message::new(A_OKAY, 1, 2, Vec::new()).header();
        h[20] ^= 1;
        assert!(Message::parse_header(&h).is_err());
    }
}
