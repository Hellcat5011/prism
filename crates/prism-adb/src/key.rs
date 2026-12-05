//! Prism's ADB key: RSA-2048, kept owner-only in `$XDG_DATA_HOME/prism/adb/adbkey` (PKCS#8
//! PEM). The phone remembers its public key when the user allows debugging (USB) or pairs
//! (Wireless debugging). It signs AUTH tokens and is the client certificate for TLS.

use base64::Engine;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, Pkcs1v15Sign, RsaPrivateKey};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct AdbKey {
    key: RsaPrivateKey,
    /// PKCS#8 DER of `key` (for rustls / rcgen).
    pkcs8: Vec<u8>,
}

/// `~/.local/share/prism/adb` (or `$XDG_DATA_HOME/prism/adb`).
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share"));
    base.join("prism/adb")
}

impl AdbKey {
    /// Load the key, making one the first time.
    pub fn load_or_create(dir: &Path) -> Result<AdbKey, String> {
        let path = dir.join("adbkey");
        if let Ok(pem) = std::fs::read_to_string(&path) {
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            let key = RsaPrivateKey::from_pkcs8_pem(&pem).map_err(|e| format!("{}: {e}", path.display()))?;
            return AdbKey::from_key(key);
        }
        let key = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).map_err(|e| format!("making the ADB key: {e}"))?;
        let pem = key.to_pkcs8_pem(LineEnding::LF).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let tmp = dir.join("adbkey.tmp");
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
        f.write_all(pem.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        AdbKey::from_key(key)
    }

    fn from_key(key: RsaPrivateKey) -> Result<AdbKey, String> {
        if key.size() != 256 {
            return Err("the ADB key must be RSA-2048".into());
        }
        let pkcs8 = key.to_pkcs8_der().map_err(|e| e.to_string())?.as_bytes().to_vec();
        Ok(AdbKey { key, pkcs8 })
    }

    /// AUTH signature: the 20-byte token is signed as if it were a SHA-1 digest.
    pub fn sign_token(&self, token: &[u8]) -> Result<Vec<u8>, String> {
        if token.len() != 20 {
            return Err(format!("adb: AUTH token of {} bytes", token.len()));
        }
        self.key.sign(Pkcs1v15Sign::new::<sha1::Sha1>(), token).map_err(|e| e.to_string())
    }

    /// The public key as adb writes it: base64 of Android's RSAPublicKey struct, a space and
    /// a name the phone shows.
    pub fn public_key_string(&self) -> String {
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_string()).unwrap_or_else(|_| "prism".into());
        format!("{} {user}@{host}", base64::engine::general_purpose::STANDARD.encode(android_pubkey(&self.key)))
    }

    pub fn pkcs8_der(&self) -> &[u8] {
        &self.pkcs8
    }

    /// A self-signed certificate for the key (the TLS client certificate; the phone only
    /// looks at its public key).
    pub fn certificate_der(&self) -> Result<Vec<u8>, String> {
        let der = rustls::pki_types::PrivatePkcs8KeyDer::from(self.pkcs8.clone());
        let kp = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&der, &rcgen::PKCS_RSA_SHA256).map_err(|e| format!("adb certificate key: {e}"))?;
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
        params.distinguished_name.push(rcgen::DnType::CommonName, "prism-adb");
        let cert = params.self_signed(&kp).map_err(|e| format!("adb certificate: {e}"))?;
        Ok(cert.der().to_vec())
    }
}

/// Android's `RSAPublicKey` (libcrypto_utils android_pubkey.c): modulus size in words, n0inv,
/// modulus, R^2 mod n (both little-endian, R = 2^2048) and the exponent; all u32 LE.
fn android_pubkey(key: &RsaPrivateKey) -> Vec<u8> {
    const WORDS: usize = 64;
    let n = key.n();
    let n_bytes = n.to_bytes_le();
    let n0 = u32::from_le_bytes([n_bytes[0], n_bytes[1], n_bytes[2], n_bytes[3]]);
    // Inverse of n0 mod 2^32 by Newton's iteration (n is odd).
    let mut inv: u32 = 1;
    for _ in 0..5 {
        inv = inv.wrapping_mul(2u32.wrapping_sub(n0.wrapping_mul(inv)));
    }
    let n0inv = inv.wrapping_neg();
    let rr = (BigUint::from(1u8) << 4096usize) % n;
    let mut out = Vec::with_capacity(8 + WORDS * 8 + 4);
    out.extend_from_slice(&(WORDS as u32).to_le_bytes());
    out.extend_from_slice(&n0inv.to_le_bytes());
    out.extend_from_slice(&padded_le(&n_bytes, WORDS * 4));
    out.extend_from_slice(&padded_le(&rr.to_bytes_le(), WORDS * 4));
    let e = key.e().to_bytes_le();
    out.extend_from_slice(&padded_le(&e, 4));
    out
}

fn padded_le(b: &[u8], len: usize) -> Vec<u8> {
    let mut v = b.to_vec();
    v.resize(len, 0);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_round_trip_and_formats() {
        let dir = std::env::temp_dir().join(format!("prism-adb-key-{}", std::process::id()));
        let k = AdbKey::load_or_create(&dir).unwrap();
        let again = AdbKey::load_or_create(&dir).unwrap();
        assert_eq!(k.pkcs8_der(), again.pkcs8_der());
        let mode = std::fs::metadata(dir.join("adbkey")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let s = k.public_key_string();
        let (b64, who) = s.split_once(' ').unwrap();
        assert!(who.contains('@'));
        let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        assert_eq!(raw.len(), 524);
        assert_eq!(&raw[0..4], &64u32.to_le_bytes());
        // n0inv * n0 == -1 mod 2^32
        let n0inv = u32::from_le_bytes(raw[4..8].try_into().unwrap());
        let n0 = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        assert_eq!(n0.wrapping_mul(n0inv), u32::MAX);
        assert_eq!(&raw[520..524], &65537u32.to_le_bytes());

        let sig = k.sign_token(&[7u8; 20]).unwrap();
        assert_eq!(sig.len(), 256);
        assert!(k.certificate_der().unwrap().len() > 300);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
