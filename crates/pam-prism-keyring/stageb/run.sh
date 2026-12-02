#!/bin/bash
# pam_prism_keyring stage B: a throwaway Arch container (pacstrap + systemd-nspawn, no network)
# where the module is installed in the container's own /etc/pam.d/login and passwd and tested
# with the real login and passwd as root (stageb.py). The host's PAM files are never touched.
#
#   cargo build --release -p prism-secret --bin prism-secretd --example keyring_ctl
#   cargo build --release -p pam-prism-keyring --lib --example pam_login
#   sudo crates/pam-prism-keyring/stageb/run.sh [--keep]
#
# --keep leaves the container in /var/tmp/prism-stageb (for a faster run next time);
# otherwise it is deleted at the end.
set -euo pipefail

D=/var/tmp/prism-stageb
M=prism-stageb
KEEP=0
[ "${1:-}" = "--keep" ] && KEEP=1
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)

if [ "$(id -u)" != 0 ]; then
    echo "run with sudo" >&2
    exit 1
fi
for f in target/release/prism-secretd target/release/libpam_prism_keyring.so target/release/examples/keyring_ctl target/release/examples/pam_login; do
    [ -f "$repo/$f" ] || { echo "build it first: $repo/$f" >&2; exit 1; }
done

cleanup() {
    machinectl terminate "$M" >/dev/null 2>&1 || true
    for _ in $(seq 20); do machinectl show "$M" >/dev/null 2>&1 || break; sleep 0.5; done
    if [ "$KEEP" = 0 ] && [ -d "$D" ]; then
        rm -rf --one-file-system "$D"
        echo "container removed"
    fi
}
trap cleanup EXIT

if [ ! -d "$D/usr" ]; then
    echo "== pacstrap (base, libsecret, python) into $D"
    mkdir -p "$D"
    pacstrap -c -K "$D" base libsecret python >/var/tmp/prism-stageb.pacstrap.log 2>&1 \
        || echo "   pacstrap reported errors (usually a hook inside the new root); see /var/tmp/prism-stageb.pacstrap.log"
    grep -iE "error|failed" /var/tmp/prism-stageb.pacstrap.log | head -5 | sed 's/^/   /' || true
fi

echo "== installing the module and prism-secretd into the container"
install -Dm755 "$repo/target/release/prism-secretd" "$D/usr/bin/prism-secretd"
install -Dm755 "$repo/target/release/libpam_prism_keyring.so" "$D/usr/lib/security/pam_prism_keyring.so"
install -Dm755 "$repo/target/release/examples/keyring_ctl" "$D/usr/local/bin/keyring_ctl"
install -Dm755 "$repo/target/release/examples/pam_login" "$D/usr/local/bin/pam_login"
install -Dm644 "$here/stageb.py" "$D/root/stageb.py"
install -Dm644 "$repo/crates/prism-common/src/pam-keyring-lines.sh" "$D/root/pam-keyring-lines.sh"

echo "== booting the container"
systemd-nspawn -q -D "$D" -M "$M" --boot --private-network --console=passive >/var/tmp/prism-stageb.console 2>&1 &
for _ in $(seq 120); do
    if systemd-run -M "$M" --wait --quiet --pipe true >/dev/null 2>&1; then break; fi
    sleep 0.5
done
systemd-run -M "$M" --wait --quiet --pipe systemctl is-system-running --wait >/dev/null 2>&1 || true

echo "== tests"
set +e
systemd-run -M "$M" --wait --quiet --pipe python3 /root/stageb.py
rc=$?
set -e
echo "== stageb.py exited with $rc"
exit $rc
