//! Test-only PAM module (never installed): asks the application's conversation for the
//! password ("password"), or for the old and new one ("old", "new") when changing it, and sets
//! PAM_AUTHTOK / PAM_OLDAUTHTOK, as pam_unix does.

use std::ffi::{c_char, c_int, c_void, CString};
use std::ptr::null;

const PAM_SUCCESS: c_int = 0;
const PAM_AUTH_ERR: c_int = 7;
const PAM_CONV: c_int = 5;
const PAM_AUTHTOK: c_int = 6;
const PAM_OLDAUTHTOK: c_int = 7;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_UPDATE_AUTHTOK: c_int = 0x2000;

#[repr(C)]
struct Message {
    style: c_int,
    msg: *const c_char,
}
#[repr(C)]
struct Response {
    resp: *mut c_char,
    code: c_int,
}
#[repr(C)]
struct Conv {
    conv: extern "C" fn(c_int, *mut *const Message, *mut *mut Response, *mut c_void) -> c_int,
    data: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_get_item(pamh: *const c_void, t: c_int, item: *mut *const c_void) -> c_int;
    fn pam_set_item(pamh: *mut c_void, t: c_int, item: *const c_void) -> c_int;
}

fn ask(pamh: *mut c_void, prompt: &str) -> Option<CString> {
    let mut c: *const c_void = null();
    if unsafe { pam_get_item(pamh, PAM_CONV, &mut c) } != PAM_SUCCESS || c.is_null() {
        return None;
    }
    let conv = unsafe { &*(c as *const Conv) };
    let p = CString::new(prompt).ok()?;
    let m = Message { style: PAM_PROMPT_ECHO_OFF, msg: p.as_ptr() };
    let mut mp: *const Message = &m;
    let mut r: *mut Response = std::ptr::null_mut();
    if (conv.conv)(1, &mut mp, &mut r, conv.data) != PAM_SUCCESS || r.is_null() {
        return None;
    }
    let resp = unsafe { (*r).resp };
    let out = (!resp.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(resp) }.to_owned());
    unsafe {
        if !resp.is_null() {
            libc::free(resp as *mut c_void);
        }
        libc::free(r as *mut c_void);
    }
    out
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_authenticate(pamh: *mut c_void, _f: c_int, _c: c_int, _v: *const *const c_char) -> c_int {
    match ask(pamh, "password") {
        Some(pw) => unsafe { pam_set_item(pamh, PAM_AUTHTOK, pw.as_ptr() as *const c_void) },
        None => PAM_AUTH_ERR,
    }
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_setcred(_p: *mut c_void, _f: c_int, _c: c_int, _v: *const *const c_char) -> c_int {
    PAM_SUCCESS
}

/// # Safety
/// Called by libpam with its handle and arguments.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_sm_chauthtok(pamh: *mut c_void, flags: c_int, _c: c_int, _v: *const *const c_char) -> c_int {
    if flags & PAM_UPDATE_AUTHTOK == 0 {
        return PAM_SUCCESS;
    }
    let (Some(old), Some(new)) = (ask(pamh, "old"), ask(pamh, "new")) else { return PAM_AUTH_ERR };
    unsafe {
        pam_set_item(pamh, PAM_OLDAUTHTOK, old.as_ptr() as *const c_void);
        pam_set_item(pamh, PAM_AUTHTOK, new.as_ptr() as *const c_void)
    }
}
