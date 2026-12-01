//! The Secret portal backend (org.freedesktop.impl.portal.Secret): each sandboxed app gets its
//! own random 64-byte key, kept in the default keyring as "Application key for <app id>" with
//! the attribute app_id, and written to the file descriptor the portal passes.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::Arc;

use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue};

use super::objects::ItemObj;
use super::*;
use crate::secmem::SecureVec;

pub const PATH: &str = "/org/freedesktop/portal/desktop";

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
        if !app.id.rsplit('/').next().is_some_and(|n| n == "xdg-desktop-portal") {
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
        if let Some(id) = k.collection.search(&attrs).first() {
            return k.collection.get(*id).map(|i| i.secret.clone());
        }
        let mut raw = SecureVec::from_slice(&[0u8; 64]);
        getrandom::getrandom(&mut raw).ok()?;
        let id = k.collection.add(&format!("Application key for {app_id}"), attrs, "application/octet-stream", raw.clone(), store::now());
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
