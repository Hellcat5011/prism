//! org.prism.SecretPrompter: Prism's keyring (prism-secretd) asks the user through Prism's
//! prompt cards.
//!
//! `AskPassword(a{ss} props, ay public) -> (b dismissed, ay public, ay iv, ay secret)`: the
//! password goes back encrypted with a key agreed for this question (prism_secret::dh, RFC 3526
//! group 5). With an "id", the card stays open after the answer while the keyring checks it:
//! the same id asked again shows its "warning" on that card (a wrong password), `Done(id)`
//! closes it. `Confirm(a{ss} props) -> b`. `Choose(a{ss} props, as choices) -> i` (-1: closed).
//!
//! Only the current owner of org.freedesktop.secrets is answered, so no other program can
//! collect the user's password through these cards.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use prism_secret::dh::{Dh, Group};

use crate::prompt::{self, Canceller, Choice, Field, Request, Session, Verdict};

const NAME: &str = "org.prism.SecretPrompter";
const PATH: &str = "/org/prism/SecretPrompter";
/// A card kept open for a verdict closes by itself after this long.
const VERDICT_WAIT: Duration = Duration::from_secs(30);

/// Cards waiting for the keyring's verdict, by "<caller>/<id>", with a generation number.
static OPEN: Mutex<Option<HashMap<String, (u64, Session)>>> = Mutex::new(None);
/// Cards with an id still waiting for their answer: `Done` closes them (the keyring opened
/// another way meanwhile, e.g. from the lock screen).
static WAITING: Mutex<Option<HashMap<String, Canceller>>> = Mutex::new(None);
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CONN: OnceLock<zbus::blocking::Connection> = OnceLock::new();

fn take(key: &str) -> Option<Session> {
    OPEN.lock().unwrap().as_mut()?.remove(key).map(|(_, s)| s)
}

/// Keep `session` open for the keyring's verdict; it closes itself after VERDICT_WAIT.
fn park(key: String, session: Session) {
    let generation = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    OPEN.lock().unwrap().get_or_insert_with(HashMap::new).insert(key.clone(), (generation, session));
    std::thread::spawn(move || {
        std::thread::sleep(VERDICT_WAIT);
        let mut open = OPEN.lock().unwrap();
        let Some(map) = open.as_mut() else { return };
        if map.get(&key).is_some_and(|(g, _)| *g == generation) {
            if let Some((_, s)) = map.remove(&key) {
                s.verdict(Verdict::Done);
            }
        }
    });
}

/// Whether `caller` is the keyring itself.
fn is_keyring(caller: &str) -> bool {
    let Some(conn) = CONN.get() else { return false };
    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetNameOwner", &("org.freedesktop.secrets",))
        .ok()
        .and_then(|r| r.body().deserialize::<String>().ok())
        .is_some_and(|owner| owner == caller)
}

fn text(props: &HashMap<String, String>, k: &str) -> String {
    props.get(k).cloned().unwrap_or_default()
}

const DISMISSED: (bool, Vec<u8>, Vec<u8>, Vec<u8>) = (true, Vec::new(), Vec::new(), Vec::new());

fn ask_password(caller: String, props: HashMap<String, String>, public: Vec<u8>) -> (bool, Vec<u8>, Vec<u8>, Vec<u8>) {
    if !is_keyring(&caller) {
        eprintln!("[prism-ui/secret] password request from {caller}, which is not the keyring: refused");
        return DISMISSED;
    }
    let dh = Dh::new(Group::Modp1536);
    let Some(key) = dh.derive(&public) else { return DISMISSED };
    let new = text(&props, "new") == "true";
    let warning = text(&props, "warning");
    let id = text(&props, "id");
    let slot = format!("{caller}/{id}");
    let session = match (!id.is_empty()).then(|| take(&slot)).flatten() {
        Some(s) => {
            s.verdict(Verdict::Retry(warning));
            s
        }
        None => {
            let mut fields = vec![Field { label: if new { "New password".into() } else { "Password".into() }, secret: true, value: String::new() }];
            if new {
                fields.push(Field { label: "Confirm password".into(), secret: true, value: String::new() });
            }
            let mut ok = text(&props, "continue");
            if ok.is_empty() {
                ok = "Unlock".into();
            }
            let title = Some(text(&props, "title")).filter(|t| !t.is_empty()).unwrap_or_else(|| "Keyring".into());
            let req = Request { title, message: text(&props, "message"), detail: text(&props, "description"), icon: "key", fields, ok_label: ok, choices: Vec::new() };
            let Some(s) = prompt::ask(req) else { return DISMISSED };
            if !warning.is_empty() {
                s.verdict(Verdict::Retry(warning));
            }
            s
        }
    };
    if !id.is_empty() {
        WAITING.lock().unwrap().get_or_insert_with(HashMap::new).insert(slot.clone(), session.canceller());
    }
    let answer = (|| loop {
        let Ok(Some(vals)) = session.answers.recv() else { return None };
        if new && vals.first() != vals.get(1) {
            let mut vals = vals;
            prism_common::secret::wipe_all(&mut vals);
            session.verdict(Verdict::Retry("The passwords do not match.".into()));
            continue;
        }
        return Some(vals);
    })();
    if let Some(m) = WAITING.lock().unwrap().as_mut() {
        m.remove(&slot);
    }
    let Some(mut vals) = answer else { return DISMISSED };
    let (iv, ct) = key.encrypt(vals.first().map(String::as_bytes).unwrap_or_default());
    prism_common::secret::wipe_all(&mut vals);
    if id.is_empty() {
        session.verdict(Verdict::Done);
    } else {
        park(slot, session);
    }
    (false, dh.public(), iv.to_vec(), ct)
}

