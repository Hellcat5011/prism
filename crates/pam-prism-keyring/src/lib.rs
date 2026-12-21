//! pam_prism_keyring.so: unlock Prism's keyring with the login password.
//!
//! ```text
//! auth     optional  pam_prism_keyring.so   # after the module that checks the password
//! session  optional  pam_prism_keyring.so
//! password optional  pam_prism_keyring.so   # after the one that changes it
//! ```
//!
//! `auth` keeps a copy of the password the stack accepted (PAM data, wiped when PAM drops it).
//! `open_session`, for a user who switched to Prism's keyring, hands it to a detached
//! `prism-secretd --login-unlock` running as that user through a pipe, and returns at once; the
//! helper waits for the user's bus and unlocks. `chauthtok` hands "old\0new" to
//! `prism-secretd --change-password` the same way.
//!
//! It must never stand between a user and a login:
//! * every entry point returns PAM_IGNORE, whatever happens (and catches any panic);
//! * it never prompts, never prints, never waits for the helper (the pipe write is non-blocking
//!   and smaller than a pipe's buffer; the only wait is for a child that exits right away);
//! * between fork and exec only async-signal-safe calls (raw syscalls), everything prepared
//!   before the fork; the helper runs with the user's ids only (exec as root never happens:
//!   a failed drop exits the child);
//! * no environment variable is read (outside the test build): a setuid program's environment
//!   is the caller's.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::panic::AssertUnwindSafe;
use std::ptr::{null, null_mut};

type PamHandle = c_void;

const PAM_SUCCESS: c_int = 0;
const PAM_IGNORE: c_int = 25;
const PAM_USER: c_int = 2;
const PAM_AUTHTOK: c_int = 6;
const PAM_OLDAUTHTOK: c_int = 7;
const PAM_PRELIM_CHECK: c_int = 0x4000;
const PAM_UPDATE_AUTHTOK: c_int = 0x2000;

const DATA: &CStr = c"prism-keyring-authtok";
/// Longer passwords are not handled (the helper reads at most this much).
const MAX_PW: usize = 4096;
/// Root's prism-secretd: the package's, else NixOS's system profile (a symlink into the store,
/// resolved first).
const HELPERS: [&str; 2] = ["/usr/bin/prism-secretd", "/run/current-system/sw/bin/prism-secretd"];

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_get_item(pamh: *const PamHandle, item_type: c_int, item: *mut *const c_void) -> c_int;
    fn pam_set_data(pamh: *mut PamHandle, name: *const c_char, data: *mut c_void, cleanup: Option<extern "C" fn(*mut PamHandle, *mut c_void, c_int)>) -> c_int;
    fn pam_get_data(pamh: *const PamHandle, name: *const c_char, data: *mut *const c_void) -> c_int;
}

/// Bytes wiped when dropped.
struct Secret(Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        for b in self.0.iter_mut() {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Run `f`, never letting a panic out (and never printing one).
fn guard(f: impl FnOnce() -> c_int) -> c_int {
    static QUIET: std::sync::Once = std::sync::Once::new();
    // This hook belongs to this library's own copy of std, not to the host program.
    QUIET.call_once(|| std::panic::set_hook(Box::new(|_| {})));
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(PAM_IGNORE)
}

fn log(msg: &CStr) {
    unsafe { libc::syslog(libc::LOG_AUTHPRIV | libc::LOG_INFO, c"pam_prism_keyring: %s".as_ptr(), msg.as_ptr()) };
}

/// A string item (user, password) as bytes.
fn item(pamh: *const PamHandle, kind: c_int) -> Option<Secret> {
    let mut p: *const c_void = null();
    if unsafe { pam_get_item(pamh, kind, &mut p) } != PAM_SUCCESS || p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p as *const c_char) }.to_bytes();
    Some(Secret(s.to_vec()))
}

extern "C" fn cleanup(_pamh: *mut PamHandle, data: *mut c_void, _status: c_int) {
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data as *mut Secret) });
    }
}

fn authenticate(pamh: *mut PamHandle) -> c_int {
    let Some(tok) = item(pamh, PAM_AUTHTOK) else { return PAM_IGNORE };
    if tok.0.is_empty() || tok.0.len() > MAX_PW {
        return PAM_IGNORE;
    }
    let p = Box::into_raw(Box::new(tok)) as *mut c_void;
    if unsafe { pam_set_data(pamh, DATA.as_ptr(), p, Some(cleanup)) } != PAM_SUCCESS {
        cleanup(pamh, p, 0);
    }
    PAM_IGNORE
}

