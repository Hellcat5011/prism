//! Asking the user, through Prism's prompter (prism-ui owns org.prism.SecretPrompter).
//!
//! `AskPassword(a{ss} properties, ay public) -> (b dismissed, ay public, ay iv, ay secret)`:
//! the password comes back encrypted with a key agreed for this one question (RFC 3526 group 5,
//! HKDF-SHA256, AES-128-CBC), so it never crosses the bus in the clear.
//! `Confirm(a{ss} properties) -> b`. `Choose(a{ss} properties, as choices) -> i` (-1: closed).
//! `Done(s id)`.
//!
//! Properties: title, message, description, warning (shown in red), continue (the button's
//! label), new ("true": a new password, typed twice), id (the card stays open after the
//! answer: asking the same id again shows the warning on it, `done` closes it).

use std::collections::HashMap;

use crate::dh::{Dh, Group};
use crate::secmem::SecureVec;

pub const DEST: &str = "org.prism.SecretPrompter";
pub const PATH: &str = "/org/prism/SecretPrompter";
pub const IFACE: &str = "org.prism.SecretPrompter";

pub enum Answer {
    Secret(SecureVec),
    Dismissed,
}

fn props_map<'a>(props: &'a [(&'a str, String)], new: bool) -> HashMap<&'a str, &'a str> {
    let mut m: HashMap<&str, &str> = props.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (*k, v.as_str())).collect();
    if new {
        m.insert("new", "true");
    }
    m
}

pub fn password(conn: &zbus::blocking::Connection, props: &[(&str, String)], new: bool) -> Answer {
    let dh = Dh::new(Group::Modp1536);
    let reply = conn.call_method(Some(DEST), PATH, Some(IFACE), "AskPassword", &(props_map(props, new), dh.public()));
    let msg = match reply {
        Ok(m) => m,
        Err(e) => {
            eprintln!("[prism-secretd] cannot ask for a password: {e}");
            return Answer::Dismissed;
        }
    };
    let Ok((dismissed, public, iv, ct)) = msg.body().deserialize::<(bool, Vec<u8>, Vec<u8>, Vec<u8>)>() else {
        eprintln!("[prism-secretd] the prompter answered in an unexpected form");
        return Answer::Dismissed;
    };
    if dismissed {
        return Answer::Dismissed;
    }
    match dh.derive(&public).and_then(|k| k.decrypt(&iv, &ct)) {
        Some(pw) => Answer::Secret(pw),
        None => {
            eprintln!("[prism-secretd] the prompter's answer could not be decrypted");
            Answer::Dismissed
        }
    }
}

/// The answer to question `id` was right: close its card.
pub fn done(conn: &zbus::blocking::Connection, id: &str) {
    let _ = conn.call_method(Some(DEST), PATH, Some(IFACE), "Done", &(id,));
}

/// Pick one of `choices`: its index, or None when the card was closed.
pub fn choose(conn: &zbus::blocking::Connection, props: &[(&str, String)], choices: &[&str]) -> Option<usize> {
    match conn.call_method(Some(DEST), PATH, Some(IFACE), "Choose", &(props_map(props, false), choices)) {
        Ok(m) => m.body().deserialize::<i32>().ok().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < choices.len()),
        Err(e) => {
            eprintln!("[prism-secretd] cannot ask: {e}");
            None
        }
    }
}

pub fn confirm(conn: &zbus::blocking::Connection, props: &[(&str, String)]) -> bool {
    match conn.call_method(Some(DEST), PATH, Some(IFACE), "Confirm", &(props_map(props, false),)) {
        Ok(m) => m.body().deserialize::<bool>().unwrap_or(false),
        Err(e) => {
            eprintln!("[prism-secretd] cannot ask: {e}");
            false
        }
    }
}
