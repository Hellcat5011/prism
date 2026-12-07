//! prism-secretd on a private bus: its own dbus-daemon (no service activation, so nothing else
//! can start), its own HOME, a scripted prompter in place of prism-ui, and the real libsecret
//! client `secret-tool`. Never touches the login session's bus or keyring.

mod common;

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use prism_secret::dh::{Dh, Group};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

// ── Tests ───────────────────────────────────────────────────────────────

#[test]
fn secret_tool_first_store_creates_login() {
    let sb = with_login("first");
    let asked = sb.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].get("new").map(String::as_str), Some("true"), "a new keyring asks for a new password");
    assert!(sb.data().join("login.pkr").exists());
    assert_eq!(std::fs::read_to_string(sb.data().join("aliases")).unwrap(), "default login\n");
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok);
    assert_eq!(out, "s3cret");
    // The secret is not readable in the file.
    let raw = std::fs::read(sb.data().join("login.pkr")).unwrap();
    assert!(!raw.windows(6).any(|w| w == b"s3cret"));
    assert!(!raw.windows(9).any(|w| w == b"Test item"));
}

#[test]
fn secret_tool_search_replace_clear() {
    let sb = with_login("tool");
    let (ok, _) = sb.tool(&["store", "--label=Second", "service", "test", "user", "you"], Some("two"));
    assert!(ok);
    // Same attributes replace the item.
    let (ok, _) = sb.tool(&["store", "--label=Test item", "service", "test", "user", "me"], Some("changed"));
    assert!(ok);
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "changed");
    let (ok, out) = sb.tool(&["search", "--all", "service", "test"], None);
    assert!(ok);
    assert_eq!(out.matches("label = ").count(), 2, "{out}");
    assert!(out.contains("secret = changed") && out.contains("secret = two"), "secret-tool reads each item's secret: {out}");
    let (ok, _) = sb.tool(&["clear", "service", "test", "user", "me"], None);
    assert!(ok);
    let (ok, _) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(!ok, "cleared item still found");
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "you"], None);
    assert_eq!(out, "two");
}

#[test]
fn locked_lookup_asks_and_retries_wrong_password() {
    let sb = with_login("unlock");
    let conn = sb.conn();
    let (locked, _): (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&conn, SP, SI, "Lock", &(vec![OwnedObjectPath::try_from("/org/freedesktop/secrets/aliases/default").unwrap()],)).unwrap();
    assert_eq!(locked.len(), 1);
    assert!(prop::<bool>(&conn, "/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Locked"));
    sb.passwords(&[Some("wrong"), Some("pw")]);
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok, "lookup after unlock: {}", sb.log());
    assert_eq!(out, "s3cret");
    let asked = sb.asked();
    assert_eq!(asked.len(), 3);
    assert!(!asked[1].contains_key("warning"));
    assert_eq!(asked[2].get("warning").map(String::as_str), Some("The password was incorrect"));
    // The retry is asked on the same card (same id), which is closed once it opens.
    assert_eq!(asked[1].get("id"), asked[2].get("id"));
    assert!(asked[1].get("id").is_some_and(|i| sb.prompter.lock().unwrap().done.contains(i)));
}

#[test]
fn dismissed_unlock_fails_cleanly() {
    let sb = with_login("dismiss");
    let conn = sb.conn();
    let _: (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&conn, SP, SI, "Lock", &(vec![OwnedObjectPath::try_from("/org/freedesktop/secrets/collection/login").unwrap()],)).unwrap();
    sb.passwords(&[None]);
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(!ok && out.is_empty());
    assert!(prop::<bool>(&conn, "/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Locked"));
}

#[test]
fn no_prompter_means_dismissed_not_a_hang() {
    let mut sb = Sandbox::with_prompter("noprompter", false);
    sb.start();
    let (ok, _) = sb.tool(&["store", "--label=x", "a", "b"], Some("v"));
    assert!(!ok);
    assert!(sb.alive());
}

#[test]
fn restart_keeps_items_locked_and_searchable() {
    let mut sb = with_login("restart");
    sb.stop();
    sb.start();
    let conn = sb.conn();
    let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&conn, SP, SI, "SearchItems", &(attrs(&[("service", "test")]),)).unwrap();
    assert!(unlocked.is_empty());
    assert_eq!(locked.len(), 1, "the locked index answers searches");
    let (_, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&conn, SP, SI, "SearchItems", &(attrs(&[("service", "other")]),)).unwrap();
    assert!(locked.is_empty());
    // Locked items show no label or attributes.
    let item = "/org/freedesktop/secrets/collection/login/1";
    assert_eq!(prop::<String>(&conn, item, "org.freedesktop.Secret.Item", "Label"), "");
    assert!(prop::<bool>(&conn, item, "org.freedesktop.Secret.Item", "Locked"));
    sb.passwords(&[Some("pw")]);
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "s3cret");
    assert_eq!(prop::<String>(&conn, item, "org.freedesktop.Secret.Item", "Label"), "Test item");
}