fn open_session(pamh: *mut PamHandle) -> c_int {
    let mut p: *const c_void = null();
    if unsafe { pam_get_data(pamh, DATA.as_ptr(), &mut p) } != PAM_SUCCESS || p.is_null() {
        return PAM_IGNORE;
    }
    let pw = unsafe { &*(p as *const Secret) };
    if let Some(user) = item(pamh, PAM_USER) {
        spawn_helper(&user.0, c"--login-unlock", &pw.0);
    }
    // Used once: dropped (and wiped) now.
    unsafe { pam_set_data(pamh, DATA.as_ptr(), null_mut(), None) };
    PAM_IGNORE
}

fn chauthtok(pamh: *mut PamHandle, flags: c_int) -> c_int {
    if flags & PAM_PRELIM_CHECK != 0 || flags & PAM_UPDATE_AUTHTOK == 0 {
        return PAM_IGNORE;
    }
    let (Some(user), Some(old), Some(new)) = (item(pamh, PAM_USER), item(pamh, PAM_OLDAUTHTOK), item(pamh, PAM_AUTHTOK)) else { return PAM_IGNORE };
    if old.0.is_empty() || new.0.is_empty() || old.0.len() > MAX_PW || new.0.len() > MAX_PW || old.0 == new.0 {
        return PAM_IGNORE;
    }
    let mut payload = Secret(Vec::with_capacity(old.0.len() + 1 + new.0.len()));
    payload.0.extend_from_slice(&old.0);
    payload.0.push(0);
    payload.0.extend_from_slice(&new.0);
    spawn_helper(&user.0, c"--change-password", &payload.0);
    PAM_IGNORE
}

// ── The helper ──────────────────────────────────────────────────────────

struct User {
    uid: libc::uid_t,
    gid: libc::gid_t,
    home: Vec<u8>,
}

fn lookup(name: &CStr) -> Option<User> {
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::passwd = null_mut();
    let mut buf = vec![0 as c_char; 16384];
    let r = unsafe { libc::getpwnam_r(name.as_ptr(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if r != 0 || out.is_null() || pw.pw_dir.is_null() {
        return None;
    }
    let home = unsafe { CStr::from_ptr(pw.pw_dir) }.to_bytes().to_vec();
    Some(User { uid: pw.pw_uid, gid: pw.pw_gid, home })
}

fn join(base: &[u8], rest: &str) -> Vec<u8> {
    let mut v = base.to_vec();
    v.extend_from_slice(rest.as_bytes());
    v
}

/// `path` is a regular file owned by `uid` (or root), not reached through a symlink at its end.
fn owned_file(path: &[u8], uid: libc::uid_t) -> bool {
    let Ok(c) = CString::new(path) else { return false };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::lstat(c.as_ptr(), &mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFREG && (st.st_uid == uid || st.st_uid == 0) }
}

/// The user's home, the folder that holds the switch state, the runtime dir and the helper.
#[cfg(not(feature = "test-hooks"))]
fn places(u: &User) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let runtime = format!("/run/user/{}", u.uid).into_bytes();
    (u.home.clone(), runtime, helper_path(u))
}

#[cfg(feature = "test-hooks")]
fn places(u: &User) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let get = |k: &str| std::env::var_os(k).map(|v| std::os::unix::ffi::OsStrExt::as_bytes(v.as_os_str()).to_vec());
    let home = get("PRISM_PAM_TEST_HOME").unwrap_or_else(|| u.home.clone());
    let runtime = get("PRISM_PAM_TEST_RUNTIME").unwrap_or_else(|| format!("/run/user/{}", u.uid).into_bytes());
    let helper = get("PRISM_PAM_TEST_HELPER").unwrap_or_else(|| helper_path(u));
    (home, runtime, helper)
}

/// The largest unit file read.
const MAX_UNIT: usize = 16 * 1024;

/// The contents of `path` if it is a regular file owned by `uid` (or root), at most
/// `MAX_UNIT` bytes. The file is the user's and this runs as root: opened without following a
/// symlink at its end and without blocking (a FIFO), checked on the open file (not by name, so
/// it cannot be swapped after the check), and read no further than the limit.
fn read_owned(path: &[u8], uid: libc::uid_t) -> Option<Vec<u8>> {
    let c = CString::new(path).ok()?;
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOCTTY) };
    if fd < 0 {
        return None;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::fstat(fd, &mut st) } == 0
        && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && (st.st_uid == uid || st.st_uid == 0)
        && (st.st_size as u64) <= MAX_UNIT as u64;
    let mut out = Vec::new();
    if ok {
        let mut buf = vec![0u8; MAX_UNIT + 1];
        let mut n = 0;
        while n < buf.len() {
            let k = unsafe { libc::read(fd, buf[n..].as_mut_ptr() as *mut c_void, buf.len() - n) };
            if k > 0 {
                n += k as usize;
            } else if k < 0 && unsafe { *libc::__errno_location() } == libc::EINTR {
                continue;
            } else {
                break;
            }
        }
        buf.truncate(n);
        out = buf;
    }
    unsafe { libc::close(fd) };
    (ok && out.len() <= MAX_UNIT).then_some(out)
}

