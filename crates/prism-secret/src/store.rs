//! The keyring file: one collection per file.
//!
//! Layout (integers little-endian):
//!
//! ```text
//! magic "PRISMKR\0" | version u16 | flags u16 | file id [16]
//! kdf u8 (1 = Argon2id v19) | memory KiB u32 | passes u32 | lanes u32 | salt [32]
//! wrap nonce [24] | wrapped data key [48]            XChaCha20-Poly1305(KEK, data key),
//!                                                    AAD = everything before the wrap nonce
//! hash key [32] | created u64 | modified u64 | label (u32 len + UTF-8)
//! index: count u32, per item: id u64, n u16, n x HMAC-SHA256(hash key, name 0 value) [32]
//! body nonce [24] | body length u32 | body           XChaCha20-Poly1305(data key, body),
//!                                                    AAD = everything before the body
//! ```
//!
//! The password only wraps a random data key (Argon2id gives the key-encryption key), so a
//! password change rewrites 48 bytes of key material, not the items. The body holds labels,
//! attributes, secrets and the extra `meta` map; nothing of it is readable without the
//! password. The index lets a locked keyring answer searches (the Secret Service asks before
//! it unlocks): it shows which items share an attribute, not the names or values as text. The
//! hash key is random per file (hashes cannot be compared across files or looked up in a table
//! made in advance) but it is stored in the clear, since a locked keyring must hash the
//! attributes it is asked for: whoever has the file can still confirm a guessed name and value
//! (a user name, a host). Every header byte is authenticated by the body's AAD, so a changed
//! byte fails the unlock. While locked, a changed index can only change search results.
//!
//! A password change makes a new data key and hash key (the body is encrypted again on every
//! save anyway), so the old password and an old copy of the file never open a newer one.
//!
//! Secrets, keys and every buffer that holds plaintext live in `SecureVec` (locked in RAM,
//! out of core dumps, wiped on drop); buffers are sized before they are filled so no growing
//! copy is left behind.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Version};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use crate::secmem::SecureVec;

pub const MAGIC: &[u8; 8] = b"PRISMKR\0";
pub const VERSION: u16 = 1;
const KDF_ARGON2ID: u8 = 1;
/// Largest file read (a keyring of tens of thousands of items stays far below it).
const MAX_FILE: usize = 64 << 20;
const TAG: usize = 16;
/// Offset of the wrap nonce: the wrap's AAD is everything before it.
const WRAP_AT: usize = 8 + 2 + 2 + 16 + 1 + 12 + 32;

