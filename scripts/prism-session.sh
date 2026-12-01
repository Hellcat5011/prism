#!/bin/sh
# prism-session.sh — starts prismd in sessions without systemd (OpenRC, runit, s6...).
# Run it once from the compositor's autostart (the installer prints the line). It does what
# prismd.service does under systemd: puts ~/.local/bin on PATH, gives D-Bus activated services
# (xdg-desktop-portal) the session's environment and ~/.local/share for Prism's portal, restarts
# prismd if it fails, and keeps its log in ~/.local/state/prism/prismd.log.
# Under systemd it does nothing: prismd.service runs prismd there.

if [ -d /run/systemd/system ] && systemctl --user is-enabled --quiet prismd 2>/dev/null; then
    echo "prism-session: prismd.service is enabled; systemd runs prismd" >&2
    exit 0
fi

PATH="$HOME/.local/bin:/usr/local/bin:/usr/bin:$PATH"
export PATH
data_dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
case ":$data_dirs:" in
    *":${XDG_DATA_HOME:-$HOME/.local/share}:"*) ;;
    *) data_dirs="${XDG_DATA_HOME:-$HOME/.local/share}:$data_dirs" ;;
esac
if command -v dbus-update-activation-environment >/dev/null 2>&1; then
    dbus-update-activation-environment WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP \
        XDG_SESSION_TYPE "XDG_DATA_DIRS=$data_dirs" PATH 2>/dev/null || true
fi

log_dir="${XDG_STATE_HOME:-$HOME/.local/state}/prism"
mkdir -p "$log_dir"
log="$log_dir/prismd.log"
[ -f "$log" ] && mv -f "$log" "$log.old"

socket="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/${WAYLAND_DISPLAY:-wayland-0}"
while :; do
    # Its own session, like the unit's cgroup: whatever prismd started (prism-ui, prism-phoned,
    # the recorder...) goes with it. Apps run in their own process groups and stay.
    setsid prismd >>"$log" 2>&1 &
    pid=$!
    wait "$pid"
    status=$?
    kill -TERM -- "-$pid" 2>/dev/null
    # 0: stopped on purpose, or another prismd already runs.
    [ "$status" = 0 ] && exit 0
    # The compositor is gone: the session is over.
    [ -S "$socket" ] || exit 0
    echo "prism-session: prismd exited with $status; restarting" >>"$log"
    sleep 1
done