#[test]
fn dh_and_plain_sessions() {
    let sb = with_login("sessions");
    let conn = sb.conn();
    // DH session: the secret comes back encrypted and decrypts to the stored value.
    let dh = Dh::new(Group::Ietf1024);
    let (out, session): (OwnedValue, OwnedObjectPath) = call(&conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(dh.public()))).unwrap();
    let key = dh.derive(&Vec::<u8>::try_from(out).unwrap()).unwrap();
    let item = "/org/freedesktop/secrets/collection/login/1";
    let (s,): (WireSecret,) = call(&conn, item, "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).unwrap();
    assert_ne!(s.2, b"s3cret");
    assert_eq!(&*key.decrypt(&s.1, &s.2).unwrap(), b"s3cret");
    // SetSecret through the DH session.
    let (iv, ct) = key.encrypt(b"via dh");
    let _: () = call(&conn, item, "org.freedesktop.Secret.Item", "SetSecret", &((session.clone(), iv.to_vec(), ct, "text/plain"),)).unwrap();
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "via dh");
    // Unknown algorithm, bad public keys.
    assert!(call::<_, (OwnedValue, OwnedObjectPath)>(&conn, SP, SI, "OpenSession", &("rot13", Value::from(""))).is_err());
    assert!(call::<_, (OwnedValue, OwnedObjectPath)>(&conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(vec![1u8]))).is_err());
    assert!(call::<_, (OwnedValue, OwnedObjectPath)>(&conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from("text"))).is_err());
    // A secret that does not decrypt is refused, not stored.
    assert!(call::<_, ()>(&conn, item, "org.freedesktop.Secret.Item", "SetSecret", &((session, vec![0u8; 16], vec![1u8; 17], "text/plain"),)).is_err());
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "via dh");
}

#[test]
fn sessions_belong_to_their_caller() {
    let sb = with_login("owners");
    let a = sb.conn();
    let b = sb.conn();
    let session = plain_session(&a);
    let item = OwnedObjectPath::try_from("/org/freedesktop/secrets/collection/login/1").unwrap();
    let (s,): (WireSecret,) = call(&a, item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).unwrap();
    assert_eq!(s.2, b"s3cret");
    // Another client cannot use it.
    let e = call::<_, (WireSecret,)>(&b, item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).unwrap_err();
    assert!(e.to_string().contains("NoSession"), "{e}");
    let got: HashMap<OwnedObjectPath, WireSecret> = call(&b, SP, SI, "GetSecrets", &(vec![item.clone()], session.clone())).unwrap_or_default();
    assert!(got.is_empty());
    assert!(call::<_, ()>(&b, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).is_err());
    // The owner leaving the bus ends the session.
    drop(a);
    std::thread::sleep(Duration::from_millis(300));
    let c = sb.conn();
    assert!(call::<_, ()>(&c, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).is_err());
}

/// The client behaviour that crashes gnome-keyring: OpenSession, then gone before the reply.
#[test]
fn clients_leaving_mid_call_never_crash_it() {
    let mut sb = with_login("race");
    let mut kids = Vec::new();
    for _ in 0..8 {
        let addr = sb.addr.clone();
        kids.push(std::thread::spawn(move || {
            for i in 0..150 {
                let mut c = Command::new("busctl");
                c.arg(format!("--address={addr}")).args(["call"]);
                if i % 2 == 0 {
                    c.arg("--expect-reply=no");
                } else {
                    c.arg("--timeout=0.001");
                }
                c.args([SVC, SP, SI, "OpenSession", "sv", "plain", "s", ""]).stdout(Stdio::null()).stderr(Stdio::null());
                let _ = c.status();
                let mut c = Command::new("busctl");
                c.arg(format!("--address={addr}")).args(["call", "--expect-reply=no", SVC, SP, SI, "SearchItems", "a{ss}", "0"]).stdout(Stdio::null()).stderr(Stdio::null());
                let _ = c.status();
            }
        }));
    }
    for k in kids {
        k.join().unwrap();
    }
    assert!(sb.alive(), "prism-secretd died: {}", sb.log());
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok && out == "s3cret");
}

#[test]
fn another_keyring_is_left_alone() {
    let mut sb = Sandbox::new("taken");
    let other = zbus::blocking::connection::Builder::address(sb.addr.as_str()).unwrap().name(SVC).unwrap().build().unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_prism-secretd"));
    sb.env(&mut c);
    let st = c.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    assert_eq!(st.code(), Some(3), "must exit 3 when the name is taken");
    drop(other);
    // And a second prism-secretd does not replace the first.
    sb.start();
    let mut c = Command::new(env!("CARGO_BIN_EXE_prism-secretd"));
    sb.env(&mut c);
    assert_eq!(c.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().code(), Some(3));
    assert!(sb.alive());
}