/// Root's prism-secretd (`HELPERS`), else the ExecStart of the user's prism-secretd unit (written
/// by the switch; only ever run with the user's own ids).
fn helper_path(u: &User) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    for h in HELPERS {
        let Ok(real) = std::fs::canonicalize(h) else { continue };
        let real = real.as_os_str().as_bytes();
        if owned_file(real, 0) {
            return real.to_vec();
        }
    }
    let unit = join(&u.home, "/.config/systemd/user/prism-secretd.service");
    let Some(text) = read_owned(&unit, u.uid) else { return Vec::new() };
    text.split(|b| *b == b'\n')
        .find_map(|l| l.strip_prefix(b"ExecStart="))
        .map(|v| v.split(|b| *b == b' ').next().unwrap_or(b"").to_vec())
        .filter(|p| p.first() == Some(&b'/'))
        .unwrap_or_default()
}

fn cstring(parts: &[&[u8]]) -> Option<CString> {
    CString::new(parts.concat()).ok()
}

/// Start `helper mode` as `user`, detached, with `payload` on its stdin. Returns at once.
fn spawn_helper(user: &[u8], mode: &CStr, payload: &[u8]) {
    let Ok(name) = CString::new(user) else { return };
    let Some(u) = lookup(&name) else { return };
    let (home, runtime, helper) = places(&u);
    // Only for a user who switched to Prism's keyring.
    if !owned_file(&join(&home, "/.local/state/prism/keyring-switch"), u.uid) {
        return;
    }
    if helper.is_empty() || !owned_file(&helper, u.uid) {
        log(c"prism-secretd not found");
        return;
    }
    let euid = unsafe { libc::geteuid() };
    let root = euid == 0;
    if !root && euid != u.uid {
        return;
    }
    // Everything the child needs, made before the fork.
    let mut groups = vec![0 as libc::gid_t; 256];
    let mut n: c_int = groups.len() as c_int;
    if unsafe { libc::getgrouplist(name.as_ptr(), u.gid, groups.as_mut_ptr(), &mut n) } < 0 {
        n = 1;
        groups[0] = u.gid;
    }
    let (Some(path), Some(h), Some(us), Some(ln), Some(rt), Some(bus)) = (
        cstring(&[&helper]),
        cstring(&[b"HOME=", &home]),
        cstring(&[b"USER=", user]),
        cstring(&[b"LOGNAME=", user]),
        cstring(&[b"XDG_RUNTIME_DIR=", &runtime]),
        cstring(&[b"DBUS_SESSION_BUS_ADDRESS=unix:path=", &runtime, b"/bus"]),
    ) else {
        return;
    };
    let Some(home_c) = cstring(&[&home]) else { return };
    let pathenv = c"PATH=/usr/local/bin:/usr/bin:/bin:/run/current-system/sw/bin";
    let argv = [path.as_ptr(), mode.as_ptr(), null()];
    let envp = [h.as_ptr(), us.as_ptr(), ln.as_ptr(), rt.as_ptr(), bus.as_ptr(), pathenv.as_ptr(), null()];
    let devnull = c"/dev/null";
    let mut empty: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe { libc::sigemptyset(&mut empty) };
    let mut fds = [0 as c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return;
    }
    let (r, w) = (fds[0], fds[1]);
    let (uid, gid) = (u.uid, u.gid);
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        unsafe {
            libc::close(r);
            libc::close(w);
        }
        return;
    }
    if pid == 0 {
        // Child: async-signal-safe calls only, then exec or _exit.
        unsafe {
            libc::setsid();
            if libc::fork() != 0 {
                libc::_exit(0);
            }
            libc::sigprocmask(libc::SIG_SETMASK, &empty, null_mut());
            // The pipe onto stdin. When it already is fd 0 (the host had stdin closed), dup2
            // would leave its close-on-exec flag set: clear it instead.
            if r == 0 {
                if libc::fcntl(0, libc::F_SETFD, 0) < 0 {
                    libc::_exit(1);
                }
            } else if libc::dup2(r, 0) < 0 {
                libc::_exit(1);
            }
            let nul = libc::open(devnull.as_ptr(), libc::O_WRONLY);
            if nul >= 0 {
                libc::dup2(nul, 1);
                libc::dup2(nul, 2);
            }
            libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
            // As root: drop to the user (groups first, uid last); any failure ends the child.
            if root
                && (libc::syscall(libc::SYS_setgroups, n as libc::size_t, groups.as_ptr()) != 0
                    || libc::syscall(libc::SYS_setresgid, gid, gid, gid) != 0
                    || libc::syscall(libc::SYS_setresuid, uid, uid, uid) != 0)
            {
                libc::_exit(1);
            }
            if libc::getuid() != uid || libc::geteuid() != uid || libc::getgid() != gid || libc::getegid() != gid {
                libc::_exit(1);
            }
            libc::chdir(home_c.as_ptr());
            libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
            libc::_exit(1);
        }
    }
    // Parent: the password into the pipe without ever blocking, then the intermediate child
    // (it exits right after its fork).
    unsafe {
        libc::close(r);
        let fl = libc::fcntl(w, libc::F_GETFL);
        libc::fcntl(w, libc::F_SETFL, fl | libc::O_NONBLOCK);
        let mut off = 0;
        while off < payload.len() {
            let k = libc::write(w, payload[off..].as_ptr() as *const c_void, payload.len() - off);
            if k > 0 {
                off += k as usize;
            } else if k < 0 && *libc::__errno_location() == libc::EINTR {
                continue;
            } else {
                break;
            }
        }
        libc::close(w);
        let mut status = 0;
        while libc::waitpid(pid, &mut status, 0) < 0 && *libc::__errno_location() == libc::EINTR {}
    }
    drop(groups);
}

