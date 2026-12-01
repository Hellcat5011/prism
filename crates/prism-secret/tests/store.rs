//! Storage format tests: round trips, wrong passwords, every byte changed or cut, random
//! damage, password changes, safe writes and a writer killed mid-save.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use prism_secret::store::{backup_path, Error, Keyring, LockedKeyring, Params, Secret};
use prism_secret::secmem::SecureVec;

/// Cheap settings so the tests can unlock thousands of times.
const FAST: Params = Params { memory_kib: 64, passes: 1, lanes: 1 };

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("prism-secret-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn attrs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn secret(b: &[u8]) -> Secret {
    SecureVec::from_slice(b)
}

fn sample() -> Keyring {
    let mut k = Keyring::create("Login", b"hunter2", FAST, 1000).unwrap();
    let c = &mut k.collection;
    c.add("GOA token", attrs(&[("goa-identity", "google:1"), ("xdg:schema", "org.gnome.OnlineAccounts")]), "text/plain", secret(b"tok-1"), 1001);
    c.add("Git", attrs(&[("protocol", "https"), ("server", "github.com"), ("xdg:schema", "org.gnome.keyring.NetworkPassword")]), "text/plain", secret(b"ghp_x"), 1002);
    c.add("Empty", BTreeMap::new(), "", secret(b""), 1003);
    c.add("Binary", attrs(&[("k", "")]), "application/octet-stream", secret(&[0, 255, 1, 254, 0]), 1004);
    c.add("Unicode ✓", attrs(&[("név", "érték ✓")]), "text/plain", secret("pässwörd".as_bytes()), 1005);
    c.meta.insert("app-access".into(), secret(b"{\"/usr/bin/foo\":true}"));
    k
}

fn same(a: &Keyring, b: &Keyring) {
    let (a, b) = (&a.collection, &b.collection);
    assert_eq!(a.label, b.label);
    assert_eq!(a.created, b.created);
    assert_eq!(a.modified, b.modified);
    assert_eq!(a.items.len(), b.items.len());
    for (x, y) in a.items.iter().zip(&b.items) {
        assert_eq!(x.id, y.id);
        assert_eq!(x.label, y.label);
        assert_eq!(x.created, y.created);
        assert_eq!(x.modified, y.modified);
        assert_eq!(x.attributes, y.attributes);
        assert_eq!(x.content_type, y.content_type);
        assert_eq!(x.secret, y.secret);
    }
    assert_eq!(a.meta.keys().collect::<Vec<_>>(), b.meta.keys().collect::<Vec<_>>());
    for (k, v) in &a.meta {
        assert_eq!(v, &b.meta[k]);
    }
}

