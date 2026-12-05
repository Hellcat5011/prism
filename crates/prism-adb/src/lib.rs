//! Prism's own ADB client (no adb binary): USB and Wireless debugging (pairing with a code,
//! TLS connections, mDNS discovery), streams, shell and push. Used by prism-mirror.

pub mod conn;
pub mod key;
pub mod mdns;
pub mod message;
pub mod pair;
pub mod tls;
pub mod usb;

pub use conn::{Connection, DeviceInfo, Stream, StreamWriter};
pub use key::AdbKey;