/// Bytes kept in locked memory and wiped when dropped.
pub type Secret = SecureVec;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Not a keyring file, a newer version, or cut short.
    Format(&'static str),
    /// The password does not open this keyring.
    WrongPassword,
    /// The password is right but the contents fail their check (changed or damaged).
    Corrupt,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Format(s) => write!(f, "not a usable keyring file: {s}"),
            Error::WrongPassword => write!(f, "wrong password"),
            Error::Corrupt => write!(f, "the keyring file is damaged or was changed"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Argon2id cost. Stored in each file, so it can be raised later without breaking old files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Params {
    pub memory_kib: u32,
    pub passes: u32,
    pub lanes: u32,
}

impl Params {
    /// 256 MiB, 3 passes: about half a second on a desktop CPU.
    pub const DEFAULT: Params = Params { memory_kib: 256 * 1024, passes: 3, lanes: 4 };

    fn check(&self) -> Result<(), Error> {
        let ok = (1..=16).contains(&self.lanes)
            && (1..=64).contains(&self.passes)
            && self.memory_kib >= 8 * self.lanes
            && self.memory_kib <= 4 << 20;
        if ok {
            Ok(())
        } else {
            Err(Error::Format("key derivation settings out of range"))
        }
    }

    fn derive(&self, password: &[u8], salt: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, Error> {
        self.check()?;
        // One derivation at a time in a process: each takes `memory_kib` (256 MiB by default),
        // so many at once (callers hammering an unlock) would exhaust the memory.
        static KDF: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = KDF.lock().unwrap_or_else(|e| e.into_inner());
        let p = argon2::Params::new(self.memory_kib, self.passes, self.lanes, Some(32))
            .map_err(|_| Error::Format("key derivation settings out of range"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        // The working memory holds values derived from the password: kept out of core dumps
        // and wiped afterwards (`Scratch`), not in the ordinary heap.
        let n = p.block_count();
        let mut mem = crate::secmem::Scratch::new(n * argon2::Block::SIZE);
        // SAFETY: Block is 128 u64s (valid for any bytes), 64-byte aligned, and `mem` holds n.
        let blocks: &mut [argon2::Block] = unsafe { mem.as_mut_slice_of(n) };
        Argon2::new(Algorithm::Argon2id, Version::V0x13, p)
            .hash_password_into_with_memory(password, salt, &mut *key, blocks)
            .map_err(|_| Error::Format("key derivation failed"))?;
        Ok(key)
    }
}

#[derive(Clone)]
pub struct Item {
    pub id: u64,
    pub label: String,
    pub created: u64,
    pub modified: u64,
    pub attributes: BTreeMap<String, String>,
    pub content_type: String,
    pub secret: Secret,
}

impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Item")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("attributes", &self.attributes)
            .field("content_type", &self.content_type)
            .field("secret", &format_args!("<{} bytes>", self.secret.len()))
            .finish()
    }
}

/// The attribute that names an item's schema; gnome-keyring does not always report it.
pub const SCHEMA_ATTR: &str = "xdg:schema";
/// The schema of items stored without one.
pub const GENERIC_SCHEMA: &str = "org.freedesktop.Secret.Generic";

/// Whether two attribute sets name the same item: equal, with xdg:schema compared only when
/// both have it.
pub fn same_item(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> bool {
    let rest = |m: &BTreeMap<String, String>| m.iter().filter(|(k, _)| *k != SCHEMA_ATTR).map(|(k, v)| (k.clone(), v.clone())).collect::<BTreeMap<_, _>>();
    let schemas_agree = match (a.get(SCHEMA_ATTR), b.get(SCHEMA_ATTR)) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    };
    schemas_agree && rest(a) == rest(b)
}

/// The contents of an unlocked keyring.
#[derive(Clone)]
pub struct Collection {
    pub label: String,
    pub created: u64,
    pub modified: u64,
    pub items: Vec<Item>,
    /// Prism's own data kept with the secrets (per-app access answers), encrypted like them.
    pub meta: BTreeMap<String, Secret>,
    next_id: u64,
}

impl Collection {
    fn new(label: &str, now: u64) -> Collection {
        Collection { label: label.to_string(), created: now, modified: now, items: Vec::new(), meta: BTreeMap::new(), next_id: 1 }
    }

    /// Add an item; ids are never reused.
    pub fn add(&mut self, label: &str, attributes: BTreeMap<String, String>, content_type: &str, secret: Secret, now: u64) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(Item { id, label: label.to_string(), created: now, modified: now, attributes, content_type: content_type.to_string(), secret });
        self.modified = now;
        id
    }

    pub fn get(&self, id: u64) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    pub fn remove(&mut self, id: u64, now: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.id != id);
        if self.items.len() != before {
            self.modified = now;
            true
        } else {
            false
        }
    }

    /// Items whose attributes include every one asked for (all items for none).
    pub fn search(&self, attrs: &BTreeMap<String, String>) -> Vec<u64> {
        self.items.iter().filter(|i| attrs.iter().all(|(k, v)| i.attributes.get(k) == Some(v))).map(|i| i.id).collect()
    }
}

/// The parts of the header that stay the same from save to save.
#[derive(Clone)]
struct Keys {
    file_id: [u8; 16],
    params: Params,
    salt: [u8; 32],
    wrap_nonce: [u8; 24],
    wrapped: [u8; 48],
    hash_key: [u8; 32],
}

impl Keys {
    fn prefix(&self) -> Vec<u8> {
        let mut w = Vec::with_capacity(WRAP_AT);
        w.extend_from_slice(MAGIC);
        w.extend_from_slice(&VERSION.to_le_bytes());
        w.extend_from_slice(&0u16.to_le_bytes());
        w.extend_from_slice(&self.file_id);
        w.push(KDF_ARGON2ID);
        w.extend_from_slice(&self.params.memory_kib.to_le_bytes());
        w.extend_from_slice(&self.params.passes.to_le_bytes());
        w.extend_from_slice(&self.params.lanes.to_le_bytes());
        w.extend_from_slice(&self.salt);
        debug_assert_eq!(w.len(), WRAP_AT);
        w
    }

    /// Wrap `data_key` under `password` with a new salt and nonce.
    fn wrap(file_id: [u8; 16], hash_key: [u8; 32], params: Params, password: &[u8], data_key: &[u8]) -> Result<Keys, Error> {
        let mut k = Keys { file_id, params, salt: random()?, wrap_nonce: random()?, wrapped: [0; 48], hash_key };
        let kek = params.derive(password, &k.salt)?;
        let mut buf = SecureVec::with_capacity(48);
        buf.extend_from_slice(data_key).map_err(|_| Error::Format("key size"))?;
        XChaCha20Poly1305::new((&*kek).into())
            .encrypt_in_place(XNonce::from_slice(&k.wrap_nonce), &k.prefix(), &mut buf)
            .map_err(|_| Error::Format("encryption failed"))?;
        k.wrapped.copy_from_slice(&buf);
        Ok(k)
    }

    fn unwrap(&self, password: &[u8]) -> Result<SecureVec, Error> {
        let kek = self.params.derive(password, &self.salt)?;
        let mut buf = SecureVec::with_capacity(48);
        buf.extend_from_slice(&self.wrapped).map_err(|_| Error::Format("key size"))?;
        XChaCha20Poly1305::new((&*kek).into())
            .decrypt_in_place(XNonce::from_slice(&self.wrap_nonce), &self.prefix(), &mut buf)
            .map_err(|_| Error::WrongPassword)?;
        Ok(buf)
    }

    fn attr_hash(&self, name: &str, value: &str) -> [u8; 32] {
        attr_hash(&self.hash_key, name, value)
    }
}

fn attr_hash(key: &[u8; 32], name: &str, value: &str) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(name.as_bytes());
    m.update(&[0]);
    m.update(value.as_bytes());
    m.finalize().into_bytes().into()
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).map_err(|_| Error::Format("no random numbers from the system"))?;
    Ok(b)
}

