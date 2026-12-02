#!/usr/bin/env python3
"""pam_prism_keyring stage B, inside the throwaway container (run.sh), as root.

The real login and passwd on a terminal (pty), the real PAM stack (pam_unix, pam_systemd,
logind, the user's systemd and bus), the module installed in this container's
/etc/pam.d/login and /etc/pam.d/passwd. Prints PASS/FAIL per check; exit status 1 on any FAIL.
"""

import os
import pty
import pwd
import select
import subprocess
import time

U = "prismtest"
PW = "Stage-B-pw-1"
NEW = "Stage-B-pw-2"
PW3 = "Stage-B-pw-3"
failures = 0


def check(name, ok, detail=""):
    global failures
    if not ok:
        failures += 1
    print(("PASS  " if ok else "FAIL  ") + name + ("" if ok or not detail else f"  [{detail}]"), flush=True)


def run(*args, **kw):
    return subprocess.run(list(args), capture_output=True, text=True, **kw)


GREETD_PAM = """#%PAM-1.0

auth       required     pam_securetty.so
auth       requisite    pam_nologin.so
auth       include      system-local-login
account    include      system-local-login
session    include      system-local-login
"""


def setup():
    # A kept container (run.sh --keep) still has the user and lines from the last run.
    if run("id", U).returncode == 0:
        run("userdel", "-r", U)
    for f in ("/etc/pam.d/login", "/etc/pam.d/passwd"):
        if not os.path.exists(f):
            continue
        text = open(f).read()
        kept, skip = [], False
        for line in text.splitlines():
            if skip:
                skip = False
                continue
            if line == "# prism: keyring":
                skip = True
                continue
            kept.append(line)
        open(f, "w").write("\n".join(kept) + "\n")
    run("useradd", "-m", U)
    subprocess.run(["chpasswd"], input=f"{U}:{PW}\n", text=True, check=True)
    with open("/etc/pam.d/login", "a") as f:
        f.write("# prism: keyring\nauth       optional     pam_prism_keyring.so\n# prism: keyring\nsession    optional     pam_prism_keyring.so\n")
    # greetd's PAM service as Arch's greetd package ships it, and Prism's lines in it and in
    # passwd from the script Settings runs through pkexec (prism_common::keyring::set_login_pam).
    with open("/etc/pam.d/greetd", "w") as f:
        f.write(GREETD_PAM)
    r = run("sh", "/root/pam-keyring-lines.sh", "prism", "prism", "pam_prism_keyring.so")
    greetd = open("/etc/pam.d/greetd").read()
    check("setup: the switch's script adds the greetd and passwd lines", r.returncode == 0
          and greetd == GREETD_PAM + "# prism: keyring\nauth       optional     pam_prism_keyring.so\n# prism: keyring\nsession    optional     pam_prism_keyring.so\n"
          and open("/etc/pam.d/passwd").read().endswith("# prism: keyring\npassword   optional     pam_prism_keyring.so\n"), r.stderr + greetd)
    p = pwd.getpwnam(U)
    home = p.pw_dir
    r = subprocess.run(["runuser", "-u", U, "--", "env", f"HOME={home}", "keyring_ctl", "create"], input=PW, text=True, capture_output=True)
    check("setup: keyring created with the login password", r.stdout.strip() == "created", r.stderr)
    files = {
        ".config/systemd/user/prism-secretd.service": "[Unit]\nDescription=Prism keyring\n[Service]\nType=dbus\nBusName=org.freedesktop.secrets\nExecStart=/usr/bin/prism-secretd\nRestartPreventExitStatus=3\n",
        ".local/share/dbus-1/services/org.freedesktop.secrets.service": "[D-BUS Service]\nName=org.freedesktop.secrets\nExec=/usr/bin/prism-secretd\nSystemdService=prism-secretd.service\n",
        ".local/state/prism/keyring-switch": "enabled prism-secretd.service\n",
    }
    for rel, text in files.items():
        path = os.path.join(home, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)
    run("chown", "-R", f"{U}:{U}", home)
    return p.pw_uid, home


def read_until(fd, needles, timeout):
    """Read from fd until one of needles appears; (needle or None, text)."""
    buf = b""
    end = time.time() + timeout
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                # login(1) hangs up its terminal (vhangup) when it starts: reads fail for a
                # moment. Keep reading until the timeout.
                time.sleep(0.05)
                continue
            if not chunk:
                time.sleep(0.05)
                continue
            buf += chunk
            for n in needles:
                if n.encode() in buf:
                    return n, buf.decode(errors="replace")
    return None, buf.decode(errors="replace")