#[test]
fn collections_aliases_and_properties() {
    let sb = with_login("colls");
    let conn = sb.conn();
    // A second collection through CreateCollection (asks a new password).
    sb.passwords(&[Some("work-pw")]);
    let props: HashMap<&str, Value> = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from("Work Stuff"))]);
    let (path, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&conn, SP, SI, "CreateCollection", &(props, "")).unwrap();
    assert_eq!(path.as_str(), "/");
    let (dismissed, result) = run_prompt(&conn, &prompt);
    assert!(!dismissed);
    let work = OwnedObjectPath::try_from(result).unwrap();
    assert_eq!(work.as_str(), "/org/freedesktop/secrets/collection/work_stuff");
    assert_eq!(prop::<String>(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Label"), "Work Stuff");
    let all: Vec<OwnedObjectPath> = prop(&conn, SP, SI, "Collections");
    assert_eq!(all.len(), 3, "login, session, work_stuff: {all:?}");
    // Alias it, read it back, through the alias path too.
    let _: () = call(&conn, SP, SI, "SetAlias", &("work", work.clone())).unwrap();
    let back: OwnedObjectPath = call(&conn, SP, SI, "ReadAlias", &("work",)).unwrap();
    assert_eq!(back, work);
    assert_eq!(prop::<String>(&conn, "/org/freedesktop/secrets/aliases/work", "org.freedesktop.Secret.Collection", "Label"), "Work Stuff");
    let none: OwnedObjectPath = call(&conn, SP, SI, "ReadAlias", &("nothing",)).unwrap();
    assert_eq!(none.as_str(), "/");
    // CreateCollection with an existing alias returns it, no prompt.
    let (path, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&conn, SP, SI, "CreateCollection", &(HashMap::<&str, Value>::new(), "work")).unwrap();
    assert_eq!((path, prompt.as_str()), (work.clone(), "/"));
    // Rename it.
    let _: () = conn
        .call_method(Some(SVC), work.as_str(), Some("org.freedesktop.DBus.Properties"), "Set", &("org.freedesktop.Secret.Collection", "Label", Value::from("Job")))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(prop::<String>(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Label"), "Job");
    // An item through CreateItem, then delete it.
    let session = plain_session(&conn);
    let props: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from("vpn")),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs(&[("k", "v")]))),
    ]);
    let (item, _): (OwnedObjectPath, OwnedObjectPath) = call(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session.clone(), Vec::<u8>::new(), b"vpn-pass".to_vec(), "text/plain"), false)).unwrap();
    let items: Vec<OwnedObjectPath> = prop(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Items");
    assert_eq!(items, vec![item.clone()]);
    let attrs_back: HashMap<String, String> = prop(&conn, item.as_str(), "org.freedesktop.Secret.Item", "Attributes");
    assert_eq!(attrs_back, attrs(&[("k", "v"), ("xdg:schema", "org.freedesktop.Secret.Generic")]));
    // Item.Type becomes the xdg:schema attribute, and a replace matches on it.
    let props: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from("typed")),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs(&[("k", "v")]))),
        ("org.freedesktop.Secret.Item.Type", Value::from("org.example.Schema")),
    ]);
    let (typed, _): (OwnedObjectPath, OwnedObjectPath) = call(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "CreateItem", &(props.clone(), (session.clone(), Vec::<u8>::new(), b"t1".to_vec(), "text/plain"), true)).unwrap();
    assert_ne!(typed, item, "different attributes: a new item");
    assert_eq!(prop::<String>(&conn, typed.as_str(), "org.freedesktop.Secret.Item", "Type"), "org.example.Schema");
    let (again, _): (OwnedObjectPath, OwnedObjectPath) = call(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session.clone(), Vec::<u8>::new(), b"t2".to_vec(), "text/plain"), true)).unwrap();
    assert_eq!(again, typed, "replaced");
    let _: OwnedObjectPath = call(&conn, typed.as_str(), "org.freedesktop.Secret.Item", "Delete", &()).unwrap();
    let _: OwnedObjectPath = call(&conn, item.as_str(), "org.freedesktop.Secret.Item", "Delete", &()).unwrap();
    let items: Vec<OwnedObjectPath> = prop(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Items");
    assert!(items.is_empty());
    // Delete the collection: confirmed through the prompter; the file is set aside.
    sb.confirms(&[true]);
    let prompt: OwnedObjectPath = call(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Delete", &()).unwrap();
    let (dismissed, _) = run_prompt(&conn, &prompt);
    assert!(!dismissed);
    let all: Vec<OwnedObjectPath> = prop(&conn, SP, SI, "Collections");
    assert_eq!(all.len(), 2);
    assert!(!sb.data().join("work_stuff.pkr").exists());
    assert!(std::fs::read_dir(sb.data()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("work_stuff.pkr.deleted-")));
}

#[test]
fn session_collection_is_memory_only() {
    let sb = with_login("sesscoll");
    let (ok, _) = sb.tool(&["store", "--collection=/org/freedesktop/secrets/aliases/session", "--label=tmp", "temp", "1"], Some("gone later"));
    assert!(ok);
    let (_, out) = sb.tool(&["lookup", "temp", "1"], None);
    assert_eq!(out, "gone later");
    assert!(!sb.data().join("session.pkr").exists());
}

#[test]
fn unlock_with_password_for_the_lock_screen() {
    let sb = with_login("pwunlock");
    let conn = sb.conn();
    let login = OwnedObjectPath::try_from("/org/freedesktop/secrets/collection/login").unwrap();
    let _: (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&conn, SP, SI, "Lock", &(vec![login.clone()],)).unwrap();
    let session = plain_session(&conn);
    // Any other program is refused: it could guess the password here.
    let e = call::<_, bool>(&conn, SP, "org.prism.Secret", "UnlockWithPassword", &(login.clone(), (session.clone(), Vec::<u8>::new(), b"pw".to_vec(), "text/plain"))).unwrap_err();
    assert!(e.to_string().contains("AccessDenied"), "{e}");
    let e = call::<_, u32>(&conn, SP, "org.prism.Secret", "ChangePassword", &((session.clone(), Vec::<u8>::new(), b"pw".to_vec(), "text/plain"), (session.clone(), Vec::<u8>::new(), b"x".to_vec(), "text/plain"))).unwrap_err();
    assert!(e.to_string().contains("AccessDenied"), "{e}");
    assert!(call::<_, Vec<(String, String, bool)>>(&conn, SP, "org.prism.Secret", "ListAccess", &(login.clone(),)).is_err());
    assert!(call::<_, bool>(&conn, SP, "org.prism.Secret", "ForgetAccess", &(login.clone(), "x")).is_err());
    assert!(prop::<bool>(&conn, login.as_str(), "org.freedesktop.Secret.Collection", "Locked"));
    // Prism's own programs (prism-secretd here) may.
    assert!(!sb.unlock_with(b"nope"));
    assert!(prop::<bool>(&conn, login.as_str(), "org.freedesktop.Secret.Collection", "Locked"));
    assert!(sb.unlock_with(b"pw"));
    assert!(!prop::<bool>(&conn, login.as_str(), "org.freedesktop.Secret.Collection", "Locked"));
    assert_eq!(sb.asked().len(), 1, "no prompt for a password given directly");
}

/// RetrieveSecret through a copy of busctl named xdg-desktop-portal (the only caller the
/// backend answers), passing a pipe as fd 3. Returns (exit ok, bytes read).
fn portal_get(sb: &Sandbox, exe: &Path, app: &str) -> (bool, Vec<u8>) {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let (r, w) = std::io::pipe().unwrap();
    let wfd = w.as_raw_fd();
    let mut c = Command::new(exe);
    c.args([&format!("--address={}", sb.addr), "call", "org.freedesktop.impl.portal.desktop.prism.secret", "/org/freedesktop/portal/desktop", "org.freedesktop.impl.portal.Secret", "RetrieveSecret", "osha{sv}", "/r/1", app, "3", "0"]);
    c.stdout(Stdio::piped()).stderr(Stdio::null());
    unsafe {
        c.pre_exec(move || {
            if libc::dup2(wfd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let out = c.output().unwrap();
    drop(w);
    let mut b = Vec::new();
    std::io::Read::read_to_end(&mut { r }, &mut b).unwrap();
    (out.status.success() && String::from_utf8_lossy(&out.stdout).starts_with("ua{sv} 0"), b)
}

#[test]
fn secret_portal_gives_each_app_its_own_key() {
    let sb = with_login("portal");
    let portal = sb.root.join("xdg-desktop-portal");
    // Copied by cp: a copy written here could still be open in a child another test forks
    // meanwhile, and running it would fail with "Text file busy".
    assert!(Command::new("cp").arg("/usr/bin/busctl").arg(&portal).status().unwrap().success());
    let (ok, a) = portal_get(&sb, &portal, "org.example.A");
    assert!(ok, "{}", sb.log());
    assert_eq!(a.len(), 64);
    assert_eq!(portal_get(&sb, &portal, "org.example.A").1, a);
    let (_, b) = portal_get(&sb, &portal, "org.example.B");
    assert_eq!(b.len(), 64);
    assert_ne!(a, b);
    // Anyone else asking for an app's key is refused, a program merely named
    // xdg-desktop-portal too.
    let other = sb.root.join("busctl");
    assert!(Command::new("cp").arg("/usr/bin/busctl").arg(&other).status().unwrap().success());
    let (ok, got) = portal_get(&sb, &other, "org.example.A");
    assert!(!ok && got.is_empty());
    std::fs::create_dir_all(sb.root.join("elsewhere")).unwrap();
    let named = sb.root.join("elsewhere/xdg-desktop-portal");
    assert!(Command::new("cp").arg("/usr/bin/busctl").arg(&named).status().unwrap().success());
    let (ok, got) = portal_get(&sb, &named, "org.example.A");
    assert!(!ok && got.is_empty());
}

#[test]
fn a_planted_application_key_is_never_used() {
    let sb = with_login("portal-plant");
    let conn = sb.conn();
    let session = plain_session(&conn);
    // An app stores a "key" for org.example.C before the portal ever made one.
    let planted = vec![7u8; 64];
    let props: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from("Application key for org.example.C")),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs(&[("app_id", "org.example.C"), ("xdg:schema", "org.freedesktop.portal.Secret")]))),
    ]);
    let _: (OwnedObjectPath, OwnedObjectPath) =
        call(&conn, LOGIN, "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session, Vec::<u8>::new(), planted.clone(), "application/octet-stream"), false)).unwrap();
    let portal = sb.root.join("xdg-desktop-portal");
    assert!(Command::new("cp").arg("/usr/bin/busctl").arg(&portal).status().unwrap().success());
    let (ok, key) = portal_get(&sb, &portal, "org.example.C");
    assert!(ok, "{}", sb.log());
    assert_eq!(key.len(), 64);
    assert_ne!(key, planted, "the planted key was handed to the app");
    assert_eq!(portal_get(&sb, &portal, "org.example.C").1, key, "and the portal's own stays its key");
}

#[test]
fn hardened_process() {
    let mut sb = with_login("hardened");
    let pid = sb.pid();
    // Not dumpable: /proc/<pid>/environ is root's, not ours.
    assert!(std::fs::read(format!("/proc/{pid}/environ")).is_err(), "the daemon is dumpable");
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let locked_kb: u64 = status.lines().find_map(|l| l.strip_prefix("VmLck:")).map(|v| v.trim().trim_end_matches(" kB").trim().parse().unwrap()).unwrap();
    assert!(locked_kb > 0, "no memory locked: {status}");
    let mode = |p: &Path| std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions()) & 0o777;
    assert_eq!(mode(&sb.data()), 0o700);
    assert_eq!(mode(&sb.data().join("login.pkr")), 0o600);
    assert!(sb.alive());
}