/// An unlocked keyring: its contents and the data key to save them.
pub struct Keyring {
    keys: Keys,
    data_key: SecureVec,
    pub collection: Collection,
}

impl Keyring {
    /// A new, empty keyring protected by `password`.
    pub fn create(label: &str, password: &[u8], params: Params, now: u64) -> Result<Keyring, Error> {
        let mut raw = Zeroizing::new(random::<32>()?);
        let data_key = SecureVec::from_slice(&*raw);
        raw.zeroize();
        let keys = Keys::wrap(random()?, random()?, params, password, &data_key)?;
        Ok(Keyring { keys, data_key, collection: Collection::new(label, now) })
    }

    /// Protect the keyring with a new password (and cost): a new data key and hash key, wrapped
    /// with a new salt. The old password and an older copy of the file (its `.bak`, a backup)
    /// open only what that copy held, never what is saved after this. Save with
    /// `save_replacing_backup` so the `.bak` is not left under the old password.
    pub fn change_password(&mut self, new_password: &[u8], params: Params) -> Result<(), Error> {
        let mut raw = Zeroizing::new(random::<32>()?);
        let data_key = SecureVec::from_slice(&*raw);
        raw.zeroize();
        self.keys = Keys::wrap(self.keys.file_id, random()?, params, new_password, &data_key)?;
        self.data_key = data_key;
        Ok(())
    }

    /// Take `other`'s password wrapping (same keyring, re-wrapped by `change_password`): its
    /// data key, salt and cost; this keyring's contents stay. Nothing happens for another
    /// keyring (a different file id).
    pub fn take_keys_from(&mut self, other: &Keyring) {
        if self.keys.file_id == other.keys.file_id {
            self.keys = other.keys.clone();
            self.data_key = other.data_key.clone();
        }
    }