class Login:
    """`login U` on a pty: the console login."""

    def __init__(self, password):
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            os.execv("/usr/bin/login", ["login", U])
        n, self.pre = read_until(self.fd, ["Password:"], 30)
        self.ok = False
        self.seconds = None
        self.out = ""
        if n is None:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            how = f"exited with status {status >> 8}" if pid else "still running"
            print(f"      login printed before any password prompt: {self.pre[-300:]!r} ({how})", flush=True)
            return
        t = time.time()
        os.write(self.fd, (password + "\n").encode())
        n, self.out = read_until(self.fd, ["$ ", "Login incorrect"], 30)
        self.seconds = time.time() - t
        self.ok = n == "$ "
        if not self.ok:
            print(f"      login printed after the password: {self.out[-300:]!r}", flush=True)

    def close(self):
        try:
            os.write(self.fd, b"exit\n")
        except OSError:
            pass
        end = time.time() + 10
        while time.time() < end:
            pid, _ = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                return
            time.sleep(0.1)
        os.kill(self.pid, 9)
        os.waitpid(self.pid, 0)


def keyring_state(uid, home):
    r = run("runuser", "-u", U, "--", "env", f"HOME={home}", f"XDG_RUNTIME_DIR=/run/user/{uid}", f"DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus", "keyring_ctl", "locked")
    return r.stdout.strip() or r.stderr.strip()[:120]


def wait_state(uid, home, want, timeout):
    end = time.time() + timeout
    s = ""
    while time.time() < end:
        s = keyring_state(uid, home)
        if s == want:
            return s
        time.sleep(0.5)
    return s


def verify(home, password):
    r = subprocess.run(["runuser", "-u", U, "--", "env", f"HOME={home}", "keyring_ctl", "verify"], input=password, text=True, capture_output=True)
    return r.stdout.strip()


def wait_verify(home, password, timeout):
    end = time.time() + timeout
    while time.time() < end:
        if verify(home, password) == "opens":
            return True
        time.sleep(0.5)
    return False


def root_helpers(seconds):
    """Watch for prism-secretd processes running as root (there must be none)."""
    seen = set()
    end = time.time() + seconds
    while time.time() < end:
        for line in run("ps", "-eo", "user:20,args").stdout.splitlines():
            if "prism-secretd" in line:
                seen.add(line.split()[0])
        time.sleep(0.05)
    return seen


def wait_user_gone(uid, timeout=30):
    end = time.time() + timeout
    while time.time() < end and os.path.exists(f"/run/user/{uid}/bus"):
        time.sleep(0.5)


def passwd(old, new):
    pid, fd = pty.fork()
    if pid == 0:
        os.execv("/usr/bin/runuser", ["runuser", "-u", U, "--", "passwd"])
    steps = [(["Current password:"], old), (["New password:"], new), (["Retype new password:"], new)]
    for needles, answer in steps:
        n, out = read_until(fd, needles, 15)
        if n is None:
            os.kill(pid, 9)
            os.waitpid(pid, 0)
            return False, out
        os.write(fd, (answer + "\n").encode())
    n, out = read_until(fd, ["successfully", "failure", "error"], 20)
    os.waitpid(pid, 0)
    return n == "successfully", out