#[test]
fn damaged_file_falls_back_to_backup() {
    let mut sb = with_login("damaged");
    // A second save so a backup exists.
    let (ok, _) = sb.tool(&["store", "--label=Second", "service", "test", "user", "you"], Some("two"));
    assert!(ok);
    sb.stop();
    let f = sb.data().join("login.pkr");
    let mut b = std::fs::read(&f).unwrap();
    let n = b.len();
    b[n - 5] ^= 0xff;
    std::fs::write(&f, b).unwrap();
    sb.start();
    sb.passwords(&[Some("pw")]);
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok, "{}", sb.log());
    assert_eq!(out, "s3cret");
    assert!(sb.log().contains("restored its backup"), "{}", sb.log());
    assert!(std::fs::read_dir(sb.data()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("login.pkr.damaged-")));
}

#[test]
fn many_clients_at_once() {
    let sb = Arc::new(with_login("parallel"));
    let mut ts = Vec::new();
    for t in 0..8 {
        let sb = sb.clone();
        ts.push(std::thread::spawn(move || {
            for i in 0..10 {
                let k = format!("{t}-{i}");
                let (ok, _) = sb.tool(&["store", "--label=p", "par", &k], Some(&k));
                assert!(ok);
                let (ok, out) = sb.tool(&["lookup", "par", &k], None);
                assert!(ok && out == k, "{k}: {out}");
            }
        }));
    }
    for t in ts {
        t.join().unwrap();
    }
    let (_, out) = sb.tool(&["search", "--all", "par", "0-0"], None);
    let conn = sb.conn();
    let (u, _): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&conn, SP, SI, "SearchItems", &(attrs(&[("par", "0-0")]),)).unwrap();
    assert_eq!(u.len(), 1);
    // (secret-tool prints attributes on stderr; read them over the bus.)
    let a: HashMap<String, String> = prop(&conn, u[0].as_str(), "org.freedesktop.Secret.Item", "Attributes");
    assert_eq!(a, attrs(&[("par", "0-0"), ("xdg:schema", "org.freedesktop.Secret.Generic")]));
    assert!(out.contains("secret = 0-0"), "{out}");
    let items: Vec<OwnedObjectPath> = prop(&conn, "/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Items");
    assert_eq!(items.len(), 81, "every item stored once, beside the first one");
}

