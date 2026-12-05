//! Phone calls (`kdeconnect.telephony`): the phone says when it rings, when a call is answered
//! ("talking") and when one was missed; the same packet with `isCancel` says that state ended.
//! Ringing shows a notification with Mute (`kdeconnect.telephony.request_mute` silences the
//! ringer); during a call the PC's media players are paused and, if asked, the sound muted, and
//! both are given back when the call ends (only the players we paused, only a mute we set).
//!
//! D-Bus and wpctl calls can block, so they run on one worker thread, never under the `Core`
//! lock, and in the order they were asked for.

use crate::core::Core;
use crate::notify::{self, Note};
use crate::packet::Packet;
use base64::Engine;
use prism_common::phone::phone_runtime_dir;
use serde_json::json;
use std::collections::HashSet;
use std::process::Command;
use std::sync::mpsc::{channel, Receiver, Sender};
use zbus::blocking::{fdo::DBusProxy, Connection, Proxy};

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
/// Contact pictures larger than this (base64 text) are not shown.
const MAX_THUMB: usize = 512 * 1024;

#[derive(Default)]
pub struct CallState {
    /// Devices whose call currently holds the media paused.
    in_call: HashSet<String>,
    worker: Option<Sender<Msg>>,
}

enum Msg {
    /// A call started: pause playing players, mute if asked.
    Start { mute: bool },
    /// The last call ended: give back what `Start` took.
    End,
}

pub fn handle(core: &mut Core, id: &str, p: &Packet) {
    let event = p.str("event").unwrap_or_default().to_string();
    let cancel = p.bool("isCancel");
    let Some(dev) = core.devices.get(id) else { return };
    let phone = dev.view.name.clone();
    let who = caller(p);

    // Notifications.
    if core.cfg.phone_call_notifications {
        match (event.as_str(), cancel) {
            ("ringing", false) => {
                let icon = thumbnail(id, p).unwrap_or_else(|| "call-start".into());
                notify::show(Note {
                    key: format!("call:{id}"),
                    app: phone.clone(),
                    summary: "Incoming call".into(),
                    body: who.clone(),
                    actions: vec![("mute".into(), "Mute".into())],
                    icon,
                    urgency: 2,
                });
            }
            ("missedCall", false) => {
                notify::close(&format!("call:{id}"));
                let icon = thumbnail(id, p).unwrap_or_else(|| "call-missed".into());
                notify::show(Note { key: format!("missed:{id}"), app: phone.clone(), summary: "Missed call".into(), body: who.clone(), actions: Vec::new(), icon, urgency: 1 });
            }
            // Answered or over: the ringing notice has done its job.
            ("talking", _) | ("ringing", true) => notify::close(&format!("call:{id}")),
            _ => {}
        }
    }

    // Media.
    let pause_on = match core.cfg.phone_call_pause.as_str() {
        "ringing" => &["ringing", "talking"][..],
        "talking" => &["talking"][..],
        _ => &[][..],
    };
    if matches!(event.as_str(), "ringing" | "talking") {
        if !cancel && pause_on.contains(&event.as_str()) {
            start(core, id);
        } else if cancel {
            end(core, id);
        }
    }
}

/// The user picked Mute on the ringing notification.
pub fn desktop_action(core: &mut Core, key: &str, action: &str) {
    if let (Some(id), "mute") = (key.strip_prefix("call:"), action) {
        core.send(id, Packet::new("kdeconnect.telephony.request_mute", json!({})));
    }
}

pub fn on_disconnected(core: &mut Core, id: &str) {
    notify::close(&format!("call:{id}"));
    end(core, id);
}

fn start(core: &mut Core, id: &str) {
    let mute = core.cfg.phone_call_mute;
    let calls = &mut core.plugins.calls;
    let first = calls.in_call.is_empty();
    if calls.in_call.insert(id.to_string()) && first {
        queue(calls, Msg::Start { mute });
    }
}

fn end(core: &mut Core, id: &str) {
    let calls = &mut core.plugins.calls;
    if calls.in_call.remove(id) && calls.in_call.is_empty() {
        queue(calls, Msg::End);
    }
}

fn queue(calls: &mut CallState, msg: Msg) {
    let tx = calls.worker.get_or_insert_with(|| {
        let (tx, rx) = channel();
        std::thread::spawn(move || worker(rx));
        tx
    });
    let _ = tx.send(msg);
}