    /// Whether `password` opens this keyring (as saved: the current wrapped key).
    pub fn check_password(&self, password: &[u8]) -> bool {
        self.keys.unwrap(password).is_ok_and(|k| k == self.data_key)
    }

    pub fn params(&self) -> Params {
        self.keys.params
    }

    /// The file's bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let c = &self.collection;
        let mut w = self.keys.prefix();
        w.extend_from_slice(&self.keys.wrap_nonce);
        w.extend_from_slice(&self.keys.wrapped);
        w.extend_from_slice(&self.keys.hash_key);
        w.extend_from_slice(&c.created.to_le_bytes());
        w.extend_from_slice(&c.modified.to_le_bytes());
        put_str(&mut w, &c.label)?;
        w.extend_from_slice(&len32(c.items.len())?.to_le_bytes());
        for i in &c.items {
            w.extend_from_slice(&i.id.to_le_bytes());
            let n = u16::try_from(i.attributes.len()).map_err(|_| Error::Format("too many attributes"))?;
            w.extend_from_slice(&n.to_le_bytes());
            for (k, v) in &i.attributes {
                w.extend_from_slice(&self.keys.attr_hash(k, v));
            }
        }
        let nonce: [u8; 24] = random()?;
        w.extend_from_slice(&nonce);
        let mut body = encode_body(c)?;
        w.extend_from_slice(&len32(body.len() + TAG)?.to_le_bytes());
        XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&self.data_key))
            .encrypt_in_place(XNonce::from_slice(&nonce), &w, &mut body)
            .map_err(|_| Error::Format("encryption failed"))?;
        w.extend_from_slice(&body);
        Ok(w)
    }

    /// Write the file safely: a new file is written and synced, the current one becomes
    /// `<path>.bak`, then the new one replaces it in one rename. A crash at any point leaves
    /// either the old or the new keyring at `path` (and the one before in `.bak`).
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        write_atomic(path, &self.to_bytes()?)
    }

    /// Save after a password change: like `save`, then the `.bak` becomes a copy of the new
    /// file, so the old password opens no copy left beside it. Fails only when the file itself
    /// was not saved: once it is, the change has happened (`retire_backup`).
    pub fn save_replacing_backup(&self, path: &Path) -> Result<(), Error> {
        self.save(path)?;
        retire_backup(path);
        Ok(())
    }

    /// The current keys, to put back with `restore_keys` when saving new ones fails.
    pub fn keys_snapshot(&self) -> KeysSnapshot {
        KeysSnapshot { keys: self.keys.clone(), data_key: self.data_key.clone() }
    }

    pub fn restore_keys(&mut self, s: KeysSnapshot) {
        self.keys = s.keys;
        self.data_key = s.data_key;
    }

    /// Lock: the same file as `to_bytes`, without the data key.
    pub fn lock(self) -> Result<LockedKeyring, Error> {
        LockedKeyring::parse(self.to_bytes()?)
    }
}

/// Keys put aside by `Keyring::keys_snapshot`.
pub struct KeysSnapshot {
    keys: Keys,
    data_key: SecureVec,
}

/// A keyring as read from its file, before the password.
pub struct LockedKeyring {
    keys: Keys,
    label: String,
    created: u64,
    modified: u64,
    index: Vec<(u64, Vec<[u8; 32]>)>,
    /// Where the body nonce starts (and so where the body's AAD ends, after the length).
    body_at: usize,
    raw: Vec<u8>,
}

