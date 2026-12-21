//! System data folders beyond the FHS ones. NixOS has no /usr/share: installed packages are linked
//! into /run/current-system/sw/share (and per-user profiles), which XDG_DATA_DIRS lists. Checks for
//! installed files (D-Bus services, wayland-sessions) go through here instead of naming /usr/share.

use std::path::{Path, PathBuf};

/// NixOS's system profile.
pub const NIX_SYSTEM_SHARE: &str = "/run/current-system/sw/share";

/// Shared data folders, most specific first: XDG_DATA_DIRS, the NixOS system profile, then
/// /usr/local/share and /usr/share. No duplicates.
pub fn data_dirs() -> Vec<PathBuf> {
    let env = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let mut out: Vec<PathBuf> = Vec::new();
    let fixed = [NIX_SYSTEM_SHARE, "/usr/local/share", "/usr/share"];
    for d in env.split(':').filter(|s| !s.is_empty()).chain(fixed) {
        let p = PathBuf::from(d);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `rel` (e.g. "dbus-1/services/x.service") in the first data folder that has it.
pub fn find_data(rel: &str) -> Option<PathBuf> {
    data_dirs().into_iter().map(|d| d.join(rel)).find(|p| p.exists())
}

/// Whether a session-bus service file for `name` is installed system-wide.
pub fn dbus_service(name: &str) -> bool {
    find_data(&format!("dbus-1/services/{name}.service")).is_some()
}

/// Whether this system is NixOS.
pub fn is_nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
}

/// A program by name in the system's bin folders (FHS, then NixOS's system and per-user profiles).
pub fn system_bin(name: &str) -> Option<PathBuf> {
    let user = std::env::var("USER").unwrap_or_default();
    ["/usr/bin".to_string(), "/usr/local/bin".to_string(), "/run/current-system/sw/bin".to_string(), format!("/etc/profiles/per-user/{user}/bin")]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dirs_end_with_fhs_and_have_no_duplicates() {
        let d = data_dirs();
        assert!(d.contains(&PathBuf::from("/usr/share")) && d.contains(&PathBuf::from(NIX_SYSTEM_SHARE)));
        let mut s = d.clone();
        s.sort();
        s.dedup();
        assert_eq!(s.len(), d.len());
    }
}
