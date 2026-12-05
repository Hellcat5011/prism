//! Wireless debugging pairing (Android 11+), as adb's pairing_connection / pairing_auth:
//! TLS 1.3 to the phone's pairing port; password = the 6-digit code followed by 64 bytes of
//! TLS exported keying material (label "adb-label\0"); BoringSSL's SPAKE2 over edwards25519
//! (we are Alice, "adb pair client\0" / "adb pair server\0"); its 64-byte key through
//! HKDF-SHA256 ("adb pairing_auth aes-128-gcm key") gives an AES-128-GCM key with a counter
//! nonce per direction. Each side then sends its PeerInfo (type byte + 8191 bytes) sealed:
//! ours carries our public key, the phone's its GUID (also its mDNS service name).

use crate::key::AdbKey;
use curve25519_dalek::constants::ED25519_BASEPOINT_POINT;
use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::digest::{Context, SHA512};
use ring::hkdf;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const CLIENT_NAME: &[u8] = b"adb pair client\0";
const SERVER_NAME: &[u8] = b"adb pair server\0";
/// BoringSSL's SPAKE2 points (spake25519.cc).
const POINT_M: &str = "5ada7e4bf6ddd9adb6626d32131c6b5c51a1e347a3478f53cfcf441b88eed12e";
const POINT_N: &str = "10e3df0ae37d8e7a99b5fe74b44672103dbddcbd06af680d71329a11693bc778";
const PEER_INFO_SIZE: usize = 8192;
const PEER_RSA_PUB_KEY: u8 = 0;
const PEER_DEVICE_GUID: u8 = 1;
const PACKET_SPAKE2: u8 = 0;
const PACKET_PEER_INFO: u8 = 1;
const MAX_PAYLOAD: u32 = PEER_INFO_SIZE as u32 * 2;

fn point(hex: &str) -> EdwardsPoint {
    let mut b = [0u8; 32];
    for (i, byte) in b.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
    }
    CompressedEdwardsY(b).decompress().expect("SPAKE2 point")
}

/// `k * P` for a 256-bit little-endian integer `k` taken as is (not reduced mod l): the
/// password scalar is made a multiple of 8 by adding multiples of l, which matters because
/// M and N are not in the prime-order subgroup.
fn mul_unreduced(p: &EdwardsPoint, k: &[u8; 32]) -> EdwardsPoint {
    // Double-and-add from the top bit (not constant time; the scalar comes from the code
    // anyway, and this runs once per pairing).
    let mut acc = EdwardsPoint::default();
    for i in (0..256).rev() {
        acc = acc + acc;
        if (k[i / 8] >> (i % 8)) & 1 == 1 {
            acc += p;
        }
    }
    acc
}

/// The group order l, little-endian.
const ORDER: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];

fn add_le(a: &mut [u8; 32], b: &[u8; 32]) {
    let mut carry = 0u16;
    for i in 0..32 {
        let s = a[i] as u16 + b[i] as u16 + carry;
        a[i] = s as u8;
        carry = s >> 8;
    }
}

fn double_le(a: &[u8; 32]) -> [u8; 32] {
    let mut out = *a;
    add_le(&mut out, a);
    out
}

pub struct Spake2 {
    /// Our ephemeral scalar k (the private key is 8k).
    k: Scalar,
    password_scalar: [u8; 32],
    password_hash: [u8; 64],
    my_msg: [u8; 32],
    alice: bool,
}

impl Spake2 {
    pub fn new(password: &[u8], alice: bool) -> Spake2 {
        let mut wide = [0u8; 64];
        getrandom(&mut wide);
        Spake2::with_random(password, alice, wide)
    }

    fn with_random(password: &[u8], alice: bool, wide: [u8; 64]) -> Spake2 {
        let k = Scalar::from_bytes_mod_order_wide(&wide);
        // P = (8k)·B
        let p = (k * ED25519_BASEPOINT_POINT).mul_by_cofactor();

        let mut password_hash = [0u8; 64];
        password_hash.copy_from_slice(ring::digest::digest(&SHA512, password).as_ref());
        let mut password_scalar = Scalar::from_bytes_mod_order_wide(&password_hash).to_bytes();
        // BoringSSL's fix-up: add l, 2l, 4l as needed so the scalar is a multiple of 8.
        let mut order = ORDER;
        for bit in [1u8, 2, 4] {
            if password_scalar[0] & bit == bit {
                add_le(&mut password_scalar, &order);
            }
            order = double_le(&order);
        }
        debug_assert_eq!(password_scalar[0] & 7, 0);

        let mask = mul_unreduced(&point(if alice { POINT_M } else { POINT_N }), &password_scalar);
        let my_msg = (p + mask).compress().to_bytes();
        Spake2 { k, password_scalar, password_hash, my_msg, alice }
    }