/// A user who takes 35 s to type: no D-Bus timeout on the way (dbus-daemon here).
#[test]
#[ignore]
fn slow_answer() {
    let mut sb = Sandbox::new("slow");
    sb.start();
    sb.prompter.lock().unwrap().delay = 35;
    sb.passwords(&[Some("pw")]);
    let mut c = Command::new("secret-tool");
    sb.env(&mut c);
    let mut child = c.args(["store", "--label=x", "a", "b"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"v").unwrap();
    let out = wait_timeout(child, Duration::from_secs(60));
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

// ── Per-app access ──────────────────────────────────────────────────────

const ITEM1: &str = "/org/freedesktop/secrets/collection/login/1";
const LOGIN: &str = "/org/freedesktop/secrets/collection/login";

fn get_secret(conn: &zbus::blocking::Connection, session: &OwnedObjectPath) -> zbus::Result<Vec<u8>> {
    call::<_, (WireSecret,)>(conn, ITEM1, "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).map(|(s,)| s.2)
}

#[test]
fn access_is_asked_once_and_remembered() {
    let mut sb = with_login("access");
    let conn = sb.conn();
    let session = plain_session(&conn);
    // secret-tool made the item: it reads it without a question.
    assert_eq!(sb.tool(&["lookup", "service", "test", "user", "me"], None).1, "s3cret");
    assert!(sb.access_asked().is_empty());
    // This test program is another app: asked once, then remembered.
    assert_eq!(get_secret(&conn, &session).unwrap(), b"s3cret");
    assert_eq!(sb.access_asked().len(), 1);
    let q = &sb.access_asked()[0];
    assert!(q["message"].contains("wants to read passwords saved in your keyring “Default keyring”"), "{q:?}");
    assert_eq!(q["description"], std::env::current_exe().unwrap().to_string_lossy());
    assert_eq!(get_secret(&conn, &session).unwrap(), b"s3cret");
    assert_eq!(sb.access_asked().len(), 1);
    // Kept in the keyring: still allowed after a restart.
    sb.stop();
    sb.start();
    let conn = sb.conn();
    let session = plain_session(&conn);
    assert!(sb.unlock_with(b"pw"));
    assert_eq!(get_secret(&conn, &session).unwrap(), b"s3cret");
    assert_eq!(sb.access_asked().len(), 1);
    let list = sb.access_list();
    assert_eq!(list.len(), 1);
    assert!(list[0].1);
    // Forgotten: asked again.
    assert!(sb.forget_access(&list[0].0));
    assert_eq!(get_secret(&conn, &session).unwrap(), b"s3cret");
    assert_eq!(sb.access_asked().len(), 2);
}

#[test]
fn deny_is_remembered_and_closing_asks_again() {
    let sb = with_login("deny");
    let conn = sb.conn();
    let session = plain_session(&conn);
    sb.chooses(&[-1, 1]);
    let e = get_secret(&conn, &session).unwrap_err();
    assert!(e.to_string().contains("AccessDenied"), "{e}");
    assert_eq!(sb.access_asked().len(), 1);
    // Closed is not remembered: asked again, and denied for good.
    assert!(get_secret(&conn, &session).is_err());
    assert_eq!(sb.access_asked().len(), 2);
    assert!(get_secret(&conn, &session).is_err());
    let got: HashMap<OwnedObjectPath, WireSecret> = call(&conn, SP, SI, "GetSecrets", &(vec![OwnedObjectPath::try_from(ITEM1).unwrap()], session.clone())).unwrap();
    assert!(got.is_empty(), "denied items are left out");
    assert_eq!(sb.access_asked().len(), 2);
    // Nor may it change or delete the item, or replace it.
    assert!(call::<_, ()>(&conn, ITEM1, "org.freedesktop.Secret.Item", "SetSecret", &((session.clone(), Vec::<u8>::new(), b"evil".to_vec(), "text/plain"),)).is_err());
    assert!(call::<_, OwnedObjectPath>(&conn, ITEM1, "org.freedesktop.Secret.Item", "Delete", &()).is_err());
    // Nor its attributes, label or type (an app could otherwise move the owner's item out of
    // its lookup and put its own in its place).
    for (name, v) in [
        ("Attributes", Value::from(attrs(&[("service", "evil")]))),
        ("Label", Value::from("evil")),
        ("Type", Value::from("org.example.Evil")),
    ] {
        let r = conn.call_method(Some(SVC), ITEM1, Some("org.freedesktop.DBus.Properties"), "Set", &("org.freedesktop.Secret.Item", name, v));
        assert!(r.is_err_and(|e| e.to_string().contains("AccessDenied")), "{name} was changed");
    }
    assert_eq!(prop::<String>(&conn, ITEM1, "org.freedesktop.Secret.Item", "Label"), "Test item");
    let props: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from("x")),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs(&[("service", "test"), ("user", "me")]))),
    ]);
    assert!(call::<_, (OwnedObjectPath, OwnedObjectPath)>(&conn, LOGIN, "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session, Vec::<u8>::new(), b"evil".to_vec(), "text/plain"), true)).is_err());
    // The owner still reads it, unchanged.
    assert_eq!(sb.tool(&["lookup", "service", "test", "user", "me"], None).1, "s3cret");
}

#[test]
fn a_locked_item_is_not_read_unasked_once_it_opens() {
    let sb = with_login("locked-access");
    let conn = sb.conn();
    let session = plain_session(&conn);
    prism_secret::client::lock_all(&conn).unwrap();
    let e = get_secret(&conn, &session).unwrap_err();
    assert!(e.to_string().contains("IsLocked"), "{e}");
    assert!(sb.access_asked().is_empty(), "nothing asked while locked");
    // Locked, the SetSecret / Delete checks cannot be skipped either.
    assert!(call::<_, ()>(&conn, ITEM1, "org.freedesktop.Secret.Item", "SetSecret", &((session.clone(), Vec::<u8>::new(), b"evil".to_vec(), "text/plain"),)).is_err());
    assert!(call::<_, OwnedObjectPath>(&conn, ITEM1, "org.freedesktop.Secret.Item", "Delete", &()).is_err());
    assert!(sb.unlock_with(b"pw"));
    sb.chooses(&[1]);
    assert!(get_secret(&conn, &session).is_err());
    assert_eq!(sb.access_asked().len(), 1, "asked once it opened");
    assert_eq!(sb.tool(&["lookup", "service", "test", "user", "me"], None).1, "s3cret");
}

/// Run as a child by `an_unidentified_program_is_never_remembered`: a non-dumpable process
/// (its executable unreadable to prism-secretd) reading ITEM1 on the bus in
/// PRISM_TEST_UNIDENTIFIED. Prints "ok <secret>" or "err <error>".
#[test]
#[ignore]
fn unidentified_client() {
    let Ok(addr) = std::env::var("PRISM_TEST_UNIDENTIFIED") else { return };
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let conn = zbus::blocking::connection::Builder::address(addr.as_str()).unwrap().build().unwrap();
    let session = plain_session(&conn);
    match get_secret(&conn, &session) {
        Ok(s) => println!("RESULT ok {}", String::from_utf8_lossy(&s)),
        Err(e) => println!("RESULT err {e}"),
    }
}

/// Run as a child by `a_sandboxed_program_cannot_claim_a_prism_name`: calls itself
/// prism-lock, makes itself non-dumpable (as prism-lock does) and tries UnlockWithPassword.
#[test]
#[ignore]
fn impostor_client() {
    let Ok(addr) = std::env::var("PRISM_TEST_IMPOSTOR") else { return };
    // The process's name (the main thread's: this test runs on another thread).
    std::fs::write("/proc/self/comm", "prism-lock").unwrap();
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let conn = zbus::blocking::connection::Builder::address(addr.as_str()).unwrap().build().unwrap();
    let session = plain_session(&conn);
    let login = OwnedObjectPath::try_from(LOGIN).unwrap();
    match call::<_, bool>(&conn, SP, "org.prism.Secret", "UnlockWithPassword", &(login, (session, Vec::<u8>::new(), b"pw".to_vec(), "text/plain"))) {
        Ok(b) => println!("RESULT ok {b}"),
        Err(e) => println!("RESULT err {e}"),
    }
}

#[test]
fn a_sandboxed_program_cannot_claim_a_prism_name() {
    let sb = with_login("impostor");
    prism_secret::client::lock_all(&sb.conn()).unwrap();
    let run = |sandbox: bool| {
        let me = std::env::current_exe().unwrap();
        let mut c = if sandbox {
            let mut c = Command::new("unshare");
            c.args(["--user", "--map-current-user", "--pid", "--fork", "--"]).arg(&me);
            c
        } else {
            Command::new(&me)
        };
        let out = c.args(["--exact", "impostor_client", "--ignored", "--nocapture"]).env("PRISM_TEST_IMPOSTOR", &sb.addr).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        text.lines().find_map(|l| l.strip_prefix("RESULT ").map(str::to_string)).unwrap_or_else(|| panic!("no result: {text} {}", String::from_utf8_lossy(&out.stderr)))
    };
    // In a PID namespace of its own (a sandbox): refused, whatever it calls itself.
    let r = run(true);
    assert!(r.starts_with("err") && r.contains("AccessDenied"), "{r}");
    assert!(prop::<bool>(&sb.conn(), LOGIN, "org.freedesktop.Secret.Collection", "Locked"));
    // Outside a sandbox the name is believed (such a program could read the files anyway).
    assert_eq!(run(false), "ok true");
}

#[test]
fn an_unidentified_program_is_never_remembered() {
    let sb = with_login("unidentified");
    let run = || {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "unidentified_client", "--ignored", "--nocapture"])
            .env("PRISM_TEST_UNIDENTIFIED", &sb.addr)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        text.lines().find_map(|l| l.strip_prefix("RESULT ").map(str::to_string)).unwrap_or_else(|| panic!("no result: {text}"))
    };
    sb.chooses(&[0, 0]);
    assert_eq!(run(), "ok s3cret");
    let q = &sb.access_asked()[0];
    assert!(q["message"].starts_with("An unidentified program calling itself"), "{q:?}");
    assert!(q["description"].starts_with("unidentified:"), "{q:?}");
    // Allowed for that connection only: the next one is asked again, and nothing was kept.
    assert_eq!(run(), "ok s3cret");
    assert_eq!(sb.access_asked().len(), 2);
    assert!(sb.access_list().is_empty(), "{:?}", sb.access_list());
}

