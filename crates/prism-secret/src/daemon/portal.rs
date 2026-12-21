//! The Secret portal backend (org.freedesktop.impl.portal.Secret): each sandboxed app gets its
//! own random 64-byte key, kept in the default keyring as "Application key for <app id>" with
//! the attributes app_id and xdg:schema org.freedesktop.portal.Secret (as gnome-keyring keeps
//! them), and written to the file descriptor the portal passes.
//!
//! Only xdg-desktop-portal itself is answered: root's executable of that name in a system
//! folder. A key is taken only from an item the portal made (owner `PORTAL_OWNER`) or one with
//! no owner at all (brought from gnome-keyring by the switch, or made before owners were
//! kept); an app storing an item with someone's app_id never has it used as that app's key.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::Arc;

use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue};

use super::objects::ItemObj;
use super::*;
use crate::secmem::SecureVec;

pub const PATH: &str = "/org/freedesktop/portal/desktop";
/// The owner recorded for application keys.
pub const PORTAL_OWNER: &str = "portal:xdg-desktop-portal";
const PORTAL_SCHEMA: &str = "org.freedesktop.portal.Secret";
/// Where distributions install xdg-desktop-portal.
const PORTAL_DIRS: [&str; 4] = ["/usr/lib", "/usr/libexec", "/usr/lib/xdg-desktop-portal", "/usr/local/libexec"];

/// `id` (an executable path, from `access::identify`) is the real xdg-desktop-portal: in a
/// system folder, the file and the folder root's. `PRISM_SECRET_TEST_PORTAL` names one more
/// path, for the tests (whoever sets prism-secretd's environment can already replace it).
fn is_portal(id: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let p = std::path::Path::new(id);
    if std::env::var_os("PRISM_SECRET_TEST_PORTAL").is_some_and(|t| t == p.as_os_str()) {
        return true;
    }
    let root_owned = |p: &std::path::Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.uid() == 0);
    if !p.file_name().is_some_and(|n| n == "xdg-desktop-portal") || !root_owned(p) {
        return false;
    }
    if p.parent().is_some_and(|d| PORTAL_DIRS.iter().any(|x| d == std::path::Path::new(x)) && root_owned(d)) {
        return true;
    }
    // NixOS: in the store, named by the system profile's (root's) service files.
    p.starts_with("/nix/store/") && NIX_PORTAL_FILES.iter().any(|f| nix_exec(f).is_some_and(|e| e == p))
}

/// NixOS's files that start xdg-desktop-portal (D-Bus activation, user unit).
const NIX_PORTAL_FILES: [&str; 2] = [
    "/run/current-system/sw/share/dbus-1/services/org.freedesktop.portal.Desktop.service",
    "/run/current-system/sw/share/systemd/user/xdg-desktop-portal.service",
];

/// The program of `file`'s Exec= / ExecStart= line, when the file is root's.
fn nix_exec(file: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let real = std::fs::canonicalize(file).ok()?;
    if std::fs::metadata(&real).ok()?.uid() != 0 {
        return None;
    }
    let text = std::fs::read_to_string(&real).ok()?;
    let v = text.lines().find_map(|l| l.strip_prefix("ExecStart=").or_else(|| l.strip_prefix("Exec=")))?;
    let prog = v.split_whitespace().next()?;
    std::fs::canonicalize(prog).ok()
}

pub struct PortalObj {
    pub d: Arc<Daemon>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Secret")]
impl PortalObj {
    async fn retrieve_secret(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        fd: OwnedFd,
        options: HashMap<String, OwnedValue>,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let _ = (handle, options);
        // Only the portal itself names the app: any other caller could ask for anyone's key.
        let caller = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        let app = super::access::identify(&self.d, conn, &caller).await;
        if !is_portal(&app.id) {
            eprintln!("[prism-secretd] Secret portal request from {}, which is not xdg-desktop-portal: refused", app.id);
            return (2, HashMap::new());
        }
        let d = self.d.clone();
        let code = blocking::unblock(move || match retrieve(&d, &app_id) {
            Some(key) => {
                let mut f = std::fs::File::from(std::os::fd::OwnedFd::from(fd));
                if f.write_all(&key).is_ok() {
                    0
                } else {
                    2
                }
            }
            None => 1,
        })
        .await;
        (code, HashMap::new())
    }

    #[zbus(property)]
    async fn version(&self) -> u32 {
        1
    }
}

/// The app's key (made on first use). None when the user declined to create or unlock.
fn retrieve(d: &Arc<Daemon>, app_id: &str) -> Option<SecureVec> {
    if app_id.is_empty() {
        return None;
    }
    let name = match d.state().alias("default") {
        Some(n) => n,
        None => prompt::create_asking(d, "Login", "default")?,
    };
    if !prompt::unlock_asking(d, &name) {
        return None;
    }
    let attrs: BTreeMap<String, String> = BTreeMap::from([("app_id".to_string(), app_id.to_string())]);
    let (key, created) = {
        let mut st = d.state();
        let c = st.colls.get_mut(&name)?;
        let k = c.open_mut()?;
        // The portal's own item first, else one without an owner; never another app's.
        let found = k.collection.search(&attrs);
        let pick = found
            .iter()
            .find(|id| super::access::owner(k, **id).as_deref() == Some(PORTAL_OWNER))
            .or_else(|| found.iter().find(|id| super::access::owner(k, **id).is_none()));
        if let Some(id) = pick {
            return k.collection.get(*id).map(|i| i.secret.clone());
        }
        let mut raw = SecureVec::from_slice(&[0u8; 64]);
        getrandom::getrandom(&mut raw).ok()?;
        let mut attrs = attrs;
        attrs.insert(store::SCHEMA_ATTR.to_string(), PORTAL_SCHEMA.to_string());
        let id = k.collection.add(&format!("Application key for {app_id}"), attrs, "application/octet-stream", raw.clone(), store::now());
        let portal = super::access::App { id: PORTAL_OWNER.into(), name: "xdg-desktop-portal".into(), trusted: false };
        super::access::set_owner(k, id, &portal);
        if let Err(e) = c.save() {
            eprintln!("[prism-secretd] saving an application key: {e}");
            return None;
        }
        (raw, id)
    };
    let conn = d.conn();
    let path = item_path(&name, created);
    let _ = conn.object_server().at(path.as_str(), ItemObj { d: d.clone(), coll: name.clone(), id: created });
    signal(conn, &coll_path(&name), IFACE_COLLECTION, "ItemCreated", &path);
    Some(key)
}