    pub fn msg(&self) -> [u8; 32] {
        self.my_msg
    }

    /// The 64-byte shared key from the peer's message.
    pub fn finish(&self, their_msg: &[u8]) -> Result<[u8; 64], String> {
        let their: [u8; 32] = their_msg.try_into().map_err(|_| "pairing: SPAKE2 message of the wrong size".to_string())?;
        let q_star = CompressedEdwardsY(their).decompress().ok_or("pairing: the phone's SPAKE2 point is not on the curve")?;
        let peers_mask = mul_unreduced(&point(if self.alice { POINT_N } else { POINT_M }), &self.password_scalar);
        let q = q_star - peers_mask;
        let shared = ((self.k * q).mul_by_cofactor()).compress().to_bytes();

        let (my_name, their_name) = if self.alice { (CLIENT_NAME, SERVER_NAME) } else { (SERVER_NAME, CLIENT_NAME) };
        let mut sha = Context::new(&SHA512);
        let mut put = |d: &[u8]| {
            sha.update(&(d.len() as u64).to_le_bytes());
            sha.update(d);
        };
        if self.alice {
            put(my_name);
            put(their_name);
            put(&self.my_msg);
            put(&their);
        } else {
            put(their_name);
            put(my_name);
            put(&their);
            put(&self.my_msg);
        }
        put(&shared);
        put(&self.password_hash);
        let mut key = [0u8; 64];
        key.copy_from_slice(sha.finish().as_ref());
        Ok(key)
    }
}

fn getrandom(buf: &mut [u8]) {
    use ring::rand::SecureRandom;
    ring::rand::SystemRandom::new().fill(buf).expect("random bytes");
}

/// AES-128-GCM with adb's counter nonces (u64 LE in the first 8 of 12 bytes).
struct Cipher {
    key: LessSafeKey,
    enc_seq: u64,
    dec_seq: u64,
}

struct Len16;
impl hkdf::KeyType for Len16 {
    fn len(&self) -> usize {
        16
    }
}

impl Cipher {
    fn new(key_material: &[u8]) -> Cipher {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &[]).extract(key_material);
        let info: &[&[u8]] = &[b"adb pairing_auth aes-128-gcm key"];
        let okm = prk.expand(info, Len16).expect("hkdf");
        let mut key = [0u8; 16];
        okm.fill(&mut key).expect("hkdf");
        Cipher { key: LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &key).unwrap()), enc_seq: 0, dec_seq: 0 }
    }

    fn nonce(seq: u64) -> Nonce {
        let mut n = [0u8; 12];
        n[..8].copy_from_slice(&seq.to_le_bytes());
        Nonce::assume_unique_for_key(n)
    }

    fn seal(&mut self, data: &[u8]) -> Vec<u8> {
        let mut buf = data.to_vec();
        self.key.seal_in_place_append_tag(Cipher::nonce(self.enc_seq), Aad::empty(), &mut buf).expect("seal");
        self.enc_seq += 1;
        buf
    }

    fn open(&mut self, data: &[u8]) -> Result<Vec<u8>, String> {
        let mut buf = data.to_vec();
        let n = self.key.open_in_place(Cipher::nonce(self.dec_seq), Aad::empty(), &mut buf).map_err(|_| "pairing: wrong code".to_string())?.len();
        buf.truncate(n);
        self.dec_seq += 1;
        Ok(buf)
    }
}

fn write_packet(w: &mut impl Write, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut b = vec![1u8, kind];
    b.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    b.extend_from_slice(payload);
    w.write_all(&b)?;
    w.flush()
}