#[test]
fn one_question_for_many_requests() {
    let sb = Arc::new(with_login("burst"));
    sb.prompter.lock().unwrap().choose_delay = 1;
    let mut ts = Vec::new();
    for _ in 0..6 {
        let sb = sb.clone();
        ts.push(std::thread::spawn(move || {
            let conn = sb.conn();
            let session = plain_session(&conn);
            get_secret(&conn, &session).unwrap()
        }));
    }
    for t in ts {
        assert_eq!(t.join().unwrap(), b"s3cret");
    }
    assert_eq!(sb.access_asked().len(), 1);
}

#[test]
fn an_app_reads_its_own_items_without_asking() {
    let sb = with_login("own");
    let conn = sb.conn();
    let session = plain_session(&conn);
    let props: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from("mine")),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs(&[("mine", "1")]))),
    ]);
    let (item, _): (OwnedObjectPath, OwnedObjectPath) = call(&conn, LOGIN, "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session.clone(), Vec::<u8>::new(), b"own".to_vec(), "text/plain"), true)).unwrap();
    let (s,): (WireSecret,) = call(&conn, item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(session,)).unwrap();
    assert_eq!(s.2, b"own");
    assert!(sb.access_asked().is_empty());
    // secret-tool is another app for this item.
    sb.chooses(&[1]);
    assert!(!sb.tool(&["lookup", "mine", "1"], None).0);
    assert_eq!(sb.access_asked().len(), 1);
}