fn confirm(caller: String, props: HashMap<String, String>) -> bool {
    if !is_keyring(&caller) {
        return false;
    }
    let mut ok = text(&props, "continue");
    if ok.is_empty() {
        ok = "Continue".into();
    }
    let title = Some(text(&props, "title")).filter(|t| !t.is_empty()).unwrap_or_else(|| "Keyring".into());
    let req = Request { title, message: text(&props, "message"), detail: text(&props, "description"), icon: "key", fields: Vec::new(), ok_label: ok, choices: Vec::new() };
    let Some(s) = prompt::ask(req) else { return false };
    let yes = matches!(s.answers.recv(), Ok(Some(_)));
    s.verdict(Verdict::Done);
    yes
}

/// One of `choices` (Allow / Deny for an app's access): its index, -1 when closed.
fn choose(caller: String, props: HashMap<String, String>, choices: Vec<String>) -> i32 {
    if !is_keyring(&caller) || choices.is_empty() {
        return -1;
    }
    let title = Some(text(&props, "title")).filter(|t| !t.is_empty()).unwrap_or_else(|| "Keyring".into());
    let icon = |c: &str| if c == "Deny" { "close" } else { "check" };
    let req = Request {
        title,
        message: text(&props, "message"),
        detail: text(&props, "description"),
        icon: "key",
        fields: Vec::new(),
        ok_label: "Choose".into(),
        choices: choices.iter().map(|c| Choice { title: c.clone(), detail: String::new(), icon: icon(c) }).collect(),
    };
    let Some(s) = prompt::ask(req) else { return -1 };
    let picked = match s.answers.recv() {
        Ok(Some(v)) => v.first().and_then(|i| i.parse::<i32>().ok()).filter(|i| (*i as usize) < choices.len()).unwrap_or(-1),
        _ => -1,
    };
    s.verdict(Verdict::Done);
    picked
}

struct Prompter;

fn sender(hdr: &zbus::message::Header<'_>) -> String {
    hdr.sender().map(|s| s.to_string()).unwrap_or_default()
}

#[zbus::interface(name = "org.prism.SecretPrompter")]
impl Prompter {
    async fn ask_password(&self, props: HashMap<String, String>, public: Vec<u8>, #[zbus(header)] hdr: zbus::message::Header<'_>) -> (bool, Vec<u8>, Vec<u8>, Vec<u8>) {
        let caller = sender(&hdr);
        blocking::unblock(move || ask_password(caller, props, public)).await
    }

    async fn confirm(&self, props: HashMap<String, String>, #[zbus(header)] hdr: zbus::message::Header<'_>) -> bool {
        let caller = sender(&hdr);
        blocking::unblock(move || confirm(caller, props)).await
    }

    async fn choose(&self, props: HashMap<String, String>, choices: Vec<String>, #[zbus(header)] hdr: zbus::message::Header<'_>) -> i32 {
        let caller = sender(&hdr);
        blocking::unblock(move || choose(caller, props, choices)).await
    }

    /// The keyring accepted the answer to `id`, or no longer needs it: close its card.
    async fn done(&self, id: String, #[zbus(header)] hdr: zbus::message::Header<'_>) {
        let slot = format!("{}/{id}", sender(&hdr));
        if let Some(s) = take(&slot) {
            s.verdict(Verdict::Done);
        } else if let Some(c) = WAITING.lock().unwrap().as_mut().and_then(|m| m.remove(&slot)) {
            c.cancel();
        }
    }
}

/// Serve the prompter (retrying while the bus or the name is not available).
pub fn start() {
    std::thread::Builder::new()
        .name("prism-secret-prompter".into())
        .spawn(|| {
            let mut logged = false;
            loop {
                let conn = zbus::blocking::connection::Builder::session()
                    .and_then(|b| b.serve_at(PATH, Prompter))
                    .and_then(|b| b.build())
                    .and_then(|c| {
                        c.request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::ReplaceExisting | zbus::fdo::RequestNameFlags::DoNotQueue)
                            .and_then(|r| if r == zbus::fdo::RequestNameReply::PrimaryOwner || r == zbus::fdo::RequestNameReply::AlreadyOwner { Ok(c) } else { Err(zbus::Error::NameTaken) })
                    });
                match conn {
                    Ok(c) => {
                        let _ = CONN.set(c);
                        return;
                    }
                    Err(e) => {
                        if !logged {
                            eprintln!("[prism-ui/secret] cannot own {NAME} ({e}); retrying");
                            logged = true;
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(10));
            }
        })
        .ok();
}