class Driver:
    """A root-run PAM login through the container's "greetd" stack (pam_login), as greetd does."""

    def __init__(self, password, hold=60):
        self.p = subprocess.Popen(["pam_login", "greetd", U, str(hold)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.p.stdin.write(password + "\n")
        self.p.stdin.close()
        self.steps = {}
        self.open = False
        end = time.time() + 30
        while time.time() < end:
            line = self.p.stdout.readline()
            if not line:
                break
            parts = line.split()
            if line.startswith("session open"):
                self.open = True
                break
            if len(parts) == 3:
                self.steps[parts[0]] = (int(parts[1]), float(parts[2]))

    def ok(self):
        return self.open and all(rc == 0 for rc, _ in self.steps.values())

    def slowest(self):
        return max((t for _, t in self.steps.values()), default=0.0)

    def close(self):
        self.p.kill()
        self.p.wait()


def reset_faillock():
    run("faillock", "--user", U, "--reset")


def main():
    uid, home = setup()
    reset_faillock()

    # 1. Login (root, real stack): every call succeeds at once, the keyring opens, the helper
    #    never runs as root.
    d = Driver(PW)
    users = root_helpers(4)
    check("login: every PAM call succeeds", d.ok(), str(d.steps))
    check(f"login: no call held up (slowest {d.slowest():.3f} s)", d.slowest() < 3.0 and d.steps.get("open_session", (1, 9))[1] < 0.3, str(d.steps))
    check("the keyring is unlocked after login", wait_state(uid, home, "unlocked", 20) == "unlocked", keyring_state(uid, home))
    check("no prism-secretd process ever ran as root", "root" not in users and users, str(users))

    # 2. passwd while logged in: the daemon re-wraps; the keyring stays open.
    ok, out = passwd(PW, NEW)
    check("passwd while logged in succeeds", ok, out[-200:])
    check("the keyring follows the new password (daemon running)", wait_verify(home, NEW, 15), verify(home, NEW))
    check("the old password no longer opens it", verify(home, PW) == "no")
    check("the keyring is still unlocked", keyring_state(uid, home) == "unlocked", keyring_state(uid, home))
    d.close()
    wait_user_gone(uid)

    # 3. A wrong password: refused by pam_unix as always.
    d = Driver("not-the-password", hold=0)
    check("a wrong password is refused (by pam_unix)", d.steps.get("authenticate", (0, 0))[0] != 0, str(d.steps))
    d.close()
    reset_faillock()

    # 4. passwd while logged out: the files are re-wrapped.
    ok, out = passwd(NEW, PW3)
    check("passwd while logged out succeeds", ok, out[-200:])
    check("the keyring files follow the new password (no daemon)", wait_verify(home, PW3, 15), verify(home, PW3))

    # 5. Login with the changed password.
    d = Driver(PW3)
    check("login with the changed password succeeds", d.ok(), str(d.steps))
    check("the keyring is unlocked after that login", wait_state(uid, home, "unlocked", 20) == "unlocked", keyring_state(uid, home))
    d.close()
    wait_user_gone(uid)

    # 6. prism-secretd missing: the login is unaffected.
    os.rename("/usr/bin/prism-secretd", "/usr/bin/prism-secretd.away")
    d = Driver(PW3, hold=2)
    check("login works with prism-secretd missing", d.ok(), str(d.steps))
    d.close()
    os.rename("/usr/bin/prism-secretd.away", "/usr/bin/prism-secretd")
    wait_user_gone(uid)

    # 7. Not switched on: the login is unaffected and no helper runs.
    state = os.path.join(home, ".local/state/prism/keyring-switch")
    os.rename(state, state + ".off")
    d = Driver(PW3)
    users = root_helpers(3)
    check("login works for a user not switched on", d.ok(), str(d.steps))
    check("no helper ran for that user", not users, str(users))
    check("the keyring stays locked for that user", wait_state(uid, home, "locked", 10) == "locked", keyring_state(uid, home))
    d.close()
    os.rename(state + ".off", state)
    wait_user_gone(uid)

    # 8. The real login program on a terminal.
    reset_faillock()
    l = Login(PW3)
    check("login(1) on a terminal succeeds", l.ok)
    check("the keyring is unlocked after login(1)", l.ok and wait_state(uid, home, "unlocked", 20) == "unlocked", keyring_state(uid, home))
    l.close()
    wait_user_gone(uid)

    # 9. Nothing crashed.
    j = run("journalctl", "-b", "--no-pager").stdout
    bad = [ln for ln in j.splitlines() if ("segfault" in ln or "dumped core" in ln or "core dump" in ln.lower())]
    check("no segfault or core dump in the journal", not bad, "; ".join(bad[:3]))
    pam_lines = [ln for ln in j.splitlines() if "pam_prism_keyring" in ln]
    print("journal lines from the module:", *pam_lines or ["(none)"], sep="\n  ")
    login_errors = [ln for ln in j.splitlines() if "PAM unable to dlopen" in ln or ("pam_prism_keyring.so" in ln and "error" in ln.lower())]
    check("PAM loaded the module without errors", not login_errors, "; ".join(login_errors[:3]))

    # 10. Switching off: the script takes its lines out again and leaves the files as they were.
    passwd_before = open("/etc/pam.d/passwd").read()
    r = run("sh", "/root/pam-keyring-lines.sh", "off", "off", "pam_prism_keyring.so")
    passwd_after = open("/etc/pam.d/passwd").read()
    check("switching off removes exactly Prism's greetd and passwd lines", r.returncode == 0
          and open("/etc/pam.d/greetd").read() == GREETD_PAM
          and passwd_after == passwd_before.replace("# prism: keyring\npassword   optional     pam_prism_keyring.so\n", "")
          and "pam_prism_keyring" not in passwd_after, r.stderr)

    if failures:
        print("\nlogin, logind and PAM in the journal:")
        lines = run("journalctl", "-b", "--no-pager", "-t", "login", "-t", "systemd-logind", "-t", "pam_login").stdout.splitlines()
        for ln in lines[-40:]:
            print("  " + ln)
        print("  /run/nologin:", "present" if os.path.exists("/run/nologin") else "absent")
        print("  system state:", run("systemctl", "is-system-running").stdout.strip())
    print(f"\n{'ALL PASSED' if failures == 0 else f'{failures} FAILED'}")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