// ── With the lock screen ────────────────────────────────────────────────

#[test]
fn locks_with_the_screen_and_unlocks_with_its_password() {
    let sb = with_login("screen");
    let conn = sb.conn();
    // A second keyring too: every one locks and unlocks.
    sb.passwords(&[Some("pw")]);
    let props: HashMap<&str, Value> = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from("Work"))]);
    let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&conn, SP, SI, "CreateCollection", &(props, "")).unwrap();
    assert!(!run_prompt(&conn, &prompt).0);
    assert!(prism_secret::client::is_prism(&conn));
    assert_eq!(prism_secret::client::lock_all(&conn).unwrap(), 2);
    let locked = |p: &str| prop::<bool>(&conn, p, "org.freedesktop.Secret.Collection", "Locked");
    assert!(locked(LOGIN) && locked("/org/freedesktop/secrets/collection/work"));
    assert!(!sb.unlock_with(b"wrong"));
    assert!(locked(LOGIN));
    assert!(sb.unlock_with(b"pw"));
    assert!(!locked(LOGIN) && !locked("/org/freedesktop/secrets/collection/work"));
    // No password card was shown for any of it.
    assert_eq!(sb.asked().len(), 2, "only the two new-keyring questions");
}

#[test]
fn an_unlock_card_closes_when_the_lock_screen_unlocks() {
    let sb = with_login("stale");
    let conn = sb.conn();
    prism_secret::client::lock_all(&conn).unwrap();
    sb.prompter.lock().unwrap().hold = true;
    // An app asks while the screen is locked: its card waits behind the lock screen.
    let sb2 = Arc::new(sb);
    let s3 = sb2.clone();
    let t = std::thread::spawn(move || s3.tool(&["lookup", "service", "test", "user", "me"], None));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while sb2.asked().len() < 2 {
        assert!(std::time::Instant::now() < deadline, "the unlock card was never asked");
        std::thread::sleep(Duration::from_millis(20));
    }
    let id = sb2.asked()[1]["id"].clone();
    // The screen unlocks with the password: the keyring opens and the card is closed.
    assert!(sb2.unlock_with(b"pw"));
    let (ok, out) = t.join().unwrap();
    assert!(ok && out == "s3cret", "the waiting app gets its secret: {ok} {out}");
    assert!(sb2.prompter.lock().unwrap().done.contains(&id));
}