impl LockedKeyring {
    pub fn read(path: &Path) -> Result<LockedKeyring, Error> {
        let f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        if len > MAX_FILE as u64 {
            return Err(Error::Format("file too large"));
        }
        let mut raw = Vec::with_capacity(len as usize);
        std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_FILE as u64 + 1), &mut raw)?;
        LockedKeyring::parse(raw)
    }

    /// Check the structure (not the contents: those need the password).
    pub fn parse(raw: Vec<u8>) -> Result<LockedKeyring, Error> {
        if raw.len() > MAX_FILE {
            return Err(Error::Format("file too large"));
        }
        let mut r = Reader { b: &raw, at: 0 };
        if r.take(8)? != MAGIC {
            return Err(Error::Format("not a Prism keyring"));
        }
        if r.u16()? != VERSION {
            return Err(Error::Format("made by a newer Prism"));
        }
        if r.u16()? != 0 {
            return Err(Error::Format("unknown flags"));
        }
        let file_id = r.array()?;
        if r.u8()? != KDF_ARGON2ID {
            return Err(Error::Format("unknown key derivation"));
        }
        let params = Params { memory_kib: r.u32()?, passes: r.u32()?, lanes: r.u32()? };
        params.check()?;
        let salt = r.array()?;
        let keys = Keys { file_id, params, salt, wrap_nonce: r.array()?, wrapped: r.array()?, hash_key: r.array()? };
        let created = r.u64()?;
        let modified = r.u64()?;
        let label = r.string()?;
        let count = r.count(8 + 2)?;
        let mut index = Vec::with_capacity(count);
        for _ in 0..count {
            let id = r.u64()?;
            let n = r.u16()? as usize;
            if n * 32 > r.left() {
                return Err(Error::Format("cut short"));
            }
            let mut hashes = Vec::with_capacity(n);
            for _ in 0..n {
                hashes.push(r.array()?);
            }
            index.push((id, hashes));
        }
        let body_at = r.at;
        r.take(24)?;
        let body_len = r.u32()? as usize;
        if body_len < TAG || body_len != r.left() {
            return Err(Error::Format("body length does not match the file"));
        }
        Ok(LockedKeyring { keys, label, created, modified, index, body_at, raw })
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn created(&self) -> u64 {
        self.created
    }

    pub fn modified(&self) -> u64 {
        self.modified
    }

    pub fn params(&self) -> Params {
        self.keys.params
    }

    pub fn ids(&self) -> Vec<u64> {
        self.index.iter().map(|(id, _)| *id).collect()
    }

    /// Items that have every one of these attributes (all for none), from the index.
    pub fn search(&self, attrs: &BTreeMap<String, String>) -> Vec<u64> {
        let want: Vec<[u8; 32]> = attrs.iter().map(|(k, v)| self.keys.attr_hash(k, v)).collect();
        self.index.iter().filter(|(_, h)| want.iter().all(|w| h.contains(w))).map(|(id, _)| *id).collect()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.raw
    }

    pub fn unlock(&self, password: &[u8]) -> Result<Keyring, Error> {
        let data_key = self.keys.unwrap(password)?;
        let nonce = XNonce::clone_from_slice(&self.raw[self.body_at..self.body_at + 24]);
        let aad_end = self.body_at + 24 + 4;
        let mut body = SecureVec::with_capacity(self.raw.len() - aad_end);
        body.extend_from_slice(&self.raw[aad_end..]).map_err(|_| Error::Corrupt)?;
        XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&data_key))
            .decrypt_in_place(&nonce, &self.raw[..aad_end], &mut body)
            .map_err(|_| Error::Corrupt)?;
        let collection = decode_body(&body, &self.label, self.created, self.modified).ok_or(Error::Corrupt)?;
        // The index is authenticated with the body, so it can only differ through a bug; still
        // never trust a search index that disagrees with the contents.
        let keys = self.keys.clone();
        let matches = collection.items.len() == self.index.len()
            && collection.items.iter().zip(&self.index).all(|(i, (id, h))| {
                i.id == *id && h.len() == i.attributes.len() && i.attributes.iter().zip(h).all(|((k, v), h)| keys.attr_hash(k, v) == *h)
            });
        if !matches {
            return Err(Error::Corrupt);
        }
        Ok(Keyring { keys, data_key, collection })
    }
}

fn len32(n: usize) -> Result<u32, Error> {
    u32::try_from(n).map_err(|_| Error::Format("too large"))
}

/// Where encoded bytes go: the plain header, or the secret body (sized exactly in advance).
trait Sink {
    fn put(&mut self, b: &[u8]) -> Result<(), Error>;
}

