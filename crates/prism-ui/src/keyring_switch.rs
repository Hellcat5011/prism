//! Settings > System > Use Prism's Keyring: the questions around `prism_secret::setup`.
//! Runs on a worker thread; asks through prompt cards; returns the message for Settings.

use prism_secret::secmem::SecureVec;
use prism_secret::setup::{self, Env, Provider};

use crate::prompt::{self, Choice, Field, Request, Verdict};

fn name(p: &Provider) -> String {
    match p {
        Provider::Nothing => "nothing".into(),
        other => other.describe(),
    }
}

/// Whether `pw` is the login password: Some(true/false), None when it cannot be checked.
fn login_password(pw: &str) -> Option<bool> {
    let lock = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("prism-lock"))).filter(|p| p.exists());
    let on_path = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("prism-lock").exists()));
    if lock.is_none() && !on_path {
        return None;
    }
    Some(crate::settings_calendars::check_password(pw))
}

pub fn on() -> Result<String, String> {
    let env = Env::real()?;
    let (provider, snap) = setup::preview(&env)?;
    if provider == Provider::Prism {
        return Err("Prism's keyring already provides the service.".into());
    }
    let snap = snap.unwrap_or_default();
    let message = match &provider {
        Provider::Nothing => "Prism starts an empty keyring for your passwords.".to_string(),
        p => format!("Copies your {} password{} from {} and turns it off.", snap.items(), if snap.items() == 1 { "" } else { "s" }, name(p)),
    };
    let greeter = !Env::testing() && prism_common::keyring::greeter_unlocks();
    let detail = if greeter {
        "Use your login password (then an admin prompt).".to_string()
    } else {
        "Use your login password.".to_string()
    };
    let Some(session) = prompt::ask(Request {
        title: "Use Prism's keyring".into(),
        message,
        detail,
        icon: "key",
        fields: vec![
            Field { label: "Login password".into(), secret: true, value: String::new() },
            Field { label: "Confirm password".into(), secret: true, value: String::new() },
        ],
        ok_label: "Switch".into(),
        choices: Vec::new(),
    }) else {
        return Err("Use Prism's Keyring: the question could not be shown.".into());
    };
    let password = loop {
        let Ok(Some(mut vals)) = session.answers.recv() else {
            return Err("Prism's keyring was not turned on.".into());
        };
        if vals.first() != vals.get(1) {
            prism_common::secret::wipe_all(&mut vals);
            session.verdict(Verdict::Retry("The passwords do not match.".into()));
            continue;
        }
        let pw = vals.first().cloned().unwrap_or_default();
        if pw.is_empty() {
            prism_common::secret::wipe_all(&mut vals);
            session.verdict(Verdict::Retry("Type a password.".into()));
            continue;
        }
        if login_password(&pw) == Some(false) {
            prism_common::secret::wipe_all(&mut vals);
            session.verdict(Verdict::Retry("That is not your login password.".into()));
            continue;
        }
        let kept = SecureVec::from_slice(pw.as_bytes());
        prism_common::secret::wipe_all(&mut vals);
        session.verdict(Verdict::Done);
        break kept;
    };
    let report = setup::switch_on(&env, &snap, &password)?;
    // Prism's own pam_gnome_keyring lines would start gnome-keyring again at login: removed
    // (pkexec) once the switch worked, and put back when it is turned off.
    let mut notes = Vec::new();
    if greeter {
        match prism_common::keyring::set_greeter_unlocks(false) {
            Ok(()) => {
                let _ = std::fs::create_dir_all(env.greeter_note().parent().unwrap_or(std::path::Path::new("/")));
                let _ = std::fs::write(env.greeter_note(), b"");
                notes.push("The greeter no longer starts gnome-keyring at login.".to_string());
            }
            Err(e) => notes.push(format!("The greeter still starts gnome-keyring at login ({e}), which can take the keyring over again.")),
        }
    }
    let others: Vec<String> = report.pam_files.iter().map(|p| p.display().to_string()).collect();
    if !others.is_empty() {
        notes.push(format!(
            "These PAM files still start gnome-keyring at login, which can take the keyring over again: {}. Remove their pam_gnome_keyring lines (or uninstall gnome-keyring).",
            others.join(", ")
        ));
    }
    let mut msg = format!("Prism's keyring is on, with {} password{}.", report.items, if report.items == 1 { "" } else { "s" });
    for n in notes {
        msg.push(' ');
        msg.push_str(&n);
    }
    Ok(msg)
}