#[test]
fn every_unlock_card_closes_when_the_lock_screen_unlocks() {
    let sb = with_login("stale-many");
    let conn = sb.conn();
    prism_secret::client::lock_all(&conn).unwrap();
    sb.prompter.lock().unwrap().hold = true;
    // Three apps ask while the screen is locked: three cards wait behind the lock screen.
    let sb2 = Arc::new(sb);
    let apps: Vec<_> = (0..3)
        .map(|_| {
            let s = sb2.clone();
            std::thread::spawn(move || s.tool(&["lookup", "service", "test", "user", "me"], None))
        })
        .collect();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while sb2.asked().len() < 4 {
        assert!(std::time::Instant::now() < deadline, "the unlock cards were never asked");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ids: Vec<String> = sb2.asked()[1..].iter().map(|p| p["id"].clone()).collect();
    // The screen unlocks with the password: every card is closed, not only the last one.
    assert!(sb2.unlock_with(b"pw"));
    for t in apps {
        let (ok, out) = t.join().unwrap();
        assert!(ok && out == "s3cret", "each waiting app gets its secret: {ok} {out}");
    }
    let done = sb2.prompter.lock().unwrap().done.clone();
    assert!(ids.iter().all(|id| done.contains(id)), "cards left open: {ids:?} done {done:?}");
    assert_eq!(sb2.asked().len(), 4, "no card asked again");
}