/// "Name (number)", or whichever the phone sent (the app needs the Contacts permission for
/// names, the Phone and Call log ones for numbers).
fn caller(p: &Packet) -> String {
    let name = p.str("contactName").unwrap_or_default().trim();
    let number = p.str("phoneNumber").unwrap_or_default().trim();
    match (name.is_empty(), number.is_empty()) {
        (false, false) if name != number => format!("{name} ({number})"),
        (false, _) => name.to_string(),
        (true, false) => number.to_string(),
        (true, true) => "Unknown caller".into(),
    }
}

/// The contact's picture (`phoneThumbnail`, base64 JPEG) as a file for the notification icon.
fn thumbnail(id: &str, p: &Packet) -> Option<String> {
    let b64 = p.str("phoneThumbnail").filter(|s| !s.is_empty() && s.len() <= MAX_THUMB)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
    let safe: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect();
    let dir = phone_runtime_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("caller-{safe}.jpg"));
    std::fs::write(&path, bytes).ok()?;
    Some(path.to_string_lossy().into_owned())
}

fn worker(rx: Receiver<Msg>) {
    let conn = Connection::session().ok();
    // Players we paused, and whether we muted the sound.
    let mut paused: Vec<String> = Vec::new();
    let mut muted = false;
    for msg in rx {
        match msg {
            Msg::Start { mute } => {
                if let Some(conn) = &conn {
                    for bus in players(conn) {
                        if status(conn, &bus).as_deref() == Some("Playing") && call(conn, &bus, "Pause") {
                            paused.push(bus);
                        }
                    }
                }
                if mute && !muted && matches!(prism_common::hardware::get_volume(), Ok((_, false))) {
                    muted = set_mute(true);
                }
                eprintln!("[prism-phoned] call: paused {} player(s){}", paused.len(), if muted { ", muted" } else { "" });
            }
            Msg::End => {
                if let Some(conn) = &conn {
                    for bus in paused.drain(..) {
                        // Only what is still paused: a player the user stopped or started
                        // again during the call is left alone.
                        if status(conn, &bus).as_deref() == Some("Paused") {
                            call(conn, &bus, "Play");
                        }
                    }
                }
                paused.clear();
                if muted {
                    set_mute(false);
                    muted = false;
                }
                eprintln!("[prism-phoned] call ended: media given back");
            }
        }
    }
}

fn players(conn: &Connection) -> Vec<String> {
    let Ok(dbus) = DBusProxy::new(conn) else { return Vec::new() };
    dbus.list_names().map(|names| names.into_iter().map(|n| n.to_string()).filter(|n| n.starts_with(MPRIS_PREFIX)).collect()).unwrap_or_default()
}

fn player(conn: &Connection, bus: &str) -> Option<Proxy<'static>> {
    Proxy::new(conn, bus.to_string(), MPRIS_PATH, PLAYER_IFACE).ok()
}

fn status(conn: &Connection, bus: &str) -> Option<String> {
    player(conn, bus)?.get_property::<String>("PlaybackStatus").ok()
}

fn call(conn: &Connection, bus: &str, method: &str) -> bool {
    player(conn, bus).is_some_and(|p| p.call_method(method, &()).is_ok())
}

fn set_mute(on: bool) -> bool {
    Command::new("wpctl").args(["set-mute", "@DEFAULT_AUDIO_SINK@", if on { "1" } else { "0" }]).status().is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(body: serde_json::Value) -> Packet {
        Packet::new("kdeconnect.telephony", body)
    }

    #[test]
    fn caller_names() {
        assert_eq!(caller(&packet(json!({"contactName": "Ana", "phoneNumber": "+1 555"}))), "Ana (+1 555)");
        assert_eq!(caller(&packet(json!({"contactName": "+1 555", "phoneNumber": "+1 555"}))), "+1 555");
        assert_eq!(caller(&packet(json!({"phoneNumber": "+1 555"}))), "+1 555");
        assert_eq!(caller(&packet(json!({"event": "ringing"}))), "Unknown caller");
    }

    #[test]
    fn thumbnail_rejects_junk() {
        assert!(thumbnail("dev", &packet(json!({"phoneThumbnail": "not base64!"}))).is_none());
        assert!(thumbnail("dev", &packet(json!({}))).is_none());
    }
}
