//! Stage B driver (never installed on a real system): `pam_login <service> <user> <hold seconds>`
//! with the password on stdin runs pam_start, authenticate, acct_mgmt, setcred, open_session,
//! holds the session, then close_session, setcred(delete) and pam_end: what login and greetd
//! do. `pam_login --chauthtok <service> <user>` with "old\nnew" on stdin changes the password.
//! Prints "<step> <rc> <seconds>" per call.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::Read;
use std::time::Instant;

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
    fn pam_start(service: *const c_char, user: *const c_char, conv: *const Conv, pamh: *mut *mut c_void) -> c_int;
    fn pam_set_item(pamh: *mut c_void, t: c_int, item: *const c_void) -> c_int;
    fn pam_authenticate(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_acct_mgmt(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_setcred(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_open_session(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_close_session(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_chauthtok(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut c_void, status: c_int) -> c_int;
}

const PAM_TTY: c_int = 3;
const PAM_ESTABLISH_CRED: c_int = 0x2;
const PAM_DELETE_CRED: c_int = 0x4;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;

/// Answers in order for hidden prompts (passwords); echoed prompts get the user name.
struct Answers {
    hidden: std::cell::RefCell<std::collections::VecDeque<CString>>,
    user: CString,
}

extern "C" fn conv(n: c_int, msgs: *mut *const Message, resp: *mut *mut Response, data: *mut c_void) -> c_int {
    let a = unsafe { &*(data as *const Answers) };
    unsafe {
        let out = libc::calloc(n as usize, std::mem::size_of::<Response>()) as *mut Response;
        for i in 0..n as usize {
            let m = &**msgs.add(i);
            let text = CStr::from_ptr(m.msg).to_string_lossy();
            let answer = match m.style {
                PAM_PROMPT_ECHO_OFF => a.hidden.borrow_mut().pop_front(),
                PAM_PROMPT_ECHO_ON => Some(a.user.clone()),
                _ => {
                    eprintln!("message: {text}");
                    None
                }
            };
            if let Some(v) = answer {
                (*out.add(i)).resp = libc::strdup(v.as_ptr());
            }
        }
        *resp = out;
    }
    0
}

fn step(name: &str, f: impl FnOnce() -> c_int) -> c_int {
    let t = Instant::now();
    let rc = f();
    println!("{name} {rc} {:.3}", t.elapsed().as_secs_f64());
    rc
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let change = args.first().map(String::as_str) == Some("--chauthtok");
    let a = if change { &args[1..] } else { &args[..] };
    let (service, user) = (CString::new(a[0].as_str()).unwrap(), CString::new(a[1].as_str()).unwrap());
    let hold: u64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let hidden = input.lines().map(|l| CString::new(l).unwrap()).collect();
    let answers = Answers { hidden: std::cell::RefCell::new(hidden), user: user.clone() };
    let c = Conv { conv, data: &answers as *const Answers as *mut c_void };
    let mut h: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { pam_start(service.as_ptr(), user.as_ptr(), &c, &mut h) };
    println!("start {rc} 0");
    let tty = CString::new("pts/stageb").unwrap();
    unsafe { pam_set_item(h, PAM_TTY, tty.as_ptr() as *const c_void) };
    if change {
        let rc = step("chauthtok", || unsafe { pam_chauthtok(h, 0) });
        unsafe { pam_end(h, rc) };
        std::process::exit(if rc == 0 { 0 } else { 1 });
    }
    let mut rc = step("authenticate", || unsafe { pam_authenticate(h, 0) });
    if rc == 0 {
        rc = step("acct_mgmt", || unsafe { pam_acct_mgmt(h, 0) });
    }
    if rc == 0 {
        rc = step("setcred", || unsafe { pam_setcred(h, PAM_ESTABLISH_CRED) });
    }
    if rc == 0 {
        rc = step("open_session", || unsafe { pam_open_session(h, 0) });
        if rc == 0 {
            println!("session open");
            use std::io::Write;
            std::io::stdout().flush().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(hold));
            step("close_session", || unsafe { pam_close_session(h, 0) });
            step("delete_cred", || unsafe { pam_setcred(h, PAM_DELETE_CRED) });
        }
    }
    unsafe { pam_end(h, rc) };
    std::process::exit(if rc == 0 { 0 } else { 1 });
}
