//! How the Phone card's Messages page sorts conversations: Inbox, Archived and Blocked, plus
//! read marks and deleted conversations. All of it is Prism's own: the phone is never asked to
//! change anything (KDE Connect cannot), so the phone keeps every message.
//!
//! Kept per phone in `$XDG_DATA_HOME/prism/sms-folders.json` (owner-only): thread ids with the
//! date of the newest message they covered, and blocked numbers as `sms_address_key`s. A newer
//! message brings an archived or deleted conversation back to the Inbox; a blocked number's
//! conversations stay in Blocked.

use prism_common::phone::{sms_address_key, SmsMessage};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    Inbox,
    Archived,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmsOp {
    Read,
    Unread,
    Archive,
    Unarchive,
    Block,
    Unblock,
    Delete,
}

/// One phone's marks. Thread ids map to the newest message date (Unix ms) the mark covered.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Marks {
    pub archived: BTreeMap<i64, i64>,
    pub deleted: BTreeMap<i64, i64>,
    /// Read here up to this date (the phone's own read flag is not changed).
    pub read: BTreeMap<i64, i64>,
    /// Marked unread here, until opened.
    pub unread: BTreeSet<i64>,
    /// Blocked numbers (`sms_address_key`).
    pub blocked: BTreeSet<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
struct File {
    devices: BTreeMap<String, Marks>,
}

fn path() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share"));
    data.join("prism/sms-folders.json")
}

fn read_file() -> File {
    std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The marks of one phone.
pub fn load(device: &str) -> Marks {
    read_file().devices.remove(device).unwrap_or_default()
}

/// Save one phone's marks (others are kept). Written to a temporary file and renamed.
pub fn save(device: &str, marks: &Marks) {
    let mut f = read_file();
    if *marks == Marks::default() {
        f.devices.remove(device);
    } else {
        f.devices.insert(device.to_string(), marks.clone());
    }
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("json.tmp");
    let ok = serde_json::to_vec_pretty(&f).ok().is_some_and(|b| prism_common::clipboard::write_private(&tmp, &b).is_ok()) && std::fs::rename(&tmp, &p).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        eprintln!("[prism-ui] cannot save {}", p.display());
    }
}

impl Marks {
    /// Every address of the conversation is blocked.
    pub fn is_blocked(&self, m: &SmsMessage) -> bool {
        !m.addresses.is_empty() && m.addresses.iter().all(|a| self.blocked.contains(&sms_address_key(a)))
    }

    /// Where a conversation (its newest message) belongs; None = deleted.
    pub fn folder(&self, m: &SmsMessage) -> Option<Folder> {
        if self.deleted.get(&m.thread_id).is_some_and(|d| m.date_ms <= *d) {
            return None;
        }
        Some(if self.is_blocked(m) {
            Folder::Blocked
        } else if self.archived.get(&m.thread_id).is_some_and(|d| m.date_ms <= *d) {
            Folder::Archived
        } else {
            Folder::Inbox
        })
    }

    pub fn unread(&self, m: &SmsMessage) -> bool {
        self.unread.contains(&m.thread_id) || (m.kind == 1 && !m.read && self.read.get(&m.thread_id).is_none_or(|d| m.date_ms > *d))
    }

    /// Apply an action to a conversation (its newest message).
    pub fn apply(&mut self, m: &SmsMessage, op: SmsOp) {
        let (tid, date) = (m.thread_id, m.date_ms);
        match op {
            SmsOp::Read => {
                self.unread.remove(&tid);
                self.read.insert(tid, date);
            }
            SmsOp::Unread => {
                self.unread.insert(tid);
            }
            SmsOp::Archive => {
                self.archived.insert(tid, date);
            }
            SmsOp::Unarchive => {
                self.archived.remove(&tid);
            }
            SmsOp::Block => {
                self.blocked.extend(m.addresses.iter().map(|a| sms_address_key(a)).filter(|k| !k.is_empty()));
                self.archived.remove(&tid);
            }
            SmsOp::Unblock => {
                for a in &m.addresses {
                    self.blocked.remove(&sms_address_key(a));
                }
            }
            SmsOp::Delete => {
                self.deleted.insert(tid, date);
                self.archived.remove(&tid);
                self.read.remove(&tid);
                self.unread.remove(&tid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(tid: i64, from: &str, date: i64, read: bool) -> SmsMessage {
        SmsMessage { uid: date, thread_id: tid, addresses: vec![from.into()], body: "hi".into(), date_ms: date, kind: 1, read, ..Default::default() }
    }

    #[test]
    fn folders_follow_marks_and_newer_messages() {
        let mut k = Marks::default();
        let a = msg(1, "+1 555 010 2000", 100, false);
        assert_eq!(k.folder(&a), Some(Folder::Inbox));
        assert!(k.unread(&a));
        k.apply(&a, SmsOp::Read);
        assert!(!k.unread(&a));
        k.apply(&a, SmsOp::Unread);
        assert!(k.unread(&a));
        k.apply(&a, SmsOp::Archive);
        assert_eq!(k.folder(&a), Some(Folder::Archived));
        // A newer message brings it back.
        let a2 = msg(1, "+1 555 010 2000", 200, false);
        assert_eq!(k.folder(&a2), Some(Folder::Inbox));
        k.apply(&a2, SmsOp::Delete);
        assert_eq!(k.folder(&a2), None);
        assert_eq!(k.folder(&msg(1, "5550102000", 300, false)), Some(Folder::Inbox));
    }

    #[test]
    fn blocked_numbers_stay_blocked() {
        let mut k = Marks::default();
        let s = msg(2, "+44 7700 900123", 100, false);
        k.apply(&s, SmsOp::Block);
        assert_eq!(k.folder(&s), Some(Folder::Blocked));
        // Same number written differently, later, in another thread.
        assert_eq!(k.folder(&msg(9, "07700900123", 500, false)), Some(Folder::Blocked));
        // A group with one blocked member is not blocked.
        let mut g = msg(3, "07700900123", 100, false);
        g.addresses.push("5550102000".into());
        assert_eq!(k.folder(&g), Some(Folder::Inbox));
        k.apply(&s, SmsOp::Delete);
        assert_eq!(k.folder(&s), None);
        assert_eq!(k.folder(&msg(2, "07700900123", 600, false)), Some(Folder::Blocked));
        k.apply(&s, SmsOp::Unblock);
        assert_eq!(k.folder(&msg(2, "07700900123", 600, false)), Some(Folder::Inbox));
    }
}