impl Sink for Vec<u8> {
    fn put(&mut self, b: &[u8]) -> Result<(), Error> {
        self.extend_from_slice(b);
        Ok(())
    }
}

impl Sink for SecureVec {
    fn put(&mut self, b: &[u8]) -> Result<(), Error> {
        self.extend_from_slice(b).map_err(|_| Error::Format("body size miscounted"))
    }
}

fn put_str(w: &mut impl Sink, s: &str) -> Result<(), Error> {
    put_bytes(w, s.as_bytes())
}

fn put_bytes(w: &mut impl Sink, b: &[u8]) -> Result<(), Error> {
    w.put(&len32(b.len())?.to_le_bytes())?;
    w.put(b)
}

fn body_size(c: &Collection) -> usize {
    let items: usize = c
        .items
        .iter()
        .map(|i| {
            8 * 3 + 4 + i.label.len() + 4 + i.content_type.len() + 4 + i.attributes.iter().map(|(k, v)| 8 + k.len() + v.len()).sum::<usize>() + 4 + i.secret.len()
        })
        .sum();
    let meta: usize = c.meta.iter().map(|(k, v)| 8 + k.len() + v.len()).sum();
    8 + 4 + items + 4 + meta
}

/// The body's plaintext, in a buffer with room for the tag (no reallocation, so no stray copy).
fn encode_body(c: &Collection) -> Result<Secret, Error> {
    let mut w = SecureVec::with_capacity(body_size(c) + TAG);
    w.put(&c.next_id.to_le_bytes())?;
    w.put(&len32(c.items.len())?.to_le_bytes())?;
    for i in &c.items {
        w.put(&i.id.to_le_bytes())?;
        w.put(&i.created.to_le_bytes())?;
        w.put(&i.modified.to_le_bytes())?;
        put_str(&mut w, &i.label)?;
        put_str(&mut w, &i.content_type)?;
        w.put(&len32(i.attributes.len())?.to_le_bytes())?;
        for (k, v) in &i.attributes {
            put_str(&mut w, k)?;
            put_str(&mut w, v)?;
        }
        put_bytes(&mut w, &i.secret)?;
    }
    w.put(&len32(c.meta.len())?.to_le_bytes())?;
    for (k, v) in &c.meta {
        put_str(&mut w, k)?;
        put_bytes(&mut w, v)?;
    }
    debug_assert_eq!(w.len(), body_size(c));
    Ok(w)
}

fn decode_body(b: &[u8], label: &str, created: u64, modified: u64) -> Option<Collection> {
    let mut r = Reader { b, at: 0 };
    let next_id = r.u64().ok()?;
    let count = r.count(8 * 3 + 4 * 4).ok()?;
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        let id = r.u64().ok()?;
        let created = r.u64().ok()?;
        let modified = r.u64().ok()?;
        let label = r.string().ok()?;
        let content_type = r.string().ok()?;
        let n = r.count(8).ok()?;
        let mut attributes = BTreeMap::new();
        for _ in 0..n {
            let k = r.string().ok()?;
            let v = r.string().ok()?;
            attributes.insert(k, v);
        }
        if attributes.len() != n || id == 0 || id >= next_id {
            return None;
        }
        let secret = r.secret().ok()?;
        items.push(Item { id, label, created, modified, attributes, content_type, secret });
    }
    let n = r.count(8).ok()?;
    let mut meta = BTreeMap::new();
    for _ in 0..n {
        let k = r.string().ok()?;
        meta.insert(k, r.secret().ok()?);
    }
    if r.left() != 0 || meta.len() != n {
        return None;
    }
    Some(Collection { label: label.to_string(), created, modified, items, meta, next_id })
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn left(&self) -> usize {
        self.b.len() - self.at
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.left() {
            return Err(Error::Format("cut short"));
        }
        let s = &self.b[self.at..self.at + n];
        self.at += n;
        Ok(s)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        Ok(self.take(N)?.try_into().expect("length checked"))
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// A count of entries at least `min` bytes each (so a bad count cannot reserve gigabytes).
    fn count(&mut self, min: usize) -> Result<usize, Error> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min) > self.left() {
            return Err(Error::Format("cut short"));
        }
        Ok(n)
    }

    fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    fn string(&mut self) -> Result<String, Error> {
        std::str::from_utf8(self.bytes()?).map(str::to_string).map_err(|_| Error::Format("text is not UTF-8"))
    }

    fn secret(&mut self) -> Result<Secret, Error> {
        Ok(SecureVec::from_slice(self.bytes()?))
    }
}

