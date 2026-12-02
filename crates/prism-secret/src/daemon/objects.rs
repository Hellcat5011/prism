//! The Secret Service objects: service, collections, items, sessions; and Prism's own
//! `org.prism.Secret` (unlock with a password, for the lock screen).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use zbus::message::Header;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::access;
use super::prompt::{self, Job};
use super::*;
use crate::dh::{Dh, Group};
use crate::secmem::SecureVec;

const DH_ALGORITHM: &str = "dh-ietf1024-sha256-aes128-cbc-pkcs7";
const ITEM_LABEL: &str = "org.freedesktop.Secret.Item.Label";
const ITEM_ATTRIBUTES: &str = "org.freedesktop.Secret.Item.Attributes";
/// libsecret sends the schema name here; like gnome-keyring it is kept as the xdg:schema
/// attribute (so items match whichever way they were stored).
const ITEM_TYPE: &str = "org.freedesktop.Secret.Item.Type";
use crate::store::{same_item, GENERIC_SCHEMA as GENERIC, SCHEMA_ATTR};
const COLL_LABEL: &str = "org.freedesktop.Secret.Collection.Label";

/// A secret on the wire: (session, parameters, value, content type).
pub type WireSecret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.Secret.Error")]
pub enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    IsLocked(String),
    NoSession(String),
    NoSuchObject(String),
}

fn fdo(e: zbus::fdo::Error) -> Error {
    Error::ZBus(zbus::Error::FDO(Box::new(e)))
}

fn invalid(msg: &str) -> Error {
    fdo(zbus::fdo::Error::InvalidArgs(msg.into()))
}

fn denied(app: &access::App) -> Error {
    fdo(zbus::fdo::Error::AccessDenied(format!("{} may not read this keyring", app.name)))
}

fn failed(msg: String) -> Error {
    fdo(zbus::fdo::Error::Failed(msg))
}

fn sender(hdr: &Header<'_>) -> String {
    hdr.sender().map(|s| s.to_string()).unwrap_or_default()
}

/// `access::permit` as the method's error: IsLocked, or AccessDenied naming the app.
fn permitted(st: &State, coll: &str, id: u64, app: &access::App) -> Result<(), Error> {
    access::permit(st, coll, id, app).map_err(|e| match e {
        access::PermitError::Locked => Error::IsLocked("the item is locked".into()),
        access::PermitError::Denied => denied(app),
    })
}

/// For property setters, which answer with fdo errors.
fn fdo_of(e: Error) -> zbus::fdo::Error {
    match e {
        Error::IsLocked(m) | Error::NoSuchObject(m) | Error::NoSession(m) => zbus::fdo::Error::AccessDenied(m),
        Error::ZBus(zbus::Error::FDO(e)) => *e,
        Error::ZBus(e) => zbus::fdo::Error::Failed(e.to_string()),
    }
}

fn ov(v: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(v).expect("values without file descriptors")
}

/// Turn a wire secret from `caller` into plaintext with its session.
pub fn decode(st: &State, caller: &str, s: &WireSecret) -> Result<SecureVec, Error> {
    let sess = st.sessions.get(s.0.as_str()).filter(|x| x.owner == caller).ok_or_else(|| Error::NoSession("no such session for this caller".into()))?;
    match &sess.key {
        None => Ok(SecureVec::from_slice(&s.2)),
        Some(k) => k.decrypt(&s.1, &s.2).ok_or_else(|| invalid("the secret could not be decrypted with this session")),
    }
}

fn encode(st: &State, caller: &str, session: &str, plain: &[u8], content_type: &str) -> Result<WireSecret, Error> {
    let sess = st.sessions.get(session).filter(|x| x.owner == caller).ok_or_else(|| Error::NoSession("no such session for this caller".into()))?;
    let (params, value) = match &sess.key {
        None => (Vec::new(), plain.to_vec()),
        Some(k) => {
            let (iv, ct) = k.encrypt(plain);
            (iv.to_vec(), ct)
        }
    };
    Ok((opath(session), params, value, content_type.to_string()))
}

fn attrs_of(v: &OwnedValue) -> Option<BTreeMap<String, String>> {
    let m: HashMap<String, String> = HashMap::try_from(v.try_clone().ok()?).ok()?;
    Some(m.into_iter().collect())
}