pub fn off() -> Result<String, String> {
    let env = Env::real()?;
    let Some(session) = prompt::ask(Request {
        title: "Turn off Prism's keyring".into(),
        message: "gnome-keyring comes back with the passwords it had before.".into(),
        detail: "Copy Prism's passwords into it?".into(),
        icon: "key",
        fields: Vec::new(),
        ok_label: "Turn Off".into(),
        choices: vec![
            Choice { title: "Copy my passwords back".into(), detail: "Also those added since".into(), icon: "key" },
            Choice { title: "Turn off without copying".into(), detail: "Prism's keyring files stay".into(), icon: "close" },
        ],
    }) else {
        return Err("Use Prism's Keyring: the question could not be shown.".into());
    };
    let Ok(Some(vals)) = session.answers.recv() else {
        return Err("Prism's keyring stays on.".into());
    };
    session.verdict(Verdict::Done);
    let copy = vals.first().map(String::as_str) == Some("0");
    let snap = if copy { Some(setup::snapshot_for_off(&env)?) } else { None };
    let report = setup::switch_off(&env, snap.as_ref())?;
    let mut msg = String::from("Prism's keyring is off.");
    if env.greeter_note().exists() {
        match prism_common::keyring::set_greeter_unlocks(true) {
            Ok(()) => {
                let _ = std::fs::remove_file(env.greeter_note());
                msg.push_str(" The greeter unlocks gnome-keyring at login again.");
            }
            Err(e) => msg.push_str(&format!(" The greeter's keyring lines were not put back ({e}): Settings > Greeter > Unlock Keyring at Login.")),
        }
    }
    if copy {
        msg.push_str(&format!(" {} password{} copied back.", report.items, if report.items == 1 { "" } else { "s" }));
    }
    for n in report.notes {
        msg.push(' ');
        msg.push_str(&n);
    }
    Ok(msg)
}

/// Settings > System > Apps With Keyring Access: the remembered answers of the default
/// keyring; picking one forgets it (that app is asked again next time).
pub fn access() {
    std::thread::spawn(|| {
        let msg = match access_flow() {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(e) => e,
        };
        if let Some(s) = prompt::ask(Request { title: "Keyring access".into(), message: msg, detail: String::new(), icon: "key", fields: Vec::new(), ok_label: "OK".into(), choices: Vec::new() }) {
            let _ = s.answers.recv();
            s.verdict(Verdict::Done);
        }
    });
}

fn access_flow() -> Result<Option<String>, String> {
    use zbus::zvariant::OwnedObjectPath;
    let conn = zbus::blocking::Connection::session().map_err(|e| e.to_string())?;
    if setup::provider(&conn) != Provider::Prism {
        return Err("Prism's keyring is not running.".into());
    }
    let default: OwnedObjectPath = conn
        .call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", Some("org.freedesktop.Secret.Service"), "ReadAlias", &("default",))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    if default.as_str() == "/" {
        return Ok(Some("There is no keyring yet.".into()));
    }
    if !setup::unlock(&conn, &default, std::time::Duration::from_secs(300))? {
        return Ok(None);
    }
    let list: Vec<(String, String, bool)> = conn
        .call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", Some("org.prism.Secret"), "ListAccess", &(default.clone(),))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    if list.is_empty() {
        return Ok(Some("No app has asked for passwords it did not save itself.".into()));
    }
    let Some(session) = prompt::ask(Request {
        title: "Apps with keyring access".into(),
        message: "Pick an app to forget its answer; it is asked again.".into(),
        detail: String::new(),
        icon: "key",
        fields: Vec::new(),
        ok_label: "Forget".into(),
        choices: list
            .iter()
            .map(|(id, name, allowed)| Choice { title: format!("{name} \u{2014} {}", if *allowed { "allowed" } else { "denied" }), detail: id.clone(), icon: if *allowed { "check" } else { "close" } })
            .collect(),
    }) else {
        return Err("The list could not be shown.".into());
    };
    let picked = match session.answers.recv() {
        Ok(Some(v)) => v.first().and_then(|i| i.parse::<usize>().ok()),
        _ => None,
    };
    session.verdict(Verdict::Done);
    let Some((id, name, _)) = picked.and_then(|i| list.get(i)) else { return Ok(None) };
    let forgot: bool = conn
        .call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", Some("org.prism.Secret"), "ForgetAccess", &(default, id.as_str()))
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;
    Ok(Some(if forgot { format!("{name} is asked again the next time it wants a password.") } else { format!("{name} had no answer kept.") }))
}