pub fn backup_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".bak");
    PathBuf::from(s)
}

fn sibling(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(ext);
    PathBuf::from(s)
}

/// Write `bytes` to `path` (owner-only), keeping the previous file as `<path>.bak`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = sibling(path, ".tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if path.exists() {
        // A hard link, then a rename: `.bak` is always a whole file.
        let bak_tmp = sibling(path, ".bak.tmp");
        let _ = std::fs::remove_file(&bak_tmp);
        std::fs::hard_link(path, &bak_tmp)?;
        std::fs::rename(&bak_tmp, backup_path(path))?;
    }
    std::fs::rename(&tmp, path)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// After a password change has been saved to `path`: no `.bak` under the old password is left.
/// It becomes a copy of the new file, else it is removed. Never an error, because the new file
/// is already in place: a caller that rolled back here would keep the old keys in memory while
/// the file has the new ones.
pub fn retire_backup(path: &Path) {
    if let Err(e) = replace_backup(path) {
        let bak = backup_path(path);
        match std::fs::remove_file(&bak) {
            Ok(()) => eprintln!("[prism-secret] {}: backup not renewed ({e}); the old one is removed", path.display()),
            Err(r) if r.kind() == std::io::ErrorKind::NotFound => {}
            Err(r) => eprintln!("[prism-secret] {}: the backup under the old password stays: {e}; {r}", path.display()),
        }
    }
}

/// Make `<path>.bak` a copy of `path` (after a password change: no copy under the old one).
pub fn replace_backup(path: &Path) -> Result<(), Error> {
    let bak_tmp = sibling(path, ".bak.tmp");
    let _ = std::fs::remove_file(&bak_tmp);
    std::fs::hard_link(path, &bak_tmp)?;
    std::fs::rename(&bak_tmp, backup_path(path))?;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// Seconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Wipe a password the caller is done with.
pub fn wipe(s: &mut String) {
    s.zeroize();
}

/// Re-wrap every `<name>.pkr` in `dir` that opens with `old` under `new` (keeping its cost
/// settings). For when no prism-secretd runs. Returns how many changed.
pub fn change_password_in_files(dir: &Path, old: &[u8], new: &[u8]) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("pkr") {
            continue;
        }
        let Ok(mut k) = LockedKeyring::read(&p).and_then(|l| l.unlock(old)) else { continue };
        let params = k.params();
        if k.change_password(new, params).is_ok() && k.save_replacing_backup(&p).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivation_matches_the_plain_argon2id() {
        // Files written before the working memory moved to `Scratch` must still open.
        let p = Params { memory_kib: 256, passes: 2, lanes: 2 };
        let salt = [7u8; 32];
        let mut plain = [0u8; 32];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2::Params::new(256, 2, 2, Some(32)).unwrap())
            .hash_password_into(b"pw", &salt, &mut plain)
            .unwrap();
        assert_eq!(*p.derive(b"pw", &salt).unwrap(), plain);
    }

    #[test]
    fn a_password_change_makes_new_keys() {
        let fast = Params { memory_kib: 64, passes: 1, lanes: 1 };
        let mut k = Keyring::create("x", b"old", fast, 1).unwrap();
        let (data, hash, file) = (k.data_key.clone(), k.keys.hash_key, k.keys.file_id);
        k.change_password(b"new", fast).unwrap();
        assert!(k.data_key != data, "the data key is new");
        assert_ne!(k.keys.hash_key, hash, "the hash key is new");
        assert_eq!(k.keys.file_id, file, "the same keyring");
    }
}