// ── PAM entry points ────────────────────────────────────────────────────

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_authenticate(pamh: *mut PamHandle, _flags: c_int, _argc: c_int, _argv: *const *const c_char) -> c_int {
    guard(|| authenticate(pamh))
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_setcred(_pamh: *mut PamHandle, _flags: c_int, _argc: c_int, _argv: *const *const c_char) -> c_int {
    PAM_IGNORE
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_open_session(pamh: *mut PamHandle, _flags: c_int, _argc: c_int, _argv: *const *const c_char) -> c_int {
    guard(|| open_session(pamh))
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_close_session(_pamh: *mut PamHandle, _flags: c_int, _argc: c_int, _argv: *const *const c_char) -> c_int {
    PAM_IGNORE
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_acct_mgmt(_pamh: *mut PamHandle, _flags: c_int, _argc: c_int, _argv: *const *const c_char) -> c_int {
    PAM_IGNORE
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_chauthtok(pamh: *mut PamHandle, flags: c_int, _argc: c_int, _argv: *const *const c_char) -> c_int {
    guard(|| chauthtok(pamh, flags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_file_read_safely() {
        let dir = std::env::temp_dir().join(format!("pam-prism-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let me = unsafe { libc::getuid() };
        let path = |n: &str| std::os::unix::ffi::OsStrExt::as_bytes(dir.join(n).as_os_str()).to_vec();
        std::fs::write(dir.join("unit"), "ExecStart=/usr/bin/prism-secretd\n").unwrap();
        assert_eq!(read_owned(&path("unit"), me).as_deref(), Some(&b"ExecStart=/usr/bin/prism-secretd\n"[..]));
        // Not another user's file.
        assert!(read_owned(&path("unit"), me + 1).is_none() || me == 0);
        // Not through a symlink at the end, not past the size limit.
        std::os::unix::fs::symlink(dir.join("unit"), dir.join("link")).unwrap();
        assert!(read_owned(&path("link"), me).is_none());
        std::fs::write(dir.join("big"), vec![b'x'; MAX_UNIT + 1]).unwrap();
        assert!(read_owned(&path("big"), me).is_none());
        // A FIFO neither blocks nor counts.
        let fifo = CString::new(path("fifo")).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(read_owned(&path("fifo"), me).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
