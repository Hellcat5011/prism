//! Diffie-Hellman key agreement and AES-128-CBC for secrets on the bus.
//!
//! * `Group::Ietf1024`: the Secret Service's `dh-ietf1024-sha256-aes128-cbc-pkcs7` session
//!   (RFC 2409 group 2; the shared value, left-padded to 128 bytes, through HKDF-SHA256 with no
//!   salt and no info gives a 16-byte AES key; each secret has its own random IV).
//! * `Group::Modp1536`: RFC 3526 group 5, the same derivation, for passwords coming back from
//!   Prism's prompter (as gcr's "sx-aes-1" does).

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use num_bigint::BigUint;

use crate::secmem::SecureVec;

const IETF1024: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381FFFFFFFFFFFFFFFF";
const MODP1536: &str = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA237327FFFFFFFFFFFFFFFF";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Ietf1024,
    Modp1536,
}

impl Group {
    fn prime(self) -> BigUint {
        let hex = match self {
            Group::Ietf1024 => IETF1024,
            Group::Modp1536 => MODP1536,
        };
        BigUint::parse_bytes(hex.as_bytes(), 16).expect("prime")
    }

    fn bytes(self) -> usize {
        match self {
            Group::Ietf1024 => 128,
            Group::Modp1536 => 192,
        }
    }
}

/// Our half of an exchange.
pub struct Dh {
    group: Group,
    private: BigUint,
    public: BigUint,
}

impl Dh {
    pub fn new(group: Group) -> Dh {
        let p = group.prime();
        let mut raw = SecureVec::from_slice(&vec![0u8; group.bytes()]);
        getrandom::getrandom(&mut raw).expect("system random numbers");
        // A private exponent in [2, p - 2].
        let private = BigUint::from_bytes_be(&raw) % (&p - 3u32) + 2u32;
        let public = BigUint::from(2u32).modpow(&private, &p);
        Dh { group, private, public }
    }

    /// Our public key, big-endian.
    pub fn public(&self) -> Vec<u8> {
        self.public.to_bytes_be()
    }

    /// The shared AES key from the peer's public key (None for a key out of range).
    pub fn derive(&self, peer: &[u8]) -> Option<AesKey> {
        // Leading zero bytes carry no value: libsecret built with GnuTLS sends a sign byte (00)
        // before a key whose top bit is set (129 bytes for a 1024-bit group).
        let first = peer.iter().position(|b| *b != 0).unwrap_or(peer.len());
        let peer = &peer[first..];
        if peer.is_empty() || peer.len() > self.group.bytes() {
            return None;
        }
        let p = self.group.prime();
        let peer = BigUint::from_bytes_be(peer);
        if peer < BigUint::from(2u32) || peer >= &p - 1u32 {
            return None;
        }
        let shared = SecureVec::from_slice(&peer.modpow(&self.private, &p).to_bytes_be());
        let mut ikm = SecureVec::with_capacity(self.group.bytes());
        ikm.extend_from_slice(&vec![0u8; self.group.bytes() - shared.len()]).ok()?;
        ikm.extend_from_slice(&shared).ok()?;
        let mut key = SecureVec::from_slice(&[0u8; 16]);
        hkdf::Hkdf::<sha2::Sha256>::new(None, &ikm).expand(&[], &mut key).ok()?;
        Some(AesKey(key))
    }
}

/// A 16-byte AES key from an exchange.
pub struct AesKey(SecureVec);

impl AesKey {
    /// (IV, ciphertext) for `plain`, with a fresh random IV.
    pub fn encrypt(&self, plain: &[u8]) -> ([u8; 16], Vec<u8>) {
        let mut iv = [0u8; 16];
        getrandom::getrandom(&mut iv).expect("system random numbers");
        let mut buf = vec![0u8; plain.len() + 16];
        buf[..plain.len()].copy_from_slice(plain);
        let n = cbc::Encryptor::<aes::Aes128>::new(self.0[..].into(), &iv.into())
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
            .expect("room for the padding")
            .len();
        buf.truncate(n);
        (iv, buf)
    }

    /// The plaintext of `ct`, or None for a wrong IV size, length or padding.
    pub fn decrypt(&self, iv: &[u8], ct: &[u8]) -> Option<SecureVec> {
        if iv.len() != 16 || ct.is_empty() || !ct.len().is_multiple_of(16) {
            return None;
        }
        let mut buf = SecureVec::from_slice(ct);
        let n = cbc::Decryptor::<aes::Aes128>::new(self.0[..].into(), iv.into()).decrypt_padded_mut::<Pkcs7>(&mut buf).ok()?.len();
        buf.truncate(n);
        Some(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree() {
        for g in [Group::Ietf1024, Group::Modp1536] {
            let (a, b) = (Dh::new(g), Dh::new(g));
            let ka = a.derive(&b.public()).unwrap();
            let kb = b.derive(&a.public()).unwrap();
            for plain in [&b""[..], b"x", b"exactly sixteen!", "pässwörd ✓".as_bytes()] {
                let (iv, ct) = ka.encrypt(plain);
                assert_eq!(ct.len() % 16, 0);
                assert_eq!(&*kb.decrypt(&iv, &ct).unwrap(), plain);
            }
            // Wrong key, cut or bad IV: refused, never garbage.
            let other = Dh::new(g).derive(&a.public()).unwrap();
            let (iv, ct) = ka.encrypt(b"secret value");
            assert!(other.decrypt(&iv, &ct).is_none_or(|p| &*p != b"secret value"));
            assert!(kb.decrypt(&iv[..15], &ct).is_none());
            assert!(kb.decrypt(&iv, &ct[..ct.len() - 1]).is_none());
        }
    }

    #[test]
    fn sign_byte_before_the_key() {
        // A peer key with its top bit set, sent with a leading 00 (libsecret + GnuTLS).
        let (a, b) = loop {
            let b = Dh::new(Group::Ietf1024);
            if b.public().len() == 128 && b.public()[0] & 0x80 != 0 {
                break (Dh::new(Group::Ietf1024), b);
            }
        };
        let mut padded = vec![0u8];
        padded.extend_from_slice(&b.public());
        let ka = a.derive(&padded).expect("padded key accepted");
        let kb = b.derive(&a.public()).unwrap();
        let (iv, ct) = ka.encrypt(b"secret");
        assert_eq!(&*kb.decrypt(&iv, &ct).unwrap(), b"secret");
    }

    #[test]
    fn bad_peer_keys() {
        let a = Dh::new(Group::Ietf1024);
        assert!(a.derive(&[]).is_none());
        assert!(a.derive(&[1]).is_none());
        assert!(a.derive(&[0, 0, 1]).is_none());
        assert!(a.derive(&[0xff; 129]).is_none());
        assert!(a.derive(&[0; 129]).is_none());
        let p_minus_1 = (Group::Ietf1024.prime() - 1u32).to_bytes_be();
        assert!(a.derive(&p_minus_1).is_none());
    }
}