#[test]
fn round_trip() {
    let d = dir("round");
    let path = d.join("login.pkr");
    let k = sample();
    k.save(&path).unwrap();
    let locked = LockedKeyring::read(&path).unwrap();
    assert_eq!(locked.label(), "Login");
    assert_eq!(locked.ids(), vec![1, 2, 3, 4, 5]);
    let open = locked.unlock(b"hunter2").unwrap();
    same(&k, &open);
    // Saving again gives a new body nonce but the same contents.
    let again = LockedKeyring::parse(open.to_bytes().unwrap()).unwrap().unlock(b"hunter2").unwrap();
    same(&k, &again);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn nothing_readable_without_the_password() {
    let bytes = sample().to_bytes().unwrap();
    for needle in [&b"tok-1"[..], b"ghp_x", b"github.com", b"GOA token", b"goa-identity", b"app-access", "pässwörd".as_bytes()] {
        assert!(!bytes.windows(needle.len()).any(|w| w == needle), "{:?} is in the file", String::from_utf8_lossy(needle));
    }
}

#[test]
fn wrong_password() {
    let locked = LockedKeyring::parse(sample().to_bytes().unwrap()).unwrap();
    for pw in [&b""[..], b"hunter3", b"Hunter2", b"hunter2 ", b"hunter"] {
        assert!(matches!(locked.unlock(pw), Err(Error::WrongPassword)), "{:?}", String::from_utf8_lossy(pw));
    }
}

#[test]
fn locked_search_matches_unlocked() {
    let k = sample();
    let locked = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap();
    let queries = [
        attrs(&[]),
        attrs(&[("xdg:schema", "org.gnome.OnlineAccounts")]),
        attrs(&[("server", "github.com"), ("protocol", "https")]),
        attrs(&[("server", "github.com"), ("protocol", "http")]),
        attrs(&[("k", "")]),
        attrs(&[("név", "érték ✓")]),
        attrs(&[("nope", "x")]),
        // The separator keeps name/value boundaries apart.
        attrs(&[("goa-identityg", "oogle:1")]),
    ];
    for q in &queries {
        assert_eq!(locked.search(q), k.collection.search(q), "{q:?}");
    }
    // Hashes are keyed per file: the same item in another keyring hashes differently.
    let other = sample().to_bytes().unwrap();
    let mine = k.to_bytes().unwrap();
    assert_ne!(&other[..100], &mine[..100]);
}

#[test]
fn every_changed_byte_is_refused() {
    let bytes = sample().to_bytes().unwrap();
    for i in 0..bytes.len() {
        for bit in [0x01u8, 0x80] {
            let mut b = bytes.clone();
            b[i] ^= bit;
            if let Ok(l) = LockedKeyring::parse(b) {
                assert!(l.unlock(b"hunter2").is_err(), "byte {i} bit {bit:#x} changed and still unlocked");
            }
        }
    }
}

#[test]
fn every_cut_is_refused() {
    let bytes = sample().to_bytes().unwrap();
    for n in 0..bytes.len() {
        if let Ok(l) = LockedKeyring::parse(bytes[..n].to_vec()) {
            assert!(l.unlock(b"hunter2").is_err(), "cut to {n} bytes and still unlocked");
        }
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(LockedKeyring::parse(longer).is_err());
}

/// Random damage (flips, inserts, deletes, splices) never panics and never unlocks.
#[test]
fn random_damage_never_panics() {
    let bytes = sample().to_bytes().unwrap();
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..20_000 {
        let mut b = bytes.clone();
        for _ in 0..1 + rnd() % 4 {
            let at = (rnd() as usize) % (b.len() + 1);
            match rnd() % 4 {
                0 if at < b.len() => b[at] = rnd() as u8,
                1 => b.insert(at, rnd() as u8),
                2 if at < b.len() => {
                    b.remove(at);
                }
                _ => {
                    // A plausible length or count in the middle of the file.
                    let v = [0u32, 1, 0xffff, 0xffff_ffff, rnd() as u32][(rnd() % 5) as usize];
                    let at = at.min(b.len().saturating_sub(4));
                    if b.len() >= 4 {
                        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
        }
        if b == bytes {
            continue;
        }
        if let Ok(l) = LockedKeyring::parse(b) {
            let _ = l.search(&attrs(&[("server", "github.com")]));
            assert!(l.unlock(b"hunter2").is_err(), "damaged file unlocked");
        }
    }
}

#[test]
fn absurd_settings_are_refused_before_any_work() {
    let mut b = sample().to_bytes().unwrap();
    // memory_kib sits right after magic, version, flags, file id and the kdf byte.
    let at = 8 + 2 + 2 + 16 + 1;
    b[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(LockedKeyring::parse(b), Err(Error::Format(_))));
    // A huge count does not reserve memory: it is refused as cut short.
    let mut b = sample().to_bytes().unwrap();
    let label_at = 8 + 2 + 2 + 16 + 1 + 12 + 32 + 24 + 48 + 32 + 16;
    b[label_at..label_at + 4].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
    assert!(LockedKeyring::parse(b).is_err());
}

#[test]
fn change_password() {
    let mut k = sample();
    let before = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap();
    k.change_password(b"correct horse", FAST).unwrap();
    assert!(k.check_password(b"correct horse"));
    assert!(!k.check_password(b"hunter2"));
    let locked = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap();
    assert!(matches!(locked.unlock(b"hunter2"), Err(Error::WrongPassword)));
    let open = locked.unlock(b"correct horse").unwrap();
    same(&k, &open);
    // A new hash key: searches still give what they gave before.
    let q = attrs(&[("server", "github.com")]);
    assert_eq!(locked.search(&q), before.search(&q));
    // New cost settings are kept.
    let slower = Params { memory_kib: 128, passes: 2, lanes: 1 };
    let mut k = open;
    k.change_password(b"x", slower).unwrap();
    assert_eq!(LockedKeyring::parse(k.to_bytes().unwrap()).unwrap().params(), slower);
}

#[test]
fn password_change_leaves_no_copy_under_the_old_password() {
    let d = dir("rekey");
    let path = d.join("login.pkr");
    let mut k = sample();
    k.save(&path).unwrap();
    k.collection.add("Later", attrs(&[("n", "1")]), "text/plain", secret(b"later"), 2000);
    k.save(&path).unwrap();
    let old_copy = std::fs::read(&path).unwrap();
    k.change_password(b"correct horse", FAST).unwrap();
    k.save_replacing_backup(&path).unwrap();
    for p in [path.clone(), backup_path(&path)] {
        let l = LockedKeyring::read(&p).unwrap();
        assert!(matches!(l.unlock(b"hunter2"), Err(Error::WrongPassword)), "{}", p.display());
        same(&k, &l.unlock(b"correct horse").unwrap());
    }
    // An older copy opens with the old password, but only to what it held.
    let old = LockedKeyring::parse(old_copy).unwrap().unlock(b"hunter2").unwrap();
    k.collection.add("After the change", BTreeMap::new(), "text/plain", secret(b"new"), 3000);
    k.save(&path).unwrap();
    assert_eq!(old.collection.items.len() + 1, k.collection.items.len());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn ids_are_never_reused() {
    let mut k = sample();
    assert!(k.collection.remove(5, 2000));
    assert!(!k.collection.remove(5, 2000));
    let mut k = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap().unlock(b"hunter2").unwrap();
    let id = k.collection.add("new", BTreeMap::new(), "text/plain", secret(b"n"), 2001);
    assert_eq!(id, 6);
    assert_eq!(k.collection.modified, 2001);
}

#[test]
fn empty_keyring() {
    let k = Keyring::create("", b"", FAST, 0).unwrap();
    let open = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap().unlock(b"").unwrap();
    same(&k, &open);
}

#[test]
fn large_secret() {
    let mut k = Keyring::create("Big", b"pw", FAST, 0).unwrap();
    let big: Vec<u8> = (0..4_000_000u32).map(|i| (i * 7) as u8).collect();
    k.collection.add("big", attrs(&[("a", "b")]), "application/octet-stream", SecureVec::from_slice(&big), 1);
    let open = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap().unlock(b"pw").unwrap();
    assert_eq!(&*open.collection.items[0].secret, &big[..]);
}

#[test]
fn save_keeps_a_backup_and_private_modes() {
    let d = dir("save");
    let path = d.join("sub").join("login.pkr");
    let mut k = sample();
    k.save(&path).unwrap();
    assert!(!backup_path(&path).exists());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    k.collection.add("second save", BTreeMap::new(), "", secret(b"2"), 3000);
    // A leftover temporary file from an earlier crash does not get in the way.
    std::fs::write(d.join("sub").join("login.pkr.tmp"), b"junk").unwrap();
    k.save(&path).unwrap();
    let bak = LockedKeyring::read(&backup_path(&path)).unwrap().unlock(b"hunter2").unwrap();
    assert_eq!(bak.collection.items.len(), 5);
    let cur = LockedKeyring::read(&path).unwrap().unlock(b"hunter2").unwrap();
    assert_eq!(cur.collection.items.len(), 6);
    assert_eq!(mode(&backup_path(&path)), 0o600);
    assert!(!d.join("sub").join("login.pkr.tmp").exists());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn not_a_keyring() {
    assert!(matches!(LockedKeyring::parse(Vec::new()), Err(Error::Format(_))));
    assert!(matches!(LockedKeyring::parse(b"GnomeKeyring\n\r\0\n".to_vec()), Err(Error::Format(_))));
    let mut b = sample().to_bytes().unwrap();
    b[8] = 2; // version 2
    assert!(matches!(LockedKeyring::parse(b), Err(Error::Format(_))));
}

#[test]
fn debug_never_shows_secrets() {
    let k = sample();
    let s = format!("{:?}", k.collection.items);
    assert!(!s.contains("tok-1") && !s.contains("ghp_x"), "{s}");
}

/// The writer for `killed_mid_save`: saves two versions of a big keyring in turn, forever.
#[test]
#[ignore]
fn writer_child() {
    let Ok(path) = std::env::var("PRISM_SECRET_WRITER") else { return };
    let path = PathBuf::from(path);
    let mut k = Keyring::create("Kill", b"pw", FAST, 0).unwrap();
    k.collection.add("big", BTreeMap::new(), "", SecureVec::from_slice(&vec![7u8; 8_000_000]), 1);
    let mut n = 0u64;
    loop {
        n += 1;
        k.collection.items[0].label = format!("v{n}");
        k.save(&path).unwrap();
    }
}

/// A writer killed with SIGKILL at random moments always leaves a whole keyring behind.
#[test]
fn killed_mid_save() {
    let d = dir("kill");
    std::fs::create_dir_all(&d).unwrap();
    let path = d.join("login.pkr");
    let exe = std::env::current_exe().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for round in 0..25u64 {
        let mut child = std::process::Command::new(&exe)
            .args(["--ignored", "--exact", "writer_child", "--nocapture"])
            .env("PRISM_SECRET_WRITER", &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Wait for the first whole save, then kill at a different moment each round.
        while !path.exists() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(3 + (round * 37) % 120));
        child.kill().unwrap();
        child.wait().unwrap();
        let k = LockedKeyring::read(&path).expect("keyring readable after kill").unlock(b"pw").expect("keyring opens after kill");
        assert_eq!(k.collection.items[0].secret.len(), 8_000_000);
        seen.insert(k.collection.items[0].label.clone());
        if backup_path(&path).exists() {
            LockedKeyring::read(&backup_path(&path)).expect("backup readable").unlock(b"pw").expect("backup opens");
        }
    }
    assert!(seen.len() > 1, "the writer never got past its first save");
    let _ = std::fs::remove_dir_all(d);
}

/// How long the default settings take here: `cargo test --release -p prism-secret default_cost -- --ignored --nocapture`.
#[test]
#[ignore]
fn default_cost() {
    let t = std::time::Instant::now();
    let k = Keyring::create("t", b"pw", Params::DEFAULT, 0).unwrap();
    let created = t.elapsed();
    let l = LockedKeyring::parse(k.to_bytes().unwrap()).unwrap();
    let t = std::time::Instant::now();
    l.unlock(b"pw").unwrap();
    eprintln!("create {created:?}, unlock {:?} ({:?})", t.elapsed(), Params::DEFAULT);
}

#[test]
fn same_item_ignores_a_missing_schema() {
    use prism_secret::store::same_item;
    let a = attrs(&[("app", "git"), ("host", "x")]);
    let b = attrs(&[("app", "git"), ("host", "x"), ("xdg:schema", "org.freedesktop.Secret.Generic")]);
    let c = attrs(&[("app", "git"), ("host", "x"), ("xdg:schema", "org.other")]);
    assert!(same_item(&a, &b) && same_item(&b, &a) && same_item(&a, &c));
    assert!(!same_item(&b, &c));
    assert!(!same_item(&a, &attrs(&[("app", "git")])));
    assert!(!same_item(&a, &attrs(&[("app", "git"), ("host", "y")])));
}
