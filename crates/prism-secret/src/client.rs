//! Prism's lock screen and Prism's keyring (prism-lock calls these through prism_common):
//! every collection is locked when the screen locks and unlocked with the password that
//! unlocked the screen. Only when prism-secretd provides the keyring; other keyrings are left
//! as they are.

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::dh::{Dh, Group};
use crate::setup::{self, Provider};

const SVC: &str = "org.freedesktop.secrets";
const SP: &str = "/org/freedesktop/secrets";
const SI: &str = "org.freedesktop.Secret.Service";

/// prism-secretd provides org.freedesktop.secrets.
pub fn is_prism(conn: &Connection) -> bool {
    setup::provider(conn) == Provider::Prism
}

fn collections(conn: &Connection) -> Result<Vec<OwnedObjectPath>, String> {
    let v: OwnedValue = conn
        .call_method(Some(SVC), SP, Some("org.freedesktop.DBus.Properties"), "Get", &(SI, "Collections"))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    let all: Vec<OwnedObjectPath> = Vec::try_from(v).map_err(|_| "Collections has an unexpected type".to_string())?;
    Ok(all.into_iter().filter(|c| !c.as_str().ends_with("/session")).collect())
}

/// Lock every collection of Prism's keyring. Returns how many are locked.
pub fn lock_all(conn: &Connection) -> Result<usize, String> {
    if !is_prism(conn) {
        return Err("Prism's keyring is not running".into());
    }
    let all = collections(conn)?;
    let (locked, _): (Vec<OwnedObjectPath>, OwnedObjectPath) =
        conn.call_method(Some(SVC), SP, Some(SI), "Lock", &(all,)).and_then(|m| m.body().deserialize()).map_err(|e| e.to_string())?;
    Ok(locked.len())
}

/// Unlock every locked collection of Prism's keyring with `password` (sent encrypted through a
/// DH session). True when none is left locked.
pub fn unlock_all_with_password(conn: &Connection, password: &[u8]) -> Result<bool, String> {
    if !is_prism(conn) {
        return Err("Prism's keyring is not running".into());
    }
    let dh = Dh::new(Group::Ietf1024);
    let (out, session): (OwnedValue, OwnedObjectPath) = conn
        .call_method(Some(SVC), SP, Some(SI), "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(dh.public())))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    let peer: Vec<u8> = Vec::try_from(out).map_err(|_| "the key exchange answer has an unexpected type".to_string())?;
    let key = dh.derive(&peer).ok_or("the keyring's public key is not usable")?;
    let mut all_open = true;
    for c in collections(conn)? {
        let (iv, ct) = key.encrypt(password);
        let ok: bool = conn
            .call_method(Some(SVC), SP, Some("org.prism.Secret"), "UnlockWithPassword", &(c, (session.clone(), iv.to_vec(), ct, "text/plain")))
            .and_then(|m| m.body().deserialize())
            .map_err(|e| e.to_string())?;
        all_open &= ok;
    }
    let _ = conn.call_method(Some(SVC), session.as_str(), Some("org.freedesktop.Secret.Session"), "Close", &());
    Ok(all_open)
}

/// Re-wrap every collection that opens with `old` under `new` (the login password changed).
/// Returns how many changed.
pub fn change_password(conn: &Connection, old: &[u8], new: &[u8]) -> Result<u32, String> {
    if !is_prism(conn) {
        return Err("Prism's keyring is not running".into());
    }
    let dh = Dh::new(Group::Ietf1024);
    let (out, session): (OwnedValue, OwnedObjectPath) = conn
        .call_method(Some(SVC), SP, Some(SI), "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(dh.public())))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    let peer: Vec<u8> = Vec::try_from(out).map_err(|_| "the key exchange answer has an unexpected type".to_string())?;
    let key = dh.derive(&peer).ok_or("the keyring's public key is not usable")?;
    let (iv1, ct1) = key.encrypt(old);
    let (iv2, ct2) = key.encrypt(new);
    let n: u32 = conn
        .call_method(Some(SVC), SP, Some("org.prism.Secret"), "ChangePassword", &((session.clone(), iv1.to_vec(), ct1, "text/plain"), (session.clone(), iv2.to_vec(), ct2, "text/plain")))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    let _ = conn.call_method(Some(SVC), session.as_str(), Some("org.freedesktop.Secret.Session"), "Close", &());
    Ok(n)
}