fn read_packet(r: &mut impl Read, kind: u8) -> Result<Vec<u8>, String> {
    let mut h = [0u8; 6];
    r.read_exact(&mut h).map_err(|e| format!("pairing: the phone closed the connection ({e}); check the code"))?;
    if h[0] != 1 {
        return Err(format!("pairing: unsupported version {}", h[0]));
    }
    if h[1] != kind {
        return Err(format!("pairing: unexpected packet type {}", h[1]));
    }
    let len = u32::from_be_bytes(h[2..6].try_into().unwrap());
    if len == 0 || len > MAX_PAYLOAD {
        return Err(format!("pairing: bad payload size {len}"));
    }
    let mut data = vec![0u8; len as usize];
    r.read_exact(&mut data).map_err(|e| format!("pairing: {e}"))?;
    Ok(data)
}

/// Pair with the phone at `addr` (its "Pair device with pairing code" address) using the
/// 6-digit `code`. Returns the phone's GUID.
pub fn pair(key: &AdbKey, addr: SocketAddr, code: &str) -> Result<String, String> {
    let code = code.trim();
    if code.is_empty() {
        return Err("pairing: no code".into());
    }
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| format!("pairing: cannot reach {addr}: {e}"))?;
    tcp.set_read_timeout(Some(Duration::from_secs(20))).ok();
    tcp.set_nodelay(true).ok();
    let (conn, tcp) = crate::tls::handshake(crate::tls::client_config(key)?, tcp).map_err(|e| format!("pairing: TLS: {e}"))?;
    let mut password = code.as_bytes().to_vec();
    let mut ekm = [0u8; 64];
    conn.export_keying_material(&mut ekm, b"adb-label\0", None).map_err(|e| format!("pairing: {e}"))?;
    password.extend_from_slice(&ekm);
    let mut s = rustls::StreamOwned::new(conn, tcp);

    let spake = Spake2::new(&password, true);
    write_packet(&mut s, PACKET_SPAKE2, &spake.msg()).map_err(|e| format!("pairing: {e}"))?;
    let theirs = read_packet(&mut s, PACKET_SPAKE2)?;
    let mut cipher = Cipher::new(&spake.finish(&theirs)?);

    let mut info = vec![0u8; PEER_INFO_SIZE];
    info[0] = PEER_RSA_PUB_KEY;
    let pubkey = key.public_key_string();
    let n = pubkey.len().min(PEER_INFO_SIZE - 2);
    info[1..1 + n].copy_from_slice(&pubkey.as_bytes()[..n]);
    write_packet(&mut s, PACKET_PEER_INFO, &cipher.seal(&info)).map_err(|e| format!("pairing: {e}"))?;
    let sealed = read_packet(&mut s, PACKET_PEER_INFO)?;
    let peer = cipher.open(&sealed)?;
    if peer.len() != PEER_INFO_SIZE || peer[0] != PEER_DEVICE_GUID {
        return Err("pairing: the phone answered with something else".into());
    }
    let end = peer[1..].iter().position(|&b| b == 0).unwrap_or(PEER_INFO_SIZE - 1);
    Ok(String::from_utf8_lossy(&peer[1..1 + end]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_decode() {
        // Both are valid curve points; neither is purely in the prime-order subgroup
        // (that is why the password scalar fix-up matters).
        for p in [POINT_M, POINT_N] {
            let pt = point(p);
            assert_eq!(pt.compress().to_bytes(), CompressedEdwardsY(point(p).compress().to_bytes()).to_bytes());
        }
    }

    #[test]
    fn alice_and_bob_agree() {
        let pw = b"123456 and some exported key material";
        let a = Spake2::new(pw, true);
        let b = Spake2::new(pw, false);
        assert_eq!(a.finish(&b.msg()).unwrap(), b.finish(&a.msg()).unwrap());
        let wrong = Spake2::new(b"654321 and some exported key material", false);
        assert_ne!(a.finish(&wrong.msg()).unwrap(), wrong.finish(&a.msg()).unwrap());
    }

    #[test]
    fn unreduced_matches_scalar_mult_in_subgroup() {
        let k = Scalar::from_bytes_mod_order([9u8; 32]);
        assert_eq!(mul_unreduced(&ED25519_BASEPOINT_POINT, &k.to_bytes()), k * ED25519_BASEPOINT_POINT);
    }

    #[test]
    fn cipher_round_trip_and_sequence() {
        let mut a = Cipher::new(&[1u8; 64]);
        let mut b = Cipher::new(&[1u8; 64]);
        let one = a.seal(b"one");
        let two = a.seal(b"two");
        assert_eq!(b.open(&one).unwrap(), b"one");
        assert_eq!(b.open(&two).unwrap(), b"two");
        assert!(b.open(&one).is_err());
    }
}