fn string_of(v: &OwnedValue) -> Option<String> {
    String::try_from(v.try_clone().ok()?).ok()
}

// ── Service ─────────────────────────────────────────────────────────────

pub struct ServiceObj {
    pub d: Arc<Daemon>,
}

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl ServiceObj {
    async fn open_session(
        &self,
        algorithm: String,
        input: OwnedValue,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(OwnedValue, OwnedObjectPath), Error> {
        let (output, key) = match algorithm.as_str() {
            "plain" => (ov(Value::from("")), None),
            DH_ALGORITHM => {
                let peer: Vec<u8> = Vec::try_from(input).map_err(|_| invalid("the input must be a byte array"))?;
                let dh = Dh::new(Group::Ietf1024);
                let key = dh.derive(&peer).ok_or_else(|| invalid("bad public key"))?;
                (ov(Value::from(dh.public())), Some(key))
            }
            _ => return Err(fdo(zbus::fdo::Error::NotSupported(format!("algorithm {algorithm} is not supported")))),
        };
        let path = {
            let mut st = self.d.state();
            let path = format!("{SESSION_PREFIX}{}", st.next_id());
            st.sessions.insert(path.clone(), Session { owner: sender(&hdr), key });
            path
        };
        conn.object_server().at(path.as_str(), SessionObj { d: self.d.clone(), path: path.clone() }).await?;
        Ok((output, opath(&path)))
    }

    async fn create_collection(
        &self,
        properties: HashMap<String, OwnedValue>,
        alias: String,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath), Error> {
        if !alias.is_empty() {
            if let Some(name) = self.d.state().alias(&alias) {
                return Ok((opath(&coll_path(&name)), root()));
            }
        }
        let label = properties.get(COLL_LABEL).and_then(string_of).unwrap_or_default();
        let p = prompt::create(&self.d, conn, &sender(&hdr), Job::Create { label, alias }).await?;
        Ok((root(), p))
    }

    async fn search_items(&self, attributes: HashMap<String, String>) -> (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) {
        let attrs: BTreeMap<String, String> = attributes.into_iter().collect();
        let st = self.d.state();
        let (mut unlocked, mut locked) = (Vec::new(), Vec::new());
        for (name, c) in &st.colls {
            let found = c.search(&attrs).into_iter().map(|id| opath(&item_path(name, id)));
            if c.locked() {
                locked.extend(found);
            } else {
                unlocked.extend(found);
            }
        }
        (unlocked, locked)
    }

    async fn unlock(
        &self,
        objects: Vec<OwnedObjectPath>,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(Vec<OwnedObjectPath>, OwnedObjectPath), Error> {
        let (done, to_unlock) = {
            let st = self.d.state();
            let mut done = Vec::new();
            let mut to_unlock: Vec<String> = Vec::new();
            for o in &objects {
                let Some((name, _)) = st.resolve(o.as_str()) else { continue };
                if st.colls[&name].locked() {
                    if !to_unlock.contains(&name) {
                        to_unlock.push(name);
                    }
                } else {
                    done.push(o.clone());
                }
            }
            (done, to_unlock)
        };
        if to_unlock.is_empty() {
            return Ok((done, root()));
        }
        let p = prompt::create(&self.d, conn, &sender(&hdr), Job::Unlock { colls: to_unlock, objects }).await?;
        Ok((done, p))
    }

    async fn lock(&self, objects: Vec<OwnedObjectPath>) -> Result<(Vec<OwnedObjectPath>, OwnedObjectPath), Error> {
        let names: Vec<String> = {
            let st = self.d.state();
            let mut v = Vec::new();
            for o in &objects {
                if let Some((n, _)) = st.resolve(o.as_str()) {
                    if !v.contains(&n) {
                        v.push(n);
                    }
                }
            }
            v
        };
        let mut locked = Vec::new();
        for n in names {
            if lock_collection(&self.d, &n) {
                for o in &objects {
                    if self.d.state().resolve(o.as_str()).is_some_and(|(c, _)| c == n) {
                        locked.push(o.clone());
                    }
                }
            }
        }
        Ok((locked, root()))
    }

    async fn get_secrets(
        &self,
        items: Vec<OwnedObjectPath>,
        session: OwnedObjectPath,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<HashMap<OwnedObjectPath, WireSecret>, Error> {
        let caller = sender(&hdr);
        if !self.d.state().sessions.get(session.as_str()).is_some_and(|s| s.owner == caller) {
            return Err(Error::NoSession("no such session for this caller".into()));
        }
        let app = access::identify(&self.d, conn, &caller).await;
        // Unlocked items only (locked ones are left out, as the spec says).
        let wanted: Vec<(OwnedObjectPath, String, u64)> = {
            let st = self.d.state();
            items
                .into_iter()
                .filter_map(|p| {
                    let (name, id) = st.resolve(p.as_str())?;
                    let id = id?;
                    st.colls[&name].open()?.collection.get(id)?;
                    Some((p, name, id))
                })
                .collect()
        };
        access::settle(&self.d, &app, &wanted.iter().map(|(_, c, i)| (c.clone(), *i)).collect::<Vec<_>>()).await;
        // Decided under the lock the secrets are read with.
        let st = self.d.state();
        let mut out = HashMap::new();
        for (p, name, id) in wanted {
            if access::permit(&st, &name, id, &app).is_err() {
                continue;
            }
            let Some(item) = st.colls.get(&name).and_then(|c| c.open()).and_then(|k| k.collection.get(id)) else { continue };
            out.insert(p, encode(&st, &caller, session.as_str(), &item.secret, &item.content_type)?);
        }
        Ok(out)
    }

    async fn read_alias(&self, name: String) -> OwnedObjectPath {
        match self.d.state().alias(&name) {
            Some(n) => opath(&coll_path(&n)),
            None => root(),
        }
    }

    async fn set_alias(&self, name: String, collection: OwnedObjectPath, #[zbus(connection)] conn: &zbus::Connection) -> Result<(), Error> {
        if name.is_empty() || name == SESSION_COLLECTION || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(invalid("not a usable alias"));
        }
        let new = {
            let mut st = self.d.state();
            if collection.as_str() == "/" {
                st.aliases.remove(&name);
            } else {
                let Some((n, None)) = st.resolve(collection.as_str()) else { return Err(Error::NoSuchObject("no such collection".into())) };
                if n == SESSION_COLLECTION {
                    return Err(invalid("the session collection cannot have an alias"));
                }
                st.aliases.insert(name.clone(), n);
            }
            self.d.save_aliases(&st).map_err(|e| failed(e.to_string()))?;
            st.aliases.contains_key(&name)
        };
        let path = format!("{ALIAS_PREFIX}{name}");
        if new {
            conn.object_server().at(path.as_str(), CollObj::alias(&self.d, &name)).await?;
        } else {
            let _ = conn.object_server().remove::<CollObj, _>(path.as_str()).await;
        }
        Ok(())
    }

    #[zbus(property)]
    async fn collections(&self) -> Vec<OwnedObjectPath> {
        self.d.state().colls.keys().map(|n| opath(&coll_path(n))).collect()
    }

    #[zbus(signal)]
    async fn collection_created(emitter: &zbus::object_server::SignalEmitter<'_>, collection: OwnedObjectPath) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn collection_deleted(emitter: &zbus::object_server::SignalEmitter<'_>, collection: OwnedObjectPath) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn collection_changed(emitter: &zbus::object_server::SignalEmitter<'_>, collection: OwnedObjectPath) -> zbus::Result<()>;
}

/// Lock one collection (true when it is locked now; the session collection never locks).
pub fn lock_collection(d: &Daemon, name: &str) -> bool {
    {
        let mut st = d.state();
        let Some(c) = st.colls.get_mut(name) else { return false };
        if name == SESSION_COLLECTION {
            return false;
        }
        let Data::Open(k) = &c.data else { return true };
        // The locked form is made before the open one is given up: if it cannot be made, the
        // collection stays open as it was rather than being lost.
        match k.to_bytes().and_then(LockedKeyring::parse) {
            Ok(l) => c.data = Data::Locked(l),
            Err(e) => {
                eprintln!("[prism-secretd] locking {name}: {e}");
                return false;
            }
        }
    }
    announce_lock_state(d, name, true);
    true
}

/// PropertiesChanged Locked on a collection, its aliases and its items.
pub fn announce_lock_state(d: &Daemon, name: &str, locked: bool) {
    let (ids, aliases) = {
        let st = d.state();
        let ids = st.colls.get(name).map(|c| c.ids()).unwrap_or_default();
        let aliases: Vec<String> = st.aliases.iter().filter(|(_, n)| *n == name).map(|(a, _)| a.clone()).collect();
        (ids, aliases)
    };
    let conn = d.conn();
    props_changed(conn, &coll_path(name), IFACE_COLLECTION, vec![("Locked", Value::from(locked))]);
    for a in aliases {
        props_changed(conn, &format!("{ALIAS_PREFIX}{a}"), IFACE_COLLECTION, vec![("Locked", Value::from(locked))]);
    }
    for id in ids {
        props_changed(conn, &item_path(name, id), IFACE_ITEM, vec![("Locked", Value::from(locked))]);
    }
    signal(conn, SERVICE_PATH, IFACE_SERVICE, "CollectionChanged", &coll_path(name));
}

// ── Collection ──────────────────────────────────────────────────────────

pub struct CollObj {
    d: Arc<Daemon>,
    /// Its own name, or the alias it stands for.
    name: Option<String>,
    alias: Option<String>,
}

impl CollObj {
    pub fn named(d: &Arc<Daemon>, name: &str) -> CollObj {
        CollObj { d: d.clone(), name: Some(name.to_string()), alias: None }
    }

    pub fn alias(d: &Arc<Daemon>, alias: &str) -> CollObj {
        CollObj { d: d.clone(), name: None, alias: Some(alias.to_string()) }
    }

    fn resolve(&self) -> Result<String, Error> {
        let st = self.d.state();
        let name = match (&self.name, &self.alias) {
            (Some(n), _) => Some(n.clone()).filter(|n| st.colls.contains_key(n)),
            (None, Some(a)) => st.alias(a),
            _ => None,
        };
        name.ok_or_else(|| Error::NoSuchObject("no such collection".into()))
    }
}

#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl CollObj {
    async fn delete(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<OwnedObjectPath, Error> {
        let name = self.resolve()?;
        if name == SESSION_COLLECTION {
            return Err(invalid("the session collection cannot be deleted"));
        }
        prompt::create(&self.d, conn, &sender(&hdr), Job::Delete { coll: name }).await
    }

    async fn search_items(&self, attributes: HashMap<String, String>) -> Result<Vec<OwnedObjectPath>, Error> {
        let name = self.resolve()?;
        let attrs: BTreeMap<String, String> = attributes.into_iter().collect();
        let st = self.d.state();
        Ok(st.colls[&name].search(&attrs).into_iter().map(|id| opath(&item_path(&name, id))).collect())
    }

    async fn create_item(
        &self,
        properties: HashMap<String, OwnedValue>,
        secret: WireSecret,
        replace: bool,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<(OwnedObjectPath, OwnedObjectPath), Error> {
        let name = self.resolve()?;
        let label = properties.get(ITEM_LABEL).and_then(string_of).unwrap_or_default();
        let mut attrs = match properties.get(ITEM_ATTRIBUTES) {
            Some(v) => attrs_of(v).ok_or_else(|| invalid("attributes must be a{ss}"))?,
            None => BTreeMap::new(),
        };
        // As gnome-keyring does: the type (default Generic) is the xdg:schema attribute, so an
        // item stored by either keyring is the same item to a later replace.
        let t = properties.get(ITEM_TYPE).and_then(string_of).filter(|t| !t.is_empty()).unwrap_or_else(|| GENERIC.to_string());
        attrs.entry(SCHEMA_ATTR.to_string()).or_insert(t);
        let caller = sender(&hdr);
        let app = access::identify(&self.d, conn, &caller).await;
        // Replacing another app's item is using it: the same question as reading it.
        if replace {
            let existing = {
                let st = self.d.state();
                st.colls.get(&name).and_then(|c| c.open()).and_then(|k| k.collection.items.iter().find(|i| same_item(&i.attributes, &attrs)).map(|i| i.id))
            };
            if let Some(id) = existing {
                access::settle(&self.d, &app, &[(name.clone(), id)]).await;
            }
        }
        let now = store::now();
        let (id, created) = {
            let mut st = self.d.state();
            let plain = decode(&st, &caller, &secret)?;
            let c = st.colls.get_mut(&name).ok_or_else(|| Error::NoSuchObject("no such collection".into()))?;
            let k = c.open_mut().ok_or_else(|| Error::IsLocked("the collection is locked".into()))?;
            let existing = if replace { k.collection.items.iter().find(|i| same_item(&i.attributes, &attrs)).map(|i| i.id) } else { None };
            // Decided here, under this lock: the item found now may not be the one asked
            // about (the collection may have opened meanwhile).
            if let Some(id) = existing {
                permitted(&st, &name, id, &app)?;
            }
            let c = st.colls.get_mut(&name).ok_or_else(|| Error::NoSuchObject("no such collection".into()))?;
            let k = c.open_mut().ok_or_else(|| Error::IsLocked("the collection is locked".into()))?;
            let (id, created) = match existing {
                Some(id) => {
                    let i = k.collection.get_mut(id).expect("found above");
                    i.label = label;
                    i.secret = plain;
                    i.content_type = secret.3.clone();
                    i.modified = now;
                    k.collection.modified = now;
                    (id, false)
                }
                None => {
                    let id = k.collection.add(&label, attrs, &secret.3, plain, now);
                    access::set_owner(k, id, &app);
                    (id, true)
                }
            };
            c.save().map_err(|e| failed(format!("saving the keyring: {e}")))?;
            (id, created)
        };
        let path = item_path(&name, id);
        if created {
            conn.object_server().at(path.as_str(), ItemObj { d: self.d.clone(), coll: name.clone(), id }).await?;
        }
        let bc = self.d.conn();
        signal(bc, &coll_path(&name), IFACE_COLLECTION, if created { "ItemCreated" } else { "ItemChanged" }, &path);
        if created {
            let items: Vec<OwnedObjectPath> = self.d.state().colls[&name].ids().into_iter().map(|i| opath(&item_path(&name, i))).collect();
            props_changed(bc, &coll_path(&name), IFACE_COLLECTION, vec![("Items", Value::from(items))]);
        }
        Ok((opath(&path), root()))
    }

    #[zbus(property)]
    async fn items(&self) -> Vec<OwnedObjectPath> {
        let Ok(name) = self.resolve() else { return Vec::new() };
        self.d.state().colls[&name].ids().into_iter().map(|i| opath(&item_path(&name, i))).collect()
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        let Ok(name) = self.resolve() else { return String::new() };
        self.d.state().colls[&name].label()
    }

    #[zbus(property)]
    async fn set_label(&mut self, value: String) -> zbus::fdo::Result<()> {
        let name = self.resolve().map_err(|_| zbus::fdo::Error::UnknownObject("no such collection".into()))?;
        let mut st = self.d.state();
        let c = st.colls.get_mut(&name).expect("resolved");
        let k = c.open_mut().ok_or_else(|| zbus::fdo::Error::AccessDenied("the collection is locked".into()))?;
        k.collection.label = value;
        k.collection.modified = store::now();
        c.save().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        let Ok(name) = self.resolve() else { return true };
        self.d.state().colls[&name].locked()
    }

    #[zbus(property)]
    async fn created(&self) -> u64 {
        let Ok(name) = self.resolve() else { return 0 };
        self.d.state().colls[&name].created()
    }

    #[zbus(property)]
    async fn modified(&self) -> u64 {
        let Ok(name) = self.resolve() else { return 0 };
        self.d.state().colls[&name].modified()
    }

    #[zbus(signal)]
    async fn item_created(emitter: &zbus::object_server::SignalEmitter<'_>, item: OwnedObjectPath) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn item_deleted(emitter: &zbus::object_server::SignalEmitter<'_>, item: OwnedObjectPath) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn item_changed(emitter: &zbus::object_server::SignalEmitter<'_>, item: OwnedObjectPath) -> zbus::Result<()>;
}

// ── Item ────────────────────────────────────────────────────────────────

pub struct ItemObj {
    pub d: Arc<Daemon>,
    pub coll: String,
    pub id: u64,
}

impl ItemObj {
    fn path(&self) -> String {
        item_path(&self.coll, self.id)
    }

    /// Run `f` on the unlocked item if `app` may change it (IsLocked / AccessDenied /
    /// NoSuchObject otherwise), deciding under the lock `f` runs with.
    fn with<T>(&self, app: &access::App, f: impl FnOnce(&mut store::Item) -> T) -> Result<T, Error> {
        let mut st = self.d.state();
        if st.colls.get(&self.coll).and_then(|c| c.open()).is_some_and(|k| k.collection.get(self.id).is_some()) {
            permitted(&st, &self.coll, self.id, app)?;
        }
        let c = st.colls.get_mut(&self.coll).ok_or_else(|| Error::NoSuchObject("no such item".into()))?;
        let k = c.open_mut().ok_or_else(|| Error::IsLocked("the item is locked".into()))?;
        let item = k.collection.get_mut(self.id).ok_or_else(|| Error::NoSuchObject("no such item".into()))?;
        Ok(f(item))
    }

    /// The calling app, after asking the user about it when needed. The decision is made by
    /// `permitted` under the lock the method then uses the item with.
    async fn settled(&self, conn: &zbus::Connection, sender: &str) -> access::App {
        let app = access::identify(&self.d, conn, sender).await;
        access::settle(&self.d, &app, &[(self.coll.clone(), self.id)]).await;
        app
    }

    /// A property setter's caller, settled (refused without a sender).
    async fn setter(&self, conn: &zbus::Connection, hdr: &Option<Header<'_>>) -> zbus::fdo::Result<access::App> {
        let caller = hdr.as_ref().map(sender).filter(|s| !s.is_empty()).ok_or_else(|| zbus::fdo::Error::AccessDenied("no caller".into()))?;
        Ok(self.settled(conn, &caller).await)
    }

    fn read<T>(&self, f: impl FnOnce(&store::Item) -> T) -> Option<T> {
        let st = self.d.state();
        st.colls.get(&self.coll)?.open()?.collection.get(self.id).map(f)
    }

    fn save_changed(&self, now: u64) -> Result<(), Error> {
        {
            let mut st = self.d.state();
            let c = st.colls.get_mut(&self.coll).ok_or_else(|| Error::NoSuchObject("no such item".into()))?;
            if let Some(k) = c.open_mut() {
                if let Some(i) = k.collection.get_mut(self.id) {
                    i.modified = now;
                }
                k.collection.modified = now;
            }
            c.save().map_err(|e| failed(format!("saving the keyring: {e}")))?;
        }
        signal(self.d.conn(), &coll_path(&self.coll), IFACE_COLLECTION, "ItemChanged", &self.path());
        Ok(())
    }
}

#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl ItemObj {
    async fn delete(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<OwnedObjectPath, Error> {
        let app = self.settled(conn, &sender(&hdr)).await;
        {
            let mut st = self.d.state();
            if !st.colls.contains_key(&self.coll) {
                return Err(Error::NoSuchObject("no such item".into()));
            }
            if st.colls[&self.coll].open().is_some_and(|k| k.collection.get(self.id).is_some()) {
                permitted(&st, &self.coll, self.id, &app)?;
            }
            let c = st.colls.get_mut(&self.coll).ok_or_else(|| Error::NoSuchObject("no such item".into()))?;
            let k = c.open_mut().ok_or_else(|| Error::IsLocked("the item is locked".into()))?;
            if !k.collection.remove(self.id, store::now()) {
                return Err(Error::NoSuchObject("no such item".into()));
            }
            c.save().map_err(|e| failed(format!("saving the keyring: {e}")))?;
        }
        let path = self.path();
        let bc = self.d.conn();
        signal(bc, &coll_path(&self.coll), IFACE_COLLECTION, "ItemDeleted", &path);
        let items: Vec<OwnedObjectPath> = self.d.state().colls.get(&self.coll).map(|c| c.ids()).unwrap_or_default().into_iter().map(|i| opath(&item_path(&self.coll, i))).collect();
        props_changed(bc, &coll_path(&self.coll), IFACE_COLLECTION, vec![("Items", Value::from(items))]);
        let server = conn.object_server().clone();
        let p = path.clone();
        // Not from inside this object's own call (its lock is held): after the reply.
        conn.executor()
            .spawn(
                async move {
                    let _ = server.remove::<ItemObj, _>(p.as_str()).await;
                },
                "remove item",
            )
            .detach();
        Ok(root())
    }

    /// One `(oayays)` value: a bare tuple would be sent as four values.
    async fn get_secret(&self, session: OwnedObjectPath, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<(WireSecret,), Error> {
        let caller = sender(&hdr);
        let app = self.settled(conn, &caller).await;
        let st = self.d.state();
        let c = st.colls.get(&self.coll).ok_or_else(|| Error::NoSuchObject("no such item".into()))?;
        let k = c.open().ok_or_else(|| Error::IsLocked("the item is locked".into()))?;
        let item = k.collection.get(self.id).ok_or_else(|| Error::NoSuchObject("no such item".into()))?;
        permitted(&st, &self.coll, self.id, &app)?;
        Ok((encode(&st, &caller, session.as_str(), &item.secret, &item.content_type)?,))
    }

    async fn set_secret(&self, secret: WireSecret, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<(), Error> {
        let caller = sender(&hdr);
        let app = self.settled(conn, &caller).await;
        let plain = decode(&self.d.state(), &caller, &secret)?;
        let ct = secret.3.clone();
        self.with(&app, move |i| {
            i.secret = plain;
            i.content_type = ct;
        })?;
        self.save_changed(store::now())
    }

    #[zbus(property)]
    async fn locked(&self) -> bool {
        let st = self.d.state();
        st.colls.get(&self.coll).is_none_or(|c| c.locked())
    }

    #[zbus(property)]
    async fn attributes(&self) -> HashMap<String, String> {
        self.read(|i| i.attributes.clone().into_iter().collect()).unwrap_or_default()
    }

    /// Changing another app's item is using it: asked like reading it.
    #[zbus(property)]
    async fn set_attributes(&mut self, value: HashMap<String, String>, #[zbus(header)] hdr: Option<Header<'_>>, #[zbus(connection)] conn: &zbus::Connection) -> zbus::fdo::Result<()> {
        let app = self.setter(conn, &hdr).await?;
        let v: BTreeMap<String, String> = value.into_iter().collect();
        self.with(&app, move |i| i.attributes = v).map_err(fdo_of)?;
        self.save_changed(store::now()).map_err(|e| zbus::fdo::Error::Failed(format!("{e:?}")))
    }

    #[zbus(property)]
    async fn label(&self) -> String {
        self.read(|i| i.label.clone()).unwrap_or_default()
    }

    /// The schema name (the xdg:schema attribute).
    #[zbus(property, name = "Type")]
    async fn item_type(&self) -> String {
        self.read(|i| i.attributes.get(SCHEMA_ATTR).cloned().unwrap_or_default()).unwrap_or_default()
    }

    #[zbus(property, name = "Type")]
    async fn set_item_type(&mut self, value: String, #[zbus(header)] hdr: Option<Header<'_>>, #[zbus(connection)] conn: &zbus::Connection) -> zbus::fdo::Result<()> {
        let app = self.setter(conn, &hdr).await?;
        self.with(&app, move |i| {
            if value.is_empty() {
                i.attributes.remove(SCHEMA_ATTR);
            } else {
                i.attributes.insert(SCHEMA_ATTR.to_string(), value);
            }
        })
        .map_err(fdo_of)?;
        self.save_changed(store::now()).map_err(|e| zbus::fdo::Error::Failed(format!("{e:?}")))
    }

    #[zbus(property)]
    async fn set_label(&mut self, value: String, #[zbus(header)] hdr: Option<Header<'_>>, #[zbus(connection)] conn: &zbus::Connection) -> zbus::fdo::Result<()> {
        let app = self.setter(conn, &hdr).await?;
        self.with(&app, move |i| i.label = value).map_err(fdo_of)?;
        self.save_changed(store::now()).map_err(|e| zbus::fdo::Error::Failed(format!("{e:?}")))
    }

    #[zbus(property)]
    async fn created(&self) -> u64 {
        self.read(|i| i.created).unwrap_or(0)
    }

    #[zbus(property)]
    async fn modified(&self) -> u64 {
        self.read(|i| i.modified).unwrap_or(0)
    }
}

// ── Session ─────────────────────────────────────────────────────────────

pub struct SessionObj {
    pub d: Arc<Daemon>,
    pub path: String,
}

#[zbus::interface(name = "org.freedesktop.Secret.Session")]
impl SessionObj {
    async fn close(&self, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<(), Error> {
        let caller = sender(&hdr);
        {
            let mut st = self.d.state();
            if !st.sessions.get(&self.path).is_some_and(|s| s.owner == caller) {
                return Err(Error::NoSession("not this caller's session".into()));
            }
            st.sessions.remove(&self.path);
        }
        let server = conn.object_server().clone();
        let p = self.path.clone();
        conn.executor()
            .spawn(
                async move {
                    let _ = server.remove::<SessionObj, _>(p.as_str()).await;
                },
                "remove session",
            )
            .detach();
        Ok(())
    }
}

// ── Prism's own: unlock with a known password ───────────────────────────

pub struct PrismObj {
    pub d: Arc<Daemon>,
}

impl PrismObj {
    /// Only Prism's own programs (`access::TRUSTED`: the lock screen, Settings, the PAM
    /// helper) may use this interface. Unlock and change answer whether a password is right,
    /// so any other caller could guess the login password here (with no faillock to stop it).
    async fn trusted_only(&self, conn: &zbus::Connection, hdr: &Header<'_>) -> Result<(), Error> {
        let app = access::identify(&self.d, conn, &sender(hdr)).await;
        if app.trusted {
            Ok(())
        } else {
            eprintln!("[prism-secretd] org.prism.Secret refused to {}", app.id);
            Err(fdo(zbus::fdo::Error::AccessDenied(format!("{} may not use Prism's keyring controls", app.name))))
        }
    }
}

#[zbus::interface(name = "org.prism.Secret")]
impl PrismObj {
    /// The apps with a remembered answer for an unlocked collection: (id, name, allowed).
    async fn list_access(&self, collection: OwnedObjectPath, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<Vec<(String, String, bool)>, Error> {
        self.trusted_only(conn, &hdr).await?;
        let st = self.d.state();
        let Some((name, None)) = st.resolve(collection.as_str()) else { return Err(Error::NoSuchObject("no such collection".into())) };
        let k = st.colls[&name].open().ok_or_else(|| Error::IsLocked("the collection is locked".into()))?;
        Ok(access::list(k))
    }

    /// Forget the answer for app `id` (it is asked again next time). No call can grant access:
    /// only the user's answer to the card does.
    async fn forget_access(&self, collection: OwnedObjectPath, id: String, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<bool, Error> {
        self.trusted_only(conn, &hdr).await?;
        let mut st = self.d.state();
        let Some((name, None)) = st.resolve(collection.as_str()) else { return Err(Error::NoSuchObject("no such collection".into())) };
        let c = st.colls.get_mut(&name).expect("resolved");
        let k = c.open_mut().ok_or_else(|| Error::IsLocked("the collection is locked".into()))?;
        let changed = access::forget(k, &id);
        if changed {
            c.save().map_err(|e| failed(format!("saving the keyring: {e}")))?;
        }
        Ok(changed)
    }

    /// Change the password of every collection that opens with `old` (the login password
    /// changed: pam_prism_keyring through `prism-secretd --change-password`). Both through one
    /// of the caller's sessions. Collections stay locked or unlocked as they were. Returns how
    /// many changed.
    async fn change_password(&self, old: WireSecret, new: WireSecret, #[zbus(header)] hdr: Header<'_>, #[zbus(connection)] conn: &zbus::Connection) -> Result<u32, Error> {
        self.trusted_only(conn, &hdr).await?;
        let caller = sender(&hdr);
        let (old, new) = {
            let st = self.d.state();
            (decode(&st, &caller, &old)?, decode(&st, &caller, &new)?)
        };
        if new.is_empty() {
            return Err(invalid("the new password is empty"));
        }
        let d = self.d.clone();
        Ok(blocking::unblock(move || prompt::change_password(&d, &old, &new)).await)
    }

    /// Unlock `collection` with a password the caller already has (the lock screen's), sent
    /// through one of the caller's sessions like any secret. True when it is unlocked now.
    async fn unlock_with_password(
        &self,
        collection: OwnedObjectPath,
        password: WireSecret,
        #[zbus(header)] hdr: Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> Result<bool, Error> {
        self.trusted_only(conn, &hdr).await?;
        let caller = sender(&hdr);
        let (name, pw) = {
            let st = self.d.state();
            let Some((name, None)) = st.resolve(collection.as_str()) else { return Err(Error::NoSuchObject("no such collection".into())) };
            if !st.colls[&name].locked() {
                return Ok(true);
            }
            (name, decode(&st, &caller, &password)?)
        };
        let d = self.d.clone();
        // Argon2 off the executor.
        let ok = blocking::unblock(move || prompt::try_unlock(&d, &name, &pw)).await;
        Ok(ok)
    }
}
